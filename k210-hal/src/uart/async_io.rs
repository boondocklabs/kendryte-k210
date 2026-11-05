//! Retained per-controller RX/TX rings. ISRs never borrow user buffers.
use super::*;
use crate::{
    interrupt::Binding,
    mode::Async,
    serial::buffer::{register, Ring},
};
use core::{
    cell::RefCell,
    future::poll_fn,
    marker::PhantomData,
    mem::ManuallyDrop,
    task::{Poll, Waker},
};
use critical_section::Mutex;
use embedded_hal_async::delay::DelayNs;
use embedded_io_async::{Read as AsyncRead, Write as AsyncWrite};
pub const RX_CAPACITY: usize = 1024;
pub const TX_CAPACITY: usize = 512;
/// Wrapping counters for one active UART owner. Reset on mode activation/drop.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub interrupts: u32,
    pub received: u32,
    pub dropped: u32,
    /// Bytes enqueued to the hardware FIFO, not an on-wire delivery count.
    pub transmitted: u32,
    pub line_errors: u32,
}
struct State {
    active: bool,
    rx: Ring<RX_CAPACITY>,
    tx: Ring<TX_CAPACITY>,
    error: Option<Error>,
    reader: Option<Waker>,
    writer: Option<Waker>,
    empty: bool,
    stats: Stats,
}
impl State {
    const fn new() -> Self {
        Self {
            active: false,
            rx: Ring::new(),
            tx: Ring::new(),
            error: None,
            reader: None,
            writer: None,
            empty: false,
            stats: Stats {
                interrupts: 0,
                received: 0,
                dropped: 0,
                transmitted: 0,
                line_errors: 0,
            },
        }
    }
}
static STATE: Mutex<[RefCell<State>; 3]> = Mutex::new([const { RefCell::new(State::new()) }; 3]);
fn regs<P: Instance>() -> &'static pac::uart1::RegisterBlock {
    // SAFETY: the active owner retains P and the handler uses the matching index.
    unsafe {
        &*match P::INDEX {
            0 => pac::UART1::ptr(),
            1 => pac::UART2::ptr(),
            _ => pac::UART3::ptr(),
        }
    }
}
fn ie<P: Instance>(tx: bool) {
    unsafe {
        regs::<P>()
            .dlh_ier
            .write(|w| w.bits(if tx { 7 } else { 5 }));
    }
    crate::dma::fence();
}
fn status<P: Instance>(s: &mut State) -> u32 {
    let lsr = regs::<P>().lsr.read().bits();
    // LSR reads can acknowledge RX errors even on a TX/flush path: retain them.
    if let Some(e) = line_error(lsr) {
        s.error = Some(e);
        s.stats.line_errors = s.stats.line_errors.wrapping_add(1);
    }
    lsr
}
pub(super) fn shutdown<P: Instance>() {
    critical_section::with(|cs| {
        unsafe {
            regs::<P>().dlh_ier.write(|w| w.bits(0));
        }
        crate::dma::fence();
        *STATE.borrow(cs)[P::INDEX as usize].borrow_mut() = State::new();
    });
}
pub fn stats<P: Instance>() -> Stats {
    critical_section::with(|cs| STATE.borrow(cs)[P::INDEX as usize].borrow().stats)
}
/// Bind P's UART PLIC source: UART1=11, UART2=12, UART3=13.
pub struct InterruptHandler<P: Instance>(PhantomData<P>);
impl<P: Instance> InterruptHandler<P> {
    pub const INTERRUPT_ID: u8 = 11 + P::INDEX;
    pub fn on_interrupt() {
        let (reader, writer) = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            if !s.active {
                return (None, None);
            }
            s.stats.interrupts = s.stats.interrupts.wrapping_add(1);
            let cause = regs::<P>().fcr_iir.read().bits() & 15;
            if cause == 7 {
                let _ = regs::<P>().usr.read();
            }
            let mut got = false;
            for _ in 0..256 {
                if status::<P>(&mut s) & 1 == 0 {
                    break;
                }
                let b = regs::<P>().rbr_dll_thr.read().bits() as u8;
                s.stats.received = s.stats.received.wrapping_add(1);
                got = true;
                if !s.rx.push(b) {
                    s.error = Some(Error::BufferOverflow);
                    s.stats.dropped = s.stats.dropped.wrapping_add(1);
                }
            }
            // Admit a single conservative burst on an actual THRE interrupt.
            // Do not infer repeated credits from potentially delayed LSR reads.
            let writer = if cause == 2 {
                let mut sent = 0;
                for _ in 0..8 {
                    let Some(b) = s.tx.pop() else {
                        break;
                    };
                    unsafe {
                        regs::<P>().rbr_dll_thr.write(|w| w.bits(u32::from(b)));
                    }
                    sent += 1;
                }
                s.stats.transmitted = s.stats.transmitted.wrapping_add(sent);
                s.empty = sent == 0;
                ie::<P>(sent != 0);
                s.writer.take()
            } else {
                None
            };
            let reader = if got || s.error.is_some() {
                s.reader.take()
            } else {
                None
            };
            (reader, writer)
        });
        if let Some(w) = reader {
            w.wake();
        }
        if let Some(w) = writer {
            w.wake();
        }
    }
}
impl<'a, 'c, P: Instance> Uart<'a, 'c, P> {
    /// Convert without resetting the FIFO or changing pin routes/baud. The IRQ
    /// dispatcher must be installed before enabling the PLIC source.
    /// A UART2 handler binding cannot authorize UART1 interrupts:
    /// ```compile_fail
    /// use kendryte_k210::{uart::{Uart,InterruptHandler},pac,interrupt::Binding};
    /// fn wrong<D:embedded_hal_async::delay::DelayNs>(
    ///     uart:Uart<'_, '_, pac::UART1>, delay:D,
    ///     irq:impl Binding<InterruptHandler<pac::UART2>>,
    /// ) { let _=uart.into_async(delay,irq); }
    /// ```
    /// Blocking owners do not implement async byte-stream traits:
    /// ```compile_fail
    /// use kendryte_k210::{uart::Uart,pac};
    /// fn async_reader<T:embedded_io_async::Read>() {}
    /// async_reader::<Uart<'static,'static,pac::UART1>>();
    /// ```
    pub fn into_async<D: DelayNs>(
        self,
        delay: D,
        _irq: impl Binding<InterruptHandler<P>>,
    ) -> Uart<'a, 'c, P, Async, D> {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            assert!(!s.active);
            *s = State::new();
            s.active = true;
            ie::<P>(true);
        });
        let this = ManuallyDrop::new(self);
        unsafe {
            Uart {
                regs: core::ptr::read(&this.regs),
                _routes: core::ptr::read(&this._routes),
                actual: this.actual,
                source: this.source,
                clocks: this.clocks,
                _mode: PhantomData,
                _delay: delay,
            }
        }
    }
}
/// Borrowed RX half. Neither half can outlive its exclusive UART owner.
pub struct Rx<'a, P: Instance> {
    _owner: PhantomData<(&'a mut *mut (), P)>,
}
pub struct Tx<'a, P: Instance, D> {
    delay: &'a mut D,
    frame_us: u32,
    _owner: PhantomData<(&'a mut *mut (), P)>,
}
impl<P: Instance, D> Uart<'_, '_, P, Async, D> {
    pub fn split(&mut self) -> (Rx<'_, P>, Tx<'_, P, D>) {
        let frame_us = 11_000_000u64.div_ceil(u64::from(self.actual)) as u32;
        (
            Rx {
                _owner: PhantomData,
            },
            Tx {
                delay: &mut self._delay,
                frame_us,
                _owner: PhantomData,
            },
        )
    }
}
struct WaitGuard<P: Instance> {
    reader: bool,
    _p: PhantomData<P>,
}
impl<P: Instance> Drop for WaitGuard<P> {
    fn drop(&mut self) {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            if self.reader {
                s.reader = None;
            } else {
                s.writer = None;
            }
        });
    }
}
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl core::error::Error for Error {}
async fn read<P: Instance>(buf: &mut [u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    let _guard = WaitGuard::<P> {
        reader: true,
        _p: PhantomData,
    };
    poll_fn(|cx| {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            if let Some(e) = s.error.take() {
                return Poll::Ready(Err(e));
            }
            let mut n = 0;
            while n < buf.len() {
                let Some(b) = s.rx.pop() else {
                    break;
                };
                buf[n] = b;
                n += 1;
            }
            if n > 0 {
                s.reader = None;
                Poll::Ready(Ok(n))
            } else {
                register(&mut s.reader, cx.waker());
                Poll::Pending
            }
        })
    })
    .await
}
async fn write<P: Instance>(buf: &[u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    let _guard = WaitGuard::<P> {
        reader: false,
        _p: PhantomData,
    };
    poll_fn(|cx| {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            let mut n = 0;
            for &b in buf {
                if !s.tx.push(b) {
                    break;
                }
                n += 1;
            }
            if n > 0 {
                s.empty = false;
                ie::<P>(true);
                s.writer = None;
                Poll::Ready(Ok(n))
            } else {
                register(&mut s.writer, cx.waker());
                Poll::Pending
            }
        })
    })
    .await
}
async fn flush<P: Instance, D: DelayNs>(frame_us: u32, delay: &mut D) -> Result<(), Error> {
    let _guard = WaitGuard::<P> {
        reader: false,
        _p: PhantomData,
    };
    poll_fn(|cx| {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            if s.empty {
                Poll::Ready(())
            } else {
                register(&mut s.writer, cx.waker());
                Poll::Pending
            }
        })
    })
    .await;
    // THRE signals FIFO empty, not the final stop bit. DW has no TEMT IRQ.
    // Yield one frame at a time only for this final shift-register drain.
    loop {
        let done = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[P::INDEX as usize].borrow_mut();
            status::<P>(&mut s) & 64 != 0
        });
        if done {
            return Ok(());
        }
        delay.delay_us(frame_us).await;
    }
}
impl embedded_io_async::Error for Error {
    fn kind(&self) -> embedded_io_async::ErrorKind {
        embedded_io_async::ErrorKind::Other
    }
}
impl<P: Instance, D> embedded_io_async::ErrorType for Uart<'_, '_, P, Async, D> {
    type Error = Error;
}
impl<P: Instance> embedded_io_async::ErrorType for Rx<'_, P> {
    type Error = Error;
}
impl<P: Instance, D> embedded_io_async::ErrorType for Tx<'_, P, D> {
    type Error = Error;
}
impl<P: Instance, D> AsyncRead for Uart<'_, '_, P, Async, D> {
    async fn read(&mut self, b: &mut [u8]) -> Result<usize, Error> {
        read::<P>(b).await
    }
}
impl<P: Instance, D: DelayNs> AsyncWrite for Uart<'_, '_, P, Async, D> {
    async fn write(&mut self, b: &[u8]) -> Result<usize, Error> {
        write::<P>(b).await
    }
    async fn flush(&mut self) -> Result<(), Error> {
        let us = 11_000_000u64.div_ceil(u64::from(self.actual)) as u32;
        flush::<P, D>(us, &mut self._delay).await
    }
}
impl<P: Instance> AsyncRead for Rx<'_, P> {
    async fn read(&mut self, b: &mut [u8]) -> Result<usize, Error> {
        read::<P>(b).await
    }
}
impl<P: Instance, D: DelayNs> AsyncWrite for Tx<'_, P, D> {
    async fn write(&mut self, b: &[u8]) -> Result<usize, Error> {
        write::<P>(b).await
    }
    async fn flush(&mut self) -> Result<(), Error> {
        flush::<P, D>(self.frame_us, self.delay).await
    }
}
impl<'a, 'c, P: Instance, D: DelayNs> Uart<'a, 'c, P, Async, D> {
    /// Drain accepted TX, discard software RX/errors, then release IRQ state.
    /// Baud changes and diagnostic
    /// loopback selection remain Blocking-mode operations.
    pub async fn into_blocking(mut self) -> Result<Uart<'a, 'c, P>, Error> {
        AsyncWrite::flush(&mut self).await?;
        shutdown::<P>();
        let mut this = ManuallyDrop::new(self);
        unsafe {
            core::ptr::drop_in_place(&mut this._delay);
            Ok(Uart {
                regs: core::ptr::read(&this.regs),
                _routes: core::ptr::read(&this._routes),
                actual: this.actual,
                source: this.source,
                clocks: this.clocks,
                _mode: PhantomData,
                _delay: (),
            })
        }
    }
}
