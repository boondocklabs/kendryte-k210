use crate::{
    hal::{
        clint::{Clint, Hart},
        interrupt::{self, Machine},
    },
    time_math,
};
use core::{
    cell::RefCell,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    task::Waker,
};
use critical_section::Mutex;
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;

struct State {
    clint: Clint,
    origin: u64,
    hz: u32,
    queue: Queue,
}
impl State {
    fn now(&self) -> u64 {
        time_math::ticks_from_raw(self.clint.now().saturating_sub(self.origin), self.hz)
    }
    fn arm(&mut self) {
        loop {
            let at = self.queue.next_expiration(self.now());
            if at == u64::MAX {
                self.clint.disarm(Hart::H0);
                return;
            }
            let deadline = time_math::raw_deadline(self.origin, at, self.hz);
            self.clint.set_deadline(Hart::H0, deadline);
            // If programming raced the deadline, expire tasks now and retry.
            // A stale pending MTIP is harmless: the ISR recomputes the queue.
            if self.clint.now() < deadline {
                return;
            }
        }
    }
}
// One integrated timer queue for this program. Only Embassy task wakers may
// be registered, as required by the queue implementation.
struct TimeDriver {
    state: Mutex<RefCell<Option<State>>>,
}
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static TIMER_IRQS: AtomicU32 = AtomicU32::new(0);
embassy_time_driver::time_driver_impl!(static DRIVER: TimeDriver = TimeDriver {
    state: Mutex::new(RefCell::new(None)),
});
impl Driver for TimeDriver {
    fn now(&self) -> u64 {
        critical_section::with(|cs| {
            self.state
                .borrow(cs)
                .borrow()
                .as_ref()
                .map_or(0, State::now)
        })
    }
    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            let s = state
                .as_mut()
                .expect("initialize CLINT before scheduling timers");
            if s.queue.schedule_wake(at, waker) {
                s.arm();
            }
        });
    }
}
pub(crate) fn initialized() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

/// Install the global 1 MHz Embassy time driver, taking ownership of CLINT.
///
/// Initializes time to zero and enables MTIE. Global interrupt delivery remains
/// disabled; enable it before running the executor. CPU/CLINT clocks must
/// remain fixed.
/// Call once on hart 0 before using timers or releasing hart 1.
///
/// # Safety
/// Call with global interrupts disabled. `trap_entry` must preserve all integer
/// and floating-point state, dispatch machine timer interrupts to
/// [`on_timer_interrupt`], handle every other enabled source and exceptions,
/// and return with `mret`. No other code may access CLINT or replace this time
/// driver/critical-section implementation. With dual-hart enabled, use the
/// runtime secondary startup protocol; otherwise hart 1 must remain parked.
pub unsafe fn init(clint: Clint, trap_entry: unsafe extern "C" fn()) {
    assert_eq!(interrupt::hart(), 0);
    assert_eq!(embassy_time_driver::TICK_HZ, time_math::TICK_HZ);
    let status: usize;
    unsafe {
        core::arch::asm!("csrr {}, mstatus", out(reg) status, options(nomem, nostack));
    }
    assert_eq!(status & 8, 0, "init requires interrupts disabled");
    critical_section::with(|cs| {
        let mut state = DRIVER.state.borrow(cs).borrow_mut();
        assert!(state.is_none(), "CLINT driver already initialized");
        let hz = clint.frequency().0;
        assert!(hz > 0);
        let origin = clint.now();
        *state = Some(State {
            clint,
            origin,
            hz,
            queue: Queue::new(),
        });
        unsafe {
            interrupt::set_vector(trap_entry);
            interrupt::enable(Machine::Timer);
            #[cfg(feature = "dual-hart")]
            interrupt::enable(Machine::Software);
        }
        INITIALIZED.store(true, Ordering::Release);
    });
}

/// Service a machine timer interrupt on hart 0 and wake expired tasks.
///
/// Call only from the non-nesting trap dispatcher installed by [`init`].
/// Spurious or delayed timer interrupts are safe; an empty queue disarms MTIE's
/// compare source. This function never polls a task.
pub fn on_timer_interrupt() {
    assert_eq!(interrupt::hart(), 0);
    critical_section::with(|cs| {
        let mut state = DRIVER.state.borrow(cs).borrow_mut();
        let s = state.as_mut().expect("CLINT interrupt before init");
        TIMER_IRQS.fetch_add(1, Ordering::Relaxed);
        s.arm();
    });
}
/// Number of machine timer interrupts, wrapping after 2^32 interrupts.
pub fn timer_interrupt_count() -> u32 {
    TIMER_IRQS.load(Ordering::Relaxed)
}
