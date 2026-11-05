//! I2C0/1/2 seven-bit masters, including repeated-start transactions.
//!
//! K210's nine-bit DATA_CMD variant issues STOP when its TX FIFO drains.
//! Blocking transactions mask local interrupts while pumping both FIFOs. With
//! the async feature, FIFO service runs in the ISR and wakes the caller on
//! completion/error. Target/slave mode is not implemented.
use crate::{
    clock::{ClockError, Clocks},
    io::{Io, PinError, Route},
    mode::{Blocking, Mode},
    pac,
};
use core::ops::Deref;
use embedded_hal::i2c::{self, NoAcknowledgeSource, Operation};
mod sealed {
    pub trait Sealed {}
}
pub trait Instance: sealed::Sealed + Deref<Target = pac::i2c0::RegisterBlock> {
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
instance!(pac::I2C0, 0);
instance!(pac::I2C1, 1);
instance!(pac::I2C2, 2);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Pins(PinError),
    Clock(ClockError),
    InvalidFrequency,
    InvalidAddress,
    InvalidTimeout,
    TooLong,
    Timeout,
    AddressNack,
    DataNack,
    ArbitrationLost,
    Abort(u32),
    Overrun,
    PrematureStop,
    Faulted,
}
impl i2c::Error for Error {
    fn kind(&self) -> i2c::ErrorKind {
        match self {
            Self::AddressNack => i2c::ErrorKind::NoAcknowledge(NoAcknowledgeSource::Address),
            Self::DataNack => i2c::ErrorKind::NoAcknowledge(NoAcknowledgeSource::Data),
            Self::ArbitrationLost => i2c::ErrorKind::ArbitrationLoss,
            Self::Overrun => i2c::ErrorKind::Overrun,
            Self::PrematureStop => i2c::ErrorKind::Bus,
            _ => i2c::ErrorKind::Other,
        }
    }
}
pub struct I2c<'a, 'c, P: Instance, M: Mode = Blocking, D = ()> {
    _mode: core::marker::PhantomData<M>,
    _delay: D,
    regs: P,
    _routes: [Route<'a, 'c>; 2],
    clocks: &'c Clocks,
    actual: u32,
    timeout_us: u32,
    start: u64,
    faulted: bool,
}
impl<'a, 'c, P: Instance> I2c<'a, 'c, P> {
    /// Route SCL/SDA physical pads with open-drain enables and weak pull-ups.
    /// External pull-ups appropriate to the device voltage are recommended.
    /// `frequency` is a maximum, up to 400 kHz. Address-only probes are not
    /// supported; empty operations are ignored without bus activity.
    pub fn new(
        regs: P,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        scl: u8,
        sda: u8,
        frequency: u32,
    ) -> Result<Self, Error> {
        let source = clocks.enable_i2c(P::INDEX).map_err(Error::Clock)?;
        let (high, low, actual) = timing(source, frequency).ok_or(Error::InvalidFrequency)?;
        let a = io.route_i2c(scl, 126 + P::INDEX * 2).map_err(Error::Pins)?;
        let b = io.route_i2c(sda, 127 + P::INDEX * 2).map_err(Error::Pins)?;
        unsafe {
            regs.enable.write(|w| w.bits(0));
            regs.intr_mask.write(|w| w.bits(0));
            regs.dma_cr.write(|w| w.bits(0));
        }
        // Source is not borrowed outside the owner, including timeout cleanup.
        let mut bus = Self {
            _mode: core::marker::PhantomData,
            _delay: (),
            regs,
            _routes: [a, b],
            clocks,
            actual,
            timeout_us: 100_000,
            start: crate::delay::cycle_count(),
            faulted: false,
        };
        while bus.regs.enable_status.read().bits() & 1 != 0 {
            bus.check_deadline()?;
        }
        unsafe {
            bus.regs.con.write(|w| w.bits(0x63)); // master, SS counters, restart, no slave
            bus.regs.ss_scl_hcnt.write(|w| w.bits(u32::from(high)));
            bus.regs.ss_scl_lcnt.write(|w| w.bits(u32::from(low)));
            bus.regs.rx_tl.write(|w| w.bits(0));
            bus.regs.tx_tl.write(|w| w.bits(0));
        }
        bus.regs.clr_intr.read();
        Ok(bus)
    }
}
impl<P: Instance, M: Mode, D> I2c<'_, '_, P, M, D> {
    /// Whether cancellation/failure requires recovery before another transaction.
    pub fn is_faulted(&self) -> bool {
        self.faulted
    }
    pub fn frequency(&self) -> u32 {
        self.actual
    }
    pub fn set_timeout_us(&mut self, us: u32) -> Result<(), Error> {
        if us == 0 {
            return Err(Error::InvalidTimeout);
        }
        self.timeout_us = us;
        Ok(())
    }
    fn check_deadline(&mut self) -> Result<(), Error> {
        if crate::delay::cycle_count().wrapping_sub(self.start)
            >= u64::from(self.clocks.cpu().0) * u64::from(self.timeout_us) / 1_000_000
        {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }
}
impl<P: Instance> I2c<'_, '_, P> {
    fn perform(&mut self, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        if address > 0x7f {
            return Err(Error::InvalidAddress);
        }
        let total = operations.iter().try_fold(0usize, |n, op| {
            n.checked_add(match op {
                Operation::Read(b) => b.len(),
                Operation::Write(b) => b.len(),
            })
            .ok_or(Error::TooLong)
        })?;
        if total == 0 {
            return Ok(());
        }
        self.start = crate::delay::cycle_count();
        unsafe {
            self.regs.enable.write(|w| w.bits(0));
        }
        while self.regs.enable_status.read().bits() & 1 != 0 {
            if let Err(e) = self.check_deadline() {
                self.faulted = true;
                return Err(e);
            }
        }
        self.regs.clr_intr.read();
        unsafe {
            self.regs.tar.write(|w| w.bits(u32::from(address)));
            self.regs.enable.write(|w| w.bits(1));
        }
        let result = pump(self, operations, total);
        // Give disable acknowledgement its own bounded cleanup interval, even
        // if the transfer itself exhausted its timeout.
        self.start = crate::delay::cycle_count();
        unsafe {
            self.regs.enable.write(|w| w.bits(0));
        }
        // A bounded disable acknowledgement before permitting another transfer.
        let stopped = (|| {
            while self.regs.enable_status.read().bits() & 1 != 0 {
                self.check_deadline()?;
            }
            Ok(())
        })();
        if stopped.is_err() {
            self.faulted = true;
        }
        self.regs.clr_intr.read();
        result.and(stopped)
    }
}
impl<P: Instance, M: Mode, D> Drop for I2c<'_, '_, P, M, D> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown::<P>();
        }
        unsafe {
            self.regs.intr_mask.write(|w| w.bits(0));
            self.regs.dma_cr.write(|w| w.bits(0));
            self.regs.enable.write(|w| w.bits(0));
        }
    }
}
impl<P: Instance, M: Mode, D> i2c::ErrorType for I2c<'_, '_, P, M, D> {
    type Error = Error;
}
impl<P: Instance> i2c::I2c for I2c<'_, '_, P> {
    fn transaction(&mut self, address: u8, operations: &mut [Operation<'_>]) -> Result<(), Error> {
        crate::interrupt::free(|| self.perform(address, operations))
    }
}
trait Controller {
    fn check(&mut self) -> Result<(), Error>;
    fn tx_len(&mut self) -> usize;
    fn rx_len(&mut self) -> usize;
    fn push(&mut self, cmd: u32);
    fn pop(&mut self) -> u8;
    fn stopped(&mut self) -> bool;
    fn idle(&mut self) -> bool;
}
impl<P: Instance> Controller for I2c<'_, '_, P> {
    fn check(&mut self) -> Result<(), Error> {
        let abort = self.regs.tx_abrt_source.read().bits();
        if abort != 0 {
            return Err(abort_error(abort));
        }
        let raw = self.regs.raw_intr_stat.read().bits();
        if raw & 0x0b != 0 {
            return Err(Error::Overrun);
        }
        self.check_deadline()
    }
    fn tx_len(&mut self) -> usize {
        self.regs.txflr.read().bits() as usize
    }
    fn rx_len(&mut self) -> usize {
        self.regs.rxflr.read().bits() as usize
    }
    fn push(&mut self, cmd: u32) {
        unsafe {
            self.regs.data_cmd.write(|w| w.bits(cmd));
        }
    }
    fn pop(&mut self) -> u8 {
        self.regs.data_cmd.read().bits() as u8
    }
    fn stopped(&mut self) -> bool {
        self.regs.raw_intr_stat.read().bits() & (1 << 9) != 0
    }
    fn idle(&mut self) -> bool {
        self.regs.status.read().bits() & 5 == 4
    }
}
#[derive(Default)]
struct Cursor {
    op: usize,
    byte: usize,
}
fn next_command(ops: &[Operation<'_>], cursor: &mut Cursor) -> Option<u32> {
    while let Some(op) = ops.get(cursor.op) {
        let len = match op {
            Operation::Read(b) => b.len(),
            Operation::Write(b) => b.len(),
        };
        if cursor.byte < len {
            let v = match op {
                Operation::Read(_) => 256,
                Operation::Write(b) => u32::from(b[cursor.byte]),
            };
            cursor.byte += 1;
            return Some(v);
        }
        cursor.op += 1;
        cursor.byte = 0;
    }
    None
}
fn store_read(ops: &mut [Operation<'_>], cursor: &mut Cursor, value: u8) {
    while let Some(op) = ops.get_mut(cursor.op) {
        if let Operation::Read(b) = op {
            if cursor.byte < b.len() {
                b[cursor.byte] = value;
                cursor.byte += 1;
                return;
            }
        }
        cursor.op += 1;
        cursor.byte = 0;
    }
}
fn pump(io: &mut impl Controller, ops: &mut [Operation<'_>], total: usize) -> Result<(), Error> {
    let mut tx = Cursor::default();
    let mut rx = Cursor::default();
    let mut command = next_command(ops, &mut tx);
    let (mut sent, mut reads, mut received) = (0, 0, 0);
    loop {
        io.check()?;
        while io.rx_len() != 0 {
            if received >= reads {
                return Err(Error::Overrun);
            }
            store_read(ops, &mut rx, io.pop());
            received += 1;
        }
        if sent != 0 && sent < total && io.stopped() {
            return Err(Error::PrematureStop);
        }
        while io.tx_len() < 8 {
            let Some(cmd) = command else {
                break;
            };
            if cmd & 256 != 0 && reads - received >= 8 {
                break;
            }
            io.check()?;
            if sent != 0 && sent < total && io.stopped() {
                return Err(Error::PrematureStop);
            }
            io.push(cmd);
            sent += 1;
            if cmd & 256 != 0 {
                reads += 1;
            }
            command = next_command(ops, &mut tx);
        }
        if sent == total && received == reads && io.idle() {
            return io.check();
        }
    }
}
fn abort_error(bits: u32) -> Error {
    if bits & (1 << 12) != 0 {
        Error::ArbitrationLost
    } else if bits & 7 != 0 {
        Error::AddressNack
    } else if bits & (1 << 3) != 0 {
        Error::DataNack
    } else {
        Error::Abort(bits)
    }
}
fn timing(source: u32, request: u32) -> Option<(u16, u16, u32)> {
    if request == 0 || request > 400_000 || source == 0 {
        return None;
    }
    // DW's high/low counters add 8/1 cycles. Use 45/55 duty to satisfy
    // standard/fast low-period minima, while never exceeding requested SCL.
    let period = u64::from(source).div_ceil(u64::from(request));
    let low = (period * 55).div_ceil(100);
    let high = period.checked_sub(low)?;
    let h = u16::try_from(high.checked_sub(8)?).ok()?;
    let l = u16::try_from(low.checked_sub(1)?).ok()?;
    if h < 8 || l < 8 {
        return None;
    }
    Some((h, l, source / (u32::from(h) + u32::from(l) + 9)))
}
#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::VecDeque, vec::Vec};
    struct Mock {
        tx: VecDeque<u32>,
        rx: VecDeque<u8>,
        sent: Vec<u32>,
        phase: usize,
        ticks_per_byte: usize,
        active: bool,
        stop: bool,
        received: u8,
        restarts: usize,
        last_read: Option<bool>,
        checks: usize,
    }
    impl Mock {
        fn new() -> Self {
            Self {
                tx: VecDeque::new(),
                rx: VecDeque::new(),
                sent: Vec::new(),
                phase: 0,
                ticks_per_byte: 7,
                active: false,
                stop: false,
                received: 0,
                restarts: 0,
                last_read: None,
                checks: 0,
            }
        }
    }
    impl Controller for Mock {
        fn check(&mut self) -> Result<(), Error> {
            self.checks += 1;
            if self.checks > 100000 {
                return Err(Error::Timeout);
            }
            self.phase += 1;
            if self.phase % self.ticks_per_byte == 0 {
                if let Some(cmd) = self.tx.pop_front() {
                    let read = cmd & 256 != 0;
                    if let Some(last) = self.last_read {
                        if last != read {
                            self.restarts += 1;
                        }
                    }
                    self.last_read = Some(read);
                    self.sent.push(cmd);
                    if read {
                        self.rx.push_back(self.received);
                        self.received = self.received.wrapping_add(1);
                    }
                    if self.rx.len() > 8 {
                        return Err(Error::Overrun);
                    }
                    if self.tx.is_empty() {
                        self.stop = true;
                        self.active = false;
                    }
                }
            }
            Ok(())
        }
        fn tx_len(&mut self) -> usize {
            self.tx.len()
        }
        fn rx_len(&mut self) -> usize {
            self.rx.len()
        }
        fn push(&mut self, c: u32) {
            self.tx.push_back(c);
            self.active = true;
        }
        fn pop(&mut self) -> u8 {
            self.rx.pop_front().unwrap()
        }
        fn stopped(&mut self) -> bool {
            self.stop
        }
        fn idle(&mut self) -> bool {
            !self.active && self.tx.is_empty()
        }
    }
    #[test]
    fn fifo_pump_preserves_multi_operation_transaction_and_read_budget() {
        let a = [0x11; 41];
        let b = [0x22; 23];
        let mut r1 = [0; 33];
        let mut r2 = [0; 31];
        let tail = [0x55; 19];
        let mut mock = Mock::new();
        let mut ops = [
            Operation::Write(&a),
            Operation::Write(&[]),
            Operation::Write(&b),
            Operation::Read(&mut r1),
            Operation::Read(&mut r2),
            Operation::Write(&tail),
        ];
        pump(&mut mock, &mut ops, 41 + 23 + 33 + 31 + 19).unwrap();
        assert_eq!(mock.restarts, 2);
        assert_eq!(mock.sent.len(), 147);
        assert!(mock.sent[..41].iter().all(|&x| x == 0x11));
        assert_eq!(r1[32], 32);
        assert_eq!(r2[30], 63);
        assert!(mock.stop);
    }
    #[test]
    fn aborts_and_clock_limits() {
        assert_eq!(abort_error(1), Error::AddressNack);
        assert_eq!(abort_error(8), Error::DataNack);
        assert_eq!(abort_error(1 << 12), Error::ArbitrationLost);
        assert!(timing(97_500_000, 0).is_none());
        assert!(timing(97_500_000, 400_001).is_none());
        for rate in [10_000, 100_000, 400_000] {
            let (_, _, actual) = timing(97_500_000, rate).unwrap();
            assert!(actual <= rate);
            assert!(actual > rate * 99 / 100);
        }
    }

    #[test]
    fn fifo_starvation_and_unexpected_receive_are_reported() {
        let mut mock = Mock::new();
        // Force the simulated wire to outrun the command producer. It must
        // report STOP instead of silently splitting one transaction in two.
        mock.ticks_per_byte = 1;
        let data = [0x55; 20];
        assert_eq!(
            pump(&mut mock, &mut [Operation::Write(&data)], data.len()),
            Err(Error::PrematureStop)
        );
        let mut mock = Mock::new();
        mock.rx.push_back(0xaa);
        assert_eq!(
            pump(&mut mock, &mut [Operation::Write(&data)], data.len()),
            Err(Error::Overrun)
        );
    }
}

#[cfg(feature = "async")]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{interrupt_count, InterruptHandler, CAPACITY};
