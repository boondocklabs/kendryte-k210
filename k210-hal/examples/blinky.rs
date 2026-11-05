//! Application body for a board-specific, single-hart machine-mode runtime.
//! Physical IO12 is only an example: check your board schematic first.
#![no_std]

use core::fmt::Write;
use embedded_hal::{
    delay::DelayNs,
    digital::{OutputPin, PinState},
};
use kendryte_k210::{
    clock::{Clocks, Hertz},
    delay::Delay,
    io::{Io, Pull},
    pac,
    serial::Serial,
};

/// Call from the runtime after initializing RAM and parking hart 1.
pub fn run(peripherals: pac::Peripherals) -> ! {
    let clocks = Clocks::from_boot(peripherals.SYSCTL, Hertz(26_000_000))
        .unwrap_or_else(|_| panic!("invalid boot clock configuration"));
    let io = Io::new(peripherals.GPIOHS, peripherals.FPIOA, &clocks);
    let mut led = io
        .gpio::<0, 12>(Pull::Floating)
        .unwrap_or_else(|_| panic!("LED route unavailable"))
        .into_output(PinState::Low);
    let mut uart = Serial::new::<5, 4>(peripherals.UARTHS, &io, &clocks, 115_200)
        .unwrap_or_else(|_| panic!("UART configuration failed"));
    let mut delay = Delay::new(&clocks);
    let _ = writeln!(uart, "K210 HAL: CPU {} Hz\r", clocks.cpu().0);
    loop {
        let _ = led.set_high();
        delay.delay_ms(500);
        let _ = led.set_low();
        delay.delay_ms(500);
    }
}
