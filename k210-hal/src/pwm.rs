//! Timer-backed PWM. Owns an entire TIMER bank; cannot coexist with Timer on it.
//! Frequency/duty changes restart the channel and are not glitch-free.
use crate::{
    clock::{Clocks, Hertz},
    io::{route_bits, Io, PinError, Pull, Route},
    timer::{Channel, Instance},
};
use core::cell::Cell;
use embedded_hal::pwm::{ErrorType, SetDutyCycle};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidFrequency,
    ChannelInUse,
    Pin(PinError),
}
impl embedded_hal::pwm::Error for Error {
    fn kind(&self) -> embedded_hal::pwm::ErrorKind {
        embedded_hal::pwm::ErrorKind::Other
    }
}
pub struct Pwm<T: Instance> {
    regs: T,
    frequency: Hertz,
    claimed: Cell<u8>,
}
impl<T: Instance> Pwm<T> {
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
            claimed: Cell::new(0),
        }
    }
    /// Claim one of four channels and a pad. Starts disabled at zero duty.
    pub fn channel<'a, 'c, const PAD: u8>(
        &'a self,
        channel: Channel,
        io: &'a Io<'c>,
        frequency: Hertz,
    ) -> Result<PwmChannel<'a, 'c, T>, Error> {
        let period = period_ticks(self.frequency.0, frequency.0)?;
        let n = channel as usize;
        if self.claimed.get() & (1 << n) != 0 {
            return Err(Error::ChannelInUse);
        }
        let route = io
            .route(PAD, 190 + T::INDEX * 4 + n as u8)
            .map_err(Error::Pin)?;
        self.claimed.set(self.claimed.get() | (1 << n));
        let mut out = PwmChannel {
            bank: self,
            channel: n,
            io,
            pad: PAD,
            _route: route,
            period,
            duty: 0,
            enabled: false,
        };
        out.apply();
        Ok(out)
    }
}
impl<T: Instance> Drop for Pwm<T> {
    fn drop(&mut self) {
        for c in &self.regs.channel {
            unsafe {
                c.control.write(|w| w.bits(4));
            }
            c.eoi.read();
        }
    }
}
pub struct PwmChannel<'a, 'c, T: Instance> {
    bank: &'a Pwm<T>,
    channel: usize,
    io: &'a Io<'c>,
    pad: u8,
    _route: Route<'a, 'c>,
    period: u32,
    duty: u16,
    enabled: bool,
}
impl<T: Instance> PwmChannel<'_, '_, T> {
    pub fn enable(&mut self) {
        self.enabled = true;
        self.apply();
    }
    /// Disable the timer and drive the pad low (before route release on Drop).
    pub fn disable(&mut self) {
        self.enabled = false;
        self.apply();
    }
    pub fn frequency(&self) -> Hertz {
        Hertz(self.bank.frequency.0 / self.period)
    }
    pub fn set_frequency(&mut self, hz: Hertz) -> Result<Hertz, Error> {
        let p = period_ticks(self.bank.frequency.0, hz.0)?;
        self.period = p;
        self.apply();
        Ok(self.frequency())
    }
    pub fn duty_cycle(&self) -> u16 {
        self.duty
    }
    fn apply(&mut self) {
        let c = &self.bank.regs.channel[self.channel];
        unsafe {
            c.control.write(|w| w.bits(4));
        }
        c.eoi.read();
        let constant = if !self.enabled || self.duty == 0 {
            Some(false)
        } else if self.duty == u16::MAX {
            Some(true)
        } else {
            None
        };
        let function = 190 + T::INDEX * 4 + self.channel as u8;
        let bits = match constant {
            // FUNC_CONSTANT supplies zero DO/OE. Invert OE to drive the pad,
            // then optionally invert DO for an exact static high endpoint.
            Some(high) => {
                route_bits(222, false, true, Pull::Floating)
                    | (1 << 13)
                    | if high { 1 << 15 } else { 0 }
            }
            None => route_bits(function, false, true, Pull::Floating),
        };
        self.io.regs.borrow_mut().fpioa.io[self.pad as usize].write(|w| unsafe { w.bits(bits) });
        if constant.is_none() {
            let (low, high) = counts(self.period, self.duty);
            unsafe {
                c.load_count.write(|w| w.bits(low));
                self.bank.regs.load_count2[self.channel].write(|w| w.bits(high));
                c.control.write(|w| w.bits(15));
            }
        }
    }
}
impl<T: Instance> ErrorType for PwmChannel<'_, '_, T> {
    type Error = Error;
}
impl<T: Instance> SetDutyCycle for PwmChannel<'_, '_, T> {
    fn max_duty_cycle(&self) -> u16 {
        u16::MAX
    }
    fn set_duty_cycle(&mut self, duty: u16) -> Result<(), Error> {
        self.duty = duty;
        self.apply();
        Ok(())
    }
}
impl<T: Instance> Drop for PwmChannel<'_, '_, T> {
    fn drop(&mut self) {
        self.disable();
        self.bank
            .claimed
            .set(self.bank.claimed.get() & !(1 << self.channel));
    }
}
fn period_ticks(clock: u32, hz: u32) -> Result<u32, Error> {
    if hz == 0 || clock == 0 {
        return Err(Error::InvalidFrequency);
    }
    let p = u64::from(clock).div_ceil(u64::from(hz));
    if p < 2 || p > u64::from(u32::MAX) {
        Err(Error::InvalidFrequency)
    } else {
        Ok(p as u32)
    }
}
fn counts(period: u32, duty: u16) -> (u32, u32) {
    let high = ((u64::from(period) * u64::from(duty) + 32767) / 65535)
        .clamp(1, u64::from(period - 1)) as u32;
    (period - high, high)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn periods_and_duty_limits() {
        assert!(period_ticks(13_000_000, 0).is_err());
        assert!(period_ticks(13_000_000, 13_000_000).is_err());
        assert_eq!(period_ticks(13_000_000, 100), Ok(130000));
        for p in [2, 130000, u32::MAX] {
            for d in [1, 16384, 32768, 49151, 65534] {
                let (l, h) = counts(p, d);
                assert!(l > 0 && h > 0);
                assert_eq!(u64::from(l) + u64::from(h), u64::from(p));
            }
        }
        assert_eq!(counts(1000, 32768), (500, 500));
    }
}
