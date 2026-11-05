use super::{Activation, BatchNorm, Conv2d, Error, Kpu, Quantization};
use crate::{dma::fence, interrupt::Binding, mode::Async, pac};
use core::{
    cell::RefCell,
    future::poll_fn,
    marker::PhantomData,
    task::{Poll, Waker},
};
use critical_section::Mutex;

struct State {
    owned: bool,
    pending: bool,
    output: bool,
    done: bool,
    count: u32,
    waker: Option<Waker>,
}
static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    owned: false,
    pending: false,
    output: false,
    done: false,
    count: 0,
    waker: None,
}));
/// Calculation-complete handler for PLIC source 25. No system DMAC is used.
pub struct InterruptHandler;
impl InterruptHandler {
    /// Service calculation completion before completing the PLIC claim.
    pub fn on_interrupt() {
        let wake = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            if !s.owned || !s.pending {
                return None;
            }
            let regs = unsafe { &*pac::KPU::ptr() };
            if regs.interrupt_raw.read().bits() & 1 == 0 {
                return None;
            }
            unsafe {
                regs.interrupt_mask.write(|w| w.bits(7));
                regs.interrupt_clear.write(|w| w.bits(7));
            }
            fence();
            s.done = true;
            s.count = s.count.wrapping_add(1);
            s.waker.take()
        });
        if let Some(w) = wake {
            w.wake();
        }
    }
}
/// Wrapping calculation-completion interrupt count for this owner.
pub fn interrupt_count() -> u32 {
    critical_section::with(|cs| STATE.borrow(cs).borrow().count)
}
pub(super) fn shutdown() {
    critical_section::with(|cs| {
        let regs = unsafe { &*pac::KPU::ptr() };
        unsafe {
            regs.interrupt_mask.write(|w| w.bits(7));
        }
        fence();
        let mut s = STATE.borrow(cs).borrow_mut();
        s.owned = false;
        s.waker = None;
    });
}
impl<'c> Kpu<'c> {
    /// Convert initialized KPU ownership. Bind and unmask PLIC source 25.
    /// A faulted blocking owner cannot be converted.
    pub fn into_async(self, _irq: impl Binding<InterruptHandler>) -> Result<Kpu<'c, Async>, Error> {
        self.ready()?;
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            assert!(!s.owned, "async KPU already owned");
            *s = State {
                owned: true,
                pending: false,
                output: false,
                done: false,
                count: 0,
                waker: None,
            };
        });
        let owner = core::mem::ManuallyDrop::new(self);
        Ok(Kpu {
            regs: unsafe { core::ptr::read(&owner.regs) },
            workspace: unsafe { core::ptr::read(&owner.workspace) },
            clocks: owner.clocks,
            frequency: owner.frequency,
            timeout_us: owner.timeout_us,
            faulted: false,
            _mode: PhantomData,
        })
    }
}
impl Kpu<'_, Async> {
    /// Copy validated parameters into permanent workspace, launch one layer,
    /// and await its calculation interrupt. Upload/download remain CPU copies.
    /// If cancelled or forgotten, call finish_pending before touching AI SRAM
    /// or launching another layer. No caller parameter slice is retained by HW.
    pub async fn convolve(
        &mut self,
        conv: Conv2d,
        weights: &[u8],
        bn: &[BatchNorm],
        activation: &Activation,
        q: Quantization,
    ) -> Result<(), Error> {
        let words = self.prepare_convolution(conv, weights, bn, activation, q)?;
        self.launch(&words)?;
        self.finish_pending().await
    }
    /// Execute an expert-provided layer and await calculation completion.
    ///
    /// # Safety
    /// The blocking run_layer_unchecked descriptor constraints apply. Parameter
    /// storage must remain initialized and reserved through completion even if
    /// this future is cancelled/forgotten. finish_pending awaits that completion.
    pub async unsafe fn run_layer_unchecked(&mut self, words: &[u64; 12]) -> Result<(), Error> {
        let mut layer = *words;
        layer[0] |= 1;
        layer[11] &= !1;
        self.launch(&layer)?;
        self.finish_pending().await
    }
    /// Execute a convolution to a cached CPU slice through the KPU output FIFO.
    /// Output must match the tensor and be at most 16 KiB. Cancellation/error
    /// poisons this KPU owner: FIFO draining cannot be safely resumed; restart
    /// the device before reuse. DMA only targets permanently reserved staging.
    #[allow(clippy::too_many_arguments)] // Layer parameters plus explicit DMA/output ownership.
    pub async fn convolve_to_memory(
        &mut self,
        dma: &mut crate::dma::AsyncDma<'_>,
        conv: Conv2d,
        weights: &[u8],
        bn: &[BatchNorm],
        activation: &Activation,
        q: Quantization,
        output: &mut [u8],
    ) -> Result<(), Error> {
        if output.len() != conv.output().elements() {
            return Err(Error::Length);
        }
        let words = self.prepare_convolution(conv, weights, bn, activation, q)?;
        // SAFETY: preparation relocated parameters to permanent private storage.
        unsafe {
            self.run_layer_to_memory_unchecked(dma, &words, output)
                .await
        }
    }
    /// Execute an expert descriptor with FIFO output into CPU memory (<=16 KiB).
    /// Cancellation leaves the owner Faulted until device restart.
    ///
    /// # Safety
    /// All run_layer_unchecked parameter/AI constraints apply, with permanent
    /// parameter retention even after cancellation. Output length must equal the
    /// descriptor's dma_total_byte+1; hardware only accesses internal staging.
    pub async unsafe fn run_layer_to_memory_unchecked(
        &mut self,
        dma: &mut crate::dma::AsyncDma<'_>,
        words: &[u64; 12],
        output: &mut [u8],
    ) -> Result<(), Error> {
        self.ready()?;
        if output.is_empty()
            || output.len() > crate::dma::KPU_OUTPUT_BYTES
            || output.len() as u64 != (words[11] >> 32) + 1
        {
            return Err(Error::Length);
        }
        let mut layer = *words;
        layer[0] &= !1;
        layer[11] |= 1;
        self.faulted = true;
        dma.read_kpu(output, || {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs).borrow_mut();
                s.output = true;
                s.pending = false;
                s.done = false;
                s.waker = None;
                unsafe {
                    self.regs.interrupt_mask.write(|w| w.bits(7));
                    self.regs.interrupt_clear.write(|w| w.bits(7));
                }
                fence();
                for &word in &layer {
                    self.regs
                        .layer_argument_fifo
                        .write(|w| unsafe { w.bits(word) });
                }
                fence();
            })
        })
        .await
        .map_err(Error::Dma)?;
        critical_section::with(|cs| {
            STATE.borrow(cs).borrow_mut().output = false;
        });
        self.faulted = false;
        Ok(())
    }
    fn launch(&mut self, words: &[u64; 12]) -> Result<(), Error> {
        self.ready()?;
        // Block all CPU access to AI SRAM/parameters until the observed finish,
        // including when the future is forgotten and its destructor never runs.
        self.faulted = true;
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            s.pending = true;
            s.done = false;
            s.waker = None;
            fence();
            unsafe {
                self.regs.interrupt_mask.write(|w| w.bits(7));
                self.regs.interrupt_clear.write(|w| w.bits(7));
                fence();
                let _ = self.regs.interrupt_raw.read(); // ordered acknowledge readback
                for &word in words {
                    self.regs.layer_argument_fifo.write(|w| w.bits(word));
                }
                fence();
                self.regs.interrupt_mask.write(|w| w.bits(6));
            }
            fence();
        });
        Ok(())
    }
    /// Collect an in-flight/cancelled layer before reusing parameters or AI SRAM.
    /// Returns immediately when idle. A runtime timeout may wrap this future;
    /// no reset or buffer release is assumed if hardware stops responding.
    pub async fn finish_pending(&mut self) -> Result<(), Error> {
        poll_fn(|cx| {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs).borrow_mut();
                if s.output {
                    return Poll::Ready(Err(Error::Faulted));
                }
                if !s.pending || s.done {
                    s.pending = false;
                    s.waker = None;
                    fence();
                    return Poll::Ready(Ok(()));
                }
                if !s.waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    s.waker = Some(cx.waker().clone());
                }
                Poll::Pending
            })
        })
        .await?;
        self.faulted = false;
        Ok(())
    }
}
