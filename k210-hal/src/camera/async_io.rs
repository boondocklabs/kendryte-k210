use super::{completed_frame, Camera, Error, Frame, Pipeline, HEIGHT, WIDTH};
use crate::{dma::fence, interrupt::Binding, mode::Async, pac};
use core::{
    cell::RefCell,
    future::poll_fn,
    marker::PhantomData,
    task::{Poll, Waker},
};
use critical_section::Mutex;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Start,
    Capturing,
    Done,
}
struct State {
    owned: bool,
    phase: Phase,
    waker: Option<Waker>,
    starts: u32,
    finishes: u32,
}
static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State {
    owned: false,
    phase: Phase::Idle,
    waker: None,
    starts: 0,
    finishes: 0,
}));
/// DVP frame-start/frame-finish handler for PLIC source 24.
pub struct InterruptHandler;
impl InterruptHandler {
    /// Acknowledge frame events and wake the capture task; no framebuffer data
    /// is accessed by the ISR. Complete the PLIC claim after this call.
    pub fn on_interrupt() {
        let wake = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            if !s.owned {
                return None;
            }
            // SAFETY: the active Camera retains DVP's SharedDataBus and all
            // static buffers. Foreground configuration uses the same CS.
            let regs = unsafe { &*pac::DVP::ptr() };
            let status = regs.sts.read().bits();
            if status & 0x100 != 0 && s.phase == Phase::Capturing {
                unsafe {
                    regs.sts.write(|w| w.bits(0x303));
                    regs.dvp_cfg.modify(|r, w| w.bits(r.bits() & !3));
                }
                fence();
                s.phase = Phase::Done;
                s.finishes = s.finishes.wrapping_add(1);
                return s.waker.take();
            }
            if status & 1 != 0 && s.phase == Phase::Start {
                s.phase = Phase::Capturing;
                s.starts = s.starts.wrapping_add(1);
                unsafe {
                    regs.dvp_cfg.modify(|r, w| w.bits((r.bits() & !1) | 2));
                    regs.sts.write(|w| w.bits(0x303 | 0x30000));
                }
                fence();
            } else if status & 0x101 != 0 {
                unsafe {
                    regs.sts.write(|w| w.bits(0x303));
                }
                fence();
            }
            None
        });
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}
/// Wrapping frame-start and completed-DMA counts for this camera owner.
pub fn interrupt_counts() -> (u32, u32) {
    critical_section::with(|cs| {
        let s = STATE.borrow(cs).borrow();
        (s.starts, s.finishes)
    })
}
pub(super) fn shutdown() {
    critical_section::with(|cs| {
        let regs = unsafe { &*pac::DVP::ptr() };
        unsafe {
            regs.dvp_cfg.modify(|r, w| w.bits(r.bits() & !3));
            regs.sts.write(|w| w.bits(0x303 | 0x20000));
        }
        fence();
        let mut s = STATE.borrow(cs).borrow_mut();
        s.owned = false;
        s.phase = Phase::Idle;
        s.waker = None;
    });
}
impl<'a, 'c> Camera<'a, 'c> {
    /// Convert initialized camera ownership to interrupt-driven frame DMA.
    /// Bind PLIC source 24 and unmask it before capture. Sensor initialization
    /// remains blocking. DVP uses its own AXI DMA, not the system DMAC.
    pub fn into_async(
        self,
        _irq: impl Binding<InterruptHandler>,
    ) -> Result<Camera<'a, 'c, Async>, Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            assert!(!s.owned, "DVP already owned asynchronously");
            s.owned = true;
            s.phase = Phase::Idle;
            s.waker = None;
            s.starts = 0;
            s.finishes = 0;
        });
        let owner = core::mem::ManuallyDrop::new(self);
        Ok(Camera {
            data: owner.data,
            // SAFETY: consuming conversion moves the sole tokens, routes and
            // permanent buffer leases without invoking old-owner teardown.
            i2c: unsafe { core::ptr::read(&owner.i2c) },
            _routes: unsafe { core::ptr::read(&owner._routes) },
            buffer: unsafe { core::ptr::read(&owner.buffer) },
            rgb: unsafe { core::ptr::read(&owner.rgb) },
            clocks: owner.clocks,
            faulted: false,
            xclk: owner.xclk,
            _mode: PhantomData,
        })
    }
}
impl Camera<'_, '_, Async> {
    /// Camera input clock after sensor initialization.
    pub fn xclk_hz(&self) -> u32 {
        self.xclk
    }
    fn arm_locked(&mut self, s: &mut State) {
        let regs = self.data.dvp.borrow_mut();
        unsafe {
            regs.dvp_cfg.write(|w| {
                w.bits(
                    3 | 8
                        | if self.rgb.is_some() { 4 } else { 0 }
                        | 0x200
                        | ((WIDTH as u32 / 8) << 12)
                        | ((HEIGHT as u32) << 20),
                )
            });
            if let Some(rgb) = self.rgb.as_deref_mut() {
                let base = rgb.bytes.as_mut_ptr() as usize as u32;
                regs.r_addr.write(|w| w.bits(base));
                regs.g_addr
                    .write(|w| w.bits(base + (WIDTH * HEIGHT) as u32));
                regs.b_addr
                    .write(|w| w.bits(base + (2 * WIDTH * HEIGHT) as u32));
            }
            regs.rgb_addr
                .write(|w| w.bits(self.buffer.words.as_mut_ptr() as usize as u32));
            regs.sts.write(|w| w.bits(0x303));
        }
        fence();
        s.phase = Phase::Start;
    }
    fn arm_next(&mut self) {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            assert!(s.phase == Phase::Idle);
            self.arm_locked(&mut s);
        });
    }
    async fn finish_capture(&mut self) {
        poll_fn(|cx| {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs).borrow_mut();
                if s.phase == Phase::Done {
                    s.phase = Phase::Idle;
                    s.waker = None;
                    return Poll::Ready(());
                }
                if s.phase == Phase::Idle {
                    self.arm_locked(&mut s);
                }
                if !s.waker.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    s.waker = Some(cx.waker().clone());
                }
                Poll::Pending
            })
        })
        .await;
    }
    /// Await one completed frame DMA. No borrow of the shared DVP register
    /// owner is retained across await. The returned Frame excludes another
    /// capture while its pixels are accessible.
    ///
    /// Cancellation (including forgetting the future) may leave one capture
    /// running into the permanently owned buffer. A subsequent call claims
    /// that completed frame instead of racing or overwriting it. Drop disables
    /// further captures; buffers are never returned/reused on an unproven stop.
    /// Use the runtime's timeout wrapper if the sensor may stop producing frames.
    pub async fn capture(&mut self) -> Result<Frame<'_>, Error> {
        self.finish_capture().await;
        // SAFETY: ISR observed frame-finish and fenced before publishing Done.
        // No new capture is armed until the returned exclusive Frame is gone.
        Ok(unsafe { completed_frame(self.buffer, self.rgb.as_deref_mut()) })
    }
}

impl<'a, 'c> Pipeline<'a, 'c> {
    /// Convert a freshly configured pipeline before its first capture. Retains
    /// both permanent RGB565/RGB888 buffer pairs. Bind/unmask PLIC source 24.
    pub fn into_async(
        self,
        irq: impl Binding<InterruptHandler>,
    ) -> Result<Pipeline<'a, 'c, Async>, Error> {
        if self.pending {
            return Err(Error::Faulted);
        }
        Ok(Pipeline {
            camera: self.camera.into_async(irq)?,
            spare: self.spare,
            spare_rgb: self.spare_rgb,
            pending: false,
        })
    }
}
impl Pipeline<'_, '_, Async> {
    /// Await the completed pair, swap it out and immediately arm the other pair.
    /// The returned Frame exclusively borrows the completed storage while DVP
    /// writes only the alternate pair. Cancellation before completion preserves
    /// the pending capture for a later call; no swap can occur while Frame lives.
    pub async fn capture(&mut self) -> Result<Frame<'_>, Error> {
        self.camera.finish_capture().await;
        core::mem::swap(&mut self.camera.buffer, &mut self.spare);
        core::mem::swap(&mut self.camera.rgb, &mut self.spare_rgb);
        self.camera.arm_next();
        self.pending = true;
        // SAFETY: finish observed DMA completion before swapping; the armed
        // writer now targets the other exclusive static pair.
        Ok(unsafe { completed_frame(self.spare, self.spare_rgb.as_deref_mut()) })
    }
}
