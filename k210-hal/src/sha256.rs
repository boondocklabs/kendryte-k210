//! Hardware SHA-256 with byte-exact padding and native Async input DMA.
//! One-shot hashes support up to 65535 padded 64-byte blocks. Async uses
//! native whole-block input DMA and IRQ completion.
#[cfg(feature = "async")]
use crate::mode::Async;
use crate::{
    clock::Clocks,
    mode::{Blocking, Mode},
    pac,
};
use core::{marker::PhantomData, time::Duration};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MessageTooLong,
    InvalidTimeout,
    Timeout,
    Overflow,
    #[cfg(feature = "async")]
    Dma(crate::dma::Error),
}
pub struct Sha256<'c, M: Mode = Blocking> {
    regs: pac::SHA256,
    clocks: &'c Clocks,
    timeout: Duration,
    _mode: PhantomData<M>,
}
impl<'c> Sha256<'c> {
    /// Blocking deadline only. Async callers use a runtime timeout wrapper;
    /// dropping the future drains its current DMA chunk and resets the peripheral.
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
    pub fn new(regs: pac::SHA256, clocks: &'c Clocks) -> Self {
        clocks.reset_crypto(false);
        Self {
            regs,
            clocks,
            timeout: Duration::from_secs(2),
            _mode: PhantomData,
        }
    }
    pub fn hash(&mut self, input: &[u8]) -> Result<[u8; 32], Error> {
        let total = padded_length(input.len())?;
        self.begin(total);
        let guard = Reset(self);
        let start = crate::delay::cycle_count();
        let mut sent = 0;
        loop {
            if guard.0.expired(start) {
                return Err(Error::Timeout);
            }
            if guard.0.pump(input, total, &mut sent)? {
                return Ok(guard.0.result());
            }
            core::hint::spin_loop();
        }
    }
    #[cfg(feature = "async")]
    pub fn into_async(self) -> Sha256<'c, Async> {
        self.convert()
    }
}
impl<'c, M: Mode> Sha256<'c, M> {
    fn expired(&self, start: u64) -> bool {
        u128::from(crate::delay::cycle_count().wrapping_sub(start)) * 1_000_000_000
            >= self.timeout.as_nanos() * u128::from(self.clocks.cpu().0)
    }
    fn reset(&self) {
        self.clocks.reset_crypto(false);
        unsafe {
            self.regs.function_reg_1.write(|w| w.bits(0));
        }
        crate::dma::fence();
    }
    fn begin(&self, total: usize) {
        self.reset();
        unsafe {
            self.regs.num_reg.write(|w| w.bits((total / 64) as u32));
            self.regs.function_reg_1.write(|w| w.bits(0));
            self.regs.function_reg_0.write(|w| w.bits((1 << 16) | 1));
        }
        crate::dma::fence();
    }
    fn pump(&self, input: &[u8], total: usize, sent: &mut usize) -> Result<bool, Error> {
        for _ in 0..64 {
            if *sent == total || self.regs.function_reg_1.read().bits() & (1 << 8) != 0 {
                break;
            }
            let word = padded_word(input, *sent, total);
            unsafe {
                self.regs.data_in.write(|w| w.bits(word));
            }
            *sent += 4;
        }
        let status = self.regs.function_reg_0.read().bits();
        if status & (1 << 8) != 0 {
            return Err(Error::Overflow);
        }
        Ok(*sent == total && status & 1 != 0)
    }
    fn result(&self) -> [u8; 32] {
        let mut out = [0; 32];
        for (i, chunk) in out.chunks_exact_mut(4).enumerate() {
            chunk.copy_from_slice(&self.regs.result[7 - i].read().bits().to_le_bytes());
        }
        out
    }
    #[cfg(feature = "async")]
    fn convert<N: Mode>(self) -> Sha256<'c, N> {
        self.reset();
        let s = core::mem::ManuallyDrop::new(self);
        Sha256 {
            regs: unsafe { core::ptr::read(&s.regs) },
            clocks: s.clocks,
            timeout: s.timeout,
            _mode: PhantomData,
        }
    }
}
#[cfg(feature = "async")]
impl<'c> Sha256<'c, Async> {
    pub fn into_blocking(self, dma: &mut crate::dma::AsyncDma<'_>) -> Sha256<'c> {
        dma.cancel();
        self.convert()
    }
    /// Feed padded blocks with IRQ-completed native SHA input DMA.
    /// Digest is returned only after
    /// completion. All DMA pointers refer to permanently retained staging.
    /// A runtime timeout bounds async waits. Cancellation drains the current
    /// staged chunk before reset; it waits for hardware quiescence, without IRQs.
    pub async fn hash(
        &mut self,
        dma: &mut crate::dma::AsyncDma<'_>,
        input: &[u8],
    ) -> Result<[u8; 32], Error> {
        let total = padded_length(input.len())?;
        dma.cancel();
        self.begin(total);
        unsafe {
            self.regs.function_reg_1.write(|w| w.bits(1));
        }
        let guard = Reset(self);
        let mut words = [0u32; crate::dma::SHA_DMA_BYTES / 4];
        for offset in (0..total).step_by(words.len() * 4) {
            let n = (total - offset).min(words.len() * 4) / 4;
            for (i, w) in words[..n].iter_mut().enumerate() {
                *w = padded_word(input, offset + i * 4, total);
            }
            dma.sha_chunk(&words[..n]).await.map_err(Error::Dma)?;
        }
        core::future::poll_fn(|cx| {
            use core::task::Poll;
            let status = guard.0.regs.function_reg_0.read().bits();
            if status & (1 << 8) != 0 {
                return Poll::Ready(Err(Error::Overflow));
            }
            if status & 1 != 0 {
                Poll::Ready(Ok(guard.0.result()))
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    }
}
impl<M: Mode> Drop for Sha256<'_, M> {
    fn drop(&mut self) {
        self.reset();
    }
}
struct Reset<'a, 'c, M: Mode>(&'a mut Sha256<'c, M>);
impl<M: Mode> Drop for Reset<'_, '_, M> {
    fn drop(&mut self) {
        self.0.reset();
    }
}
fn padded_length(n: usize) -> Result<usize, Error> {
    let total = n
        .checked_add(9)
        .and_then(|n| n.checked_add(63))
        .map(|n| n / 64 * 64)
        .ok_or(Error::MessageTooLong)?;
    if total / 64 > 65535 {
        Err(Error::MessageTooLong)
    } else {
        Ok(total)
    }
}
fn padded_word(input: &[u8], offset: usize, total: usize) -> u32 {
    if offset + 4 <= input.len() {
        return u32::from_le_bytes(input[offset..offset + 4].try_into().unwrap());
    }
    let mut b = [0; 4];
    let bits = (input.len() as u64 * 8).to_be_bytes();
    for (i, out) in b.iter_mut().enumerate() {
        let p = offset + i;
        *out = if p < input.len() {
            input[p]
        } else if p == input.len() {
            0x80
        } else if p >= total - 8 {
            bits[p - (total - 8)]
        } else {
            0
        };
    }
    u32::from_le_bytes(b)
}
#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    #[test]
    fn padding_boundaries_and_length_encoding() {
        for n in [0, 1, 3, 55, 56, 63, 64, 65, 127, 128, 129, 1024] {
            let input = std::vec![0x61;n];
            let total = padded_length(n).unwrap();
            assert_eq!(total % 64, 0);
            assert!(total >= n + 9 && total <= n + 72);
            let mut bytes = std::vec::Vec::new();
            for p in (0..total).step_by(4) {
                bytes.extend_from_slice(&padded_word(&input, p, total).to_le_bytes());
            }
            assert_eq!(&bytes[..n], &input);
            assert_eq!(bytes[n], 0x80);
            assert!(bytes[n + 1..total - 8].iter().all(|&b| b == 0));
            assert_eq!(&bytes[total - 8..], &(n as u64 * 8).to_be_bytes());
        }
        assert_eq!(padded_length(65535 * 64 - 9), Ok(65535 * 64));
        assert!(padded_length(65535 * 64 - 8).is_err());
        assert!(padded_length(usize::MAX).is_err());
    }
}
