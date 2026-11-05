//! Polling eight-bit SPI0/SPI1 masters, and an exclusive GPIO-CS SpiDevice.
//! SPI0 takes DVP ownership to exclude concurrent use of its fixed LCD/data bus.
use crate::{
    clock::{ClockError, Clocks},
    io::{Io, PinError, Route},
    mode::{Blocking, Mode as DriverMode},
    pac,
};
use core::{marker::PhantomData, ops::Deref};
use embedded_hal::{
    delay::DelayNs,
    digital::OutputPin,
    spi::{self, Mode, Phase, Polarity, SpiBus},
};
mod sealed {
    pub trait Sealed {}
}
pub trait Instance: sealed::Sealed + Deref<Target = pac::spi0::RegisterBlock> {
    const INDEX: u8;
}
impl sealed::Sealed for pac::SPI0 {}
impl Instance for pac::SPI0 {
    const INDEX: u8 = 0;
}
impl sealed::Sealed for pac::SPI1 {}
impl Instance for pac::SPI1 {
    const INDEX: u8 = 1;
}
#[derive(Clone, Copy, Debug)]
pub struct Pins {
    pub sck: u8,
    pub mosi: u8,
    pub miso: u8,
}
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub frequency: u32,
    pub mode: Mode,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            frequency: 1_000_000,
            mode: spi::MODE_0,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Pins(PinError),
    Clock(ClockError),
    InvalidFrequency,
    InvalidTimeout,
    Timeout,
    Overrun,
    ModeFault,
    Dma(crate::dma::Error),
}
impl spi::Error for Error {
    fn kind(&self) -> spi::ErrorKind {
        match self {
            Self::Overrun => spi::ErrorKind::Overrun,
            Self::ModeFault => spi::ErrorKind::ModeFault,
            _ => spi::ErrorKind::Other,
        }
    }
}
pub struct Spi<'a, 'c, P: Instance, M: DriverMode = Blocking> {
    regs: Option<P>,
    dvp: Option<pac::DVP>,
    _routes: [Route<'a, 'c>; 3],
    clocks: &'c Clocks,
    source: u32,
    actual: u32,
    control: u32,
    timeout_us: u32,
    _mode: PhantomData<M>,
    #[cfg(feature = "async")]
    dma: Option<&'a mut crate::dma::AsyncDma<'c>>,
}
impl<'a, 'c> Spi<'a, 'c, pac::SPI1> {
    pub fn new(
        regs: pac::SPI1,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        pins: Pins,
        config: Config,
    ) -> Result<Self, Error> {
        Self::construct(regs, None, io, clocks, pins, config)
    }
}
impl<'a, 'c> Spi<'a, 'c, pac::SPI0> {
    pub fn new_with_dvp(
        regs: pac::SPI0,
        dvp: pac::DVP,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        pins: Pins,
        config: Config,
    ) -> Result<Self, Error> {
        clocks.enable_spi0_dvp_registers();
        // SAFETY: owns DVP; disable inherited capture before switching SPI0 data.
        unsafe {
            dvp.dvp_cfg.write(|w| w.bits(0));
            dvp.sts.write(|w| w.bits(0x20000));
        }
        Self::construct(regs, Some(dvp), io, clocks, pins, config)
    }
}
impl<'a, 'c, P: Instance, M: DriverMode> Spi<'a, 'c, P, M> {
    fn construct(
        regs: P,
        dvp: Option<pac::DVP>,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        pins: Pins,
        config: Config,
    ) -> Result<Self, Error> {
        let source = clocks.enable_spi(P::INDEX).map_err(Error::Clock)?;
        let divisor = divider(source, config.frequency).ok_or(Error::InvalidFrequency)?;
        let base = if P::INDEX == 0 { 4 } else { 70 };
        let routes = [
            io.route(pins.sck, base + 13),
            io.route_spi_data(pins.mosi, base),
            io.route_spi_data(pins.miso, base + 1),
        ];
        let [a, b, c] = routes;
        let routes = [
            a.map_err(Error::Pins)?,
            b.map_err(Error::Pins)?,
            c.map_err(Error::Pins)?,
        ];
        let control = control(config.mode, false);
        unsafe {
            regs.ser.write(|w| w.bits(0));
            regs.ssienr.write(|w| w.bits(0));
            regs.imr.write(|w| w.bits(0));
            regs.dmacr.write(|w| w.bits(0));
            regs.ctrlr0.write(|w| w.bits(control));
            regs.ctrlr1.write(|w| w.bits(0));
            regs.spi_ctrlr0.write(|w| w.bits(0));
            regs.endian.write(|w| w.bits(0));
            regs.baudr.write(|w| w.bits(u32::from(divisor)));
        }
        regs.icr.read();
        Ok(Self {
            _mode: PhantomData,
            #[cfg(feature = "async")]
            dma: None,
            regs: Some(regs),
            dvp,
            _routes: routes,
            clocks,
            source,
            actual: source / u32::from(divisor),
            control,
            timeout_us: 100_000,
        })
    }
    fn regs(&self) -> &pac::spi0::RegisterBlock {
        self.regs.as_ref().unwrap()
    }
    pub fn frequency(&self) -> u32 {
        self.actual
    }
    pub(crate) fn milliseconds(&self) -> u64 {
        crate::delay::cycle_count() / (u64::from(self.clocks.cpu().0) / 1000)
    }
    pub fn configure(&mut self, config: Config) -> Result<(), Error> {
        let divisor = divider(self.source, config.frequency).ok_or(Error::InvalidFrequency)?;
        self.abort_dma();
        self.stop();
        self.control = control(config.mode, self.control & (1 << 11) != 0);
        unsafe {
            self.regs().ctrlr0.write(|w| w.bits(self.control));
            self.regs().baudr.write(|w| w.bits(u32::from(divisor)));
        }
        self.actual = self.source / u32::from(divisor);
        Ok(())
    }
    /// Internal serial loopback for diagnostics; no external MOSI/MISO jumper.
    pub fn set_loopback(&mut self, enabled: bool) {
        self.abort_dma();
        self.stop();
        self.control = (self.control & !(1 << 11)) | if enabled { 1 << 11 } else { 0 };
        unsafe {
            self.regs().ctrlr0.write(|w| w.bits(self.control));
        }
    }
    pub fn release(mut self) -> (P, Option<pac::DVP>) {
        self.abort_dma();
        self.stop();
        (self.regs.take().unwrap(), self.dvp.take())
    }
    fn abort_dma(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            if let Some(dma) = self.dma.as_mut() {
                dma.cancel();
            }
        }
    }
    fn stop(&self) {
        if let Some(regs) = self.regs.as_ref() {
            unsafe {
                regs.ser.write(|w| w.bits(0));
                regs.ssienr.write(|w| w.bits(0));
            }
            regs.icr.read();
        }
    }
}
impl<P: Instance> Spi<'_, '_, P> {
    /// Set the blocking polling deadline. Async mode uses runtime timeouts.
    pub fn set_timeout_us(&mut self, us: u32) -> Result<(), Error> {
        if us == 0 {
            return Err(Error::InvalidTimeout);
        }
        self.timeout_us = us;
        Ok(())
    }
    fn check(&self, start: u64) -> Result<(), Error> {
        let status = self.regs().risr.read().bits();
        if status & (1 << 5) != 0 {
            return Err(Error::ModeFault);
        }
        if status & 0x0e != 0 {
            return Err(Error::Overrun);
        }
        if crate::delay::cycle_count().wrapping_sub(start)
            >= u64::from(self.clocks.cpu().0) * u64::from(self.timeout_us) / 1_000_000
        {
            return Err(Error::Timeout);
        }
        Ok(())
    }
    fn exchange(&self, byte: u8, start: u64) -> Result<u8, Error> {
        while self.regs().txflr.read().bits() >= 32 {
            self.check(start)?;
        }
        unsafe {
            self.regs().dr[0].write(|w| w.bits(u32::from(byte)));
        }
        while self.regs().rxflr.read().bits() == 0 {
            self.check(start)?;
        }
        self.check(start)?;
        Ok(self.regs().dr[0].read().bits() as u8)
    }
    fn run(&mut self, f: impl FnOnce(&Self, u64) -> Result<(), Error>) -> Result<(), Error> {
        self.stop();
        let start = crate::delay::cycle_count();
        unsafe {
            self.regs().ctrlr0.write(|w| w.bits(self.control));
            self.regs().ssienr.write(|w| w.bits(1));
            self.regs().ser.write(|w| w.bits(1));
        }
        let result = f(self, start).and_then(|()| {
            while self.regs().sr.read().bits() & 5 != 4 {
                self.check(start)?;
            }
            self.check(start)
        });
        self.stop();
        result
    }
}
impl<P: Instance, M: DriverMode> Drop for Spi<'_, '_, P, M> {
    fn drop(&mut self) {
        self.abort_dma();
        self.stop();
    }
}
impl<P: Instance, M: DriverMode> spi::ErrorType for Spi<'_, '_, P, M> {
    type Error = Error;
}
impl<P: Instance> SpiBus<u8> for Spi<'_, '_, P> {
    fn read(&mut self, words: &mut [u8]) -> Result<(), Error> {
        if words.is_empty() {
            return Ok(());
        }
        self.run(|s, t| {
            for v in words {
                *v = s.exchange(0xff, t)?;
            }
            Ok(())
        })
    }
    fn write(&mut self, words: &[u8]) -> Result<(), Error> {
        if words.is_empty() {
            return Ok(());
        }
        self.run(|s, t| {
            for &v in words {
                s.exchange(v, t)?;
            }
            Ok(())
        })
    }
    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), Error> {
        let n = read.len().max(write.len());
        if n == 0 {
            return Ok(());
        }
        self.run(|s, t| {
            for i in 0..n {
                let v = s.exchange(write.get(i).copied().unwrap_or(0xff), t)?;
                if let Some(out) = read.get_mut(i) {
                    *out = v;
                }
            }
            Ok(())
        })
    }
    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), Error> {
        if words.is_empty() {
            return Ok(());
        }
        self.run(|s, t| {
            for v in words {
                *v = s.exchange(*v, t)?;
            }
            Ok(())
        })
    }
    fn flush(&mut self) -> Result<(), Error> {
        let start = crate::delay::cycle_count();
        let result = (|| {
            while self.regs().sr.read().bits() & 5 != 4 {
                self.check(start)?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.stop();
        }
        result
    }
}
fn divider(source: u32, request: u32) -> Option<u16> {
    if source == 0 || request == 0 {
        return None;
    }
    let d = u64::from(source)
        .div_ceil(u64::from(request))
        .max(2)
        .next_multiple_of(2);
    u16::try_from(d).ok()
}
fn control(mode: Mode, loopback: bool) -> u32 {
    (7 << 16)
        | if mode.phase == Phase::CaptureOnSecondTransition {
            1 << 6
        } else {
            0
        }
        | if mode.polarity == Polarity::IdleHigh {
            1 << 7
        } else {
            0
        }
        | if loopback { 1 << 11 } else { 0 }
}

/// Exclusive device wrapper. The bus can be owned or `&mut Spi`; GPIO CS stays
/// asserted across every operation, with flush before delays and deassertion.
pub struct Device<B, CS, D> {
    bus: B,
    cs: CS,
    delay: D,
}
#[derive(Debug)]
pub enum DeviceError<B, C> {
    Bus(B),
    ChipSelect(C),
}
impl<B: spi::Error, C: embedded_hal::digital::Error> spi::Error for DeviceError<B, C> {
    fn kind(&self) -> spi::ErrorKind {
        match self {
            Self::Bus(e) => e.kind(),
            Self::ChipSelect(_) => spi::ErrorKind::ChipSelectFault,
        }
    }
}
impl<B, CS: OutputPin, D> Device<B, CS, D> {
    pub fn new(bus: B, mut cs: CS, delay: D) -> Result<Self, CS::Error> {
        cs.set_high()?;
        Ok(Self { bus, cs, delay })
    }
    pub fn release(self) -> (B, CS, D) {
        (self.bus, self.cs, self.delay)
    }
}
impl<B: spi::ErrorType, CS: OutputPin, D> spi::ErrorType for Device<B, CS, D> {
    type Error = DeviceError<B::Error, CS::Error>;
}
impl<B: SpiBus<u8>, CS: OutputPin, D: DelayNs> spi::SpiDevice<u8> for Device<B, CS, D> {
    fn transaction(
        &mut self,
        operations: &mut [spi::Operation<'_, u8>],
    ) -> Result<(), Self::Error> {
        if let Err(e) = self.cs.set_low() {
            let _ = self.cs.set_high();
            return Err(DeviceError::ChipSelect(e));
        }
        let result = (|| {
            for op in operations {
                match op {
                    spi::Operation::Read(b) => self.bus.read(b)?,
                    spi::Operation::Write(b) => self.bus.write(b)?,
                    spi::Operation::Transfer(r, w) => self.bus.transfer(r, w)?,
                    spi::Operation::TransferInPlace(b) => self.bus.transfer_in_place(b)?,
                    spi::Operation::DelayNs(ns) => {
                        self.bus.flush()?;
                        self.delay.delay_ns(*ns);
                    }
                }
            }
            Ok(())
        })();
        let flush = self.bus.flush();
        let cs = self.cs.set_high();
        result.and(flush).map_err(DeviceError::Bus)?;
        cs.map_err(DeviceError::ChipSelect)
    }
}
#[cfg(feature = "async")]
#[path = "spi/async_io.rs"]
mod async_io;

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{cell::RefCell, rc::Rc, vec::Vec};
    type Events = Rc<RefCell<Vec<&'static str>>>;
    struct Bus(Events, bool);
    impl spi::ErrorType for Bus {
        type Error = Error;
    }
    impl SpiBus for Bus {
        fn read(&mut self, b: &mut [u8]) -> Result<(), Error> {
            self.0.borrow_mut().push("read");
            b.fill(0x55);
            Ok(())
        }
        fn write(&mut self, _: &[u8]) -> Result<(), Error> {
            self.0.borrow_mut().push("write");
            if self.1 {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        }
        fn transfer(&mut self, r: &mut [u8], w: &[u8]) -> Result<(), Error> {
            self.0.borrow_mut().push("transfer");
            r.copy_from_slice(w);
            Ok(())
        }
        fn transfer_in_place(&mut self, _: &mut [u8]) -> Result<(), Error> {
            self.0.borrow_mut().push("inplace");
            Ok(())
        }
        fn flush(&mut self) -> Result<(), Error> {
            self.0.borrow_mut().push("flush");
            Ok(())
        }
    }
    struct Cs(Events);
    impl embedded_hal::digital::ErrorType for Cs {
        type Error = core::convert::Infallible;
    }
    impl OutputPin for Cs {
        fn set_low(&mut self) -> Result<(), Self::Error> {
            self.0.borrow_mut().push("low");
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Self::Error> {
            self.0.borrow_mut().push("high");
            Ok(())
        }
    }
    struct Delay(Events);
    impl DelayNs for Delay {
        fn delay_ns(&mut self, _: u32) {
            self.0.borrow_mut().push("delay");
        }
    }
    #[test]
    fn device_holds_cs_and_flushes_before_delay_and_deassert_even_on_error() {
        use spi::SpiDevice;
        let events = Events::default();
        let mut d = Device::new(
            Bus(events.clone(), false),
            Cs(events.clone()),
            Delay(events.clone()),
        )
        .unwrap();
        let mut read = [0; 2];
        let mut inplace = [1, 2];
        d.transaction(&mut [
            spi::Operation::Write(&[1]),
            spi::Operation::DelayNs(20),
            spi::Operation::Read(&mut read),
            spi::Operation::TransferInPlace(&mut inplace),
        ])
        .unwrap();
        assert_eq!(read, [0x55; 2]);
        assert_eq!(
            *events.borrow(),
            ["high", "low", "write", "flush", "delay", "read", "inplace", "flush", "high"]
        );
        events.borrow_mut().clear();
        d.bus.1 = true;
        assert!(matches!(
            d.transaction(&mut [spi::Operation::Write(&[1]), spi::Operation::Read(&mut read)]),
            Err(DeviceError::Bus(Error::Timeout))
        ));
        assert_eq!(*events.borrow(), ["low", "write", "flush", "high"]);
    }
    #[test]
    fn divider_and_mode_boundaries() {
        assert_eq!(divider(390_000_000, 10_000_000), Some(40));
        assert_eq!(divider(390_000_000, 1), None);
        assert_eq!(divider(1, 0), None);
        assert_eq!(divider(100, 1000), Some(2));
        assert_eq!(control(spi::MODE_0, false), 7 << 16);
        assert_eq!(control(spi::MODE_3, true), (7 << 16) | (3 << 6) | (1 << 11));
    }
}
