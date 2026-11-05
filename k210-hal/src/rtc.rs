//! Crystal-clocked Gregorian calendar, periodic ticks and one-shot exact alarms.
//! PLIC source 20 has no separate status/EOI register. Call `on_interrupt()`
//! once per claim; it filters tick boundaries and disables a matched alarm.
use crate::{clock::Clocks, interrupt::Source, pac};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidDateTime,
    UnstableRead,
    AlarmNotFuture,
    SynchronizationTimeout,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}
impl DateTime {
    pub fn new(
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
    ) -> Result<Self, Error> {
        let d = Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        };
        d.validate()?;
        Ok(d)
    }
    pub fn validate(&self) -> Result<(), Error> {
        if !(1..=3199).contains(&self.year)
            || !(1..=12).contains(&self.month)
            || self.day == 0
            || self.day > days(self.year, self.month)
            || self.hour > 23
            || self.minute > 59
            || self.second > 59
        {
            Err(Error::InvalidDateTime)
        } else {
            Ok(())
        }
    }
    /// Sunday=0 through Saturday=6.
    pub fn weekday(&self) -> Result<u8, Error> {
        self.validate()?;
        let y = i32::from(self.year) - i32::from(self.month < 3);
        let offsets = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        Ok(((y + y / 4 - y / 100
            + y / 400
            + offsets[usize::from(self.month - 1)]
            + i32::from(self.day))
            % 7) as u8)
    }
}
fn leap(y: u16) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}
fn days(y: u16, m: u8) -> u8 {
    match m {
        2 => {
            if leap(y) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
fn encode(d: DateTime) -> Result<(u32, u32, u32), Error> {
    d.validate()?;
    Ok((
        u32::from(d.weekday()?)
            | (u32::from(d.day) << 8)
            | (u32::from(d.month) << 16)
            | (u32::from(d.year % 100) << 20),
        (u32::from(d.second) << 10) | (u32::from(d.minute) << 16) | (u32::from(d.hour) << 24),
        u32::from(d.year / 100) | (u32::from(leap(d.year)) << 5),
    ))
}
fn decode(date: u32, time: u32, ext: u32) -> Result<DateTime, Error> {
    let yy = (date >> 20) & 4095;
    if yy > 99 {
        return Err(Error::InvalidDateTime);
    }
    DateTime::new(
        ((ext & 31) * 100 + yy) as u16,
        ((date >> 16) & 15) as u8,
        ((date >> 8) & 31) as u8,
        ((time >> 24) & 31) as u8,
        ((time >> 16) & 63) as u8,
        ((time >> 10) & 63) as u8,
    )
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    Second = 0,
    Minute = 1,
    Hour = 2,
    Day = 3,
}
impl Tick {
    fn matches(self, d: DateTime) -> bool {
        match self {
            Self::Second => true,
            Self::Minute => d.second == 0,
            Self::Hour => d.second == 0 && d.minute == 0,
            Self::Day => d.second == 0 && d.minute == 0 && d.hour == 0,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Events {
    pub tick: bool,
    pub alarm: bool,
}
pub struct Rtc {
    regs: pac::RTC,
    sync_cycles: u64,
    tick: Option<Tick>,
    alarm: Option<DateTime>,
    last: Option<DateTime>,
}
impl Rtc {
    /// Enable/calibrate from the supplied crystal clock, disable inherited IRQs,
    /// and restart the subsecond divider. Calendar registers are preserved;
    /// call set_datetime if no valid calendar has been established yet.
    pub fn new(regs: pac::RTC, clocks: &Clocks) -> Result<Self, Error> {
        let hz = clocks.enable_rtc().0;
        let s = Self {
            regs,
            // Allow the APB-to-RTC synchronizers to settle, not just one
            // crystal edge. One microsecond is > 20 RTC clocks on the Dock.
            sync_cycles: (u64::from(clocks.cpu().0) * 8)
                .div_ceil(u64::from(hz))
                .max(u64::from(clocks.cpu().0).div_ceil(1_000_000))
                .max(1),
            tick: None,
            alarm: None,
            last: None,
        };
        s.update(
            || unsafe {
                s.regs.initial_count.write(|w| w.bits(hz));
                s.regs.current_count.write(|w| w.bits(1));
                s.regs.interrupt_ctrl.write(|w| w.bits(0));
            },
            || {
                s.regs.initial_count.read().bits() == hz
                    && s.regs.interrupt_ctrl.read().bits() & 0xff00000f == 0
            },
        )?;
        Ok(s)
    }
    pub fn source() -> Source {
        Source::new(20).unwrap()
    }
    fn mode(&self, bits: u32) {
        // Order prior data writes before closing the RTC write window.
        crate::dma::fence();
        unsafe {
            self.regs
                .register_ctrl
                .write(|w| w.bits((0xfe << 13) | (0xfe << 21) | (1 << 29) | (1 << 30) | bits));
        }
        crate::dma::fence();
        let start = crate::delay::cycle_count();
        while crate::delay::cycle_count().wrapping_sub(start) < self.sync_cycles {
            core::hint::spin_loop();
        }
    }
    fn setting(&self) {
        self.mode(2);
    }
    fn running(&self) {
        self.mode(1);
    }
    // A bounded write-window transaction checks the value after returning to
    // running mode. Clock-crossing writes must never silently lose settings.
    fn update(&self, write: impl Fn(), verify: impl Fn() -> bool) -> Result<(), Error> {
        for _ in 0..16 {
            self.setting();
            write();
            crate::dma::fence();
            self.running();
            if verify() {
                return Ok(());
            }
        }
        Err(Error::SynchronizationTimeout)
    }
    pub fn set_datetime(&mut self, d: DateTime) -> Result<(), Error> {
        let (date, time, ext) = encode(d)?;
        self.update(
            || unsafe {
                self.regs.date.write(|w| w.bits(date));
                self.regs.time.write(|w| w.bits(time));
                self.regs.extended.write(|w| w.bits(ext));
                self.regs.current_count.write(|w| w.bits(1));
            },
            || self.now() == Ok(d),
        )?;
        self.last = None;
        Ok(())
    }
    /// Bounded coherent snapshot: retries if any register rolls over during read.
    pub fn now(&self) -> Result<DateTime, Error> {
        for _ in 0..8 {
            let a = (
                self.regs.date.read().bits(),
                self.regs.time.read().bits(),
                self.regs.extended.read().bits(),
            );
            let b = (
                self.regs.date.read().bits(),
                self.regs.time.read().bits(),
                self.regs.extended.read().bits(),
            );
            if a == b {
                return decode(a.0, a.1, a.2);
            }
        }
        Err(Error::UnstableRead)
    }
    pub fn set_tick(&mut self, tick: Option<Tick>) -> Result<(), Error> {
        self.tick = tick;
        self.last = None;
        self.configure_interrupts()
    }
    /// Set an exact, future one-shot calendar alarm. Alarm service also needs
    /// second ticks internally; `Events::tick` still follows the user's Tick mode.
    pub fn set_alarm(&mut self, alarm: DateTime) -> Result<(), Error> {
        let (date, time, _) = encode(alarm)?;
        if alarm <= self.now()? {
            return Err(Error::AlarmNotFuture);
        }
        self.update(
            || unsafe {
                self.regs.alarm_date.write(|w| w.bits(date));
                self.regs.alarm_time.write(|w| w.bits(time));
            },
            || {
                self.regs.alarm_date.read().bits() & 0xffff1f07 == date
                    && self.regs.alarm_time.read().bits() & 0x1f3ffc00 == time
            },
        )?;
        self.alarm = Some(alarm);
        self.last = None;
        self.configure_interrupts()
    }
    pub fn cancel_alarm(&mut self) -> Result<(), Error> {
        self.alarm = None;
        self.configure_interrupts()
    }
    fn configure_interrupts(&self) -> Result<(), Error> {
        let enabled = self.tick.is_some() || self.alarm.is_some();
        let mode = if self.alarm.is_some() {
            0
        } else {
            self.tick.map_or(0, |t| t as u32)
        };
        let bits = u32::from(enabled)
            | (mode << 2)
            | if self.alarm.is_some() {
                2 | (0xfe << 24)
            } else {
                0
            };
        // Tick-mode changes must be latched while tick delivery is disabled.
        // Commit each phase across the RTC clock domain before enabling it.
        for value in [0, bits & !3, bits] {
            self.update(
                || unsafe {
                    self.regs.interrupt_ctrl.write(|w| w.bits(value));
                },
                || self.regs.interrupt_ctrl.read().bits() & 0xff00000f == value,
            )?;
        }
        Ok(())
    }
    pub fn on_interrupt(&mut self) -> Result<Events, Error> {
        let now = self.now()?;
        if self.last == Some(now) {
            return Ok(Events::default());
        }
        self.last = Some(now);
        let alarm = self.alarm.is_some_and(|deadline| now >= deadline);
        let tick = self.tick.is_some_and(|t| t.matches(now));
        if alarm {
            self.alarm = None;
            self.configure_interrupts()?;
        }
        Ok(Events { tick, alarm })
    }
    /// Mask RTC interrupts while keeping the calendar running.
    pub fn disable_interrupts(&mut self) -> Result<(), Error> {
        self.tick = None;
        self.alarm = None;
        self.configure_interrupts()
    }
}
impl Drop for Rtc {
    fn drop(&mut self) {
        let _ = self.disable_interrupts();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn calendar_validation_weekdays_and_register_roundtrip() {
        for (y, m, d, w) in [
            (2000, 1, 1, 6),
            (2026, 10, 31, 6),
            (2024, 2, 29, 4),
            (2100, 3, 1, 1),
            (1, 1, 1, 1),
            (3199, 12, 31, 5),
        ] {
            let dt = DateTime::new(y, m, d, 23, 59, 59).unwrap();
            assert_eq!(dt.weekday(), Ok(w));
            let (a, b, c) = encode(dt).unwrap();
            assert_eq!(decode(a, b, c), Ok(dt));
        }
        for (y, m, d) in [
            (1900, 2, 29),
            (2100, 2, 29),
            (2026, 4, 31),
            (2026, 0, 1),
            (0, 1, 1),
            (3200, 1, 1),
        ] {
            assert!(DateTime::new(y, m, d, 0, 0, 0).is_err());
        }
        assert!(DateTime::new(2026, 1, 1, 24, 0, 0).is_err());
        assert!(DateTime::new(2026, 1, 1, 0, 0, 60).is_err());
    }
    #[test]
    fn tick_boundaries() {
        let d = DateTime::new(2026, 1, 1, 0, 0, 0).unwrap();
        assert!(Tick::Day.matches(d));
        let d = DateTime { second: 1, ..d };
        assert!(!Tick::Minute.matches(d));
        assert!(Tick::Second.matches(d));
        assert!(!leap(2100));
        assert!(leap(2000));
    }
}
