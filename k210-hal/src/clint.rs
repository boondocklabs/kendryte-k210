//! RV64 CLINT counter, per-hart compare deadlines and software interrupts.
//! CLINT ticks at CPU / 50 on K210. CPU interrupt enable/dispatch is separate.
use crate::{
    clock::{Clocks, Hertz},
    pac,
};
use core::time::Duration;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hart {
    H0 = 0,
    H1 = 1,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    DeadlineOverflow,
    ZeroPeriod,
}
pub struct Clint {
    regs: pac::CLINT,
    frequency: Hertz,
}
impl Clint {
    /// Clear both software interrupts and disarm both comparators. This owner
    /// must run before releasing hart 1. It does not install a dual-hart runtime;
    /// a runtime must coordinate compare and software-register ownership.
    pub fn new(regs: pac::CLINT, clocks: &Clocks) -> Self {
        for h in 0..2 {
            unsafe {
                regs.msip[h].write(|w| w.bits(0));
                regs.mtimecmp[h].write(|w| w.bits(u64::MAX));
            }
        }
        Self {
            regs,
            frequency: Hertz(clocks.cpu().0 / 50),
        }
    }
    pub fn frequency(&self) -> Hertz {
        self.frequency
    }
    pub fn now(&self) -> u64 {
        self.regs.mtime.read().bits()
    }
    pub fn set_deadline(&mut self, hart: Hart, deadline: u64) {
        unsafe {
            self.regs.mtimecmp[hart as usize].write(|w| w.bits(deadline));
        }
        crate::dma::fence();
    }
    pub fn disarm(&mut self, hart: Hart) {
        self.set_deadline(hart, u64::MAX);
    }
    pub fn after(&mut self, hart: Hart, period: Duration) -> Result<u64, Error> {
        let deadline = deadline(self.now(), self.frequency.0, period)?;
        self.set_deadline(hart, deadline);
        Ok(deadline)
    }
    pub fn send_software(&mut self, hart: Hart) {
        unsafe {
            self.regs.msip[hart as usize].write(|w| w.bits(1));
        }
        crate::dma::fence();
    }
    pub fn clear_software(&mut self, hart: Hart) {
        unsafe {
            self.regs.msip[hart as usize].write(|w| w.bits(0));
        }
        crate::dma::fence();
    }
}
impl Drop for Clint {
    fn drop(&mut self) {
        crate::interrupt::disable(crate::interrupt::Machine::Timer);
        crate::interrupt::disable(crate::interrupt::Machine::Software);
        for h in [Hart::H0, Hart::H1] {
            self.disarm(h);
            self.clear_software(h);
        }
    }
}
fn deadline(now: u64, hz: u32, period: Duration) -> Result<u64, Error> {
    let ticks = (period.as_nanos() * u128::from(hz)).div_ceil(1_000_000_000);
    if ticks == 0 {
        return Err(Error::ZeroPeriod);
    }
    let ticks = u64::try_from(ticks).map_err(|_| Error::DeadlineOverflow)?;
    now.checked_add(ticks).ok_or(Error::DeadlineOverflow)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deadline_rounding_and_wrap_are_checked() {
        assert_eq!(
            deadline(100, 7_800_000, Duration::from_millis(10)),
            Ok(78100)
        );
        assert_eq!(deadline(0, 7_800_000, Duration::from_nanos(1)), Ok(1));
        assert_eq!(
            deadline(0, 7_800_000, Duration::ZERO),
            Err(Error::ZeroPeriod)
        );
        assert_eq!(
            deadline(u64::MAX, 7_800_000, Duration::from_nanos(1)),
            Err(Error::DeadlineOverflow)
        );
        assert!(deadline(0, 7_800_000, Duration::MAX).is_err());
    }
}
