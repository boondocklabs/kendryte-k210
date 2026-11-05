//! Exclusive allocation of physical pads and GPIOHS channels.
use crate::{
    clock::Clocks,
    gpio::{Input, Pin},
    pac,
};
use core::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    Floating,
    Up,
    Down,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinError {
    InvalidPad,
    InvalidChannel,
    PadInUse,
    ChannelInUse,
}

pub(crate) struct Registers {
    pub gpio: pac::GPIOHS,
    pub fpioa: pac::FPIOA,
}

/// Owns GPIOHS and FPIOA. RefCell serializes shared-register operations;
/// this controller and its borrowed pins cannot be shared between harts.
pub struct Io<'c> {
    pub(crate) regs: RefCell<Registers>,
    pads: Cell<u64>,
    channels: Cell<u32>,
    _clocks: &'c Clocks,
}

impl<'c> Io<'c> {
    /// Take control of GPIOHS and its interrupts, and disconnect inherited
    /// GPIOHS/UARTHS routes. Other peripheral routes are preserved until claimed.
    pub fn new(gpio: pac::GPIOHS, fpioa: pac::FPIOA, clocks: &'c Clocks) -> Self {
        // SAFETY: owned peripherals; masks write only documented register bits.
        unsafe {
            gpio.input_en.write(|w| w.bits(0));
            gpio.output_en.write(|w| w.bits(0));
            gpio.output_xor.write(|w| w.bits(0));
            gpio.iof_en.write(|w| w.bits(0));
            gpio.rise_ie.write(|w| w.bits(0));
            gpio.fall_ie.write(|w| w.bits(0));
            gpio.high_ie.write(|w| w.bits(0));
            gpio.low_ie.write(|w| w.bits(0));
            for pad in &fpioa.io {
                let function = pad.read().bits() & 255;
                if matches!(function, 18 | 19 | 24..=55) {
                    pad.write(|w| w.bits(20));
                }
            }
            // Remove bootloader global input ties for the supported functions.
            fpioa.tie_en[0].modify(|r, w| w.bits(r.bits() & !0xff0c_0000));
            fpioa.tie_en[1].modify(|r, w| w.bits(r.bits() & !0x00ff_ffff));
        }
        Self {
            regs: RefCell::new(Registers { gpio, fpioa }),
            pads: Cell::new(0),
            channels: Cell::new(0),
            _clocks: clocks,
        }
    }

    /// Route physical IO `PAD` to GPIOHS `CHANNEL` as an input.
    pub fn gpio<const CHANNEL: u8, const PAD: u8>(
        &self,
        pull: Pull,
    ) -> Result<Pin<'_, 'c, Input>, PinError> {
        if CHANNEL >= 32 {
            return Err(PinError::InvalidChannel);
        }
        if self.channels.get() & (1 << CHANNEL) != 0 {
            return Err(PinError::ChannelInUse);
        }
        self.claim_pad(PAD)?;
        self.channels.set(self.channels.get() | (1 << CHANNEL));
        let pin = Pin::new(self, CHANNEL, PAD);
        pin.configure_input(pull);
        Ok(pin)
    }

    pub(crate) fn route(&self, pad: u8, function: u8) -> Result<Route<'_, 'c>, PinError> {
        self.route_config(pad, function, false)
    }
    pub(crate) fn route_input(&self, pad: u8, function: u8) -> Result<Route<'_, 'c>, PinError> {
        self.route_config(pad, function, true)
    }
    pub(crate) fn route_spi_data(&self, pad: u8, function: u8) -> Result<Route<'_, 'c>, PinError> {
        let route = self.route_config(pad, function, true)?;
        // SPI data-line enables are active low, unlike UART/GPIO. Match the
        // documented OE_INV/IE_INV settings so D0 drives and D1 receives.
        self.regs.borrow_mut().fpioa.io[pad as usize]
            .write(|w| unsafe { w.bits(spi_data_bits(function)) });
        Ok(route)
    }
    pub(crate) fn route_i2c(&self, pad: u8, function: u8) -> Result<Route<'_, 'c>, PinError> {
        let route = self.route_config(pad, function, true)?;
        // SAFETY: owned pad. I2C uses dynamic output enable, input enable,
        // pull-up and slew limiting (PAD_DI bit 31 is read-only).
        self.regs.borrow_mut().fpioa.io[pad as usize]
            .write(|w| unsafe { w.bits(0x0099_1000 | u32::from(function)) });
        Ok(route)
    }
    fn route_config(&self, pad: u8, function: u8, input: bool) -> Result<Route<'_, 'c>, PinError> {
        self.claim_pad(pad)?;
        {
            let regs = self.regs.borrow_mut();
            for io in &regs.fpioa.io {
                if io.read().bits() & 255 == u32::from(function) {
                    // SAFETY: disconnect duplicate inherited routes of this owned function.
                    io.write(|w| unsafe { w.bits(20) });
                }
            }
            // SAFETY: function fits the 256-entry tie table; allocated pad is valid.
            unsafe {
                regs.fpioa.tie_en[usize::from(function) / 32]
                    .modify(|r, w| w.bits(r.bits() & !(1u32 << (function % 32))));
                regs.fpioa.io[pad as usize]
                    .write(|w| w.bits(route_bits(function, input, !input, Pull::Floating)));
            }
        }
        Ok(Route { io: self, pad })
    }

    pub(crate) fn claim_pad(&self, pad: u8) -> Result<(), PinError> {
        if pad >= 48 {
            return Err(PinError::InvalidPad);
        }
        if self.pads.get() & (1 << pad) != 0 {
            return Err(PinError::PadInUse);
        }
        self.pads.set(self.pads.get() | (1 << pad));
        Ok(())
    }

    pub(crate) fn release_pad(&self, pad: u8) {
        // SAFETY: pad is a previously validated allocation; disconnect output.
        self.regs.borrow_mut().fpioa.io[pad as usize].write(|w| unsafe { w.bits(20) });
        self.pads.set(self.pads.get() & !(1 << pad));
    }

    pub(crate) fn release_channel(&self, channel: u8) {
        self.channels.set(self.channels.get() & !(1 << channel));
    }
}

pub(crate) struct Route<'a, 'c> {
    io: &'a Io<'c>,
    pad: u8,
}
impl Drop for Route<'_, '_> {
    fn drop(&mut self) {
        self.io.release_pad(self.pad);
    }
}

fn spi_data_bits(function: u8) -> u32 {
    0x00b0_3f00 | u32::from(function)
}

pub(crate) fn route_bits(function: u8, input: bool, output: bool, pull: Pull) -> u32 {
    u32::from(function)
        | if output { 0xf00 | (1 << 12) } else { 0 }
        | if input { (1 << 20) | (1 << 23) } else { 0 }
        | match pull {
            Pull::Floating => 0,
            Pull::Up => 1 << 16,
            Pull::Down => 1 << 17,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routing_has_correct_function_direction_and_pull() {
        assert_eq!(route_bits(19, false, true, Pull::Floating), 0x1f13);
        assert_eq!(route_bits(18, true, false, Pull::Up), 0x910012);
        assert_eq!(route_bits(55, true, false, Pull::Down), 0x920037);
        assert_eq!(spi_data_bits(4), 0x00b0_3f04);
        assert_eq!(spi_data_bits(71), 0x00b0_3f47);
    }
}
