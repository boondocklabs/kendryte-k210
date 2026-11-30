//! Dedicated fixed-pin SPI3 CS0 transport, independent of FPIOA/SPI0/DVP.
use super::*;
use crate::{
    clock::{ClockError, Clocks},
    mode::{Blocking, Mode},
    pac,
};
#[cfg(feature = "async")]
use crate::{dma::AsyncDma, mode::Async};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spi3Error {
    Clock(ClockError),
    InvalidFrequency,
    InvalidCommand,
    OutOfBounds,
    QuadDisabled,
    InvalidTimeout,
    Timeout,
    Overrun,
    #[cfg(feature = "async")]
    Dma(crate::dma::Error),
}
/// Requested clock for blocking quad-output reads. The even SPI3 divider may
/// yield a lower actual rate when the source clock differs from 390 MHz.
pub const DEFAULT_QUAD_READ_HZ: u32 = 65_000_000;
pub struct Spi3<'d, 'c, M: Mode = Blocking> {
    regs: Option<pac::SPI3>,
    clocks: &'c Clocks,
    source: u32,
    frequency: u32,
    timeout_us: u32,
    _mode: PhantomData<M>,
    #[cfg(feature = "async")]
    dma: Option<&'d mut AsyncDma<'c>>,
    _borrow: PhantomData<&'d mut ()>,
}
impl<'c> Spi3<'c, 'c> {
    /// Take the fixed-pin flash controller. No flash command is sent.
    ///
    /// # Safety
    /// Both harts must execute from SRAM (or be parked), with no active XIP
    /// access or references to flash-mapped memory while this owner exists.
    /// Release/Drop does not restore the inherited XIP configuration.
    pub unsafe fn new(
        regs: pac::SPI3,
        clocks: &'c Clocks,
        frequency: u32,
    ) -> Result<Self, Spi3Error> {
        let source = clocks.enable_flash().map_err(Spi3Error::Clock)?;
        let div = divider(source, frequency).ok_or(Spi3Error::InvalidFrequency)?;
        unsafe {
            regs.ser.write(|w| w.bits(0));
            regs.ssienr.write(|w| w.bits(0));
            regs.xip_ser.write(|w| w.bits(0));
            regs.xip_ctrl.write(|w| w.bits(0));
            regs.imr.write(|w| w.bits(0));
            regs.dmacr.write(|w| w.bits(0));
            regs.ctrlr0.write(|w| w.bits(7));
            regs.ctrlr1.write(|w| w.bits(0));
            regs.spi_ctrlr0.write(|w| w.bits(0));
            regs.endian.write(|w| w.bits(0));
            regs.baudr.write(|w| w.bits(u32::from(div)));
        }
        regs.icr.read();
        Ok(Self {
            regs: Some(regs),
            clocks,
            source,
            frequency: source / u32::from(div),
            timeout_us: 100_000,
            _mode: PhantomData,
            #[cfg(feature = "async")]
            dma: None,
            _borrow: PhantomData,
        })
    }
}
impl<M: Mode> Spi3<'_, '_, M> {
    pub fn frequency(&self) -> u32 {
        self.frequency
    }
    pub fn configure(&mut self, frequency: u32) -> Result<(), Spi3Error> {
        let div = divider(self.source, frequency).ok_or(Spi3Error::InvalidFrequency)?;
        self.abort();
        unsafe {
            self.regs
                .as_ref()
                .unwrap()
                .baudr
                .write(|w| w.bits(u32::from(div)));
        }
        self.frequency = self.source / u32::from(div);
        Ok(())
    }
    fn stop(&self) {
        if let Some(r) = self.regs.as_ref() {
            unsafe {
                r.ser.write(|w| w.bits(0));
                r.ssienr.write(|w| w.bits(0));
                r.dmacr.write(|w| w.bits(0));
            }
            r.icr.read();
        }
    }
    fn abort(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            if let Some(dma) = self.dma.as_mut() {
                dma.cancel();
            }
        }
        self.stop();
    }
    pub fn release(mut self) -> pac::SPI3 {
        self.abort();
        self.regs.take().unwrap()
    }
}
impl<'d, 'c> Spi3<'d, 'c> {
    pub fn set_timeout_us(&mut self, us: u32) -> Result<(), Spi3Error> {
        if us == 0 {
            return Err(Spi3Error::InvalidTimeout);
        }
        self.timeout_us = us;
        Ok(())
    }
    #[cfg(feature = "async")]
    pub fn into_async<'a>(mut self, dma: &'a mut AsyncDma<'c>) -> Spi3<'a, 'c, Async> {
        self.abort();
        Spi3 {
            regs: self.regs.take(),
            clocks: self.clocks,
            source: self.source,
            frequency: self.frequency,
            timeout_us: self.timeout_us,
            _mode: PhantomData,
            dma: Some(dma),
            _borrow: PhantomData,
        }
    }
    fn check(&self, start: u64) -> Result<(), Spi3Error> {
        let r = self.regs.as_ref().unwrap();
        if r.risr.read().bits() & 0x0e != 0 {
            return Err(Spi3Error::Overrun);
        }
        if crate::delay::cycle_count().wrapping_sub(start)
            >= u64::from(self.clocks.cpu().0) * u64::from(self.timeout_us) / 1_000_000
        {
            return Err(Spi3Error::Timeout);
        }
        Ok(())
    }

    /// Read through the flash's 1-1-4 Quad Output Fast Read (`0x6B`) command.
    /// Uses 65 MHz by default on the tested 390 MHz SPI3 source, splitting
    /// requests into FIFO-sized chunks so polling cannot overrun the RX FIFO.
    /// Requires the common status-register-2 Quad Enable bit to be set.
    /// Restores the normal single-line bus configuration before returning.
    pub fn read_quad(&mut self, offset: u32, out: &mut [u8]) -> Result<(), Spi3Error> {
        if out.is_empty() {
            return Ok(());
        }
        if u64::from(offset) + out.len() as u64 > 0x0100_0000 {
            return Err(Spi3Error::OutOfBounds);
        }
        let mut status2 = [0];
        self.command(&[0x35], &[], &mut status2)?;
        if status2[0] & 0x02 == 0 {
            return Err(Spi3Error::QuadDisabled);
        }
        let div = divider_with_limit(self.source, DEFAULT_QUAD_READ_HZ, DEFAULT_QUAD_READ_HZ)
            .ok_or(Spi3Error::InvalidFrequency)?;
        self.stop();
        let r = self.regs.as_ref().unwrap();
        let old_div = r.baudr.read().bits();
        let old_delay = r.rx_sample_delay.read().bits();
        unsafe {
            r.baudr.write(|w| w.bits(u32::from(div)));
            r.rx_sample_delay.write(|w| w.bits(0));
        }
        let result = (|| {
            for (index, chunk) in out.chunks_mut(16).enumerate() {
                let address = offset + (index * 16) as u32;
                r.icr.read();
                unsafe {
                    r.ser.write(|w| w.bits(0));
                    r.ssienr.write(|w| w.bits(0));
                    r.ctrlr0.write(|w| w.bits(7 | (3 << 10) | (2 << 22)));
                    r.ctrlr1.write(|w| w.bits((chunk.len() - 1) as u32));
                    r.spi_ctrlr0
                        .write(|w| w.bits((8 << 11) | (2 << 8) | (6 << 2)));
                    r.ssienr.write(|w| w.bits(1));
                    r.dr[0].write(|w| w.bits(0x6b));
                    r.dr[0].write(|w| w.bits(address));
                    r.ser.write(|w| w.bits(1));
                }
                let start = crate::delay::cycle_count();
                for byte in chunk {
                    loop {
                        self.check(start)?;
                        if r.rxflr.read().bits() != 0 {
                            *byte = r.dr[0].read().bits() as u8;
                            break;
                        }
                    }
                }
                while r.sr.read().bits() & 5 != 4 {
                    self.check(start)?;
                }
                self.stop();
            }
            Ok(())
        })();
        self.stop();
        unsafe {
            r.baudr.write(|w| w.bits(old_div));
            r.rx_sample_delay.write(|w| w.bits(old_delay));
            r.ctrlr0.write(|w| w.bits(7));
            r.ctrlr1.write(|w| w.bits(0));
            r.spi_ctrlr0.write(|w| w.bits(0));
        }
        result
    }
}
impl Bus for Spi3<'_, '_> {
    type Error = Spi3Error;
    fn command(&mut self, command: &[u8], write: &[u8], read: &mut [u8]) -> Result<(), Spi3Error> {
        valid(command, write, read)?;
        self.abort();
        let r = self.regs.as_ref().unwrap();
        let start = crate::delay::cycle_count();
        // Native CS may rise on TX starvation. Keep a blocking command atomic
        // with respect to local interrupts; async writes use continuous DMA.
        let result = crate::interrupt::free(|| {
            unsafe {
                r.ctrlr0
                    .write(|w| w.bits(7 | if read.is_empty() { 1 << 10 } else { 3 << 10 }));
                r.ctrlr1
                    .write(|w| w.bits(read.len().saturating_sub(1) as u32));
                r.ssienr.write(|w| w.bits(1));
            }
            let total = command.len() + write.len();
            let first = total.min(32);
            for &b in command.iter().chain(write).take(first) {
                unsafe {
                    r.dr[0].write(|w| w.bits(u32::from(b)));
                }
            }
            unsafe {
                r.ser.write(|w| w.bits(1));
            }
            let mut sent = first;
            let mut received = 0;
            loop {
                self.check(start)?;
                while sent < total && r.txflr.read().bits() < 32 {
                    let b = if sent < command.len() {
                        command[sent]
                    } else {
                        write[sent - command.len()]
                    };
                    unsafe {
                        r.dr[0].write(|w| w.bits(u32::from(b)));
                    }
                    sent += 1;
                }
                while received < read.len() && r.rxflr.read().bits() != 0 {
                    read[received] = r.dr[0].read().bits() as u8;
                    received += 1;
                }
                if sent == total && received == read.len() && r.sr.read().bits() & 5 == 4 {
                    break;
                }
            }
            self.check(start)
        });
        self.stop();
        result
    }
}
#[cfg(feature = "async")]
impl<'c> Spi3<'_, 'c, Async> {
    pub fn into_blocking(mut self) -> Spi3<'c, 'c> {
        self.abort();
        self.dma.take();
        Spi3 {
            regs: self.regs.take(),
            clocks: self.clocks,
            source: self.source,
            frequency: self.frequency,
            timeout_us: self.timeout_us,
            _mode: PhantomData,
            dma: None,
            _borrow: PhantomData,
        }
    }
}
#[cfg(feature = "async")]
impl AsyncBus for Spi3<'_, '_, Async> {
    type Error = Spi3Error;
    async fn command(
        &mut self,
        command: &[u8],
        write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Spi3Error> {
        valid(command, write, read)?;
        self.dma
            .as_mut()
            .unwrap()
            .flash_command(self.regs.as_ref().unwrap(), command, write, read)
            .await
            .map_err(Spi3Error::Dma)
    }
}
impl<M: Mode> Drop for Spi3<'_, '_, M> {
    fn drop(&mut self) {
        self.abort();
    }
}
fn divider(source: u32, hz: u32) -> Option<u16> {
    divider_with_limit(source, hz, 25_000_000)
}
fn divider_with_limit(source: u32, hz: u32, limit: u32) -> Option<u16> {
    if hz == 0 || hz > limit {
        return None;
    }
    let d = (u64::from(source).div_ceil(u64::from(hz)).max(2) + 1) & !1;
    u16::try_from(d).ok().filter(|&d| d != 0)
}
fn valid(command: &[u8], write: &[u8], read: &[u8]) -> Result<(), Spi3Error> {
    if command.is_empty()
        || command.len() > 8
        || write.len() > PAGE_SIZE
        || read.len() > READ_CHUNK
        || (!write.is_empty() && !read.is_empty())
    {
        Err(Spi3Error::InvalidCommand)
    } else {
        Ok(())
    }
}
