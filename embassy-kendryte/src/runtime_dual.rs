//! Two pinned executors, global reentrant critical sections and CLINT IPIs.
use crate::{Spawner, hal::interrupt, raw};
use core::{
    marker::PhantomData,
    sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
};

static OWNER: AtomicUsize = AtomicUsize::new(2);
static DEPTH: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static WORK: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
static RUNNING: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
static IDLES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static IPIS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
struct DualHartCriticalSection;
critical_section::set_impl!(DualHartCriticalSection);

fn mask() -> usize {
    let previous;
    // SAFETY: local MIE mask, with compiler memory barrier.
    unsafe {
        core::arch::asm!("csrrci {}, mstatus, 8", out(reg) previous, options(nostack));
    }
    previous
}
fn restore(previous: usize) {
    if previous & 8 != 0 {
        unsafe {
            core::arch::asm!("csrsi mstatus, 8", options(nostack));
        }
    }
}
// SAFETY: both harts mask local interrupts before acquiring one global lock.
// Owner identity plus nesting depth allow same-hart recursion. The outermost
// release publishes all protected memory before restoring local interrupts.
unsafe impl critical_section::Impl for DualHartCriticalSection {
    unsafe fn acquire() -> usize {
        let previous = mask();
        let h = interrupt::hart();
        assert!(h < 2);
        if OWNER.load(Ordering::Relaxed) != h {
            while OWNER
                .compare_exchange_weak(2, h, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                core::hint::spin_loop();
            }
        }
        DEPTH[h].fetch_add(1, Ordering::Relaxed);
        previous
    }
    unsafe fn release(previous: usize) {
        let h = interrupt::hart();
        if DEPTH[h].fetch_sub(1, Ordering::Relaxed) == 1 {
            OWNER.store(2, Ordering::Release);
        }
        restore(previous);
    }
}
fn software(hart: usize, pending: bool) {
    // CLINT MSIP words are separate per hart. The time driver owns mtime/compare;
    // this runtime exclusively owns both software interrupt registers.
    unsafe {
        core::arch::asm!("fence iorw, iorw", options(nostack));
        core::ptr::write_volatile((0x0200_0000 + 4 * hart) as *mut u32, u32::from(pending));
        core::arch::asm!("fence iorw, iorw", options(nostack));
    }
}
#[unsafe(export_name = "__pender")]
fn pender(context: *mut ()) {
    notify_hart(context as usize - 1);
}
pub(crate) fn notify_hart(h: usize) {
    WORK[h].store(true, Ordering::Release);
    software(h, true);
}
/// Service a machine software interrupt on the executing hart. Never polls tasks.
pub fn on_software_interrupt() {
    let h = interrupt::hart();
    software(h, false);
    IPIS[h].fetch_add(1, Ordering::Relaxed);
}
/// Software interrupt services for one hart.
pub fn software_interrupt_count(hart: usize) -> u32 {
    IPIS[hart].load(Ordering::Relaxed)
}
/// Number of WFI entries on the executing hart.
pub fn idle_count() -> u32 {
    idle_count_for(interrupt::hart())
}
/// Number of WFI entries on one hart.
pub fn idle_count_for(hart: usize) -> u32 {
    IDLES[hart].load(Ordering::Relaxed)
}

/// Thread-mode executor pinned to the hart on which it is constructed.
/// One executor may run on each hart. Neither the executor nor local Spawner
/// may move between harts; use SendSpawner or synchronized channels instead.
pub struct Executor {
    inner: raw::Executor,
    hart: usize,
    _not_send: PhantomData<*mut ()>,
}
impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}
impl Executor {
    /// Construct on the destination hart, after runtime initialization.
    pub fn new() -> Self {
        let hart = interrupt::hart();
        assert!(hart < 2);
        Self {
            inner: raw::Executor::new((hart + 1) as *mut ()),
            hart,
            _not_send: PhantomData,
        }
    }
    /// Run forever with machine software interrupts and global delivery enabled.
    /// Do not call from an ISR or while holding a critical section.
    pub fn run(&'static mut self, spawn: impl FnOnce(Spawner)) -> ! {
        assert_eq!(self.hart, interrupt::hart());
        assert!(crate::time_driver::initialized());
        assert!(!RUNNING[self.hart].swap(true, Ordering::AcqRel));
        let status = mask();
        assert_ne!(status & 8, 0, "enable interrupts before run");
        restore(status);
        let enabled: usize;
        unsafe {
            core::arch::asm!("csrr {}, mie", out(reg) enabled, options(nomem, nostack));
        }
        assert_ne!(enabled & 8, 0, "enable software interrupts before run");
        spawn(self.inner.spawner());
        loop {
            // SAFETY: this hart is the sole poll site for this executor.
            unsafe {
                self.inner.poll();
            }
            let previous = mask();
            // Clear the old IPI BEFORE checking the flag. A subsequent remote
            // wake either makes WORK true or leaves MSIP pending across WFI.
            // Never sleep holding the global critical-section lock.
            software(self.hart, false);
            if !WORK[self.hart].swap(false, Ordering::AcqRel) {
                IDLES[self.hart].fetch_add(1, Ordering::Relaxed);
                unsafe {
                    core::arch::asm!("wfi", options(nostack));
                }
            }
            restore(previous);
        }
    }
}
