//! Static LCD layout diagnostic: continuous DMA versus polling explicit rows.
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
#[link_section = ".dma.camera"]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();

#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[repr(C, align(64))]
struct Staging([core::mem::MaybeUninit<u32>; 9600]);
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.staging"]
static mut STAGING: Staging = Staging([core::mem::MaybeUninit::uninit(); 9600]);

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use embedded_graphics::{
        mono_font::{ascii::FONT_6X10, MonoTextStyle},
        pixelcolor::{raw::RawU16, IntoStorage},
        prelude::*,
        text::Text,
    };
    use kendryte_k210::{
        camera::Camera,
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::Dma,
        io::Io,
        lcd::{Color, Lcd, MaixDockBus, SharedDataBus},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    let data = SharedDataBus::new(p.DVP);
    let bus = MaixDockBus::new_shared(p.SPI0, &data, &io, &clocks, 10_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    // SAFETY: single hart, static buffer exclusively owned by Camera thereafter.
    let buffer = unsafe { &mut *core::ptr::addr_of_mut!(FRAME) };
    // SAFETY: exclusive static allocations, uncached and linker-reserved.
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let staging = unsafe { &mut *core::ptr::addr_of_mut!(STAGING) };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    let mut camera = Camera::new_gc0328(&data, p.I2C2, &io, &clocks, buffer, &mut delay).unwrap();
    let frame = camera.capture().unwrap();
    lcd.clear(Color::BLACK).unwrap_or_else(|error| {
        writeln!(uart, "FAIL LCD clear {:?}\r", error).unwrap();
        panic!("LCD transfer");
    });
    // Identical generated pattern: horizontal/vertical grid, color ramps,
    // and a diagonal. No sensor data or framebuffer stride involved here.
    let pattern = |x: usize, y: usize| -> Color {
        let p = if x % 16 == 0 || y % 16 == 0 || x == y * 2 {
            0xffff
        } else {
            (((x / 5) as u16 & 31) << 11) | (((y * 2) as u16 & 63) << 5) | ((x + y) as u16 & 31)
        };
        RawU16::new(p).into()
    };
    for i in 0..160 * 64 / 2 {
        staging.0[i].write(
            (u32::from(pattern((i * 2) % 160, (i * 2) / 160).into_storage()) << 16)
                | u32::from(pattern((i * 2 + 1) % 160, (i * 2 + 1) / 160).into_storage()),
        );
    }
    // SAFETY: every selected word initialized above; DMA completes before reuse.
    let words =
        unsafe { core::slice::from_raw_parts(staging.0.as_ptr().cast::<u32>(), 160 * 64 / 2) };
    lcd.blit_words_dma(0, 24, 160, 64, words, &mut dma)
        .unwrap_or_else(|e| {
            writeln!(uart, "FAIL DMA pattern {:?}\r", e).unwrap();
            panic!("DMA");
        });
    for y in 0..64 {
        lcd.blit_iter(160, 24 + y as u16, 160, 1, (0..160).map(|x| pattern(x, y)))
            .unwrap();
    }
    // Identical downsampled camera image on each side; remains frozen.
    for i in 0..160 * 120 / 2 {
        let a = i * 2;
        let b = a + 1;
        staging.0[i].write(
            (u32::from(frame.pixel((a % 160) * 2, (a / 160) * 2).unwrap()) << 16)
                | u32::from(frame.pixel((b % 160) * 2, (b / 160) * 2).unwrap()),
        );
    }
    // SAFETY: all selected words initialized and remain borrowed through DMA.
    let words = unsafe { core::slice::from_raw_parts(staging.0.as_ptr().cast::<u32>(), 9600) };
    lcd.blit_words_dma(0, 104, 160, 120, words, &mut dma)
        .unwrap_or_else(|e| {
            writeln!(uart, "FAIL DMA camera {:?}\r", e).unwrap();
            panic!("DMA");
        });
    for y in 0..120 {
        lcd.blit_iter(
            160,
            104 + y as u16,
            160,
            1,
            (0..160).map(|x| RawU16::new(frame.pixel(x * 2, y * 2).unwrap()).into()),
        )
        .unwrap();
    }
    let style = MonoTextStyle::new(&FONT_6X10, Color::WHITE);
    Text::new("DMA", Point::new(40, 15), style)
        .draw(&mut lcd)
        .unwrap();
    Text::new("EXPLICIT ROWS", Point::new(200, 15), style)
        .draw(&mut lcd)
        .unwrap();
    Text::new("STATIC CAMERA / SAME FRAME", Point::new(50, 238), style)
        .draw(&mut lcd)
        .unwrap();
    writeln!(
        uart,
        "PASS CAMERA layout diagnostic loaded\r\nREADY echo: static DMA left / ROWS right\r"
    )
    .unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
