extern crate std;
use super::*;
use std::{cell::RefCell, rc::Rc, vec, vec::Vec};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IoError {
    Injected,
}
struct Chip {
    bytes: Vec<u8>,
    wel: bool,
    busy: u32,
    protected: bool,
    cmp: bool,
    fail: Option<u8>,
    ignore_program: bool,
    deny_wren: bool,
    log: Vec<(u8, u32, usize)>,
}
impl Chip {
    fn new() -> Self {
        Self {
            bytes: vec![0xff; 1 << 20],
            wel: false,
            busy: 0,
            protected: false,
            cmp: false,
            fail: None,
            ignore_program: false,
            deny_wren: false,
            log: Vec::new(),
        }
    }
}
#[derive(Clone)]
struct Mock(Rc<RefCell<Chip>>);
impl Bus for Mock {
    type Error = IoError;
    fn command(&mut self, c: &[u8], w: &[u8], r: &mut [u8]) -> Result<(), IoError> {
        let mut s = self.0.borrow_mut();
        let op = c[0];
        let a = if c.len() >= 4 {
            u32::from_be_bytes([0, c[1], c[2], c[3]])
        } else {
            0
        };
        s.log.push((op, a, w.len()));
        if s.fail == Some(op) {
            s.fail = None;
            return Err(IoError::Injected);
        }
        match op {
            0x9f => r.copy_from_slice(&[0xc8, 0x60, 0x14]),
            0x05 => {
                r[0] = u8::from(s.busy != 0) | (u8::from(s.wel) * 2) | (u8::from(s.protected) * 4);
                s.busy = s.busy.saturating_sub(1);
            }
            0x35 => r[0] = u8::from(s.cmp) * 0x40,
            0x5a => {
                let data = b"SFDP fixture";
                for (i, b) in r.iter_mut().enumerate() {
                    *b = data[(a as usize + i) % data.len()];
                }
            }
            0x03 => r.copy_from_slice(&s.bytes[a as usize..a as usize + r.len()]),
            0x06 => s.wel = !s.deny_wren,
            0x04 => s.wel = false,
            0x02 => {
                assert!(s.wel && !s.protected && !s.cmp);
                assert!(!w.is_empty() && w.len() <= 256);
                assert_eq!(a / 256, (a + w.len() as u32 - 1) / 256);
                if !s.ignore_program {
                    for (i, &v) in w.iter().enumerate() {
                        s.bytes[a as usize + i] &= v;
                    }
                }
                s.wel = false;
                s.busy = 2;
            }
            0x20 => {
                assert!(s.wel && !s.protected && !s.cmp);
                assert_eq!(a % 4096, 0);
                s.bytes[a as usize..a as usize + 4096].fill(0xff);
                s.wel = false;
                s.busy = 3;
            }
            _ => panic!("unexpected command {op:x}"),
        }
        Ok(())
    }
}
struct Delay;
impl DelayNs for Delay {
    fn delay_ns(&mut self, _: u32) {}
}
fn fixture() -> (Flash<Mock, Delay>, Rc<RefCell<Chip>>) {
    let s = Rc::new(RefCell::new(Chip::new()));
    (Flash::new(Mock(s.clone()), Delay), s)
}
#[test]
fn geometry_identification_and_range_validation() {
    for id in [
        [0xef, 0x40, 0x18],
        [0xef, 0x60, 0x17],
        [0xc8, 0x40, 0x16],
        [0xc8, 0x60, 0x14],
    ] {
        assert_eq!(identify(id).unwrap().capacity, 1 << id[2]);
    }
    for id in [
        [0; 3],
        [0xff; 3],
        [0xc8, 0x60, 0x19],
        [0x20, 0x20, 0x18],
        [0xef, 0x40, 0x13],
    ] {
        assert!(identify(id).is_err());
    }
    let (mut f, s) = fixture();
    assert_eq!(f.read(0, &mut [0]), Err(Error::NotInitialized));
    f.init().unwrap();
    let before = s.borrow().log.len();
    assert_eq!(f.read(u32::MAX, &mut [0]), Err(Error::OutOfBounds));
    assert_eq!(f.program((1 << 20) - 1, &[0, 0]), Err(Error::OutOfBounds));
    assert_eq!(f.erase(0, 4097), Err(Error::NotAligned));
    assert_eq!(f.erase(4096, 0), Err(Error::OutOfBounds));
    assert_eq!(before, s.borrow().log.len());
    f.read(1 << 20, &mut []).unwrap();
    f.program(1 << 20, &[]).unwrap();
    f.erase(4096, 4096).unwrap();
    assert_eq!(before, s.borrow().log.len());
}
#[test]
fn program_page_splitting_and_full_preflight() {
    let (mut f, s) = fixture();
    f.init().unwrap();
    let data: Vec<_> = (0..800).map(|i| (i * 73 + 19) as u8).collect();
    f.program(253, &data).unwrap();
    assert!(!f.is_faulted());
    assert!(!s.borrow().wel);
    let mut out = vec![0; data.len()];
    f.read(253, &mut out).unwrap();
    assert_eq!(out, data);
    let pages: Vec<_> = s
        .borrow()
        .log
        .iter()
        .filter(|x| x.0 == 0x02)
        .copied()
        .collect();
    assert_eq!(
        pages,
        vec![
            (2, 253, 3),
            (2, 256, 256),
            (2, 512, 256),
            (2, 768, 256),
            (2, 1024, 29)
        ]
    );
    assert_eq!(s.borrow().bytes[252], 0xff);
    assert_eq!(s.borrow().bytes[1053], 0xff);
    let before = s.borrow().log.iter().filter(|x| x.0 == 6).count();
    let mut invalid = vec![0; 800];
    invalid[799] = 0xff;
    assert_eq!(f.program(253, &invalid), Err(Error::NeedsErase(1052)));
    assert_eq!(before, s.borrow().log.iter().filter(|x| x.0 == 6).count());
    assert_eq!(&s.borrow().bytes[253..1053], &data);
}
#[test]
fn erase_verify_protection_and_storage_traits() {
    use embedded_storage::nor_flash::{NorFlash, ReadNorFlash};
    let (mut f, s) = fixture();
    f.init().unwrap();
    assert_eq!(ReadNorFlash::capacity(&f), 1 << 20);
    NorFlash::write(&mut f, 4090, &[0; 32]).unwrap();
    NorFlash::erase(&mut f, 4096, 8192).unwrap();
    assert!(s.borrow().bytes[4096..8192].iter().all(|&b| b == 0xff));
    assert_eq!(s.borrow().bytes[4090], 0);
    s.borrow_mut().protected = true;
    let before = s.borrow().log.iter().filter(|x| x.0 == 6).count();
    assert_eq!(f.erase(0, 4096), Err(Error::Protected));
    s.borrow_mut().protected = false;
    s.borrow_mut().cmp = true;
    assert_eq!(f.program(0, &[0]), Err(Error::Protected));
    assert_eq!(before, s.borrow().log.iter().filter(|x| x.0 == 6).count());
}
#[test]
fn failures_poison_and_recover_without_retry() {
    let (mut f, s) = fixture();
    f.init().unwrap();
    s.borrow_mut().fail = Some(2);
    assert_eq!(f.program(0, &[0; 16]), Err(Error::Bus(IoError::Injected)));
    assert!(f.is_faulted());
    assert_eq!(f.read(0, &mut [0]), Err(Error::Faulted));
    assert_eq!(f.init(), Err(Error::Faulted));
    assert!(s.borrow().wel);
    f.recover().unwrap();
    assert!(!f.is_faulted());
    assert!(!s.borrow().wel);
    assert_eq!(s.borrow().bytes[0], 0xff);
    s.borrow_mut().ignore_program = true;
    assert_eq!(f.program(0, &[0; 16]), Err(Error::Verify(0)));
    assert!(f.is_faulted());
    f.recover().unwrap();
    s.borrow_mut().ignore_program = false;
    s.borrow_mut().deny_wren = true;
    assert_eq!(f.program(0, &[0]), Err(Error::WriteEnable));
    f.recover().unwrap();
    f.set_poll_limit(2).unwrap();
    s.borrow_mut().busy = 20;
    assert_eq!(f.recover(), Err(Error::Timeout));
    s.borrow_mut().busy = 0;
    f.recover().unwrap();
    assert!(!f.is_faulted());
}
#[test]
fn read_chunks_sfdp_and_guards() {
    let (mut f, s) = fixture();
    f.init().unwrap();
    for (i, b) in s.borrow_mut().bytes.iter_mut().enumerate() {
        *b = (i * 11 + 7) as u8;
    }
    let mut b = vec![0xcc; 9004];
    f.read(31, &mut b[2..9002]).unwrap();
    assert_eq!(&b[2..9002], &s.borrow().bytes[31..9031]);
    assert_eq!(&b[..2], &[0xcc; 2]);
    assert_eq!(&b[9002..], &[0xcc; 2]);
    let reads: Vec<_> = s
        .borrow()
        .log
        .iter()
        .filter(|x| x.0 == 3)
        .map(|x| x.1)
        .collect();
    assert_eq!(reads, vec![31, 4127, 8223]);
    let mut sf = [0; 4];
    f.read_sfdp(0, &mut sf).unwrap();
    assert_eq!(&sf, b"SFDP");
    assert_eq!(f.read_sfdp(0xffffff, &mut [0; 2]), Err(Error::OutOfBounds));
}

#[cfg(feature = "async")]
mod asynchronous {
    use super::*;
    use core::{
        future::{poll_fn, Future},
        task::{Context, Poll, Waker},
    };
    use std::{boxed::Box, cell::Cell, sync::Arc, task::Wake};
    struct Wakeup;
    impl Wake for Wakeup {
        fn wake(self: Arc<Self>) {}
    }
    fn waker() -> Waker {
        Waker::from(Arc::new(Wakeup))
    }
    fn run<F: Future>(f: F) -> F::Output {
        let w = waker();
        let mut cx = Context::from_waker(&w);
        let mut f = Box::pin(f);
        for _ in 0..100000 {
            if let Poll::Ready(x) = f.as_mut().poll(&mut cx) {
                return x;
            }
        }
        panic!("fixture stalled")
    }
    struct AsyncMock {
        bus: Mock,
        stall: Rc<Cell<Option<u8>>>,
    }
    impl AsyncBus for AsyncMock {
        type Error = IoError;
        async fn command(&mut self, c: &[u8], w: &[u8], r: &mut [u8]) -> Result<(), IoError> {
            if self.stall.get() == Some(c[0]) {
                core::future::pending::<()>().await;
            }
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
            .await;
            self.bus.command(c, w, r)
        }
    }
    impl AsyncDelay for Delay {
        async fn delay_ns(&mut self, _: u32) {}
    }
    #[test]
    fn async_program_erase_and_cancelled_write_enable_recovery() {
        let chip = Rc::new(RefCell::new(Chip::new()));
        let stall = Rc::new(Cell::new(None));
        let mut f = Flash::new_async(
            AsyncMock {
                bus: Mock(chip.clone()),
                stall: stall.clone(),
            },
            Delay,
        );
        run(f.init()).unwrap();
        let data = vec![0x51; 600];
        run(f.program(255, &data)).unwrap();
        let mut out = vec![0; 600];
        run(embedded_storage_async::nor_flash::ReadNorFlash::read(
            &mut f, 255, &mut out,
        ))
        .unwrap();
        assert_eq!(out, data);
        run(embedded_storage_async::nor_flash::NorFlash::erase(
            &mut f, 0, 4096,
        ))
        .unwrap();
        assert!(chip.borrow().bytes[..4096].iter().all(|&b| b == 0xff));
        stall.set(Some(2));
        let w = waker();
        let mut cx = Context::from_waker(&w);
        let mut op = Box::pin(f.program(4, &[0; 40]));
        for _ in 0..20 {
            assert!(op.as_mut().poll(&mut cx).is_pending());
        }
        drop(op);
        assert!(f.is_faulted());
        assert!(chip.borrow().wel);
        assert_eq!(run(f.read(0, &mut [0])), Err(Error::Faulted));
        stall.set(None);
        run(f.recover()).unwrap();
        assert!(!chip.borrow().wel);
        assert_eq!(chip.borrow().bytes[4], 0xff);
        run(f.program(4, &[0x42; 40])).unwrap();
        assert_eq!(chip.borrow().bytes[4], 0x42);
    }
    #[test]
    fn cancellation_after_page_program_does_not_undo_or_retry() {
        let chip = Rc::new(RefCell::new(Chip::new()));
        let stall = Rc::new(Cell::new(None));
        let mut f = Flash::new_async(
            AsyncMock {
                bus: Mock(chip.clone()),
                stall,
            },
            Delay,
        );
        run(f.init()).unwrap();
        let w = waker();
        let mut cx = Context::from_waker(&w);
        let mut op = Box::pin(f.program(93, &[0; 32]));
        let mut accepted = false;
        for _ in 0..100 {
            assert!(op.as_mut().poll(&mut cx).is_pending());
            if chip.borrow().bytes[93] == 0 {
                accepted = true;
                break;
            }
        }
        assert!(accepted);
        drop(op);
        assert!(f.is_faulted());
        assert_eq!(run(f.read(93, &mut [0])), Err(Error::Faulted));
        let writes = chip.borrow().log.iter().filter(|x| x.0 == 2).count();
        run(f.recover()).unwrap();
        assert_eq!(
            writes,
            chip.borrow().log.iter().filter(|x| x.0 == 2).count()
        );
        assert_eq!(&chip.borrow().bytes[93..125], &[0; 32]);
    }
    #[test]
    fn cancelled_read_does_not_poison_and_verify_failure_does() {
        let chip = Rc::new(RefCell::new(Chip::new()));
        let stall = Rc::new(Cell::new(None));
        let mut f = Flash::new_async(
            AsyncMock {
                bus: Mock(chip.clone()),
                stall: stall.clone(),
            },
            Delay,
        );
        run(f.init()).unwrap();
        stall.set(Some(3));
        let mut out = [0xcc; 32];
        let w = waker();
        let mut cx = Context::from_waker(&w);
        let mut op = Box::pin(f.read(0, &mut out));
        assert!(op.as_mut().poll(&mut cx).is_pending());
        drop(op);
        assert!(!f.is_faulted());
        assert_eq!(out, [0xcc; 32]);
        stall.set(None);
        run(f.read(0, &mut out)).unwrap();
        assert_eq!(out, [0xff; 32]);
        chip.borrow_mut().ignore_program = true;
        assert_eq!(run(f.program(0, &[0; 16])), Err(Error::Verify(0)));
        assert!(f.is_faulted());
        run(f.recover()).unwrap();
    }
}

#[test]
fn programming_timeout_retains_fault_and_recovery_preserves_changes() {
    let (mut f, s) = fixture();
    f.init().unwrap();
    f.set_poll_limit(1).unwrap();
    assert_eq!(f.program(77, &[0; 32]), Err(Error::Timeout));
    assert!(f.is_faulted());
    assert_eq!(&s.borrow().bytes[77..109], &[0; 32]);
    f.recover().unwrap();
    assert!(!f.is_faulted());
    assert_eq!(&s.borrow().bytes[77..109], &[0; 32]);
    assert_eq!(f.set_poll_limit(0), Err(Error::InvalidConfig));
}
