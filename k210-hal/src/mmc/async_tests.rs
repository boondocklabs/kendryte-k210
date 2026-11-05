use super::*;
use crate::mmc::async_io::{AsyncBus, AsyncCard};
use core::{
    cell::Cell,
    future::{poll_fn, Future},
    task::{Context, Poll, Waker},
};
use std::{boxed::Box, sync::Arc, task::Wake};
struct Noop;
impl Wake for Noop {
    fn wake(self: Arc<Self>) {}
}
fn run<F: Future>(f: F) -> F::Output {
    let w = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&w);
    let mut f = Box::pin(f);
    for _ in 0..100000 {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
    panic!("async fixture did not finish");
}
async fn yield_once() {
    let mut first = true;
    poll_fn(|cx| {
        if first {
            first = false;
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await
}
struct AsyncMock {
    bus: MockBus,
    stalled: Rc<Cell<bool>>,
}
impl embedded_hal::spi::ErrorType for AsyncMock {
    type Error = IoError;
}
impl embedded_hal_async::spi::SpiBus for AsyncMock {
    async fn read(&mut self, b: &mut [u8]) -> Result<(), IoError> {
        if self.stalled.get() {
            core::future::pending::<()>().await;
        }
        yield_once().await;
        // Payload and CRC must share one bus call for sectors and registers.
        assert!(!matches!(b.len(), 2 | 16 | 512));
        SpiBus::read(&mut self.bus, b)
    }
    async fn write(&mut self, b: &[u8]) -> Result<(), IoError> {
        if self.stalled.get() {
            core::future::pending::<()>().await;
        }
        yield_once().await;
        SpiBus::write(&mut self.bus, b)
    }
    async fn transfer(&mut self, r: &mut [u8], t: &[u8]) -> Result<(), IoError> {
        yield_once().await;
        SpiBus::transfer(&mut self.bus, r, t)
    }
    async fn transfer_in_place(&mut self, b: &mut [u8]) -> Result<(), IoError> {
        yield_once().await;
        SpiBus::transfer_in_place(&mut self.bus, b)
    }
    async fn flush(&mut self) -> Result<(), IoError> {
        yield_once().await;
        SpiBus::flush(&mut self.bus)
    }
}
impl AsyncBus for AsyncMock {
    fn set_frequency(&mut self, hz: u32) -> Result<(), IoError> {
        Bus::set_frequency(&mut self.bus, hz)
    }
    fn now_ms(&self) -> u64 {
        Bus::now_ms(&self.bus)
    }
}
struct AsyncDelay(Rc<RefCell<Wire>>);
impl embedded_hal_async::delay::DelayNs for AsyncDelay {
    async fn delay_ns(&mut self, ns: u32) {
        yield_once().await;
        self.0.borrow_mut().ticks += u64::from(ns).div_ceil(100000);
    }
}
type ACard = AsyncCard<AsyncMock, Cs, AsyncDelay>;
fn acard(kind: Kind) -> (ACard, Rc<RefCell<Wire>>, Rc<Cell<bool>>) {
    let wire = Rc::new(RefCell::new(Wire::new(kind)));
    let stalled = Rc::new(Cell::new(false));
    (
        Card::new_async(
            AsyncMock {
                bus: MockBus(wire.clone()),
                stalled: stalled.clone(),
            },
            Cs(wire.clone()),
            AsyncDelay(wire.clone()),
            Config::default(),
        ),
        wire,
        stalled,
    )
}
#[test]
fn async_families_crc_and_sector_addressing() {
    run(async {
        for kind in [Kind::SdHc, Kind::SdV2, Kind::SdV1, Kind::Mmc] {
            let (mut card, w, _) = acard(kind);
            let info = card.initialize().await.unwrap();
            assert_eq!(info.kind, kind);
            assert_eq!(info.blocks, 1024);
            let mut b = [0; 512];
            card.read_block(2, &mut b).await.unwrap();
            assert_eq!((b[0], b[511]), (2, 1));
            assert!(w
                .borrow()
                .commands
                .contains(&(17, if kind == Kind::SdHc { 2 } else { 1024 })));
            assert!(w.borrow().high);
            assert!(!card.is_faulted());
            let n = w.borrow().commands.len();
            assert_eq!(
                card.read_blocks(1023, &mut [[0; 512]; 2]).await,
                Err(Error::OutOfRange)
            );
            assert_eq!(w.borrow().commands.len(), n);
            assert!(!card.is_faulted());
        }
    });
}
#[test]
fn async_write_crc_status_busy_and_protection() {
    run(async {
        for kind in [Kind::SdHc, Kind::SdV1, Kind::Mmc] {
            let (mut card, w, _) = acard(kind);
            card.initialize().await.unwrap();
            let mut data = [0; 512];
            for (i, b) in data.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(73);
            }
            card.write_blocks(7, &[data]).await.unwrap();
            let mut b = [0; 512];
            card.read_block(7, &mut b).await.unwrap();
            assert_eq!(b, data);
            assert!(w.borrow().commands.contains(&(13, 0)));
        }
        for failure in 0..4 {
            let (mut card, w, _) = acard(Kind::SdHc);
            if failure == 3 {
                w.borrow_mut().protect = true;
            }
            card.initialize().await.unwrap();
            match failure {
                0 => w.borrow_mut().reject = true,
                1 => w.borrow_mut().status = 4,
                2 => w.borrow_mut().busy_after_write = true,
                _ => {}
            }
            let result = card.write_block(3, &[0x55; 512]).await;
            assert_eq!(
                result,
                Err(match failure {
                    0 => Error::WriteRejected(0x0b),
                    1 => Error::WriteStatus(4),
                    2 => Error::Timeout,
                    _ => Error::WriteProtected,
                })
            );
            assert_eq!(card.is_faulted(), failure != 3);
            assert!(w.borrow().high);
        }
    });
}
#[test]
fn async_cancel_forget_and_reinitialize() {
    let (mut card, w, _) = acard(Kind::SdHc);
    run(card.initialize()).unwrap();
    let mut out = [0xcc; 512];
    let wak = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&wak);
    let mut f = Box::pin(card.read_block(0, &mut out));
    assert!(f.as_mut().poll(&mut cx).is_pending());
    assert!(!w.borrow().high);
    drop(f);
    assert!(w.borrow().high);
    assert_eq!(out, [0xcc; 512]);
    assert!(card.is_faulted());
    assert_eq!(run(card.read_block(0, &mut out)), Err(Error::Faulted));
    run(card.initialize()).unwrap();
    let mut f = Box::pin(card.read_block(0, &mut out));
    assert!(f.as_mut().poll(&mut cx).is_pending());
    core::mem::forget(f);
    assert!(card.is_faulted());
    assert_eq!(run(card.read_block(0, &mut out)), Err(Error::Faulted));
    run(card.initialize()).unwrap();
    run(card.read_block(2, &mut out)).unwrap();
    assert_eq!(out[0], 2);
    assert!(w.borrow().high);
}
#[test]
fn async_failures_leave_output_unchanged_and_cs_high() {
    run(async {
        for failure in 0..4 {
            let (mut card, w, stalled) = acard(Kind::SdHc);
            card.initialize().await.unwrap();
            let mut out = [0xcc; 512];
            match failure {
                0 => w.borrow_mut().corrupt = true,
                1 => w.borrow_mut().fail = true,
                2 => w.borrow_mut().stall_data = true,
                _ => stalled.set(true),
            }
            let result = card.read_block(0, &mut out).await;
            assert_eq!(
                result,
                Err(match failure {
                    0 => Error::Crc,
                    1 => Error::Bus(IoError::Fail),
                    _ => Error::Timeout,
                })
            );
            assert_eq!(out, [0xcc; 512]);
            assert!(card.is_faulted());
            assert!(w.borrow().high);
            w.borrow_mut().corrupt = false;
            w.borrow_mut().fail = false;
            w.borrow_mut().stall_data = false;
            stalled.set(false);
            card.initialize().await.unwrap();
            card.read_block(0, &mut out).await.unwrap();
            assert_eq!(out[0], 0);
        }
    });
}

#[test]
fn async_reinitialize_drains_partial_data_frame_before_cmd0() {
    let (mut card, wire, _) = acard(Kind::SdHc);
    wire.borrow_mut().remaining_read = 600;
    run(card.initialize()).unwrap();
    assert_eq!(wire.borrow().remaining_read, 0);
    let mut block = [0; 512];
    run(card.read_block(2, &mut block)).unwrap();
    assert_eq!(block[0], 2);
}

#[test]
fn streamed_sd_reads_use_one_command_and_check_every_crc() {
    run(async {
        for kind in [Kind::SdHc, Kind::SdV2, Kind::SdV1, Kind::Mmc] {
            let (mut card, w, _) = acard(kind);
            card.initialize().await.unwrap();
            let before = w.borrow().commands.len();
            let mut blocks = [[0; 512]; 64];
            card.read_blocks(7, &mut blocks).await.unwrap();
            for (i, b) in blocks.iter().enumerate() {
                for (n, &v) in b.iter().enumerate() {
                    assert_eq!(v, (n as u8).wrapping_add((7 + i) as u8));
                }
            }
            let wire = w.borrow();
            let cmds = &wire.commands[before..];
            if kind == Kind::Mmc {
                assert_eq!(cmds.iter().filter(|c| c.0 == 17).count(), 64);
            } else {
                assert_eq!(
                    cmds,
                    [(18, if kind == Kind::SdHc { 7 } else { 7 * 512 }), (12, 0)]
                );
                assert!(wire.stream.is_none());
            }
            assert!(wire.high);
            assert!(!card.is_faulted());
        }
    });
}
#[test]
fn streamed_crc_or_stop_failure_faults_and_preserves_checked_prefix() {
    run(async {
        let (mut card, w, _) = acard(Kind::SdHc);
        card.initialize().await.unwrap();
        w.borrow_mut().corrupt_lba = Some(3);
        let mut out = [[0xcc; 512]; 3];
        assert_eq!(card.read_blocks(2, &mut out).await, Err(Error::Crc));
        assert_eq!(out[0][0], 2);
        assert_eq!(out[1], [0xcc; 512]);
        assert_eq!(out[2], [0xcc; 512]);
        assert!(card.is_faulted());
        assert!(w.borrow().high);
        assert!(w.borrow().stream.is_none());
        w.borrow_mut().corrupt_lba = None;
        card.initialize().await.unwrap();
        w.borrow_mut().stop_status = 4;
        assert_eq!(
            card.read_blocks(2, &mut out).await,
            Err(Error::Response {
                command: 12,
                status: 4
            })
        );
        assert!(card.is_faulted());
        assert!(w.borrow().stream.is_some());
        w.borrow_mut().stop_status = 0;
        card.initialize().await.unwrap();
        assert!(w.borrow().stream.is_none());
    });
}
#[test]
fn cancelled_and_forgotten_streams_are_stopped_during_reinitialization() {
    let (mut card, w, _) = acard(Kind::SdHc);
    run(card.initialize()).unwrap();
    let mut blocks = [[0xcc; 512]; 16];
    let wak = Waker::from(Arc::new(Noop));
    let mut cx = Context::from_waker(&wak);
    for forget in [false, true] {
        let mut f = Box::pin(card.read_blocks(2, &mut blocks));
        let mut started = false;
        for _ in 0..100 {
            assert!(f.as_mut().poll(&mut cx).is_pending());
            if w.borrow().stream.is_some() {
                started = true;
                break;
            }
        }
        assert!(started);
        if forget {
            core::mem::forget(f);
        } else {
            drop(f);
            assert!(w.borrow().high);
        }
        assert!(card.is_faulted());
        run(card.initialize()).unwrap();
        assert!(w.borrow().stream.is_none());
        run(card.read_blocks(2, &mut blocks)).unwrap();
        assert_eq!(blocks[0][0], 2);
        assert_eq!(blocks[15][0], 17);
    }
}

#[test]
fn configured_clock_accepts_25mhz_and_rejects_higher_before_io() {
    let (mut blocking, w) = card(Kind::SdHc);
    blocking.config.frequency = 25_000_000;
    blocking.initialize().unwrap();
    assert_eq!(w.borrow().frequencies.last(), Some(&25_000_000));
    let before = w.borrow().commands.len();
    blocking.config.frequency = 25_000_001;
    assert_eq!(blocking.initialize(), Err(Error::InvalidConfig));
    assert_eq!(w.borrow().commands.len(), before);
    run(async {
        let (mut card, w, _) = acard(Kind::SdHc);
        card.config.frequency = 25_000_000;
        card.initialize().await.unwrap();
        assert_eq!(w.borrow().frequencies.last(), Some(&25_000_000));
        let before = w.borrow().commands.len();
        card.config.frequency = 25_000_001;
        assert_eq!(card.initialize().await, Err(Error::InvalidConfig));
        assert_eq!(w.borrow().commands.len(), before);
    });
}
