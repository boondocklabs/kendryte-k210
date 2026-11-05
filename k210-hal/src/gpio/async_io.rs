//! One cancellation-safe waiter per owned GPIOHS input; no runtime dependency.
use super::*;
use crate::{interrupt::Binding, mode::Async, pac};
use core::{
    cell::RefCell,
    future::poll_fn,
    task::{Poll, Waker},
};
use critical_section::Mutex;
struct State {
    active: bool,
    armed: bool,
    fired: bool,
    waker: Option<Waker>,
    interrupts: u32,
}
impl State {
    const fn new() -> Self {
        Self {
            active: false,
            armed: false,
            fired: false,
            waker: None,
            interrupts: 0,
        }
    }
}
static STATE: Mutex<[RefCell<State>; 32]> = Mutex::new([const { RefCell::new(State::new()) }; 32]);
fn regs() -> &'static pac::gpiohs::RegisterBlock {
    unsafe { &*pac::GPIOHS::ptr() }
}
fn mask_clear(channel: u8) {
    let m = 1u32 << channel;
    let r = regs();
    unsafe {
        r.rise_ie.modify(|v, w| w.bits(v.bits() & !m));
        r.fall_ie.modify(|v, w| w.bits(v.bits() & !m));
        r.high_ie.modify(|v, w| w.bits(v.bits() & !m));
        r.low_ie.modify(|v, w| w.bits(v.bits() & !m));
        r.rise_ip.write(|w| w.bits(m));
        r.fall_ip.write(|w| w.bits(m));
        r.high_ip.write(|w| w.bits(m));
        r.low_ip.write(|w| w.bits(m));
    }
    crate::dma::fence();
}
pub(super) fn shutdown(channel: u8) {
    critical_section::with(|cs| {
        mask_clear(channel);
        *STATE.borrow(cs)[channel as usize].borrow_mut() = State::new();
    });
}
/// Bind GPIOHS channel C's PLIC interrupt (34+C). A separate binding is needed
/// for every channel used; conversion checks that C equals the allocated channel.
pub struct InterruptHandler<const C: u8>;
impl<const C: u8> InterruptHandler<C> {
    pub const INTERRUPT_ID: u8 = 34 + C;
    pub fn on_interrupt() {
        assert!(C < 32);
        let wake = critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[C as usize].borrow_mut();
            let r = regs();
            let m = 1 << C;
            let pending = (r.rise_ip.read().bits() & r.rise_ie.read().bits())
                | (r.fall_ip.read().bits() & r.fall_ie.read().bits())
                | (r.high_ip.read().bits() & r.high_ie.read().bits())
                | (r.low_ip.read().bits() & r.low_ie.read().bits());
            if pending & m == 0 {
                return None;
            }
            mask_clear(C);
            s.interrupts = s.interrupts.wrapping_add(1);
            if s.active && s.armed {
                s.fired = true;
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
/// Wrapping count of handled events, not the number of physical edges.
pub fn interrupt_count(channel: u8) -> u32 {
    assert!(channel < 32);
    critical_section::with(|cs| STATE.borrow(cs)[channel as usize].borrow().interrupts)
}
impl<'a, 'c> Pin<'a, 'c, Input> {
    pub fn into_async<const C: u8>(
        self,
        _irq: impl Binding<InterruptHandler<C>>,
    ) -> Pin<'a, 'c, Input, Async> {
        assert_eq!(C, self.channel);
        critical_section::with(|cs| {
            let mut s = STATE.borrow(cs)[C as usize].borrow_mut();
            assert!(!s.active);
            mask_clear(C);
            *s = State::new();
            s.active = true;
        });
        let this = ManuallyDrop::new(self);
        Pin::new(this.io, this.channel, this.pad)
    }
}
#[derive(Clone, Copy)]
enum Event {
    High,
    Low,
    Rise,
    Fall,
    Any,
}
struct Guard(u8);
impl Drop for Guard {
    fn drop(&mut self) {
        critical_section::with(|cs| {
            mask_clear(self.0);
            let mut s = STATE.borrow(cs)[self.0 as usize].borrow_mut();
            s.armed = false;
            s.fired = false;
            s.waker = None;
        });
    }
}
impl Pin<'_, '_, Input, Async> {
    async fn wait(&mut self, event: Event) -> Result<(), Infallible> {
        let c = self.channel;
        let m = 1 << c;
        let _guard = Guard(c);
        critical_section::with(|cs| {
            mask_clear(c);
            let r = regs();
            let mut s = STATE.borrow(cs)[c as usize].borrow_mut();
            let high = r.input_val.read().bits() & m != 0;
            s.fired = matches!(event, Event::High) && high || matches!(event, Event::Low) && !high;
            s.armed = true;
            s.waker = None;
            if !s.fired {
                unsafe {
                    match event {
                        Event::High => r.high_ie.modify(|v, w| w.bits(v.bits() | m)),
                        Event::Low => r.low_ie.modify(|v, w| w.bits(v.bits() | m)),
                        Event::Rise => r.rise_ie.modify(|v, w| w.bits(v.bits() | m)),
                        Event::Fall => r.fall_ie.modify(|v, w| w.bits(v.bits() | m)),
                        Event::Any => {
                            r.rise_ie.modify(|v, w| w.bits(v.bits() | m));
                            r.fall_ie.modify(|v, w| w.bits(v.bits() | m));
                        }
                    }
                }
            }
            crate::dma::fence();
        });
        poll_fn(|cx| {
            critical_section::with(|cs| {
                let mut s = STATE.borrow(cs)[c as usize].borrow_mut();
                if s.fired {
                    Poll::Ready(Ok(()))
                } else {
                    if s.waker.as_ref().map_or(true, |w| !w.will_wake(cx.waker())) {
                        s.waker = Some(cx.waker().clone());
                    }
                    Poll::Pending
                }
            })
        })
        .await
    }
}
impl<'a, 'c> Pin<'a, 'c, Input, Async> {
    pub fn into_blocking(self) -> Pin<'a, 'c, Input> {
        shutdown(self.channel);
        let this = ManuallyDrop::new(self);
        Pin::new(this.io, this.channel, this.pad)
    }
}

impl embedded_hal_async::digital::Wait for Pin<'_, '_, Input, Async> {
    async fn wait_for_high(&mut self) -> Result<(), Infallible> {
        self.wait(Event::High).await
    }
    async fn wait_for_low(&mut self) -> Result<(), Infallible> {
        self.wait(Event::Low).await
    }
    async fn wait_for_rising_edge(&mut self) -> Result<(), Infallible> {
        self.wait(Event::Rise).await
    }
    async fn wait_for_falling_edge(&mut self) -> Result<(), Infallible> {
        self.wait(Event::Fall).await
    }
    async fn wait_for_any_edge(&mut self) -> Result<(), Infallible> {
        self.wait(Event::Any).await
    }
}
