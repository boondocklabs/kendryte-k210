//! Whole-controller async ownership with permanently reserved staging memory.
use super::{fence, Dma, Error, Workspace};
use crate::{interrupt::Binding, pac};
use core::{
    cell::RefCell,
    future::poll_fn,
    sync::atomic::{AtomicU32, Ordering},
    task::{Poll, Waker},
};
use critical_section::Mutex;

const SIGNALS: u64 = 0x1fe2; // transfer done + errors, not block-done
const ERRORS: u64 = 0x1fe0;
// Bound CPU FIFO service so other executor tasks and deadlines can progress.
const AES_FEED_BYTES: usize = 1024;
/// Maximum bytes in one staged eight-bit SPI DMA block.
pub const SPI_BLOCK: usize = super::INPUT_WORDS * 2;
/// Largest CPU-bound KPU output accepted in one retained DMA buffer.
pub const KPU_OUTPUT_BYTES: usize = 16 * 1024;
/// Retained AES output chunk size.
pub const AES_DMA_BYTES: usize = 16 * 1024;
/// Retained SHA input chunk size.
pub const SHA_DMA_BYTES: usize = 4096;
struct State {
    owned: bool,
    pending: u8,
    done: u8,
    error: Option<Error>,
    waker: Option<Waker>,
}
static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    owned: false,
    pending: 0,
    done: 0,
    error: None,
    waker: None,
}));
static INTERRUPTS: AtomicU32 = AtomicU32::new(0);

/// Dispatcher for both private DMAC channels: PLIC sources 27 and 28.
pub struct InterruptHandler;
impl InterruptHandler {
    /// Service both channels before completing the current PLIC claim.
    pub fn on_interrupt() {
        let wake = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            if !s.owned || s.pending == 0 {
                return None;
            }
            // SAFETY: async owner retains the whole DMAC token, and these are
            // its private channels. All configuration is under the same CS.
            let regs = unsafe { &*pac::DMAC::ptr() };
            let mut changed = false;
            for ch in 0..2 {
                let status = regs.channel[ch].intstatus.read().bits() & SIGNALS;
                if status == 0 {
                    continue;
                }
                changed = true;
                unsafe {
                    regs.channel[ch].intsignal_en.write(|w| w.bits(0));
                    regs.channel[ch].intclear.write(|w| w.bits(0x1fe3));
                }
                if status & ERRORS != 0 {
                    s.error = Some(Error::TransferFault {
                        channel: ch as u8,
                        status,
                    });
                }
                if status & 2 != 0 {
                    s.done |= 1 << ch;
                }
            }
            fence();
            if changed {
                INTERRUPTS.fetch_add(1, Ordering::Relaxed);
                s.waker.take()
            } else {
                None
            }
        });
        if let Some(w) = wake {
            w.wake();
        }
    }
}
/// Number of DMA completion/error handler services (wrapping).
pub fn interrupt_count() -> u32 {
    INTERRUPTS.load(Ordering::Relaxed)
}

/// Async owner of the whole DMAC, using channels 0/1 and a static workspace.
///
/// Only internal staging memory is ever passed to DMA. Caller slices may be on
/// cached stacks: they are copied before/after each transfer. Forgetting a
/// transfer cannot leave hardware referencing a caller buffer. Dropping a
/// transfer quiesces the controller; each peripheral driver performs its own
/// teardown. A later operation also quiesces a forgotten transfer before
/// accessing staging RAM.
pub struct AsyncDma<'c> {
    inner: Dma<'static, 'c>,
    sha_active: bool,
}
impl<'c> Dma<'static, 'c> {
    /// Transfer whole-controller ownership into IRQ-driven mode. Bind both
    /// PLIC sources 27/28 to `InterruptHandler`; unmask them before awaiting.
    /// The workspace must be permanently reserved, including if a future is
    /// forgotten. No other owner or channel allocator may access this DMAC.
    pub fn into_async(self, _irq: impl Binding<InterruptHandler>) -> AsyncDma<'c> {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            assert!(!s.owned, "async DMAC already owned");
            s.owned = true;
        });
        AsyncDma {
            inner: self,
            sha_active: false,
        }
    }
}
impl<'c> AsyncDma<'c> {
    /// Quiesce DMA and return the original blocking controller/workspace owner.
    pub fn into_blocking(mut self) -> Dma<'static, 'c> {
        self.cancel();
        critical_section::with(|cs| STATE.borrow(cs).borrow_mut().owned = false);
        let owner = core::mem::ManuallyDrop::new(self);
        // SAFETY: consuming conversion suppresses the wrapper's Drop; the
        // original sole DMAC/workspace ownership is transferred exactly once.
        unsafe { core::ptr::read(&owner.inner) }
    }
    pub(crate) fn cancel(&mut self) {
        critical_section::with(|cs| {
            if self.sha_active {
                // Do not reset/abort DMAC during a native SHA destination
                // burst: that can strand an APB write and hang SHA MMIO.
                // A whole staged chunk runs without CPU/IRQ service. Drain it
                // before withdrawing requests and resetting either peripheral.
                // As with reset(), failed hardware must retain its DMA memory.
                while self.inner.regs.chen.read().bits() & 1 != 0 {
                    core::hint::spin_loop();
                }
                unsafe {
                    (&*pac::SHA256::ptr()).function_reg_1.write(|w| w.bits(0));
                }
                fence();
                self.sha_active = false;
            }
            self.inner.reset();
            let mut s = STATE.borrow(cs).borrow_mut();
            s.pending = 0;
            s.done = 0;
            s.error = None;
            s.waker = None;
        });
    }
    /// Internal callers must quiesce DMA before accessing this staging RAM.
    pub(crate) fn workspace(&mut self) -> &mut Workspace {
        self.inner.workspace
    }
    pub(crate) async fn read_kpu(
        &mut self,
        output: &mut [u8],
        start: impl FnOnce(),
    ) -> Result<(), Error> {
        if output.is_empty() || output.len() > KPU_OUTPUT_BYTES {
            return Err(Error::InvalidLength);
        }
        self.cancel();
        self.inner.clocks.dma_requests(24, 22); // KPU AI_RX request.
        let target = self.inner.workspace.output.as_mut_ptr() as u64;
        self.inner
            .configure(1, 0x4080_0030, target, output.len().div_ceil(8), 3, false);
        self.inner.regs.channel[1].ctl.modify(|r, w| unsafe {
            w.bits((r.bits() & !((0xf << 14) | (0xf << 18))) | (2 << 14) | (2 << 18))
        });
        self.complete_with(2, start).await?;
        fence();
        // SAFETY: completed FIFO DMA initialized the exact requested byte span.
        unsafe {
            core::ptr::copy_nonoverlapping(target as *const u8, output.as_mut_ptr(), output.len());
        }
        Ok(())
    }
    /// AES output DMA with bounded CPU service of the input FIFO. Static RX
    /// staging is retained even if a future is forgotten; no caller DMA pointer.
    pub(crate) async fn aes_chunk(
        &mut self,
        regs: &pac::aes::RegisterBlock,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<(), Error> {
        if !valid_aes_bytes(input.len()) || input.len() != output.len() {
            return Err(Error::InvalidLength);
        }
        self.cancel();
        self.inner.clocks.dma_requests(24, 20);
        let target = self.inner.workspace.output.as_mut_ptr().cast::<u8>();
        self.inner
            .configure(1, 0x5045_0060, target as u64, output.len() / 4, 2, false);
        let mut sent = 0;
        {
            use core::{future::Future, pin::pin};
            let mut transfer = pin!(self.complete(2));
            poll_fn(|cx| {
                // Start RX before feeding input; continue polling its error/IRQ state.
                if let Poll::Ready(result) = transfer.as_mut().poll(cx) {
                    return Poll::Ready(result);
                }
                let end = (sent + AES_FEED_BYTES).min(input.len());
                let feed = &input[sent..end];
                // SAFETY: validated whole AES blocks imply whole words;
                // the aligned specialization is selected only after checking.
                sent += unsafe {
                    if feed.as_ptr() as usize & 3 == 0 {
                        feed_aes::<true>(regs, feed)
                    } else {
                        feed_aes::<false>(regs, feed)
                    }
                };
                if sent < input.len() {
                    cx.waker().wake_by_ref();
                }
                // The first poll registers the completion waker before any
                // input is written. An IRQ during feeding schedules another
                // poll; otherwise await it after the final input word.
                Poll::Pending
            })
            .await?;
        }
        fence();
        // SAFETY: completed DMA initialized exactly output.len() bytes in the
        // retained workspace; the borrowed caller destination cannot overlap it.
        unsafe {
            copy_aes_output(target, output);
        }
        Ok(())
    }
    /// Native SHA input DMA. A SHA request must transfer a complete 64-byte
    /// block: sixteen 32-bit beats per destination burst. Smaller bursts leave
    /// an incomplete block and SHA never requests the remaining words.
    pub(crate) async fn sha_chunk(&mut self, words: &[u32]) -> Result<(), Error> {
        if !valid_sha_words(words.len()) {
            return Err(Error::InvalidLength);
        }
        self.cancel();
        self.inner.clocks.dma_requests(21, 20);
        let source = self.inner.workspace.input.as_mut_ptr().cast::<u32>();
        unsafe {
            core::ptr::copy_nonoverlapping(words.as_ptr(), source, words.len());
        }
        self.inner
            .configure(0, source as u64, 0x502c_0020, words.len(), 2, true);
        self.inner.regs.channel[0]
            .ctl
            .write(|w| unsafe { w.bits(sha_channel_ctl()) });
        self.sha_active = true;
        unsafe {
            (&*pac::SHA256::ptr()).function_reg_1.write(|w| w.bits(1));
        }
        fence();
        self.complete(1).await
    }
    /// SPI3 native-CS0 command; full payload is retained before asserting CS.
    pub(crate) async fn flash_command(
        &mut self,
        regs: &pac::spi3::RegisterBlock,
        command: &[u8],
        write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Error> {
        if command.is_empty()
            || command.len() > 8
            || write.len() > 256
            || read.len() > 4096
            || (!write.is_empty() && !read.is_empty())
        {
            return Err(Error::InvalidLength);
        }
        self.cancel();
        let receive = !read.is_empty();
        let source = self.inner.workspace.input.as_mut_ptr().cast::<u32>();
        let target = self.inner.workspace.output.as_mut_ptr().cast::<u32>();
        unsafe {
            regs.ser.write(|w| w.bits(0));
            regs.ssienr.write(|w| w.bits(0));
            regs.ctrlr0
                .write(|w| w.bits(7 | if receive { 3 << 10 } else { 1 << 10 }));
            regs.ctrlr1
                .write(|w| w.bits(read.len().saturating_sub(1) as u32));
            regs.spi_ctrlr0.write(|w| w.bits(0));
            regs.endian.write(|w| w.bits(0));
            regs.dmardlr.write(|w| w.bits(0));
            regs.dmatdlr.write(|w| w.bits(16));
            regs.dmacr.write(|w| w.bits(if receive { 1 } else { 2 }));
        }
        self.inner.clocks.dma_requests(7, 6);
        let ch = usize::from(receive);
        if receive {
            self.inner.configure(
                1,
                regs.dr.as_ptr() as u64,
                target as u64,
                read.len(),
                2,
                false,
            );
        } else {
            for (i, &b) in command.iter().chain(write).enumerate() {
                unsafe {
                    source.add(i).write(u32::from(b));
                }
            }
            self.inner.configure(
                0,
                source as u64,
                regs.dr.as_ptr() as u64,
                command.len() + write.len(),
                2,
                true,
            );
        }
        self.inner.regs.channel[ch]
            .ctl
            .modify(|r, w| unsafe { w.bits(r.bits() & !((15 << 14) | (15 << 18))) });
        let guard = FlashTransfer {
            dma: self,
            spi: regs,
        };
        unsafe {
            regs.ssienr.write(|w| w.bits(1));
            if receive {
                for &b in command {
                    regs.dr[0].write(|w| w.bits(u32::from(b)));
                }
            }
        }
        guard
            .dma
            .complete_with(1 << ch, || unsafe {
                regs.ser.write(|w| w.bits(1));
            })
            .await?;
        poll_fn(|cx| {
            if regs.sr.read().bits() & 5 == 4 {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
        fence();
        if receive {
            for (i, b) in read.iter_mut().enumerate() {
                *b = unsafe { target.add(i).read() } as u8;
            }
        }
        drop(guard);
        Ok(())
    }
    pub(crate) async fn exchange_fft(&mut self, words: usize) -> Result<(), Error> {
        self.cancel();
        self.inner.clocks.dma_requests(24, 23);
        let input = self.inner.workspace.input.as_ptr() as u64;
        let output = self.inner.workspace.output.as_ptr() as u64;
        self.inner.configure(0, input, 0x4200_0000, words, 3, true);
        self.inner
            .configure(1, 0x4200_0038, output, words, 3, false);
        self.complete(3).await
    }
    pub(crate) async fn read_apu(&mut self, voice: bool, words: usize) -> Result<(), Error> {
        self.cancel();
        self.inner
            .clocks
            .dma_requests(24, if voice { 32 } else { 31 });
        let source = if voice { 0x5025_0324 } else { 0x5025_0320 };
        let output = self.inner.workspace.output.as_ptr() as u64;
        self.inner.configure(1, source, output, words, 2, false);
        self.complete(2).await
    }
    async fn complete(&mut self, mask: u8) -> Result<(), Error> {
        self.complete_with(mask, || {}).await
    }
    async fn complete_with(&mut self, mask: u8, start: impl FnOnce()) -> Result<(), Error> {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            s.pending = mask;
            s.done = 0;
            s.error = None;
            s.waker = None;
            unsafe {
                for ch in 0..2 {
                    if mask & (1 << ch) != 0 {
                        self.inner.regs.channel[ch]
                            .intsignal_en
                            .write(|w| w.bits(SIGNALS));
                    }
                }
                fence();
                if mask & 2 != 0 {
                    self.inner.regs.chen.write(|w| w.bits((1 << 9) | 2));
                }
                if mask & 1 != 0 {
                    self.inner.regs.chen.write(|w| w.bits((1 << 8) | 1));
                }
            }
            fence();
            start();
            fence();
        });
        let guard = DmaTransfer(self);
        let result = poll_fn(|cx| {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs).borrow_mut();
                if let Some(e) = s.error {
                    return Poll::Ready(Err(e));
                }
                if s.done & s.pending == s.pending {
                    return Poll::Ready(Ok(()));
                }
                if !s.waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    s.waker = Some(cx.waker().clone());
                }
                Poll::Pending
            })
        })
        .await;
        fence();
        drop(guard);
        result
    }
    pub(crate) async fn lcd_bytes(
        &mut self,
        regs: &pac::spi0::RegisterBlock,
        command: bool,
        bytes: &[u8],
    ) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > SPI_BLOCK {
            return Err(Error::InvalidLength);
        }
        self.cancel();
        let p = self.inner.workspace.input.as_mut_ptr().cast::<u32>();
        for (i, &b) in bytes.iter().enumerate() {
            unsafe {
                p.add(i).write(u32::from(b));
            }
        }
        // SAFETY: this permanently owned staging area is initialized above.
        unsafe {
            self.lcd_transfer(regs, p as u64, bytes.len(), 8, command)
                .await
        }
    }
    /// Source must be initialized, permanently reserved uncached RAM, with at
    /// least frames u32s. It must not be mutated until DMA is quiesced, including
    /// after cancellation/forgetting a future. Only LCD-owned staging is used.
    pub(crate) async unsafe fn lcd_transfer(
        &mut self,
        regs: &pac::spi0::RegisterBlock,
        source: u64,
        frames: usize,
        bits: u8,
        command: bool,
    ) -> Result<(), Error> {
        if frames == 0 || frames > 0x40_0000 || ![8, 16, 32].contains(&bits) {
            return Err(Error::InvalidLength);
        }
        self.cancel();
        unsafe {
            regs.ser.write(|w| w.bits(0));
            regs.ssienr.write(|w| w.bits(0));
            regs.ctrlr0
                .write(|w| w.bits((u32::from(bits - 1) << 16) | (3 << 21) | (1 << 8)));
            regs.spi_ctrlr0
                .write(|w| w.bits(if command { 0x202 } else { u32::from(bits) + 2 }));
            regs.dmatdlr.write(|w| w.bits(16));
            regs.dmacr.write(|w| w.bits(2));
        }
        self.inner.clocks.dma_requests(1, 23);
        self.inner
            .configure(0, source, regs.dr.as_ptr() as u64, frames, 2, true);
        // Single beats also cover command bytes and odd pixel counts.
        self.inner.regs.channel[0]
            .ctl
            .modify(|r, w| unsafe { w.bits(r.bits() & !((0xf << 14) | (0xf << 18))) });
        let guard = Transfer {
            dma: self,
            spi: regs,
        };
        unsafe {
            regs.ssienr.write(|w| w.bits(1));
        }
        fence();
        guard
            .dma
            .complete_with(1, || unsafe {
                regs.ser.write(|w| w.bits(1 << 3));
            })
            .await?;
        // DMAC completion precedes the final FIFO drain. Yield for this short
        // SSI tail; the peripheral has no dedicated end-of-wire interrupt.
        poll_fn(|cx| {
            if regs.sr.read().bits() & 5 == 4 {
                Poll::Ready(())
            } else {
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
        drop(guard);
        Ok(())
    }
    pub(crate) async fn spi_exchange(
        &mut self,
        regs: &pac::spi0::RegisterBlock,
        index: u8,
        control: u32,
        frames: usize,
        write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Error> {
        if frames == 0 || frames > SPI_BLOCK || write.len() > frames || read.len() > frames {
            return Err(Error::InvalidLength);
        }
        // Receive-only even-sized byte slices can use 16-bit SSI frames.
        // MOSI stays all ones and each frame is unpacked MSB first, preserving
        // the SpiBus<u8> wire contract while halving FIFO/DMA memory traffic.
        let paired_read = write.is_empty() && frames % 2 == 0;
        let dma_frames = if paired_read { frames / 2 } else { frames };
        let control = if paired_read {
            (control & !(31 << 16)) | (15 << 16)
        } else {
            control
        };
        self.cancel(); // also recovers a deliberately forgotten operation
        unsafe {
            regs.ser.write(|w| w.bits(0));
            regs.ssienr.write(|w| w.bits(0));
        }
        let tx = self.inner.workspace.input.as_mut_ptr().cast::<u32>();
        let rx = self.inner.workspace.output.as_mut_ptr().cast::<u32>();
        if write.is_empty() {
            // Reads need a constant MOSI=0xff clock source. Reuse one retained
            // word instead of filling the whole uncached TX staging block.
            unsafe {
                tx.write(if paired_read { 0xffff } else { 0xff });
            }
        } else {
            for i in 0..frames {
                // SAFETY: frames <= SPI_BLOCK words in the owned workspace.
                unsafe {
                    tx.add(i)
                        .write(u32::from(write.get(i).copied().unwrap_or(0xff)));
                }
            }
        }
        self.inner.clocks.dma_requests(1 + index * 2, index * 2);
        let fifo = regs.dr.as_ptr() as u64;
        self.inner
            .configure(0, tx as u64, fifo, dma_frames, 2, true);
        if write.is_empty() {
            // DW DMAC SINC=1: fixed source address, matching the RX FIFO's
            // existing fixed-source configuration. Destination stays fixed too.
            self.inner.regs.channel[0]
                .ctl
                .modify(|r, w| unsafe { w.bits(r.bits() | (1 << 4)) });
        }
        self.inner
            .configure(1, fifo, rx as u64, dma_frames, 2, false);
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            s.pending = 3;
            s.done = 0;
            s.error = None;
            s.waker = None;
            unsafe {
                for ch in 0..2 {
                    // Single-beat requests support any byte length, including
                    // tails smaller than the DMA's usual four-beat burst.
                    self.inner.regs.channel[ch]
                        .ctl
                        .modify(|r, w| w.bits(r.bits() & !((0xf << 14) | (0xf << 18))));
                    self.inner.regs.channel[ch]
                        .intsignal_en
                        .write(|w| w.bits(SIGNALS));
                }
                regs.ctrlr0.write(|w| w.bits(control));
                regs.ctrlr1.write(|w| w.bits(0));
                regs.spi_ctrlr0.write(|w| w.bits(0));
                regs.endian.write(|w| w.bits(0));
                regs.dmardlr.write(|w| w.bits(0));
                regs.dmatdlr.write(|w| w.bits(16));
                regs.dmacr.write(|w| w.bits(3));
                regs.ssienr.write(|w| w.bits(1));
                fence();
                self.inner.regs.chen.write(|w| w.bits((1 << 9) | 2));
                self.inner.regs.chen.write(|w| w.bits((1 << 8) | 1));
                fence();
                regs.ser.write(|w| w.bits(1));
            }
            fence();
        });
        let guard = Transfer {
            dma: self,
            spi: regs,
        };
        let result = poll_fn(|cx| {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs).borrow_mut();
                if let Some(error) = s.error {
                    return Poll::Ready(Err(error));
                }
                if s.done & s.pending == s.pending {
                    return Poll::Ready(Ok(()));
                }
                if !s.waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    s.waker = Some(cx.waker().clone());
                }
                Poll::Pending
            })
        })
        .await;
        if result.is_ok() {
            // RX DMA completion is after the last received frame. The SSI busy
            // flag may trail it briefly; cooperatively finish that wire-idle
            // tail (SSI has no dedicated transfer-complete interrupt).
            poll_fn(|cx| {
                if regs.sr.read().bits() & 5 == 4 {
                    Poll::Ready(())
                } else {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
            .await;
            fence();
            if paired_read {
                for (i, pair) in read.chunks_exact_mut(2).enumerate() {
                    // SAFETY: completed DMA initialized dma_frames words.
                    let word = unsafe { rx.add(i).read() as u16 };
                    pair.copy_from_slice(&word.to_be_bytes());
                }
            } else {
                for (i, byte) in read.iter_mut().enumerate() {
                    // SAFETY: completed RX DMA initialized all eight-bit frames.
                    *byte = unsafe { rx.add(i).read() as u8 };
                }
            }
        }
        drop(guard); // quiesce on success, error, or future cancellation
        result
    }
}
struct Transfer<'a, 'c> {
    dma: &'a mut AsyncDma<'c>,
    spi: &'a pac::spi0::RegisterBlock,
}
impl Drop for Transfer<'_, '_> {
    fn drop(&mut self) {
        self.dma.cancel();
        unsafe {
            self.spi.ser.write(|w| w.bits(0));
            self.spi.ssienr.write(|w| w.bits(0));
            self.spi.dmacr.write(|w| w.bits(0));
        }
        fence();
    }
}
impl Drop for AsyncDma<'_> {
    fn drop(&mut self) {
        self.cancel();
        critical_section::with(|cs| STATE.borrow(cs).borrow_mut().owned = false);
    }
}

struct FlashTransfer<'a, 'c> {
    dma: &'a mut AsyncDma<'c>,
    spi: &'a pac::spi3::RegisterBlock,
}
impl Drop for FlashTransfer<'_, '_> {
    fn drop(&mut self) {
        self.dma.cancel();
        unsafe {
            self.spi.ser.write(|w| w.bits(0));
            self.spi.ssienr.write(|w| w.bits(0));
            self.spi.dmacr.write(|w| w.bits(0));
        }
        fence();
    }
}
struct DmaTransfer<'a, 'c>(&'a mut AsyncDma<'c>);
impl Drop for DmaTransfer<'_, '_> {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

// Caller checks alignment for ALIGNED; the slice always contains whole words.
#[inline(always)]
unsafe fn feed_aes<const ALIGNED: bool>(regs: &pac::aes::RegisterBlock, input: &[u8]) -> usize {
    let mut sent = 0;
    while sent < input.len() {
        if regs.data_in_flag.read().bits() & 1 == 0 {
            break;
        }
        let ptr = unsafe { input.as_ptr().add(sent).cast::<u32>() };
        // SAFETY: sent advances by whole words inside the initialized slice;
        // caller checked alignment for the aligned specialization.
        let word = unsafe {
            if ALIGNED {
                ptr.read()
            } else {
                ptr.read_unaligned()
            }
        };
        regs.text_data
            .write(|w| unsafe { w.bits(u32::from_le(word)) });
        sent += 4;
    }
    sent
}

// Source is retained, aligned staging initialized by completed AES DMA.
unsafe fn copy_aes_output(source: *const u8, output: &mut [u8]) {
    if output.as_ptr() as usize & 7 != 0 {
        unsafe {
            core::ptr::copy_nonoverlapping(source, output.as_mut_ptr(), output.len());
        }
        return;
    }
    let src = source.cast::<u64>();
    let dst = output.as_mut_ptr().cast::<u64>();
    let words = output.len() / 8;
    let mut i = 0;
    // SAFETY: both pointers are aligned and every access stays in the exact
    // initialized DMA span. Input/output lengths are whole AES blocks.
    unsafe {
        while words - i >= 8 {
            let a = src.add(i).read();
            let b = src.add(i + 1).read();
            let c = src.add(i + 2).read();
            let d = src.add(i + 3).read();
            let e = src.add(i + 4).read();
            let f = src.add(i + 5).read();
            let g = src.add(i + 6).read();
            let h = src.add(i + 7).read();
            dst.add(i).write(a);
            dst.add(i + 1).write(b);
            dst.add(i + 2).write(c);
            dst.add(i + 3).write(d);
            dst.add(i + 4).write(e);
            dst.add(i + 5).write(f);
            dst.add(i + 6).write(g);
            dst.add(i + 7).write(h);
            i += 8;
        }
        while i < words {
            dst.add(i).write(src.add(i).read());
            i += 1;
        }
    }
}

// DW AXI DMAC MSIZE=3 encodes sixteen beats, not eight. SHA requires one
// complete 512-bit block for each handshake; keep both sides at 32-bit width.
fn sha_channel_ctl() -> u64 {
    (super::channel_ctl(2, true) & !((0xf << 14) | (0xf << 18))) | (3 << 14) | (3 << 18)
}
fn valid_aes_bytes(n: usize) -> bool {
    (16..=AES_DMA_BYTES).contains(&n) && n % 16 == 0
}
fn valid_sha_words(n: usize) -> bool {
    (16..=SHA_DMA_BYTES / 4).contains(&n) && n % 16 == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sha_dma_requests_transfer_a_whole_block() {
        let ctl = sha_channel_ctl();
        assert_eq!((ctl >> 14) & 15, 3); // 16 source beats
        assert_eq!((ctl >> 18) & 15, 3); // 16 destination beats
        assert_eq!((ctl >> 8) & 7, 2); // 32-bit source
        assert_eq!((ctl >> 11) & 7, 2); // 32-bit destination
        assert_eq!((ctl >> 4) & 1, 0); // increment source
        assert_eq!((ctl >> 6) & 1, 1); // fixed SHA input address
    }
    #[test]
    fn crypto_staging_and_block_bounds() {
        let w = Workspace::new();
        assert!(AES_DMA_BYTES <= core::mem::size_of_val(&w.output));
        assert!(SHA_DMA_BYTES <= core::mem::size_of_val(&w.input));
        for n in [0, 1, 15, AES_DMA_BYTES + 16] {
            assert!(!valid_aes_bytes(n));
        }
        for n in [16, 64, AES_DMA_BYTES] {
            assert!(valid_aes_bytes(n));
        }
        for n in [0, 1, 15, 17, SHA_DMA_BYTES / 4 + 16] {
            assert!(!valid_sha_words(n));
        }
        for n in [16, 32, SHA_DMA_BYTES / 4] {
            assert!(valid_sha_words(n));
        }
    }
    #[test]
    fn kpu_output_growth_does_not_expand_the_spi_input_bound() {
        let workspace = Workspace::new();
        assert_eq!(
            SPI_BLOCK * core::mem::size_of::<u32>(),
            core::mem::size_of_val(&workspace.input)
        );
        assert!(
            core::mem::size_of_val(&workspace.input) / core::mem::size_of::<u32>() >= 514,
            "SD payload and CRC must fit one DMA transfer"
        );
        assert_eq!(KPU_OUTPUT_BYTES, core::mem::size_of_val(&workspace.output));
        assert!(
            core::mem::size_of_val(&workspace.input)
                >= 512 * core::mem::size_of::<crate::fft::Complex>()
        );
    }
}
