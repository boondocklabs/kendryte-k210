//! Live microphone -> APU -> hardware FFT -> LCD spectrum.
//! Run with `cargo run --release --features hardware-examples --example
//! maix_dock_spectrum --target riscv64imac-unknown-none-elf`; the Cargo target
//! runner expects the installed `kprog` binary on `PATH`.
//! For an XIP flash boot, see the instructions in `hardware/flash-validation.md`.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(any(target_arch = "riscv64", test))]
#[path = "support/spectrum.rs"]
mod spectrum;
#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use embedded_graphics::{
        mono_font::{
            ascii::{FONT_10X20, FONT_6X10},
            MonoTextStyle,
        },
        prelude::*,
        text::Text,
    };
    use kendryte_k210::{
        apu::{Apu, MaixDockMic, Status},
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::Dma,
        fft::{Complex, Config, Fft},
        io::Io,
        lcd::{Color, Lcd, MaixDockBus},
        pac,
        serial::Serial,
    };
    use spectrum::{BARS, HEIGHT, POINTS};
    let p = pac::Peripherals::take().unwrap();
    // This board example owns the audio peripherals: PLL2 bypass supplies 26 MHz.
    p.SYSCTL.pll2.modify(|_, w| unsafe {
        w.ckin_sel()
            .bits(0)
            .bypass()
            .set_bit()
            .out_en()
            .set_bit()
            .pwrd()
            .set_bit()
            .reset()
            .clear_bit()
    });
    let clocks =
        Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap_or_else(|_| panic!("clocks"));
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nK210 LIVE SPECTRUM cpu={}\r", clocks.cpu().0).unwrap();
    let bus = MaixDockBus::new(p.SPI0, p.DVP, &io, &clocks, 10_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    lcd.clear(Color::BLACK).unwrap();
    let white = MonoTextStyle::new(&FONT_6X10, Color::WHITE);
    Text::new(
        "LIVE AUDIO",
        Point::new(12, 22),
        MonoTextStyle::new(&FONT_10X20, Color::CYAN),
    )
    .draw(&mut lcd)
    .unwrap();
    Text::new("MIC > APU > HARDWARE FFT", Point::new(12, 37), white)
        .draw(&mut lcd)
        .unwrap();
    Text::new("512 POINTS / HANN / GAIN x8", Point::new(12, 49), white)
        .draw(&mut lcd)
        .unwrap();
    for (y, label) in [(64, "  0"), (107, "-24"), (150, "-48"), (193, "-72")] {
        Text::new(label, Point::new(0, y), white)
            .draw(&mut lcd)
            .unwrap();
    }
    lcd.fill_rect(23, 60, 1, 131, Color::new(9, 18, 9)).unwrap();
    lcd.fill_rect(23, 190, 289, 1, Color::new(9, 18, 9))
        .unwrap();
    for (x, label) in [
        (24, "0"),
        (93, "2k"),
        (167, "4k"),
        (240, "6k"),
        (286, "7.8k"),
    ] {
        Text::new(label, Point::new(x, 204), white)
            .draw(&mut lcd)
            .unwrap();
    }
    // SAFETY: unique reference to the linker-reserved, uncached NOLOAD workspace.
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    dma.set_timeout_us(500_000).unwrap();
    let mut fft = Fft::new(p.FFT, &clocks);
    let mut apu = Apu::new(p.APU, p.I2S0, &clocks);
    let _mic = MaixDockMic::new(&io).unwrap();
    let rate = apu.configure_receiver(16_000, 1).unwrap();
    apu.select_direction(0).unwrap();
    apu.set_decimation(1, 1, 16).unwrap();
    apu.set_gain(1024).unwrap();
    let mut samples = [0i16; POINTS];
    let mut input = [Complex::default(); POINTS];
    let mut output = [Complex::default(); POINTS];
    let mut heights = [0u16; BARS];
    let mut peaks = [0u16; BARS];
    let mut frames = 0u32;
    let mut clip_count = 0u32;
    let start = mtime();
    loop {
        // Capture fresh independent blocks; stop the APU while rendering to
        // avoid stale/overwritten voice buffers on the polling LCD path.
        apu.reset_paths();
        apu.clear_ready(Status {
            directions_ready: true,
            voice_ready: true,
        });
        apu.start_voice(1);
        match apu.read_voice(&mut dma, &mut samples) {
            Ok(()) => {}
            Err(error) => {
                apu.stop();
                writeln!(uart, "SPECTRUM capture retry {:?}\r", error).unwrap();
                continue;
            }
        }
        apu.stop();
        let clipped = spectrum::prepare(&samples, &mut input);
        clip_count += u32::from(clipped);
        fft.transform(
            &mut dma,
            &input,
            &mut output,
            Config {
                shift_mask: 0x1ff,
                ..Config::forward()
            },
        )
        .unwrap();
        let frame = spectrum::analyze(&output, rate.0);
        let old_heights = heights;
        let old_peaks = peaks;
        spectrum::smooth(&frame, &mut heights, &mut peaks);
        for index in 0..BARS {
            let x = 24 + index as u16 * 9;
            let color = Color::new((index as u8).min(31), 48, 31 - index as u8);
            if heights[index] > old_heights[index] {
                lcd.fill_rect(
                    x,
                    190 - heights[index],
                    7,
                    heights[index] - old_heights[index],
                    color,
                )
                .unwrap();
            } else if heights[index] < old_heights[index] {
                lcd.fill_rect(
                    x,
                    190 - old_heights[index],
                    7,
                    old_heights[index] - heights[index],
                    Color::BLACK,
                )
                .unwrap();
            }
            if old_peaks[index] > 0 && old_peaks[index] != peaks[index] {
                let background = if old_peaks[index] <= heights[index] {
                    color
                } else {
                    Color::BLACK
                };
                lcd.fill_rect(x, 190 - old_peaks[index], 7, 1, background)
                    .unwrap();
            }
            if peaks[index] > 0 {
                lcd.fill_rect(x, 190 - peaks[index], 7, 1, Color::WHITE)
                    .unwrap();
            }
        }
        frames = frames.wrapping_add(1);
        if frames == 1 || frames % 16 == 0 {
            let ticks = mtime().wrapping_sub(start);
            let fps10 = (u64::from(frames) * u64::from(clocks.cpu().0) / 5)
                .checked_div(ticks)
                .unwrap_or(0);
            let mut line = Line::new();
            write!(
                line,
                "PEAK {:4} Hz  REL {:3} dB",
                frame.peak_hz,
                frame.level_db10 / 10
            )
            .unwrap();
            lcd.fill_rect(0, 210, 320, 12, Color::BLACK).unwrap();
            Text::new(line.as_str(), Point::new(12, 220), white)
                .draw(&mut lcd)
                .unwrap();
            line.clear();
            write!(
                line,
                "{}.{:01} FPS  {} Hz  {}",
                fps10 / 10,
                fps10 % 10,
                rate.0,
                if clipped { "CLIP" } else { "    " }
            )
            .unwrap();
            lcd.fill_rect(0, 225, 320, 15, Color::BLACK).unwrap();
            Text::new(line.as_str(), Point::new(12, 237), white)
                .draw(&mut lcd)
                .unwrap();
            writeln!(
                uart,
                "SPECTRUM frame={} peak_hz={} level_db10={} fps10={} clips={} range={}..{}\r",
                frames,
                frame.peak_hz,
                frame.level_db10,
                fps10,
                clip_count,
                samples.iter().min().unwrap(),
                samples.iter().max().unwrap()
            )
            .unwrap();
        }
        if frames == 3 {
            writeln!(uart,"PASS LIVE spectrum: microphone + APU + hardware FFT + LCD\r\nREADY echo: live spectrum running\r").unwrap();
        }
        while let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, byte)).unwrap();
        }
        debug_assert!(heights.iter().all(|height| *height <= HEIGHT));
    }
}

#[cfg(target_arch = "riscv64")]
struct Line {
    bytes: [u8; 64],
    len: usize,
}
#[cfg(target_arch = "riscv64")]
impl Line {
    fn new() -> Self {
        Self {
            bytes: [0; 64],
            len: 0,
        }
    }
    fn clear(&mut self) {
        self.len = 0;
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap()
    }
}
#[cfg(target_arch = "riscv64")]
impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if self.len + s.len() > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}
#[cfg(target_arch = "riscv64")]
fn mtime() -> u64 {
    // SAFETY: aligned K210 CLINT machine-time counter, no configuration changes.
    unsafe { core::ptr::read_volatile(0x0200_bff8 as *const u64) }
}
