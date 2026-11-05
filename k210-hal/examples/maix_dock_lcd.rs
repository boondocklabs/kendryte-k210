//! SRAM demo for the standard 320×240 Maix Dock ST7789 display.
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
    use embedded_graphics::{
        mono_font::{ascii::FONT_10X20, MonoTextStyle},
        prelude::*,
        primitives::{PrimitiveStyle, Rectangle},
        text::Text,
    };
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        io::Io,
        lcd::{Color, Lcd, MaixDockBus, Rotation},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks =
        Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap_or_else(|_| panic!("clocks"));
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(
        uart,
        "\r\nK210 HAL MAIX DOCK LCD TEST cpu={}\r",
        clocks.cpu().0
    )
    .unwrap();
    let bus = MaixDockBus::new(p.SPI0, p.DVP, &io, &clocks, 10_000_000)
        .unwrap_or_else(|_| panic!("LCD bus"));
    writeln!(uart, "LCD WR clock={} Hz\r", bus.frequency()).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap_or_else(|_| panic!("LCD init"));
    for rotation in [
        Rotation::Landscape,
        Rotation::Portrait,
        Rotation::LandscapeFlipped,
        Rotation::PortraitFlipped,
    ] {
        lcd.set_rotation(rotation).unwrap();
        lcd.clear(Color::BLACK).unwrap();
        let size = lcd.dimensions();
        lcd.fill_rect(
            size.width as u16 - 1,
            size.height as u16 - 1,
            1,
            1,
            Color::WHITE,
        )
        .unwrap();
    }
    lcd.set_rotation(Rotation::Landscape).unwrap();
    lcd.clear(Color::BLACK).unwrap();
    for (i, color) in [
        Color::RED,
        Color::GREEN,
        Color::BLUE,
        Color::CYAN,
        Color::MAGENTA,
        Color::YELLOW,
        Color::WHITE,
        Color::BLACK,
    ]
    .into_iter()
    .enumerate()
    {
        lcd.fill_rect((i * 40) as u16, 60, 40, 140, color).unwrap();
    }
    Rectangle::new(Point::new(0, 59), Size::new(320, 142))
        .into_styled(PrimitiveStyle::with_stroke(Color::WHITE, 1))
        .draw(&mut lcd)
        .unwrap();
    let style = MonoTextStyle::new(&FONT_10X20, Color::WHITE);
    Text::new("K210 RUST HAL", Point::new(16, 25), style)
        .draw(&mut lcd)
        .unwrap();
    Text::new("MAIX DOCK / ST7789", Point::new(16, 47), style)
        .draw(&mut lcd)
        .unwrap();
    Text::new("320x240 RGB565", Point::new(16, 226), style)
        .draw(&mut lcd)
        .unwrap();
    writeln!(uart,"PASS LCD init, rotations, RGB565 fills and graphics text\r\nREADY echo: LCD demo remains visible\r").unwrap();
    nb::block!(embedded_hal_nb::serial::Write::flush(&mut uart)).unwrap();
    loop {
        if let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, byte)).unwrap();
        }
    }
}
