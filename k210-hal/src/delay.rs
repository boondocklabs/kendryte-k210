//! Busy-wait delays using the machine cycle counter.
use crate::clock::Clocks;

/// A machine-mode cycle-counter delay. Interrupts can extend the delay.
/// Panics on non-RV64 hosts; hardware access requires a K210.
/// The CPU clock and mcountinhibit.CY must remain unchanged while in use.
pub struct Delay<'c> {
    clocks: &'c Clocks,
}
impl<'c> Delay<'c> {
    pub fn new(clocks: &'c Clocks) -> Self {
        Self { clocks }
    }
}

impl embedded_hal::delay::DelayNs for Delay<'_> {
    fn delay_ns(&mut self, ns: u32) {
        let ticks = ticks_for_ns(self.clocks.cpu().0, ns);
        let start = cycle_count();
        while cycle_count().wrapping_sub(start) < ticks {
            core::hint::spin_loop();
        }
    }
}

#[cfg(target_arch = "riscv64")]
pub(crate) fn cycle_count() -> u64 {
    let value: u64;
    // SAFETY: mcycle is readable in the required machine-mode runtime.
    unsafe {
        core::arch::asm!("csrr {value}, mcycle", value = out(reg) value, options(nomem, nostack));
    }
    value
}

fn ticks_for_ns(hz: u32, ns: u32) -> u64 {
    (u64::from(hz) * u64::from(ns)).div_ceil(1_000_000_000)
}

// Also useful to inspect the associated clock on a host without invoking MMIO.
impl Delay<'_> {
    pub fn frequency(&self) -> crate::clock::Hertz {
        self.clocks.cpu()
    }
}

#[cfg(not(target_arch = "riscv64"))]
pub(crate) fn cycle_count() -> u64 {
    panic!("hardware timing requires a K210 in RV64 machine mode")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rounds_up_without_overflow() {
        assert_eq!(ticks_for_ns(26_000_000, 0), 0);
        assert_eq!(ticks_for_ns(26_000_000, 1), 1);
        assert_eq!(ticks_for_ns(400_000_000, 1_000), 400);
        assert_eq!(ticks_for_ns(u32::MAX, u32::MAX), 18_446_744_066);
    }
}
