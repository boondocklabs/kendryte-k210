use super::{Error, Instance, Spi};
use crate::{
    dma::{AsyncDma, SPI_BLOCK},
    mode::Async,
    pac,
};
use core::{future::poll_fn, marker::PhantomData, task::Poll};
use embedded_hal_async::spi::SpiBus;

impl<'a, 'c, P: Instance> Spi<'a, 'c, P> {
    /// Consume the blocking SPI owner and borrow a whole-controller async DMA
    /// owner. Transfers above 16 bytes use permanently reserved uncached staging;
    /// short control transfers use bounded cooperative FIFO polling. Caller
    /// slices need not be uncached or static. Enable DMA IRQs 27/28 first.
    pub fn into_async<'d>(self, dma: &'d mut AsyncDma<'c>) -> Spi<'d, 'c, P, Async>
    where
        'a: 'd,
    {
        self.stop();
        let owner = core::mem::ManuallyDrop::new(self);
        Spi {
            // SAFETY: consuming mode conversion transfers all tokens and route
            // guards exactly once, without running the old owner's Drop.
            regs: unsafe { core::ptr::read(&owner.regs) },
            dvp: unsafe { core::ptr::read(&owner.dvp) },
            _routes: unsafe { core::ptr::read(&owner._routes) },
            clocks: owner.clocks,
            source: owner.source,
            actual: owner.actual,
            control: owner.control,
            timeout_us: owner.timeout_us,
            _mode: PhantomData,
            dma: Some(dma),
        }
    }
}
// Drop stops SSI on cancellation. configure()/the next operation also stops
// SSI after a forgotten future. No DMA sees caller memory.
struct FifoTransfer<'a>(&'a pac::spi0::RegisterBlock);
impl Drop for FifoTransfer<'_> {
    fn drop(&mut self) {
        unsafe {
            self.0.ser.write(|w| w.bits(0));
            self.0.ssienr.write(|w| w.bits(0));
            self.0.dmacr.write(|w| w.bits(0));
        }
        self.0.icr.read();
    }
}
impl<P: Instance> Spi<'_, '_, P, Async> {
    async fn exchange_fifo(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Error> {
        let n = read.len().max(write.len());
        debug_assert!(n > 0 && n <= 16);
        self.dma.as_mut().unwrap().cancel();
        self.stop();
        let regs = self.regs();
        let guard = FifoTransfer(regs);
        unsafe {
            regs.ctrlr0.write(|w| w.bits(self.control));
            regs.ctrlr1.write(|w| w.bits(0));
            regs.spi_ctrlr0.write(|w| w.bits(0));
            regs.endian.write(|w| w.bits(0));
            regs.dmacr.write(|w| w.bits(0));
            regs.ssienr.write(|w| w.bits(1));
            // At most half the FIFO: all frames can be queued before starting.
            for i in 0..n {
                regs.dr[0].write(|w| w.bits(u32::from(write.get(i).copied().unwrap_or(0xff))));
            }
            regs.ser.write(|w| w.bits(1));
        }
        let mut received = 0;
        let result = poll_fn(|cx| {
            // A bounded poll completes fast control bytes without an IRQ round
            // trip, but yields for slow clocks or stalled hardware. Runtime
            // timeouts remain effective and Drop stops SSI on cancellation.
            for _ in 0..32 {
                let status = regs.risr.read().bits();
                if status & (1 << 5) != 0 {
                    return Poll::Ready(Err(Error::ModeFault));
                }
                if status & 0x0e != 0 {
                    return Poll::Ready(Err(Error::Overrun));
                }
                while received < n && regs.rxflr.read().bits() != 0 {
                    let byte = regs.dr[0].read().bits() as u8;
                    if received < read.len() {
                        read[received] = byte;
                    }
                    received += 1;
                }
                if received == n && regs.sr.read().bits() & 5 == 4 {
                    return Poll::Ready(Ok(()));
                }
                core::hint::spin_loop();
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        })
        .await;
        drop(guard);
        result
    }
    async fn exchange_dma(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Error> {
        let length = read.len().max(write.len());
        if length == 0 {
            return Ok(());
        }
        if length <= 16 {
            return self.exchange_fifo(read, write).await;
        }
        let regs = self.regs.as_ref().unwrap();
        let dma = self.dma.as_mut().unwrap();
        for start in (0..length).step_by(SPI_BLOCK) {
            let n = (length - start).min(SPI_BLOCK);
            let rx_start = start.min(read.len());
            let rx_end = (start + n).min(read.len());
            let tx_start = start.min(write.len());
            let tx_end = (start + n).min(write.len());
            dma.spi_exchange(
                regs,
                P::INDEX,
                self.control,
                n,
                &write[tx_start..tx_end],
                &mut read[rx_start..rx_end],
            )
            .await
            .map_err(Error::Dma)?;
        }
        Ok(())
    }
}
impl<P: Instance> SpiBus<u8> for Spi<'_, '_, P, Async> {
    async fn read(&mut self, read: &mut [u8]) -> Result<(), Error> {
        self.exchange_dma(read, &[]).await
    }
    async fn write(&mut self, write: &[u8]) -> Result<(), Error> {
        self.exchange_dma(&mut [], write).await
    }
    async fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Error> {
        self.exchange_dma(read, write).await
    }
    async fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Error> {
        let mut input = [0u8; SPI_BLOCK];
        for chunk in words.chunks_mut(SPI_BLOCK) {
            input[..chunk.len()].copy_from_slice(chunk);
            self.exchange_dma(chunk, &input[..chunk.len()]).await?;
        }
        Ok(())
    }
    async fn flush(&mut self) -> Result<(), Error> {
        poll_fn(|cx| {
            if self.regs().sr.read().bits() & 5 == 4 {
                Poll::Ready(Ok(()))
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    }
}

struct Selected<'a, CS: embedded_hal::digital::OutputPin> {
    cs: &'a mut CS,
    armed: bool,
}
impl<CS: embedded_hal::digital::OutputPin> Selected<'_, CS> {
    fn finish(&mut self) -> Result<(), CS::Error> {
        let result = self.cs.set_high();
        if result.is_ok() {
            self.armed = false;
        }
        result
    }
}
impl<CS: embedded_hal::digital::OutputPin> Drop for Selected<'_, CS> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.cs.set_high();
        }
    }
}
impl<
        B: SpiBus<u8>,
        CS: embedded_hal::digital::OutputPin,
        D: embedded_hal_async::delay::DelayNs,
    > embedded_hal_async::spi::SpiDevice<u8> for super::Device<B, CS, D>
{
    async fn transaction(
        &mut self,
        operations: &mut [embedded_hal_async::spi::Operation<'_, u8>],
    ) -> Result<(), Self::Error> {
        use super::DeviceError;
        use embedded_hal_async::spi::Operation;
        if let Err(error) = self.cs.set_low() {
            let _ = self.cs.set_high();
            return Err(DeviceError::ChipSelect(error));
        }
        let mut selected = Selected {
            cs: &mut self.cs,
            armed: true,
        };
        let result = async {
            for op in operations {
                match op {
                    Operation::Read(b) => self.bus.read(b).await?,
                    Operation::Write(b) => self.bus.write(b).await?,
                    Operation::Transfer(r, w) => self.bus.transfer(r, w).await?,
                    Operation::TransferInPlace(b) => self.bus.transfer_in_place(b).await?,
                    Operation::DelayNs(ns) => {
                        self.bus.flush().await?;
                        self.delay.delay_ns(*ns).await;
                    }
                }
            }
            Ok(())
        }
        .await;
        let flush = self.bus.flush().await;
        let deselect = selected.finish();
        result.and(flush).map_err(DeviceError::Bus)?;
        deselect.map_err(DeviceError::ChipSelect)
    }
}
