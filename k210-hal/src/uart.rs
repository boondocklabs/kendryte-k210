//! DW UART1/2/3, eight data bits, no parity, one stop bit; Blocking or Async.
use crate::{
    clock::Clocks,
    io::{Io, PinError, Route},
    mode::{Blocking, Mode},
    pac,
};
use core::ops::Deref;
use embedded_hal_nb::serial::{self, ErrorType, Read, Write};
mod sealed {
    pub trait Sealed {}
}
pub trait Instance: sealed::Sealed + Deref<Target = pac::uart1::RegisterBlock> {
    const INDEX: u8;
}
macro_rules! instance {
    ($p:ty,$n:expr) => {
        impl sealed::Sealed for $p {}
        impl Instance for $p {
            const INDEX: u8 = $n;
        }
    };
}
instance!(pac::UART1, 0);
instance!(pac::UART2, 1);
instance!(pac::UART3, 2);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Pins(PinError),
    InvalidBaud,
    Overrun,
    /// The async software RX ring filled; newest bytes were discarded.
    BufferOverflow,
    Parity,
    Framing,
    Break,
}
impl serial::Error for Error {
    fn kind(&self) -> serial::ErrorKind {
        match self {
            Self::Overrun | Self::BufferOverflow => serial::ErrorKind::Overrun,
            Self::Parity => serial::ErrorKind::Parity,
            Self::Framing | Self::Break => serial::ErrorKind::FrameFormat,
            _ => serial::ErrorKind::Other,
        }
    }
}
pub struct Uart<'a, 'c, P: Instance, M: Mode = Blocking, D = ()> {
    _mode: core::marker::PhantomData<M>,
    _delay: D,
    regs: P,
    _routes: [Route<'a, 'c>; 2],
    actual: u32,
    source: u32,
    clocks: &'c Clocks,
}
impl<'a, 'c, P: Instance> Uart<'a, 'c, P> {
    /// TX/RX are physical pad numbers; no hardware flow control or IRQ installed.
    pub fn new(
        regs: P,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        tx: u8,
        rx: u8,
        baud: u32,
    ) -> Result<Self, Error> {
        let source = clocks.enable_uart(P::INDEX).0;
        let (divisor, actual) = divisor(source, baud).ok_or(Error::InvalidBaud)?;
        let a = io.route(tx, 65 + 2 * P::INDEX).map_err(Error::Pins)?;
        let b = io.route_input(rx, 64 + 2 * P::INDEX).map_err(Error::Pins)?;
        // SAFETY: owns a hardware-reset UART and routed pads. DLAB exposes
        // divisor aliases, fractional bits 0..3.
        unsafe {
            regs.lcr.write(|w| w.bits(0x80));
            regs.dlh_ier.write(|w| w.bits((divisor >> 12) & 255));
            regs.rbr_dll_thr.write(|w| w.bits((divisor >> 4) & 255));
            regs.dlf.write(|w| w.bits(divisor & 15));
            regs.lcr.write(|w| w.bits(3));
            regs.dlh_ier.write(|w| w.bits(0));
            regs.mcr.write(|w| w.bits(0));
            regs.fcr_iir.write(|w| w.bits(7));
        }
        Ok(Self {
            _mode: core::marker::PhantomData,
            _delay: (),
            regs,
            _routes: [a, b],
            actual,
            source,
            clocks,
        })
    }
}
impl<P: Instance, M: Mode, D> Uart<'_, '_, P, M, D> {
    pub fn baud(&self) -> u32 {
        self.actual
    }
    /// Validate a new rate without modifying the peripheral; return actual baud.
    pub fn validate_baud(&self, baud: u32) -> Result<u32, Error> {
        divisor(self.source, baud)
            .map(|(_, actual)| actual)
            .ok_or(Error::InvalidBaud)
    }
}
impl<P: Instance> Uart<'_, '_, P> {
    /// Internal TX-to-RX loopback for controller diagnostics, no jumper needed.
    /// Enable only while the peer is quiescent.
    pub fn set_loopback(&mut self, enabled: bool) {
        self.regs.mcr.modify(|r, w| unsafe {
            w.bits(if enabled {
                r.bits() | 16
            } else {
                r.bits() & !16
            })
        });
    }
    /// Reinitialize this UART at a new baud after the final stop bit leaves.
    /// Returns WouldBlock until TX is idle. The peer must be quiescent: this
    /// resets RX/TX FIFOs, selects 8N1/no flow control and masks UART interrupts.
    /// An interrupt-buffered adapter must restore its own interrupt mask after
    /// success. Pin routes are retained; no other UART or clock preset changes.
    pub fn set_baud(&mut self, baud: u32) -> nb::Result<u32, Error> {
        let (d, actual) = divisor(self.source, baud).ok_or(nb::Error::Other(Error::InvalidBaud))?;
        crate::interrupt::free(|| {
            let status = self.regs.lsr.read().bits();
            if let Some(e) = line_error(status) {
                return Err(nb::Error::Other(e));
            }
            if status & (1 << 6) == 0 {
                return Err(nb::Error::WouldBlock);
            }
            // Reprogram only after resetting the owned UART. Live divisor
            // reprogramming stalled the tested handoff; the same reset/config
            // sequence used by new() gives a clean DLAB/fractional boundary.
            self.source = self.clocks.enable_uart(P::INDEX).0;
            unsafe {
                self.regs.lcr.write(|w| w.bits(0x80));
                self.regs.dlh_ier.write(|w| w.bits((d >> 12) & 255));
                self.regs.rbr_dll_thr.write(|w| w.bits((d >> 4) & 255));
                self.regs.dlf.write(|w| w.bits(d & 15));
                self.regs.lcr.write(|w| w.bits(3));
                self.regs.dlh_ier.write(|w| w.bits(0));
                self.regs.mcr.write(|w| w.bits(0));
                self.regs.fcr_iir.write(|w| w.bits(7));
            }
            #[cfg(target_arch = "riscv64")]
            unsafe {
                core::arch::asm!("fence iorw, iorw", options(nostack));
            }
            self.actual = actual;
            Ok(actual)
        })
    }
    pub(crate) fn milliseconds(&self) -> u64 {
        crate::delay::cycle_count() / (u64::from(self.clocks.cpu().0) / 1000)
    }
}
fn divisor(source: u32, baud: u32) -> Option<(u32, u32)> {
    if source == 0 || baud == 0 {
        return None;
    }
    let d = (u64::from(source) + u64::from(baud) / 2) / u64::from(baud);
    if !(16..=0xfffff).contains(&d) {
        return None;
    }
    let actual = source / d as u32;
    if u64::from(actual.abs_diff(baud)) * 100 > u64::from(baud) * 2 {
        return None;
    }
    Some((d as u32, actual))
}
pub(crate) fn line_error(lsr: u32) -> Option<Error> {
    if lsr & 2 != 0 {
        Some(Error::Overrun)
    } else if lsr & 4 != 0 {
        Some(Error::Parity)
    } else if lsr & 8 != 0 {
        Some(Error::Framing)
    } else if lsr & 16 != 0 {
        Some(Error::Break)
    } else {
        None
    }
}
impl<P: Instance> ErrorType for Uart<'_, '_, P> {
    type Error = Error;
}
impl<P: Instance> Read<u8> for Uart<'_, '_, P> {
    fn read(&mut self) -> nb::Result<u8, Error> {
        let lsr = self.regs.lsr.read().bits();
        if let Some(e) = line_error(lsr) {
            return Err(nb::Error::Other(e));
        }
        if lsr & 1 == 0 {
            return Err(nb::Error::WouldBlock);
        }
        Ok(self.regs.rbr_dll_thr.read().bits() as u8)
    }
}
impl<P: Instance> Write<u8> for Uart<'_, '_, P> {
    fn write(&mut self, b: u8) -> nb::Result<(), Error> {
        // PTIME is disabled: standard LSR.THRE means TX FIFO empty.
        // K210 returns zero for USR on this UART; use the implemented LSR.
        let lsr = self.regs.lsr.read().bits();
        if let Some(e) = line_error(lsr) {
            return Err(nb::Error::Other(e));
        }
        if lsr & (1 << 5) == 0 {
            return Err(nb::Error::WouldBlock);
        }
        unsafe {
            self.regs.rbr_dll_thr.write(|w| w.bits(u32::from(b)));
        }
        Ok(())
    }
    fn flush(&mut self) -> nb::Result<(), Error> {
        let lsr = self.regs.lsr.read().bits();
        if let Some(e) = line_error(lsr) {
            return Err(nb::Error::Other(e));
        }
        if lsr & (1 << 6) == 0 {
            Err(nb::Error::WouldBlock)
        } else {
            Ok(())
        }
    }
}
impl<P: Instance, M: Mode, D> Drop for Uart<'_, '_, P, M, D> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown::<P>();
        }
        // SAFETY: exclusive UART; mask interrupts and discard queued FIFO data.
        unsafe {
            self.regs.dlh_ier.write(|w| w.bits(0));
            self.regs.srr.write(|w| w.bits(7));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_divisor_and_baud_limits() {
        assert_eq!(divisor(195_000_000, 115200), Some((1693, 115180)));
        for baud in [115200, 460800, 921600] {
            let (d, actual) = divisor(195_000_000, baud).unwrap();
            assert_eq!(actual, 195_000_000 / d);
            assert!(u64::from(actual.abs_diff(baud)) * 100 <= u64::from(baud) * 2);
        }
        assert!(divisor(195_000_000, 1).is_none());
        assert!(divisor(100, 20).is_none());
        assert!(divisor(0, 115200).is_none());
        assert_eq!(line_error(0x62), Some(Error::Overrun));
        assert_eq!(line_error(0x64), Some(Error::Parity));
        assert_eq!(line_error(0x68), Some(Error::Framing));
        assert_eq!(line_error(0x70), Some(Error::Break));
        assert_eq!(line_error(0x61), None);
    }
}

#[cfg(feature = "async")]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{stats, InterruptHandler, Rx, Stats, Tx, RX_CAPACITY, TX_CAPACITY};
