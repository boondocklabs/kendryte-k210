//! WDT0/1 supervision. Interrupt mode resets on the second unserviced timeout.
//! Dropping a watchdog leaves it armed. Explicit `stop()` uses peripheral reset.
use crate::{
    clock::{Clocks, Hertz},
    interrupt::Source,
    pac,
};
use core::{ops::Deref, time::Duration};
mod sealed {
    pub trait Sealed {}
}
pub trait Instance: sealed::Sealed + Deref<Target = pac::wdt0::RegisterBlock> {
    const INDEX: u8;
}
macro_rules! instance {
    ($t:ty,$n:expr) => {
        impl sealed::Sealed for $t {}
        impl Instance for $t {
            const INDEX: u8 = $n;
        }
    };
}
instance!(pac::WDT0, 0);
instance!(pac::WDT1, 1);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Reset,
    InterruptThenReset,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TimeoutOutOfRange,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetCause {
    pub watchdog0: bool,
    pub watchdog1: bool,
    pub software: bool,
    pub pin: bool,
}
impl ResetCause {
    pub(crate) fn from_bits(bits: u32) -> Self {
        Self {
            watchdog0: bits & 4 != 0,
            watchdog1: bits & 8 != 0,
            software: bits & 16 != 0,
            pin: bits & 2 != 0,
        }
    }
}
pub struct Watchdog<'c, W: Instance> {
    regs: W,
    clocks: &'c Clocks,
    frequency: Hertz,
}
impl<'c, W: Instance> Watchdog<'c, W> {
    /// Enable crystal/2 and reset inherited watchdog configuration (disarms it).
    pub fn new(regs: W, clocks: &'c Clocks) -> Self {
        let frequency = clocks.enable_watchdog(W::INDEX);
        Self {
            regs,
            clocks,
            frequency,
        }
    }
    pub fn frequency(&self) -> Hertz {
        self.frequency
    }
    pub fn source() -> Source {
        Source::new(21 + W::INDEX).unwrap()
    }
    /// Round UP to a supported 2^(16+TOP) clock interval. This is one stage;
    /// InterruptThenReset asserts its IRQ first and resets on the next stage.
    /// Feed/acknowledge promptly in the handler. No PLIC setup is done here.
    pub fn start(&mut self, timeout: Duration, mode: Mode) -> Result<Duration, Error> {
        let (top, actual) = timeout_top(self.frequency.0, timeout)?;
        self.stop();
        unsafe {
            self.regs.torr.write(|w| w.bits(u32::from(top) * 17));
            self.regs.crr.write(|w| w.bits(0x76));
            self.regs.cr.write(|w| {
                w.bits(
                    1 | 28
                        | if mode == Mode::InterruptThenReset {
                            2
                        } else {
                            0
                        },
                )
            });
            self.regs.crr.write(|w| w.bits(0x76));
        }
        Ok(actual)
    }
    pub fn feed(&mut self) {
        unsafe {
            self.regs.crr.write(|w| w.bits(0x76));
        }
    }
    pub fn interrupt_pending(&self) -> bool {
        self.regs.stat.read().bits() & 1 != 0
    }
    pub fn acknowledge(&mut self) {
        self.regs.eoi.read();
        crate::dma::fence();
    }
    pub fn current(&self) -> u32 {
        self.regs.ccvr.read().bits()
    }
    pub fn stop(&mut self) {
        self.clocks.reset_watchdog(W::INDEX);
    }
    /// Return the token without changing an armed watchdog.
    pub fn release(self) -> W {
        self.regs
    }
}
fn timeout_top(hz: u32, d: Duration) -> Result<(u8, Duration), Error> {
    let ticks = (d.as_nanos() * u128::from(hz)).div_ceil(1_000_000_000);
    if hz == 0 || ticks == 0 || ticks > (1u128 << 31) {
        return Err(Error::TimeoutOutOfRange);
    }
    let top = (0..16).find(|n| ticks <= (1u128 << (16 + n))).unwrap();
    Ok((
        top,
        Duration::from_nanos(((1u64 << (16 + top)) * 1_000_000_000).div_ceil(u64::from(hz))),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timeout_rounds_up_and_rejects_overflow() {
        for hz in [13_000_000, 12_000_000] {
            for top in 0..16 {
                let d =
                    Duration::from_nanos(((1u64 << (16 + top)) * 1_000_000_000) / u64::from(hz));
                let (t, a) = timeout_top(hz, d).unwrap();
                assert_eq!(t, top);
                assert!(a >= d);
            }
        }
        assert_eq!(
            timeout_top(13_000_000, Duration::ZERO),
            Err(Error::TimeoutOutOfRange)
        );
        assert!(timeout_top(13_000_000, Duration::MAX).is_err());
        let (_, a) = timeout_top(13_000_000, Duration::from_millis(50)).unwrap();
        assert!(a >= Duration::from_millis(50));
        assert!(a < Duration::from_millis(101));
    }
    #[test]
    fn sources_and_reset_bits() {
        assert_eq!(Watchdog::<pac::WDT0>::source().id(), 21);
        assert_eq!(Watchdog::<pac::WDT1>::source().id(), 22);
        let c = ResetCause::from_bits(4);
        assert!(c.watchdog0);
        assert!(!c.watchdog1);
    }
}
