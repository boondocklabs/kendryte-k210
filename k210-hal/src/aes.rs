//! Hardware AES-128/192/256 ECB/CBC block operations (no padding or authentication).
//! Async operations use IRQ-driven output DMA and bounded CPU input-FIFO service
//! (at most 1 KiB per poll), with aligned word-load/copy fast paths.
//! This peripheral exposes no dedicated completion interrupt.
#[cfg(feature = "async")]
use crate::mode::Async;
use crate::{
    clock::Clocks,
    mode::{Blocking, Mode as DriverMode},
    pac,
};
use core::{marker::PhantomData, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Encrypt,
    Decrypt,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CipherMode {
    Ecb,
    Cbc { iv: [u8; 16] },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidKeyLength,
    InvalidLength,
    OutputLength,
    InvalidTimeout,
    Timeout,
    #[cfg(feature = "async")]
    Dma(crate::dma::Error),
}
pub struct Aes<'c, M: DriverMode = Blocking> {
    regs: pac::AES,
    clocks: &'c Clocks,
    timeout: Duration,
    _mode: PhantomData<M>,
}
impl<'c> Aes<'c> {
    /// Blocking deadline only. Async callers use a runtime timeout wrapper;
    /// dropping the future cancels DMA and resets the peripheral.
    pub fn set_timeout(&mut self, timeout: Duration) -> Result<(), Error> {
        if timeout.is_zero()
            || timeout.as_nanos()
                > u128::from(u64::MAX) * 1_000_000_000 / u128::from(self.clocks.cpu().0)
        {
            return Err(Error::InvalidTimeout);
        }
        self.timeout = timeout;
        Ok(())
    }
    pub fn new(regs: pac::AES, clocks: &'c Clocks) -> Self {
        clocks.reset_crypto(true);
        Self {
            regs,
            clocks,
            timeout: Duration::from_secs(2),
            _mode: PhantomData,
        }
    }
    pub fn crypt(
        &mut self,
        key: &[u8],
        mode: CipherMode,
        direction: Direction,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        validate(key.len(), input.len(), output.len())?;
        if input.is_empty() {
            return Ok(());
        }
        self.begin(key, mode, direction, input.len());
        let guard = Reset(self);
        let start = crate::delay::cycle_count();
        let (mut sent, mut received) = (0, 0);
        loop {
            if guard.0.expired(start) {
                return Err(Error::Timeout);
            }
            if guard.0.pump(input, output, &mut sent, &mut received) {
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }
    #[cfg(feature = "async")]
    pub fn into_async(self) -> Aes<'c, Async> {
        self.convert()
    }
}
impl<'c, M: DriverMode> Aes<'c, M> {
    fn expired(&self, start: u64) -> bool {
        u128::from(crate::delay::cycle_count().wrapping_sub(start)) * 1_000_000_000
            >= self.timeout.as_nanos() * u128::from(self.clocks.cpu().0)
    }
    fn reset(&self) {
        self.clocks.reset_crypto(true);
        unsafe {
            self.regs.en.write(|w| w.bits(0));
            self.regs.dma_sel.write(|w| w.bits(0));
            for r in &self.regs.key {
                r.write(|w| w.bits(0));
            }
            for r in &self.regs.key_ext {
                r.write(|w| w.bits(0));
            }
            for r in &self.regs.iv {
                r.write(|w| w.bits(0));
            }
        }
        crate::dma::fence();
    }
    fn begin(&self, key: &[u8], mode: CipherMode, direction: Direction, len: usize) {
        self.reset();
        unsafe {
            self.regs.endian.write(|w| w.bits(1));
            self.regs.dma_sel.write(|w| w.bits(0));
            for (i, chunk) in key.rchunks_exact(4).enumerate() {
                let word = u32::from_le_bytes(chunk.try_into().unwrap());
                if i < 4 {
                    self.regs.key[i].write(|w| w.bits(word));
                } else {
                    self.regs.key_ext[i - 4].write(|w| w.bits(word));
                }
            }
            if let CipherMode::Cbc { iv } = mode {
                for (i, chunk) in iv.rchunks_exact(4).enumerate() {
                    self.regs.iv[i]
                        .write(|w| w.bits(u32::from_le_bytes(chunk.try_into().unwrap())));
                }
            }
            let control = (((key.len() / 8) - 2) as u32) << 3
                | u32::from(matches!(mode, CipherMode::Cbc { .. }));
            self.regs.mode_ctl.write(|w| w.bits(control));
            self.regs
                .encrypt_sel
                .write(|w| w.bits(u32::from(direction == Direction::Decrypt)));
            self.regs.aad_num.write(|w| w.bits(u32::MAX));
            self.regs.pc_num.write(|w| w.bits((len - 1) as u32));
            self.regs.en.write(|w| w.bits(1));
        }
        crate::dma::fence();
    }
    // Each step drains output before feeding more input to avoid FIFO deadlock.
    fn pump(
        &self,
        input: &[u8],
        output: &mut [u8],
        sent: &mut usize,
        received: &mut usize,
    ) -> bool {
        for _ in 0..64 {
            let mut progress = false;
            if *received < output.len() && self.regs.data_out_flag.read().bits() & 1 != 0 {
                output[*received..*received + 4]
                    .copy_from_slice(&self.regs.out_data.read().bits().to_le_bytes());
                *received += 4;
                progress = true;
            }
            if *sent < input.len() && self.regs.data_in_flag.read().bits() & 1 != 0 {
                let word = u32::from_le_bytes(input[*sent..*sent + 4].try_into().unwrap());
                unsafe {
                    self.regs.text_data.write(|w| w.bits(word));
                }
                *sent += 4;
                progress = true;
            }
            if *received == output.len() {
                return true;
            }
            if !progress {
                break;
            }
        }
        false
    }
    #[cfg(feature = "async")]
    fn convert<N: DriverMode>(self) -> Aes<'c, N> {
        self.reset();
        let s = core::mem::ManuallyDrop::new(self);
        Aes {
            regs: unsafe { core::ptr::read(&s.regs) },
            clocks: s.clocks,
            timeout: s.timeout,
            _mode: PhantomData,
        }
    }
}
#[cfg(feature = "async")]
impl<'c> Aes<'c, Async> {
    pub fn into_blocking(self, dma: &mut crate::dma::AsyncDma<'_>) -> Aes<'c> {
        dma.cancel();
        self.convert()
    }
    /// Output uses IRQ-driven DMA; input FIFO pumping is bounded to 1 KiB per poll.
    /// Wrap in a runtime timeout to bound stalled hardware.
    /// A completed chunk prefix can remain visible on error/cancellation.
    /// The next operation quiesces DMA before resetting a forgotten operation.
    pub async fn crypt(
        &mut self,
        dma: &mut crate::dma::AsyncDma<'_>,
        key: &[u8],
        mode: CipherMode,
        direction: Direction,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        validate(key.len(), input.len(), output.len())?;
        dma.cancel();
        if input.is_empty() {
            self.reset();
            return Ok(());
        }
        self.begin(key, mode, direction, input.len());
        unsafe {
            self.regs.dma_sel.write(|w| w.bits(1));
        }
        let guard = Reset(self);
        for (plain, cipher) in input
            .chunks(crate::dma::AES_DMA_BYTES)
            .zip(output.chunks_mut(crate::dma::AES_DMA_BYTES))
        {
            dma.aes_chunk(&guard.0.regs, plain, cipher)
                .await
                .map_err(Error::Dma)?;
        }
        Ok(())
    }
}
impl<M: DriverMode> Drop for Aes<'_, M> {
    fn drop(&mut self) {
        self.reset();
    }
}
struct Reset<'a, 'c, M: DriverMode>(&'a mut Aes<'c, M>);
impl<M: DriverMode> Drop for Reset<'_, '_, M> {
    fn drop(&mut self) {
        self.0.reset();
    }
}
fn validate(key: usize, input: usize, output: usize) -> Result<(), Error> {
    if !matches!(key, 16 | 24 | 32) {
        return Err(Error::InvalidKeyLength);
    }
    if input % 16 != 0 || input > u32::MAX as usize {
        return Err(Error::InvalidLength);
    }
    if input != output {
        return Err(Error::OutputLength);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn block_key_and_output_validation() {
        for k in [16, 24, 32] {
            for n in [0, 16, 64, 65536] {
                assert_eq!(validate(k, n, n), Ok(()));
            }
        }
        assert_eq!(validate(17, 16, 16), Err(Error::InvalidKeyLength));
        assert_eq!(validate(16, 17, 17), Err(Error::InvalidLength));
        assert_eq!(validate(16, 16, 32), Err(Error::OutputLength));
    }
}
