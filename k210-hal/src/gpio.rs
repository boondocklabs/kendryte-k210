//! GPIOHS pins with type-state direction and embedded-hal 1.0 digital traits.
use crate::{
    io::{route_bits, Io, Pull},
    mode::{Blocking, Mode},
};
use core::{convert::Infallible, marker::PhantomData, mem::ManuallyDrop};
use embedded_hal::digital::{ErrorType, InputPin, OutputPin, PinState, StatefulOutputPin};

pub struct Input;
pub struct Output;

/// A physical pad routed to an exclusively allocated GPIOHS channel.
/// Output pins do not implement the input trait:
/// ```compile_fail
/// use embedded_hal::digital::InputPin;
/// use kendryte_k210::gpio::{Pin, Output};
/// fn read_output(pin: &mut Pin<'_, '_, Output>) { pin.is_high().unwrap(); }
/// ```
/// Pins cannot be transferred to another hart:
/// ```compile_fail
/// use kendryte_k210::gpio::{Pin, Input};
/// fn require_send<T: Send>() {}
/// require_send::<Pin<'static, 'static, Input>>();
/// ```
/// Dropping a pin disables it, disconnects its route, and releases both claims.
pub struct Pin<'a, 'c, Direction, M: Mode = Blocking> {
    io: &'a Io<'c>,
    channel: u8,
    pad: u8,
    _mode: PhantomData<(Direction, M)>,
}

impl<'a, 'c, Direction, M: Mode> Pin<'a, 'c, Direction, M> {
    pub(crate) fn new(io: &'a Io<'c>, channel: u8, pad: u8) -> Self {
        Self {
            io,
            channel,
            pad,
            _mode: PhantomData,
        }
    }
    pub fn channel(&self) -> u8 {
        self.channel
    }
    pub fn pad(&self) -> u8 {
        self.pad
    }

    pub(crate) fn configure_input(&self, pull: Pull) {
        let regs = self.io.regs.borrow_mut();
        let mask = 1u32 << self.channel;
        // SAFETY: only this allocated channel and pad are changed, under one borrow.
        unsafe {
            regs.gpio.output_en.modify(|r, w| w.bits(r.bits() & !mask));
            regs.gpio.pullup_en.modify(|r, w| w.bits(r.bits() & !mask));
            regs.fpioa.io[self.pad as usize]
                .write(|w| w.bits(route_bits(24 + self.channel, true, false, pull)));
            regs.gpio.input_en.modify(|r, w| w.bits(r.bits() | mask));
        }
    }
}

impl<'a, 'c, Direction> Pin<'a, 'c, Direction> {
    pub fn into_input(self, pull: Pull) -> Pin<'a, 'c, Input> {
        self.configure_input(pull);
        let this = ManuallyDrop::new(self);
        Pin::new(this.io, this.channel, this.pad)
    }

    /// Preload the output latch before enabling the driver to avoid glitches.
    pub fn into_output(self, initial: PinState) -> Pin<'a, 'c, Output> {
        {
            let regs = self.io.regs.borrow_mut();
            let mask = 1u32 << self.channel;
            // SAFETY: exclusive channel allocation and serialized register access.
            unsafe {
                regs.gpio.output_en.modify(|r, w| w.bits(r.bits() & !mask));
                regs.gpio.input_en.modify(|r, w| w.bits(r.bits() & !mask));
                regs.gpio.output_val.modify(|r, w| {
                    w.bits(if initial == PinState::High {
                        r.bits() | mask
                    } else {
                        r.bits() & !mask
                    })
                });
                regs.fpioa.io[self.pad as usize]
                    .write(|w| w.bits(route_bits(24 + self.channel, false, true, Pull::Floating)));
                regs.gpio.output_en.modify(|r, w| w.bits(r.bits() | mask));
            }
        }
        let this = ManuallyDrop::new(self);
        Pin::new(this.io, this.channel, this.pad)
    }
}

impl<Direction, M: Mode> Drop for Pin<'_, '_, Direction, M> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown(self.channel);
        }
        {
            let regs = self.io.regs.borrow_mut();
            let mask = 1u32 << self.channel;
            // SAFETY: exclusive channel allocation.
            unsafe {
                regs.gpio.output_en.modify(|r, w| w.bits(r.bits() & !mask));
                regs.gpio.input_en.modify(|r, w| w.bits(r.bits() & !mask));
            }
        }
        self.io.release_pad(self.pad);
        self.io.release_channel(self.channel);
    }
}
impl<Direction, M: Mode> ErrorType for Pin<'_, '_, Direction, M> {
    type Error = Infallible;
}
impl<M: Mode> InputPin for Pin<'_, '_, Input, M> {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.io.regs.borrow().gpio.input_val.read().bits() & (1 << self.channel) != 0)
    }
    fn is_low(&mut self) -> Result<bool, Infallible> {
        self.is_high().map(|v| !v)
    }
}
impl OutputPin for Pin<'_, '_, Output> {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.set_state(PinState::Low)
    }
    fn set_high(&mut self) -> Result<(), Infallible> {
        self.set_state(PinState::High)
    }
    fn set_state(&mut self, state: PinState) -> Result<(), Infallible> {
        let regs = self.io.regs.borrow_mut();
        let mask = 1u32 << self.channel;
        // SAFETY: only this pin's output latch is modified under a shared bank borrow.
        regs.gpio.output_val.modify(|r, w| unsafe {
            w.bits(if state == PinState::High {
                r.bits() | mask
            } else {
                r.bits() & !mask
            })
        });
        Ok(())
    }
}
impl StatefulOutputPin for Pin<'_, '_, Output> {
    fn is_set_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.io.regs.borrow().gpio.output_val.read().bits() & (1 << self.channel) != 0)
    }
    fn is_set_low(&mut self) -> Result<bool, Infallible> {
        self.is_set_high().map(|v| !v)
    }
}

#[cfg(feature = "async")]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{interrupt_count, InterruptHandler};
