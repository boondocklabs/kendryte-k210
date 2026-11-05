//! Async UARTHS implementation. Runtime/executor ownership remains external.
use super::{
    buffer::{register, Ring, TxCredit},
    Serial,
};
use crate::{mode::Async, pac};
use core::{
    cell::RefCell,
    future::poll_fn,
    marker::PhantomData,
    task::{Poll, Waker},
};
use critical_section::Mutex;
use embedded_hal_async::delay::DelayNs;
use embedded_io_async::{ErrorType, Read, Write};

/// Number of received bytes retained while the reader task is suspended.
pub const RX_CAPACITY: usize = 1024;
/// Hardware PLIC source ID (not the PAC enum's Rust discriminant).
pub const INTERRUPT_ID: u8 = 33;

/// UARTHS cannot report hardware framing/parity/overrun status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The software receive ring filled; one or more new bytes were discarded.
    Overflow,
}
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("UARTHS receive buffer overflow")
    }
}
impl core::error::Error for Error {}
impl embedded_io_async::Error for Error {
    fn kind(&self) -> embedded_io_async::ErrorKind {
        embedded_io_async::ErrorKind::Other
    }
}
/// Wrapping diagnostic counters, captured under the driver critical section.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// UART handler invocations.
    pub interrupts: u32,
    /// Bytes removed from the hardware receive FIFO, including dropped bytes.
    pub received: u32,
    /// Bytes discarded because the software receive ring was full.
    pub dropped: u32,
    /// Interrupts that woke a writer waiting for FIFO space or drain.
    pub tx_wakes: u32,
    /// Bytes written to the hardware TX FIFO (not an on-wire delivery count).
    pub enqueued: u32,
}
struct State {
    active: bool,
    rx: Ring<RX_CAPACITY>,
    overflow: bool,
    reader: Option<Waker>,
    writer: Option<Waker>,
    tx_credit: TxCredit,
    stats: Stats,
}
impl State {
    const fn new() -> Self {
        Self {
            active: false,
            rx: Ring::new(),
            overflow: false,
            reader: None,
            writer: None,
            tx_credit: TxCredit::new(),
            stats: Stats {
                interrupts: 0,
                received: 0,
                dropped: 0,
                tx_wakes: 0,
                enqueued: 0,
            },
        }
    }
}
static STATE: Mutex<RefCell<State>> = Mutex::new(RefCell::new(State::new()));

// SAFETY: the only active Serial<Async, D> owns its PAC token and pad claims.
// All register and ring accesses are serialized with the single-hart backend.
fn regs() -> &'static pac::uarths::RegisterBlock {
    unsafe { &*pac::UARTHS::ptr() }
}
fn set_ie(bits: u32) {
    unsafe {
        regs().ie.write(|w| w.bits(bits));
    }
    crate::dma::fence();
}

/// UARTHS interrupt handler, routed through PLIC source 33.
pub struct InterruptHandler;
impl InterruptHandler {
    /// Service this UART before completing its PLIC claim. Never polls futures.
    pub fn on_interrupt() {
        on_interrupt();
    }
}

pub(super) fn activate() {
    critical_section::with(|cs| {
        let mut s = STATE.borrow(cs).borrow_mut();
        assert!(!s.active, "UARTHS async owner already active");
        *s = State::new();
        s.active = true;
        // TX watermark 1 means FIFO empty; RX watermark 0 means >=1 byte.
        unsafe {
            regs().txctrl.write(|w| w.bits(1 | (1 << 16)));
            regs().rxctrl.write(|w| w.bits(1));
        }
        // Also observe inherited blocking TX draining before issuing credit.
        set_ie(3);
    });
}
pub(super) fn shutdown() {
    critical_section::with(|cs| {
        set_ie(0);
        *STATE.borrow(cs).borrow_mut() = State::new();
    });
}
/// Read wrapping UART diagnostic counters without clearing them.
pub fn stats() -> Stats {
    critical_section::with(|cs| STATE.borrow(cs).borrow().stats)
}
impl<D> Serial<'_, '_, Async, D> {
    /// Borrow independent RX/TX handles. Their lifetimes retain the UART owner.
    pub fn split(&mut self) -> (Rx<'_>, Tx<'_, D>) {
        let frame_us = 11_000_000u64.div_ceil(u64::from(self.baud())) as u32;
        (
            Rx {
                _owner: PhantomData,
            },
            Tx {
                frame_us,
                delay: &mut self.delay,
                _owner: PhantomData,
            },
        )
    }
}
/// Borrowed receive half. Its lifetime prevents dropping the UART owner.
pub struct Rx<'a> {
    _owner: PhantomData<&'a mut *mut ()>,
}
/// Borrowed transmit half. Its lifetime prevents dropping the UART owner.
pub struct Tx<'a, D> {
    frame_us: u32,
    delay: &'a mut D,
    _owner: PhantomData<&'a mut *mut ()>,
}

async fn read(buf: &mut [u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    poll_fn(|cx| {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            if core::mem::take(&mut s.overflow) {
                return Poll::Ready(Err(Error::Overflow));
            }
            let mut n = 0;
            while n < buf.len() {
                let Some(b) = s.rx.pop() else { break };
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
async fn write(buf: &[u8]) -> Result<usize, Error> {
    if buf.is_empty() {
        return Ok(0);
    }
    poll_fn(|cx| {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            let n = s.tx_credit.admit(buf.len());
            for &byte in &buf[..n] {
                unsafe {
                    regs().txdata.write(|w| w.bits(u32::from(byte)));
                }
                crate::dma::fence();
            }
            s.stats.enqueued = s.stats.enqueued.wrapping_add(n as u32);
            if n > 0 {
                s.writer = None;
                // Each burst consumes the empty-FIFO credit. Only its next
                // empty interrupt may authorize another burst, even if the
                // full-status register still reflects an earlier FIFO state.
                set_ie(3);
                Poll::Ready(Ok(n))
            } else {
                register(&mut s.writer, cx.waker());
                set_ie(3);
                Poll::Pending
            }
        })
    })
    .await
}
async fn flush<D: DelayNs>(frame_us: u32, delay: &mut D) -> Result<(), Error> {
    poll_fn(|cx| {
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs).borrow_mut();
            if s.tx_credit.is_empty() {
                s.writer = None;
                set_ie(2);
                Poll::Ready(())
            } else {
                register(&mut s.writer, cx.waker());
                set_ie(3);
                Poll::Pending
            }
        })
    })
    .await;
    // No shift-register-empty flag exists. After FIFO empty, allow one complete
    // 8N1 frame plus margin to drain using the caller-supplied async delay.
    delay.delay_us(frame_us).await;
    Ok(())
}
impl<D> ErrorType for Serial<'_, '_, Async, D> {
    type Error = Error;
}
impl ErrorType for Rx<'_> {
    type Error = Error;
}
impl<D> ErrorType for Tx<'_, D> {
    type Error = Error;
}
impl<D> Read for Serial<'_, '_, Async, D> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        read(buf).await
    }
}
impl<D: DelayNs> Write for Serial<'_, '_, Async, D> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        write(buf).await
    }
    async fn flush(&mut self) -> Result<(), Error> {
        let frame_us = 11_000_000u64.div_ceil(u64::from(self.baud())) as u32;
        flush(frame_us, &mut self.delay).await
    }
}
impl Read for Rx<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        read(buf).await
    }
}
impl<D: DelayNs> Write for Tx<'_, D> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        write(buf).await
    }
    async fn flush(&mut self) -> Result<(), Error> {
        flush(self.frame_us, self.delay).await
    }
}

/// Handle UARTHS PLIC source 33, before completing the PLIC claim.
///
/// RX bytes are removed exactly once. New bytes are discarded on ring overflow,
/// recorded in `Stats`, and reported by the next nonempty read. TX watermark
/// interrupts reclaim one empty-FIFO credit per burst and are then masked,
/// preventing idle IRQ storms.
/// Call from a non-nesting hart-0 dispatcher; this function never polls a future.
fn on_interrupt() {
    let (reader, writer) = critical_section::with(|cs| {
        let mut s = STATE.borrow(cs).borrow_mut();
        if !s.active {
            return (None, None);
        }
        s.stats.interrupts = s.stats.interrupts.wrapping_add(1);
        let mut received = false;
        for _ in 0..32 {
            let data = regs().rxdata.read().bits();
            if data & (1 << 31) != 0 {
                break;
            }
            received = true;
            s.stats.received = s.stats.received.wrapping_add(1);
            if !s.rx.push(data as u8) {
                s.overflow = true;
                s.stats.dropped = s.stats.dropped.wrapping_add(1);
            }
        }
        let reader = if received { s.reader.take() } else { None };
        let writer = if regs().ip.read().bits() & regs().ie.read().bits() & 1 != 0 {
            set_ie(2);
            s.tx_credit.on_empty();
            let writer = s.writer.take();
            if writer.is_some() {
                s.stats.tx_wakes = s.stats.tx_wakes.wrapping_add(1);
            }
            writer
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
