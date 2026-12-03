//! Maix Dock microphone -> FFT -> Micro Speech -> LCD path.
#![no_std]
#![no_main]

#[path = "support/heap.rs"]
mod heap;
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;

use core::fmt::Write;
use embedded_graphics::{
    mono_font::{ascii::FONT_10X20, MonoTextStyle},
    prelude::*,
    text::Text,
};
use k210_burn::micro_speech::{best_label, frontend::Frontend, infer, Scratch, INPUT_LEN};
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

#[link_section = ".dma"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
static mut AUDIO: [i16; 16_000] = [0; 16_000];
static mut FEATURES: [i8; INPUT_LEN] = [-128; INPUT_LEN];
static mut SCRATCH: Scratch = Scratch::new();

#[no_mangle]
extern "C" fn rust_main() -> ! {
    heap::init();
    let p = pac::Peripherals::take().unwrap();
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
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    let bus = MaixDockBus::new(p.SPI0, p.DVP, &io, &clocks, 10_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    lcd.clear(Color::BLACK).unwrap();
    let style = MonoTextStyle::new(&FONT_10X20, Color::CYAN);
    Text::new("MICRO SPEECH", Point::new(10, 30), style)
        .draw(&mut lcd)
        .unwrap();
    Text::new("YES / NO", Point::new(10, 55), style)
        .draw(&mut lcd)
        .unwrap();
    writeln!(uart, "MICRO_SPEECH boot cpu={}\r", clocks.cpu().0).unwrap();
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let audio = unsafe { &mut *core::ptr::addr_of_mut!(AUDIO) };
    let features = unsafe { &mut *core::ptr::addr_of_mut!(FEATURES) };
    let scratch = unsafe { &mut *core::ptr::addr_of_mut!(SCRATCH) };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    dma.set_timeout_us(500_000).unwrap();
    let mut fft = Fft::new(p.FFT, &clocks);
    let mut apu = Apu::new(p.APU, p.I2S0, &clocks);
    let _mic = MaixDockMic::new(&io).unwrap();
    let rate = apu.configure_receiver(16_000, 1).unwrap();
    apu.select_direction(0).unwrap();
    apu.set_decimation(1, 1, 16).unwrap();
    apu.set_gain(1024).unwrap();
    writeln!(uart, "MICRO_SPEECH mic_rate={}\r", rate.0).unwrap();
    let mut frontend = Frontend::new();
    let mut capture = [0i16; 512];
    let mut window = [0i16; 480];
    let mut shaped = [0i16; 512];
    let mut fft_input = [Complex::default(); 512];
    let mut fft_output = [Complex::default(); 512];
    let mut spectrum = [(0i16, 0i16); 257];
    let mut source_index = 0u64;
    let mut output_tick = 0u64;
    let mut output_index = 0usize;
    let mut next_frame = 480usize;
    let mut frame_count = 0usize;
    let mut old_sample = 0i16;
    apu.reset_paths();
    apu.clear_ready(Status {
        directions_ready: true,
        voice_ready: true,
    });
    apu.start_voice(1);
    loop {
        if let Err(error) = apu.read_voice(&mut dma, &mut capture) {
            writeln!(uart, "MICRO_SPEECH capture error {:?}\r", error).unwrap();
            apu.stop();
            apu.reset_paths();
            apu.clear_ready(Status {
                directions_ready: true,
                voice_ready: true,
            });
            apu.start_voice(1);
            frontend.reset();
            features.fill(-128);
            source_index = 0;
            output_tick = 0;
            output_index = 0;
            next_frame = 480;
            frame_count = 0;
            old_sample = 0;
            continue;
        }
        for &current in &capture {
            let current_tick = source_index * 128;
            while output_tick <= current_tick {
                let fraction =
                    (output_tick.saturating_sub(current_tick.saturating_sub(128))) as i32;
                let sample = i32::from(old_sample)
                    + (i32::from(current) - i32::from(old_sample)) * fraction / 128;
                audio[output_index % 16_000] = sample as i16;
                output_index += 1;
                output_tick += 125;
                if output_index == next_frame {
                    for i in 0..480 {
                        window[i] = audio[(output_index - 480 + i) % 16_000];
                    }
                    let shift = Frontend::prepare(&window, &mut shaped);
                    for i in 0..512 {
                        fft_input[i] = Complex::new(shaped[i], 0);
                    }
                    fft.transform(
                        &mut dma,
                        &fft_input,
                        &mut fft_output,
                        Config {
                            shift_mask: 0x1ff,
                            ..Config::forward()
                        },
                    )
                    .unwrap();
                    for i in 0..257 {
                        spectrum[i] = (fft_output[i].re, fft_output[i].im);
                    }
                    let feature = frontend.transform(&spectrum, shift);
                    features.copy_within(40.., 0);
                    features[INPUT_LEN - 40..].copy_from_slice(&feature);
                    frame_count += 1;
                    next_frame += 320;
                    if frame_count >= 49 && frame_count.is_multiple_of(10) {
                        let scores = infer(features, scratch);
                        let (label, score) = best_label(&scores);
                        writeln!(
                            uart,
                            "MICRO_SPEECH {} score={} all={:?}\r",
                            label, score, scores
                        )
                        .unwrap();
                        lcd.fill_rect(10, 70, 300, 30, Color::BLACK).unwrap();
                        let display = if score >= 180 { label } else { "listening" };
                        Text::new(display, Point::new(10, 90), style)
                            .draw(&mut lcd)
                            .unwrap();
                    }
                }
            }
            old_sample = current;
            source_index += 1;
        }
    }
}
