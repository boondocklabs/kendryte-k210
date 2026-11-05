//! UARTHS with blocking (default) and optional interrupt-driven async modes.
//! `Serial<Blocking>` retains embedded-hal-nb and core::fmt support (8N1).
use crate::{
    clock::Clocks,
    io::{route_bits, Io, PinError, Pull},
    mode::{Blocking, Mode},
    pac,
};
use core::{convert::Infallible, fmt, marker::PhantomData};
use embedded_hal_nb::serial::{ErrorType, Read, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SerialError {
    Pins(PinError),
    InvalidBaud,
}

/// UARTHS owner with an explicit operating mode. Owns both pads until dropped.
///
/// The default `Blocking` mode supports embedded-hal-nb and formatted writes.
/// With the `async` feature, consuming `into_async` selects `Async` mode and
/// implements embedded-io-async. Its generic delay provider `D` is used only
/// for final transmit drain; no executor or global time driver is installed.
/// Hardware TX/RX FIFO errors are not exposed by this peripheral.
pub struct Serial<'a, 'c, M: Mode = Blocking, D = ()> {
    uart: pac::UARTHS,
    io: &'a Io<'c>,
    tx: u8,
    rx: u8,
    actual_baud: u32,
    drain: Drain,
    _mode: PhantomData<M>,
    #[cfg_attr(not(feature = "async"), allow(dead_code))]
    delay: D,
}

impl<'a, 'c> Serial<'a, 'c> {
    /// Configure UARTHS. TX and RX are physical FPIOA pad numbers.
    /// On failure the peripheral is returned for retry.
    pub fn new<const TX: u8, const RX: u8>(
        uart: pac::UARTHS,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        baud: u32,
    ) -> Result<Self, (SerialError, pac::UARTHS)> {
        let divisor = match baud_divisor(clocks.cpu().0, baud) {
            Some(divisor) => divisor,
            None => return Err((SerialError::InvalidBaud, uart)),
        };
        if let Err(e) = io.claim_pad(TX) {
            return Err((SerialError::Pins(e), uart));
        }
        if let Err(e) = io.claim_pad(RX) {
            io.release_pad(TX);
            return Err((SerialError::Pins(e), uart));
        }
        {
            let regs = io.regs.borrow_mut();
            // SAFETY: validated and exclusively claimed pad indices, documented masks.
            unsafe {
                uart.ie.write(|w| w.bits(0));
                uart.txctrl.write(|w| w.bits(0));
                uart.rxctrl.write(|w| w.bits(0));
                uart.div.write(|w| w.bits(u32::from(divisor)));
                regs.fpioa.io[TX as usize]
                    .write(|w| w.bits(route_bits(19, false, true, Pull::Floating)));
                regs.fpioa.io[RX as usize]
                    .write(|w| w.bits(route_bits(18, true, false, Pull::Floating)));
                uart.txctrl.write(|w| w.bits(1 | (1 << 16)));
                uart.rxctrl.write(|w| w.bits(1));
            }
        }
        Ok(Self {
            _mode: PhantomData,
            delay: (),
            uart,
            io,
            tx: TX,
            rx: RX,
            actual_baud: clocks.cpu().0 / (u32::from(divisor) + 1),
            drain: Drain {
                since: None,
                ticks: 11 * (u64::from(divisor) + 1),
            },
        })
    }
    /// Wait for each byte to enter the transmit FIFO. This does not wait for
    /// the last stop bit to leave the wire.
    pub fn write_all(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let _ = nb::block!(self.write(byte));
        }
    }
}

impl<M: Mode, D> Serial<'_, '_, M, D> {
    /// Actual baud rate selected by the hardware divisor.
    pub fn baud(&self) -> u32 {
        self.actual_baud
    }
}

impl ErrorType for Serial<'_, '_> {
    type Error = Infallible;
}
impl Read<u8> for Serial<'_, '_> {
    fn read(&mut self) -> nb::Result<u8, Infallible> {
        // Read exactly once: a read pops a byte from the FIFO.
        let data = self.uart.rxdata.read().bits();
        if data & (1 << 31) != 0 {
            Err(nb::Error::WouldBlock)
        } else {
            Ok(data as u8)
        }
    }
}
impl Write<u8> for Serial<'_, '_> {
    fn write(&mut self, byte: u8) -> nb::Result<(), Infallible> {
        if self.uart.txdata.read().bits() & (1 << 31) != 0 {
            return Err(nb::Error::WouldBlock);
        }
        self.drain.since = None;
        // SAFETY: low eight bits are the TX data field.
        self.uart
            .txdata
            .write(|w| unsafe { w.bits(u32::from(byte)) });
        Ok(())
    }
    fn flush(&mut self) -> nb::Result<(), Infallible> {
        // TXWM with watermark=1 reports FIFO empty. Wait a further full
        // frame plus a bit of margin for the shift register to finish.
        let empty = self.uart.ip.read().bits() & 1 != 0;
        if !empty {
            self.drain.since = None;
            return Err(nb::Error::WouldBlock);
        }
        if self.drain.poll(crate::delay::cycle_count()) {
            Ok(())
        } else {
            Err(nb::Error::WouldBlock)
        }
    }
}
impl fmt::Write for Serial<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_all(s.as_bytes());
        Ok(())
    }
}
impl<M: Mode, D> Drop for Serial<'_, '_, M, D> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown();
        }
        // SAFETY: this driver exclusively owns the peripheral.
        unsafe {
            self.uart.txctrl.write(|w| w.bits(0));
            self.uart.rxctrl.write(|w| w.bits(0));
        }
        self.io.release_pad(self.tx);
        self.io.release_pad(self.rx);
    }
}
struct Drain {
    since: Option<u64>,
    ticks: u64,
}
impl Drain {
    fn poll(&mut self, now: u64) -> bool {
        let start = *self.since.get_or_insert(now);
        now.wrapping_sub(start) >= self.ticks
    }
}

fn baud_divisor(clock: u32, baud: u32) -> Option<u16> {
    if baud == 0 || baud > clock {
        return None;
    }
    let period = (u64::from(clock) + u64::from(baud) / 2) / u64::from(baud);
    u16::try_from(period.checked_sub(1)?).ok()
}

#[cfg(feature = "async")]
#[path = "serial/async_io.rs"]
mod async_io;
#[cfg(feature = "async")]
#[path = "serial/buffer.rs"]
pub(crate) mod buffer;
#[cfg(feature = "async")]
pub use async_io::{stats, Error, InterruptHandler, Rx, Stats, Tx, INTERRUPT_ID, RX_CAPACITY};

#[cfg(feature = "async")]
impl<'a, 'c> Serial<'a, 'c> {
    /// Transfer this UART and its pad claims into interrupt-driven async mode.
    ///
    /// `binding` proves the application routes PLIC source 33 to
    /// [`InterruptHandler::on_interrupt`]. Configure the PLIC and machine
    /// external interrupt class before awaiting I/O. Existing RX is retained.
    /// `delay` supplies an executor-independent async delay for final TX drain;
    /// its clock and the UART clock must remain stable.
    ///
    /// The blocking owner is consumed; its Drop must not release the pads.
    /// The returned UART implements embedded-io-async, not embedded-hal-nb.
    /// ```compile_fail
    /// use kendryte_k210::{serial::Serial, mode::Async};
    /// fn blocking<T: embedded_hal_nb::serial::Read<u8>>() {}
    /// blocking::<Serial<'static, 'static, Async>>();
    /// ```
    /// ```compile_fail
    /// use kendryte_k210::serial::Serial;
    /// fn asynchronous<T: embedded_io_async::Read>() {}
    /// asynchronous::<Serial<'static, 'static>>();
    /// ```
    /// A binding token is required; passing an unrelated value cannot enable
    /// the interrupt-driven driver.
    /// ```compile_fail
    /// use kendryte_k210::serial::Serial;
    /// fn invalid<'a, 'c>(serial: Serial<'a, 'c>, delay: impl embedded_hal_async::delay::DelayNs) {
    ///     let _ = serial.into_async((), delay);
    /// }
    /// ```
    pub fn into_async<D: embedded_hal_async::delay::DelayNs>(
        self,
        _binding: impl crate::interrupt::Binding<InterruptHandler>,
        delay: D,
    ) -> Serial<'a, 'c, crate::mode::Async, D> {
        async_io::activate();
        let owner = core::mem::ManuallyDrop::new(self);
        Serial {
            // SAFETY: consuming conversion transfers the sole peripheral token;
            // ManuallyDrop suppresses the old owner's hardware/pad teardown.
            uart: unsafe { core::ptr::read(&owner.uart) },
            io: owner.io,
            tx: owner.tx,
            rx: owner.rx,
            actual_baud: owner.actual_baud,
            drain: Drain {
                since: None,
                ticks: owner.drain.ticks,
            },
            _mode: PhantomData,
            delay,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flush_waits_for_shift_register_across_counter_wrap() {
        let mut drain = Drain {
            since: None,
            ticks: 20,
        };
        assert!(!drain.poll(u64::MAX - 10));
        assert!(!drain.poll(8));
        assert!(drain.poll(9));
        drain.since = None; // a subsequent write restarts draining
        assert!(!drain.poll(100));
    }
    #[test]
    fn divisor_rounding_and_boundaries() {
        assert_eq!(baud_divisor(26_000_000, 115_200), Some(225));
        assert_eq!(baud_divisor(400_000_000, 115_200), Some(3471));
        assert_eq!(baud_divisor(65_536, 1), Some(65_535));
        assert_eq!(baud_divisor(65_537, 1), None);
        assert_eq!(baud_divisor(100, 100), Some(0));
        assert_eq!(baud_divisor(100, 101), None);
        assert_eq!(baud_divisor(100, 0), None);
    }
}
