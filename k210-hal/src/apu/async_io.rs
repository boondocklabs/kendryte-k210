use super::{copy_samples, Apu, Error, Status, BLOCK_SAMPLES, DIRECTIONS};
use crate::{
    dma::{fence, AsyncDma},
    interrupt::Binding,
    mode::Async,
    pac,
};
use core::{
    cell::RefCell,
    future::poll_fn,
    marker::PhantomData,
    task::{Poll, Waker},
};
use critical_section::Mutex;

struct State {
    owned: bool,
    waker: Option<Waker>,
    count: u32,
}
static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    owned: false,
    waker: None,
    count: 0,
}));
/// APU data-ready handler, sharing I2S0's PLIC source 5. I2S FIFO interrupts
/// must remain masked; this owner also retains the I2S0 PAC token.
pub struct InterruptHandler;
impl InterruptHandler {
    /// Mask ready events until their buffers have been DMA-drained. Do not clear
    /// ready here: foreground owns the event until the final sample is copied.
    pub fn on_interrupt() {
        let wake = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            if !s.owned {
                return None;
            }
            let regs = unsafe { &*pac::APU::ptr() };
            if regs.int_stat.read().bits() & !regs.int_mask.read().bits() & 3 == 0 {
                return None;
            }
            unsafe {
                regs.int_mask.write(|w| w.bits(3));
            }
            fence();
            s.count = s.count.wrapping_add(1);
            s.waker.take()
        });
        if let Some(w) = wake {
            w.wake();
        }
    }
}
/// Wrapping data-ready interrupt count for this APU owner.
pub fn interrupt_count() -> u32 {
    critical_section::with(|cs| STATE.borrow(cs).borrow().count)
}
fn disarm() {
    critical_section::with(|cs| {
        let regs = unsafe { &*pac::APU::ptr() };
        unsafe {
            regs.int_mask.write(|w| w.bits(3));
        }
        fence();
        STATE.borrow(cs).borrow_mut().waker = None;
    });
}
pub(super) fn shutdown() {
    disarm();
    critical_section::with(|cs| STATE.borrow(cs).borrow_mut().owned = false);
}
impl<'c> Apu<'c> {
    /// Convert the initialized APU. Bind/unmask I2S0 PLIC source 5; all I2S
    /// FIFO IRQs must stay masked. DMA uses its separate bindings on 27/28.
    pub fn into_async(self, _irq: impl Binding<InterruptHandler>) -> Apu<'c, Async> {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            assert!(!s.owned, "async APU already owned");
            *s = State {
                owned: true,
                waker: None,
                count: 0,
            };
        });
        let owner = core::mem::ManuallyDrop::new(self);
        Apu {
            regs: unsafe { core::ptr::read(&owner.regs) },
            i2s: unsafe { core::ptr::read(&owner.i2s) },
            _clocks: owner._clocks,
            _mode: PhantomData,
            async_pending: false,
        }
    }
}
impl Apu<'_, Async> {
    async fn wait_ready(&mut self, voice: bool) {
        let bit = if voice { 2 } else { 1 };
        poll_fn(|cx| {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs).borrow_mut();
                if self.regs.int_stat.read().bits() & bit != 0 {
                    unsafe {
                        self.regs.int_mask.write(|w| w.bits(3));
                    }
                    s.waker = None;
                    return Poll::Ready(());
                }
                if !s.waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    s.waker = Some(cx.waker().clone());
                }
                unsafe {
                    self.regs.int_mask.write(|w| w.bits(3 & !bit));
                }
                fence();
                Poll::Pending
            })
        })
        .await;
    }
    /// Await a 512-sample block and IRQ-driven DMA into private staging RAM.
    /// Cancellation/error requires recover() and restarting the chosen paths.
    /// No caller output slice is retained by hardware. No samples are copied
    /// before DMA completion; an incomplete voice read leaves output unchanged.
    pub async fn read_voice(
        &mut self,
        dma: &mut AsyncDma<'_>,
        output: &mut [i16; BLOCK_SAMPLES],
    ) -> Result<(), Error> {
        dma.cancel();
        if self.async_pending {
            return Err(Error::Faulted);
        }
        self.async_pending = true;
        let guard = ReadyGuard;
        self.wait_ready(true).await;
        dma.read_apu(true, BLOCK_SAMPLES / 2)
            .await
            .map_err(Error::Dma)?;
        copy_samples(dma.workspace(), output);
        self.clear_ready(Status {
            directions_ready: false,
            voice_ready: true,
        });
        self.async_pending = false;
        drop(guard);
        Ok(())
    }
    /// Read all sixteen direction blocks. A cancelled/failed operation may have
    /// copied a prefix of complete blocks; recover() before another read.
    pub async fn read_directions(
        &mut self,
        dma: &mut AsyncDma<'_>,
        output: &mut [[i16; BLOCK_SAMPLES]; DIRECTIONS],
    ) -> Result<(), Error> {
        dma.cancel();
        if self.async_pending {
            return Err(Error::Faulted);
        }
        self.async_pending = true;
        let guard = ReadyGuard;
        self.wait_ready(false).await;
        for block in output {
            dma.read_apu(false, BLOCK_SAMPLES / 2)
                .await
                .map_err(Error::Dma)?;
            copy_samples(dma.workspace(), block);
        }
        self.clear_ready(Status {
            directions_ready: true,
            voice_ready: false,
        });
        self.async_pending = false;
        drop(guard);
        Ok(())
    }
    /// Quiesce DMA, mask readiness interrupts, stop/reset both processing paths
    /// and discard pending blocks. Configure/start the desired path before read.
    /// Safe after cancellation or forgetting an operation: staging is permanent.
    pub fn recover(&mut self, dma: &mut AsyncDma<'_>) {
        dma.cancel();
        disarm();
        self.stop();
        self.reset_paths();
        self.clear_ready(Status {
            directions_ready: true,
            voice_ready: true,
        });
        self.async_pending = false;
    }
}
struct ReadyGuard;
impl Drop for ReadyGuard {
    fn drop(&mut self) {
        disarm();
    }
}
