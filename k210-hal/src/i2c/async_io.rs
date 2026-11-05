//! IRQ-driven FIFO engine. Only retained command/RX arrays are accessed by ISR.
use super::*;
use crate::{interrupt::Binding, mode::Async};
use core::{
    cell::RefCell,
    future::{poll_fn, Future},
    marker::PhantomData,
    mem::ManuallyDrop,
    pin::pin,
    task::{Poll, Waker},
};
use critical_section::Mutex;
use embedded_hal_async::delay::DelayNs;
/// Maximum total command bytes (write bytes plus requested read bytes).
pub const CAPACITY: usize = 512;
const ERRORS: u32 = 0x0b | (1 << 6);
const STOP: u32 = 1 << 9;
const TX: u32 = 1 << 4;
const RX: u32 = 1 << 2;
struct State {
    owner: bool,
    running: bool,
    result: Option<Result<(), Error>>,
    waker: Option<Waker>,
    commands: [u16; CAPACITY],
    rx: [u8; CAPACITY],
    total: usize,
    sent: usize,
    reads: usize,
    received: usize,
    expected: usize,
    interrupts: u32,
}
impl State {
    const fn new() -> Self {
        Self {
            owner: false,
            running: false,
            result: None,
            waker: None,
            commands: [0; CAPACITY],
            rx: [0; CAPACITY],
            total: 0,
            sent: 0,
            reads: 0,
            received: 0,
            expected: 0,
            interrupts: 0,
        }
    }
}
static STATE: Mutex<[RefCell<State>; 3]> = Mutex::new([const { RefCell::new(State::new()) }; 3]);
fn regs<P: Instance>() -> &'static pac::i2c0::RegisterBlock {
    unsafe {
        &*match P::INDEX {
            0 => pac::I2C0::ptr(),
            1 => pac::I2C1::ptr(),
            _ => pac::I2C2::ptr(),
        }
    }
}
fn finish<P: Instance>(s: &mut State, result: Result<(), Error>) {
    unsafe {
        regs::<P>().intr_mask.write(|w| w.bits(0));
    }
    s.running = false;
    s.result = Some(result);
    crate::dma::fence();
}
fn service<P: Instance>(s: &mut State) {
    let r = regs::<P>();
    if !s.running {
        unsafe {
            r.intr_mask.write(|w| w.bits(0));
        }
        return;
    }
    let abort = r.tx_abrt_source.read().bits();
    if abort != 0 {
        finish::<P>(s, Err(abort_error(abort)));
        return;
    }
    let raw = r.raw_intr_stat.read().bits();
    if raw & 0x0b != 0 {
        finish::<P>(s, Err(Error::Overrun));
        return;
    }
    while r.rxflr.read().bits() != 0 {
        if s.received >= s.reads || s.received >= s.expected {
            finish::<P>(s, Err(Error::Overrun));
            return;
        }
        s.rx[s.received] = r.data_cmd.read().bits() as u8;
        s.received += 1;
    }
    if raw & STOP != 0 && s.sent < s.total {
        finish::<P>(s, Err(Error::PrematureStop));
        return;
    }
    // Refill before returning to the executor. K210 stops on FIFO starvation.
    while s.sent < s.total && r.txflr.read().bits() < 8 {
        let cmd = s.commands[s.sent];
        if cmd & 256 != 0 && s.reads - s.received >= 8 {
            break;
        }
        if r.raw_intr_stat.read().bits() & STOP != 0 && s.sent != 0 {
            finish::<P>(s, Err(Error::PrematureStop));
            return;
        }
        unsafe {
            r.data_cmd.write(|w| w.bits(u32::from(cmd)));
        }
        s.sent += 1;
        if cmd & 256 != 0 {
            s.reads += 1;
        }
    }
    if r.raw_intr_stat.read().bits() & STOP != 0
        && s.sent == s.total
        && s.received == s.expected
        && r.status.read().bits() & 5 == 4
    {
        finish::<P>(s, Ok(()));
        return;
    }
    let mask = ERRORS
        | STOP
        | RX
        | if s.sent < s.total && s.reads - s.received < 8 {
            TX
        } else {
            0
        };
    unsafe {
        r.intr_mask.write(|w| w.bits(mask));
    }
    crate::dma::fence();
}
/// Typed binding for I2C P's PLIC source (8 + instance index).
pub struct InterruptHandler<P: Instance>(PhantomData<P>);
impl<P: Instance> InterruptHandler<P> {
    pub const INTERRUPT_ID: u8 = 8 + P::INDEX;
    pub fn on_interrupt() {
        let wake = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            s.interrupts = s.interrupts.wrapping_add(1);
            service::<P>(&mut s);
            if s.result.is_some() {
                s.waker.take()
            } else {
                None
            }
        });
        if let Some(w) = wake {
            w.wake();
        }
    }
}
pub fn interrupt_count<P: Instance>() -> u32 {
    critical_section::with(|cs| STATE.borrow(cs)[P::INDEX as usize].borrow().interrupts)
}
fn cancel<P: Instance>() {
    critical_section::with(|cs| {
        let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
        unsafe {
            regs::<P>().intr_mask.write(|w| w.bits(0));
            regs::<P>().enable.write(|w| w.bits(0));
        }
        s.running = false;
        s.waker = None;
        s.result = None;
        crate::dma::fence();
    });
}
pub(super) fn shutdown<P: Instance>() {
    cancel::<P>();
    critical_section::with(|cs| STATE.borrow(cs)[P::INDEX as usize].borrow_mut().owner = false);
}
struct Guard<P: Instance>(PhantomData<P>);
impl<P: Instance> Drop for Guard<P> {
    fn drop(&mut self) {
        cancel::<P>();
    }
}
impl<'a, 'c, P: Instance> I2c<'a, 'c, P> {
    pub fn into_async<D: DelayNs>(
        self,
        delay: D,
        _irq: impl Binding<InterruptHandler<P>>,
    ) -> I2c<'a, 'c, P, Async, D> {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            assert!(!s.owner);
            *s = State::new();
            s.owner = true;
        });
        let this = ManuallyDrop::new(self);
        // Move exclusive ownership without executing Blocking's destructor.
        unsafe {
            I2c {
                regs: core::ptr::read(&this.regs),
                _routes: core::ptr::read(&this._routes),
                clocks: this.clocks,
                actual: this.actual,
                timeout_us: this.timeout_us,
                start: this.start,
                faulted: this.faulted,
                _mode: PhantomData,
                _delay: delay,
            }
        }
    }
}
impl<P: Instance, D: DelayNs> I2c<'_, '_, P, Async, D> {
    /// Complete peripheral disable after cancellation/failure, discard FIFO/IRQ
    /// state, and allow reuse. The target may need its own protocol recovery.
    /// This cleanup polls disable acknowledgement with interrupts enabled for
    /// at most 100 ms, independent of the configured transaction timeout.
    pub fn recover(&mut self) -> Result<(), Error> {
        self.faulted = true;
        cancel::<P>();
        self.start = crate::delay::cycle_count();
        while self.regs.enable_status.read().bits() & 1 != 0 {
            if crate::delay::cycle_count().wrapping_sub(self.start)
                >= u64::from(self.clocks.cpu().0) / 10
            {
                return Err(Error::Timeout);
            }
        }
        self.regs.clr_intr.read();
        self.faulted = false;
        Ok(())
    }
    async fn perform_async(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        if address > 127 {
            return Err(Error::InvalidAddress);
        }
        let mut total = 0usize;
        let mut expected = 0usize;
        for op in ops.iter() {
            let n = match op {
                Operation::Read(b) => {
                    expected = expected.checked_add(b.len()).ok_or(Error::TooLong)?;
                    b.len()
                }
                Operation::Write(b) => b.len(),
            };
            total = total
                .checked_add(n)
                .filter(|&n| n <= CAPACITY)
                .ok_or(Error::TooLong)?;
        }
        if total == 0 {
            return Ok(());
        }
        self.recover()?;
        // Stored poison survives dropping or forgetting the operation future.
        self.faulted = true;
        let guard = Guard::<P>(PhantomData);
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            s.total = total;
            s.expected = expected;
            s.sent = 0;
            s.reads = 0;
            s.received = 0;
            s.result = None;
            s.waker = None;
            let mut cursor = Cursor::default();
            for n in 0..total {
                s.commands[n] = next_command(ops, &mut cursor).unwrap() as u16;
            }
            self.regs.clr_intr.read();
            unsafe {
                self.regs.tar.write(|w| w.bits(u32::from(address)));
                self.regs.tx_tl.write(|w| w.bits(4));
                self.regs.rx_tl.write(|w| w.bits(0));
                self.regs.enable.write(|w| w.bits(1));
            }
            s.running = true;
            service::<P>(&mut s);
        });
        let timeout = self.timeout_us;
        let mut deadline = pin!(self._delay.delay_us(timeout));
        let result = poll_fn(|cx| {
            let result = critical_section::with(|cs| {
                let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
                if let Some(r) = s.result {
                    Some(r)
                } else {
                    if s.waker.as_ref().map_or(true, |w| !w.will_wake(cx.waker())) {
                        s.waker = Some(cx.waker().clone());
                    }
                    None
                }
            });
            if let Some(r) = result {
                return Poll::Ready(r);
            }
            if deadline.as_mut().poll(cx).is_ready() {
                Poll::Ready(Err(Error::Timeout))
            } else {
                Poll::Pending
            }
        })
        .await;
        if result.is_ok() {
            critical_section::with(|cs| {
                let s = STATE.borrow(cs)[P::INDEX as usize].borrow();
                let mut cursor = Cursor::default();
                for &v in &s.rx[..expected] {
                    store_read(ops, &mut cursor, v);
                }
            });
        }
        drop(guard);
        // Completion IRQ may precede the final hardware disable acknowledgement.
        // Reuse always passes through recover() before enabling the controller.
        if result.is_ok() {
            self.faulted = false;
        }
        result
    }
}
impl<P: Instance, D: DelayNs> embedded_hal_async::i2c::I2c for I2c<'_, '_, P, Async, D> {
    async fn transaction(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), Error> {
        self.perform_async(address, ops).await
    }
}
