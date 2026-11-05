//! Secondary-hart release protocol for the accompanying dual-core startup.
use crate::hal::interrupt::{self, Machine};
use core::{
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Dedicated, permanently retained hart-1 stack, aligned for the RV64 ABI.
#[repr(C, align(16))]
pub struct Stack<const N: usize> {
    bytes: [MaybeUninit<u8>; N],
}
impl<const N: usize> Default for Stack<N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const N: usize> Stack<N> {
    /// Uninitialized stack storage. At least 4096 bytes, in a multiple of 16.
    pub const fn new() -> Self {
        Self {
            bytes: [MaybeUninit::uninit(); N],
        }
    }
}
static SECONDARY_INITIALIZED: AtomicBool = AtomicBool::new(false);

// Explicit PROGBITS zero: hart 1 may read the release word before hart 0 clears
// BSS. The loader must initialize .data before either hart enters this image.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".data.k210_secondary")]
static K210_SECONDARY_ENTRY: AtomicUsize = AtomicUsize::new(0);
#[unsafe(no_mangle)]
static K210_SECONDARY_SP: AtomicUsize = AtomicUsize::new(0);

core::arch::global_asm!(
    r#"
.section .text.k210_secondary, "ax"
.global k210_secondary_wait
k210_secondary_wait:
    csrw mie, zero
    csrci mstatus, 8
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    li tp, 0
    la t0, K210_SECONDARY_ENTRY
1:
    ld t1, 0(t0)
    beqz t1, 1b
    fence r, rw
    la t0, K210_SECONDARY_SP
    ld sp, 0(t0)
    li t0, 0x6000
    csrs mstatus, t0
    csrw fcsr, zero
    fence.i
    jr t1
"#
);

/// Release hart 1 onto a dedicated stack; callable once, on hart 0 after init.
///
/// # Safety
/// The loader must send both harts into the same image (hart 1 may wait for
/// the release IPI). The image startup must send hart 1 directly to
/// `k210_secondary_wait`, before it uses a stack or touches BSS. The loader must initialize .data first. All shared state and
/// hart-0 CLINT initialization must be complete. No other hart-1 launch method
/// may be used. `entry` must call init_secondary before running an executor.
/// Stack and shared state must use one consistent SRAM alias across harts.
pub unsafe fn start_core1<const N: usize>(stack: &'static mut Stack<N>, entry: fn() -> !) {
    assert_eq!(interrupt::hart(), 0);
    assert!(crate::time_driver::initialized());
    assert!(N >= 4096 && N.is_multiple_of(16));
    assert_eq!(
        K210_SECONDARY_ENTRY.load(Ordering::Acquire),
        0,
        "hart 1 already released"
    );
    K210_SECONDARY_SP.store(stack.bytes.as_mut_ptr() as usize + N, Ordering::Relaxed);
    K210_SECONDARY_ENTRY.store(entry as usize, Ordering::Release);
    // The SRAM loader may leave the secondary hart waiting for an IPI.
    crate::runtime::notify_hart(1);
}

/// Install the hart-1 trap vector and enable software interrupts (not global MIE).
/// Hart-0 timer interrupts service deadlines for both executors.
///
/// # Safety
/// Call once on hart 1 through start_core1 with local interrupts disabled.
/// The vector must preserve integer/FP state and dispatch Software to
/// on_software_interrupt. No peripheral or timer interrupts may be enabled on
/// hart 1. Global interrupt delivery must be enabled before Executor::run.
pub unsafe fn init_secondary(trap_entry: unsafe extern "C" fn()) {
    assert_eq!(interrupt::hart(), 1);
    assert!(crate::time_driver::initialized());
    let status: usize;
    unsafe {
        core::arch::asm!("csrr {}, mstatus", out(reg) status, options(nomem, nostack));
    }
    assert_eq!(status & 8, 0, "secondary init requires interrupts disabled");
    assert!(!SECONDARY_INITIALIZED.swap(true, Ordering::AcqRel));
    unsafe {
        interrupt::set_vector(trap_entry);
        interrupt::enable(Machine::Software);
    }
}
