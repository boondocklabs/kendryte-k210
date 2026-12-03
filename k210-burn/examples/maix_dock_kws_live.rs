//! Maix Dock microphone -> MLPerf Tiny MFCC -> KPU DS-CNN -> LCD.
#![no_std]
#![no_main]
extern crate alloc;

#[path = "support/heap.rs"]
mod heap;
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;

use alloc::format;
use core::{convert::Infallible, fmt::Write};
use embedded_graphics::{
    draw_target::DrawTarget,
    mono_font::{ascii::FONT_10X20, MonoTextStyle},
    pixelcolor::IntoStorage,
    prelude::*,
    text::Text,
};
use k210_burn::mlperf_tiny::{frontend::Frontend, Runtime, INPUT_LEN};
use kendryte_k210::{
    apu::{Apu, MaixDockMic, Status},
    clock::{Clocks, Hertz},
    delay::Delay,
    dma::Dma,
    io::Io,
    kpu::Kpu,
    lcd::{Color, Lcd, MaixDockBus},
    pac,
    serial::Serial,
};

#[link_section = ".dma"]
static mut DMA_WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[link_section = ".dma.kpu"]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
static mut AUDIO: [i16; 16_000] = [0; 16_000];
static mut CLIP: [i16; 16_000] = [0; 16_000];
static mut FEATURES: [i8; INPUT_LEN] = [0; INPUT_LEN];
static mut RUNTIME: Runtime = Runtime::new();
const STATUS_WIDTH: usize = 220;
const STATUS_HEIGHT: usize = 56;
const STATUS_WORDS: usize = STATUS_WIDTH * STATUS_HEIGHT / 2;
const LOGO_WIDTH: usize = 240;
const LOGO_HEIGHT: usize = 76;
const LOGO_WORDS: usize = LOGO_WIDTH * LOGO_HEIGHT / 2;
static BURN_LOGO: &[u8; LOGO_WIDTH * LOGO_HEIGHT * 2] =
    include_bytes!("../models/mlperf-tiny/burn-wordmark-240x76.rgb565");
#[repr(C, align(64))]
struct StatusFrame {
    words: [u32; LOGO_WORDS],
}
#[link_section = ".dma.lcd"]
static mut STATUS_FRAME: StatusFrame = StatusFrame {
    words: [0; LOGO_WORDS],
};

struct StatusCanvas<'a> {
    words: &'a mut [u32],
}

impl OriginDimensions for StatusCanvas<'_> {
    fn size(&self) -> Size {
        Size::new(STATUS_WIDTH as u32, STATUS_HEIGHT as u32)
    }
}

impl DrawTarget for StatusCanvas<'_> {
    type Color = Color;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x < 0
                || point.y < 0
                || point.x as usize >= STATUS_WIDTH
                || point.y as usize >= STATUS_HEIGHT
            {
                continue;
            }
            let position = point.y as usize * STATUS_WIDTH + point.x as usize;
            let word = &mut self.words[position / 2];
            let color = u32::from(color.into_storage());
            if position.is_multiple_of(2) {
                *word = (*word & 0x0000_ffff) | (color << 16);
            } else {
                *word = (*word & 0xffff_0000) | color;
            }
        }
        Ok(())
    }
}

const LABELS: [&str; 12] = [
    "down", "go", "left", "no", "off", "on", "right", "stop", "up", "yes", "silence", "unknown",
];

fn cycles() -> u64 {
    let value;
    unsafe { core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack)) };
    value
}

#[no_mangle]
extern "C" fn rust_main() -> ! {
    heap::init();
    let p = pac::Peripherals::take().unwrap();
    // The microphone needs PLL2's crystal input while the KPU uses PLL1.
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
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap()
        .with_kpu_pll_390mhz()
        .unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    let bus = MaixDockBus::new(p.SPI0, p.DVP, &io, &clocks, 10_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    lcd.clear(Color::BLACK).unwrap();
    let title = MonoTextStyle::new(&FONT_10X20, Color::CYAN);
    let text = MonoTextStyle::new(&FONT_10X20, Color::WHITE);
    Text::new("MLPERF TINY KWS", Point::new(85, 110), title)
        .draw(&mut lcd)
        .unwrap();
    Text::new("warming up...", Point::new(50, 160), text)
        .draw(&mut lcd)
        .unwrap();

    let mut dma = Dma::new(
        p.DMAC,
        unsafe { &mut *core::ptr::addr_of_mut!(DMA_WORKSPACE) },
        &clocks,
    )
    .unwrap();
    dma.set_timeout_us(500_000).unwrap();
    let frame = unsafe { &mut *core::ptr::addr_of_mut!(STATUS_FRAME) };
    for (word, pixels) in frame.words[..LOGO_WORDS]
        .iter_mut()
        .zip(BURN_LOGO.as_chunks::<4>().0)
    {
        *word = u32::from_be_bytes([pixels[0], pixels[1], pixels[2], pixels[3]]);
    }
    lcd.blit_words_dma(
        40,
        6,
        LOGO_WIDTH as u16,
        LOGO_HEIGHT as u16,
        &frame.words[..LOGO_WORDS],
        &mut dma,
    )
    .unwrap();
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    let kpu_hz = kpu.frequency().0;
    let mut backend = k210_burn::QuantizedKpu::new(&mut kpu);
    let runtime = unsafe { &mut *core::ptr::addr_of_mut!(RUNTIME) };
    let audio = unsafe { &mut *core::ptr::addr_of_mut!(AUDIO) };
    let clip = unsafe { &mut *core::ptr::addr_of_mut!(CLIP) };
    let features = unsafe { &mut *core::ptr::addr_of_mut!(FEATURES) };
    let mut frontend = Frontend::new();
    let reference_wav = include_bytes!("../models/micro-speech/yes_1000ms.wav");
    let reference_mfcc = include_bytes!("../models/mlperf-tiny/fixtures/yes_mfcc_reference.bin");
    for (sample, bytes) in clip.iter_mut().zip(reference_wav[44..].as_chunks::<2>().0) {
        *sample = i16::from_le_bytes([bytes[0], bytes[1]]);
    }
    frontend.extract(clip, features);
    let mismatches = features
        .iter()
        .zip(reference_mfcc)
        .filter(|(actual, expected)| **actual as u8 != **expected)
        .count();
    let fixture_scores = runtime.infer(&mut backend, features).unwrap();
    writeln!(
        uart,
        "KWS MFCC fixture mismatches={}/490 yes_score={}\r",
        mismatches, fixture_scores[9]
    )
    .unwrap();
    let mut apu = Apu::new(p.APU, p.I2S0, &clocks);
    let _mic = MaixDockMic::new(&io).unwrap();
    let rate = apu.configure_receiver(16_000, 1).unwrap();
    apu.select_direction(0).unwrap();
    apu.set_decimation(1, 1, 16).unwrap();
    apu.set_gain(1024).unwrap();
    writeln!(
        uart,
        "KWS LIVE mic_rate={} cpu={} kpu={}\r",
        rate.0,
        clocks.cpu().0,
        kpu_hz
    )
    .unwrap();
    let mut capture = [0i16; 512];
    let mut source_index = 0u64;
    let mut output_tick = 0u64;
    let mut output_index = 0usize;
    let mut next_infer = 16_000usize;
    let mut old_sample = 0i16;
    let mut inference_count = 0usize;
    let mut last_display = "";
    let mut last_score_bucket = u8::MAX;
    apu.reset_paths();
    apu.clear_ready(Status {
        directions_ready: true,
        voice_ready: true,
    });
    apu.start_voice(1);
    loop {
        if let Err(error) = apu.read_voice(&mut dma, &mut capture) {
            writeln!(uart, "KWS LIVE capture error {:?}\r", error).unwrap();
            apu.stop();
            apu.reset_paths();
            apu.clear_ready(Status {
                directions_ready: true,
                voice_ready: true,
            });
            apu.start_voice(1);
            source_index = 0;
            output_tick = 0;
            output_index = 0;
            next_infer = 16_000;
            old_sample = 0;
            continue;
        }
        for &current in &capture {
            let current_tick = source_index * 128;
            while output_tick <= current_tick {
                let fraction = output_tick.saturating_sub(current_tick.saturating_sub(128)) as i32;
                let sample = i32::from(old_sample)
                    + (i32::from(current) - i32::from(old_sample)) * fraction / 128;
                audio[output_index % 16_000] = sample as i16;
                output_index += 1;
                output_tick += 125;
            }
            old_sample = current;
            source_index += 1;
        }
        if output_index >= next_infer {
            next_infer = output_index + 3_200; // 5 predictions/second.
            for i in 0..16_000 {
                clip[i] = audio[(output_index + i) % 16_000];
            }
            let started = cycles();
            frontend.extract(clip, features);
            let frontend_us =
                cycles().wrapping_sub(started) * 1_000_000 / u64::from(clocks.cpu().0);
            let started = cycles();
            let scores = runtime.infer(&mut backend, features).unwrap();
            let infer_us = cycles().wrapping_sub(started) * 1_000_000 / u64::from(clocks.cpu().0);
            let mut best = 0;
            for i in 1..scores.len() {
                if scores[i] > scores[best] {
                    best = i;
                }
            }
            inference_count += 1;
            writeln!(
                uart,
                "KWS LIVE #{} class={} score={} frontend_us={} infer_us={}\r",
                inference_count, LABELS[best], scores[best], frontend_us, infer_us
            )
            .unwrap();
            let display = if best < 10 && scores[best] >= 160 {
                LABELS[best]
            } else {
                "listening..."
            };
            let score_bucket = if best < 10 && scores[best] >= 160 {
                scores[best] / 16
            } else {
                0
            };
            if display != last_display || score_bucket != last_score_bucket {
                let frame = unsafe { &mut *core::ptr::addr_of_mut!(STATUS_FRAME) };
                frame.words[..STATUS_WORDS].fill(0);
                let mut canvas = StatusCanvas {
                    words: &mut frame.words[..STATUS_WORDS],
                };
                Text::new(display, Point::new(0, 22), title)
                    .draw(&mut canvas)
                    .unwrap();
                if score_bucket != 0 {
                    let line = format!("confidence {}%", u32::from(scores[best]) * 100 / 255);
                    Text::new(&line, Point::new(0, 50), text)
                        .draw(&mut canvas)
                        .unwrap();
                }
                lcd.blit_words_dma(
                    50,
                    135,
                    STATUS_WIDTH as u16,
                    STATUS_HEIGHT as u16,
                    &frame.words[..STATUS_WORDS],
                    &mut dma,
                )
                .unwrap();
                last_display = display;
                last_score_bucket = score_bucket;
            }
            if inference_count == 1 {
                writeln!(uart, "READY KWS live microphone\r").unwrap();
            }
        }
    }
}
