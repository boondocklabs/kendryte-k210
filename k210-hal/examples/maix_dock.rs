//! Maix Dock smoke test; boots from ROM UART or a K210 flash image copied to SRAM.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}

#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use embedded_hal::{
        delay::DelayNs,
        digital::{InputPin, OutputPin, PinState, StatefulOutputPin},
    };
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        io::{Io, PinError, Pull},
        pac,
        serial::Serial,
    };

    let p = pac::Peripherals::take().unwrap();
    let clocks =
        Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap_or_else(|_| panic!("clocks"));
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115_200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(
        uart,
        "\r\nK210 HAL MAIX DOCK SRAM TEST cpu={} baud={}\r",
        clocks.cpu().0,
        uart.baud()
    )
    .unwrap();

    let mut led = io
        .gpio::<0, 12>(Pull::Floating)
        .unwrap()
        .into_output(PinState::High);
    assert!(matches!(
        io.gpio::<0, 13>(Pull::Floating),
        Err(PinError::ChannelInUse)
    ));
    assert!(matches!(
        io.gpio::<1, 12>(Pull::Floating),
        Err(PinError::PadInUse)
    ));
    assert!(matches!(
        io.gpio::<1, 5>(Pull::Floating),
        Err(PinError::PadInUse)
    ));
    assert!(matches!(
        io.gpio::<32, 13>(Pull::Floating),
        Err(PinError::InvalidChannel)
    ));
    assert!(matches!(
        io.gpio::<1, 48>(Pull::Floating),
        Err(PinError::InvalidPad)
    ));
    led.set_low().unwrap();
    assert!(led.is_set_low().unwrap());
    delay.delay_ms(100);
    led.set_high().unwrap();
    assert!(led.is_set_high().unwrap());
    let mut input = led.into_input(Pull::Up);
    // Exercise the input trait without assuming the LED pad's electrical level.
    let level = input.is_high().unwrap();
    writeln!(
        uart,
        "PASS GPIO allocation, latch, direction; input={}\r",
        level
    )
    .unwrap();
    drop(input);
    let mut led = io
        .gpio::<0, 12>(Pull::Floating)
        .unwrap()
        .into_output(PinState::High);
    writeln!(uart, "PASS GPIO drop and reclaim\r").unwrap();

    // Compare cycle-based delays against the independent CLINT mtime counter.
    // K210 mtime ticks at CPU / 50; no CLINT configuration is changed.
    let start = mtime();
    delay.delay_ms(100);
    let elapsed = mtime().wrapping_sub(start);
    let expected = u64::from(clocks.cpu().0) / 500;
    assert!(elapsed >= expected && elapsed < expected + expected / 5);
    writeln!(
        uart,
        "PASS delay mtime_ticks={} expected={}\r",
        elapsed, expected
    )
    .unwrap();
    nb::block!(embedded_hal_nb::serial::Write::flush(&mut uart)).unwrap();
    writeln!(
        uart,
        "PASS UART flush\r\nREADY echo: send K210, receive K210\r"
    )
    .unwrap();
    nb::block!(embedded_hal_nb::serial::Write::flush(&mut uart)).unwrap();
    // Keep running until reset; LEDs blink and incoming bytes are echoed.
    loop {
        led.set_low().unwrap();
        delay.delay_ms(100);
        led.set_high().unwrap();
        delay.delay_ms(100);
        while let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, byte)).unwrap();
        }
    }
}

#[cfg(target_arch = "riscv64")]
fn mtime() -> u64 {
    // SAFETY: K210 CLINT mtime is an aligned, read-only 64-bit MMIO counter.
    unsafe { core::ptr::read_volatile(0x0200_bff8 as *const u64) }
}
