//! Four periodic/countdown channels per TIMER0/1/2, with polling or PLIC IRQs.
//! One-shot mode stops on acknowledge/poll; hardware itself reloads in user mode.
use crate::{
    clock::{Clocks, Hertz},
    interrupt::Source,
    pac,
};
use core::{ops::Deref, time::Duration};
mod sealed {
    pub trait Sealed {}
}
pub trait Instance: sealed::Sealed + Deref<Target = pac::timer0::RegisterBlock> {
    const INDEX: u8;
}
macro_rules! instance {
    ($ty:ty,$id:expr) => {
        impl sealed::Sealed for $ty {}
        impl Instance for $ty {
            const INDEX: u8 = $id;
        }
    };
}
instance!(pac::TIMER0, 0);
instance!(pac::TIMER1, 1);
instance!(pac::TIMER2, 2);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    C0 = 0,
    C1 = 1,
    C2 = 2,
    C3 = 3,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Periodic,
    OneShot,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    PeriodOutOfRange,
}
pub struct Timer<T: Instance> {
    regs: T,
    frequency: Hertz,
    oneshot: [bool; 4],
}
impl<T: Instance> Timer<T> {
    /// Select the crystal / 2 clock and reset all four channels to masked/stopped.
    pub fn new(regs: T, clocks: &Clocks) -> Self {
        let frequency = clocks.enable_timer(T::INDEX);
        for c in &regs.channel {
            unsafe {
                c.control.write(|w| w.bits(4));
            }
            c.eoi.read();
        }
        Self {
            regs,
            frequency,
            oneshot: [false; 4],
        }
    }
    pub fn frequency(&self) -> Hertz {
        self.frequency
    }
    pub fn source(channel: Channel) -> Source {
        Source::new(14 + T::INDEX * 2 + channel as u8 / 2).unwrap()
    }
    /// Configure a positive interval, rounded upward to a clock tick. Periods
    /// must fit the 32-bit reload register; no PWM/pin routing is enabled.
    pub fn start(
        &mut self,
        channel: Channel,
        period: Duration,
        mode: Mode,
        interrupt: bool,
    ) -> Result<Duration, Error> {
        let ticks = period_ticks(self.frequency.0, period)?;
        let c = &self.regs.channel[channel as usize];
        unsafe {
            c.control.write(|w| w.bits(4));
        }
        c.eoi.read();
        self.oneshot[channel as usize] = mode == Mode::OneShot;
        unsafe {
            c.load_count.write(|w| w.bits(ticks - 1));
            c.control
                .write(|w| w.bits(3 | if interrupt { 0 } else { 4 }));
        }
        Ok(Duration::from_nanos(
            (u64::from(ticks) * 1_000_000_000).div_ceil(u64::from(self.frequency.0)),
        ))
    }
    pub fn stop(&mut self, channel: Channel) {
        let c = &self.regs.channel[channel as usize];
        unsafe {
            c.control.write(|w| w.bits(4));
        }
        c.eoi.read();
    }
    pub fn current(&self, channel: Channel) -> u32 {
        self.regs.channel[channel as usize]
            .current_value
            .read()
            .bits()
    }
    pub fn pending_mask(&self) -> u8 {
        (self.regs.raw_intr_stat.read().bits() & 15) as u8
    }
    /// Clear this channel's status only. For OneShot, stop before clearing so a
    /// sibling channel sharing the same PLIC source can continue independently.
    pub fn acknowledge(&mut self, channel: Channel) {
        if self.oneshot[channel as usize] {
            self.stop(channel);
        } else {
            self.regs.channel[channel as usize].eoi.read();
        }
        crate::dma::fence();
    }
    pub fn poll(&mut self, channel: Channel) -> bool {
        if self.pending_mask() & (1 << channel as u8) == 0 {
            return false;
        }
        self.acknowledge(channel);
        true
    }
}
impl<T: Instance> Drop for Timer<T> {
    fn drop(&mut self) {
        for c in &self.regs.channel {
            unsafe {
                c.control.write(|w| w.bits(4));
            }
            c.eoi.read();
        }
    }
}
fn period_ticks(hz: u32, duration: Duration) -> Result<u32, Error> {
    let ticks = (duration.as_nanos() * u128::from(hz)).div_ceil(1_000_000_000);
    if ticks == 0 || ticks > u128::from(u32::MAX) {
        Err(Error::PeriodOutOfRange)
    } else {
        Ok(ticks as u32)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interval_rounding_and_overflow() {
        assert_eq!(
            period_ticks(13_000_000, Duration::ZERO),
            Err(Error::PeriodOutOfRange)
        );
        assert_eq!(period_ticks(13_000_000, Duration::from_nanos(1)), Ok(1));
        assert_eq!(
            period_ticks(13_000_000, Duration::from_millis(10)),
            Ok(130000)
        );
        assert!(period_ticks(13_000_000, Duration::MAX).is_err());
    }
    #[test]
    fn shared_irq_pairs_match_hardware() {
        assert_eq!(Timer::<pac::TIMER0>::source(Channel::C0).id(), 14);
        assert_eq!(Timer::<pac::TIMER0>::source(Channel::C1).id(), 14);
        assert_eq!(Timer::<pac::TIMER1>::source(Channel::C3).id(), 17);
        assert_eq!(Timer::<pac::TIMER2>::source(Channel::C2).id(), 19);
    }
}
