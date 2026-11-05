use crate::{Spawner, hal::interrupt, raw};
use core::{
    marker::PhantomData,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

struct SingleHartCriticalSection;
critical_section::set_impl!(SingleHartCriticalSection);

// SAFETY: local interrupt masking excludes all competing execution on hart 0.
// Hart 1 must stay parked. Reject other harts before granting access. Nested
// acquisitions retain their prior MIE state, and the assembly is a compiler
// memory barrier (no `nomem` or `readonly` options).
unsafe impl critical_section::Impl for SingleHartCriticalSection {
    unsafe fn acquire() -> usize {
        assert_eq!(interrupt::hart(), 0, "Embassy runtime is hart-0 only");
        let previous;
        unsafe {
            core::arch::asm!("csrrci {}, mstatus, 8", out(reg) previous, options(nostack));
        }
        previous
    }
    unsafe fn release(previous: usize) {
        if previous & 8 != 0 {
            unsafe {
                core::arch::asm!("csrsi mstatus, 8", options(nostack));
            }
        }
    }
}

static WORK: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static IDLES: AtomicU32 = AtomicU32::new(0);

// Waking never polls a future or borrows timer state. With only hart 0 running,
// a wake comes from the poll itself or an interrupt handled before idle checks.
#[unsafe(export_name = "__pender")]
fn pender(_context: *mut ()) {
    WORK.store(true, Ordering::Release);
}

/// Number of WFI entries, wrapping after 2^32 entries; useful for diagnostics.
pub fn idle_count() -> u32 {
    IDLES.load(Ordering::Relaxed)
}

/// Thread-mode Embassy executor for hart 0. Hart 1 must remain parked.
///
/// Initialize the CLINT driver with [`crate::init`] before running. Futures are
/// polled only here, never in interrupt context. The executor is neither Send
/// nor Sync; it supports one active instance for the program's lifetime.
pub struct Executor {
    inner: raw::Executor,
    _not_send: PhantomData<*mut ()>,
}
impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}
impl Executor {
    /// Construct an executor. Store it in static memory before calling `run`.
    pub fn new() -> Self {
        Self {
            inner: raw::Executor::new(core::ptr::null_mut()),
            _not_send: PhantomData,
        }
    }
    /// Spawn initial tasks and run forever, sleeping between interrupt wakeups.
    ///
    /// Global machine interrupts must already be enabled. Do not enter from a
    /// critical section or interrupt handler.
    pub fn run(&'static mut self, spawn: impl FnOnce(Spawner)) -> ! {
        assert_eq!(interrupt::hart(), 0);
        assert!(crate::time_driver::initialized(), "call init before run");
        assert!(
            !RUNNING.swap(true, Ordering::AcqRel),
            "executor already running"
        );
        let status: usize;
        unsafe {
            core::arch::asm!("csrr {}, mstatus", out(reg) status, options(nomem, nostack));
        }
        assert_ne!(status & 8, 0, "enable global interrupts before run");
        spawn(self.inner.spawner());
        loop {
            // SAFETY: this is the only poll site and cannot be reentered.
            unsafe {
                self.inner.poll();
            }
            critical_section::with(|_| {
                if !WORK.swap(false, Ordering::AcqRel) {
                    IDLES.fetch_add(1, Ordering::Relaxed);
                    // MIE is masked until after WFI to close the check/sleep
                    // race. MTIE remains enabled; a pending timer wakes WFI
                    // even with global MIE clear. The ISR runs on restoration.
                    unsafe {
                        core::arch::asm!("wfi", options(nostack));
                    }
                }
            });
        }
    }
}
