//! Model-only KPU benchmark for the official MLPerf Tiny KWS DS-CNN.
#![no_std]
#![no_main]
extern crate alloc;
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;
use linked_list_allocator::LockedHeap;

use alloc::format;
use core::fmt::Write;
use embedded_graphics::{
    mono_font::{
        ascii::{FONT_10X20, FONT_6X10},
        MonoTextStyle,
    },
    prelude::*,
    text::Text,
};
use k210_burn::mlperf_tiny::{Runtime, INPUT_LEN};
use kendryte_k210::{
    clock::{Clocks, Hertz},
    delay::Delay,
    io::Io,
    kpu::Kpu,
    lcd::{Color, Lcd, MaixDockBus},
    pac,
    serial::Serial,
};

#[link_section = ".dma.kpu"]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
static mut RUNTIME: Runtime = Runtime::new();
static mut TIMES: [u64; 1000] = [0; 1000];
static EVAL_DATA: &[u8; 490_000] = include_bytes!("../models/mlperf-tiny/kws-eval.bin");
static EVAL_LABELS: &[u8; 1000] = include_bytes!("../models/mlperf-tiny/kws-eval-labels.bin");
static EVAL_PREDICTIONS: &[u8; 1000] =
    include_bytes!("../models/mlperf-tiny/kws-eval-litert-predictions.bin");
#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();
static mut HEAP: [u8; 16 * 1024] = [0; 16 * 1024];

fn cycles() -> u64 {
    let value;
    unsafe {
        core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack));
    }
    value
}

#[no_mangle]
extern "C" fn rust_main() -> ! {
    unsafe {
        ALLOCATOR
            .lock()
            .init(core::ptr::addr_of_mut!(HEAP).cast::<u8>(), 16 * 1024);
    }
    let p = pac::Peripherals::take().unwrap();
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
    Text::new(
        "MLPERF TINY KWS",
        Point::new(10, 28),
        MonoTextStyle::new(&FONT_10X20, Color::CYAN),
    )
    .draw(&mut lcd)
    .unwrap();
    Text::new(
        "DS-CNN  K210 KPU",
        Point::new(10, 48),
        MonoTextStyle::new(&FONT_6X10, Color::WHITE),
    )
    .draw(&mut lcd)
    .unwrap();
    Text::new(
        "CHECKING MODEL...",
        Point::new(10, 74),
        MonoTextStyle::new(&FONT_6X10, Color::WHITE),
    )
    .draw(&mut lcd)
    .unwrap();
    lcd.fill_rect(10, 94, 300, 10, Color::new(6, 12, 6))
        .unwrap();
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    let runtime = unsafe { &mut *core::ptr::addr_of_mut!(RUNTIME) };
    writeln!(
        uart,
        "KWS BENCH start cpu={} kpu={}\r",
        clocks.cpu().0,
        kpu.frequency().0
    )
    .unwrap();
    let mut backend = k210_burn::QuantizedKpu::new(&mut kpu);
    for (label, bytes) in [
        (
            "zero",
            include_bytes!("../models/mlperf-tiny/fixtures/zero.bin").as_slice(),
        ),
        (
            "ramp",
            include_bytes!("../models/mlperf-tiny/fixtures/ramp.bin").as_slice(),
        ),
        (
            "steps",
            include_bytes!("../models/mlperf-tiny/fixtures/steps.bin").as_slice(),
        ),
    ] {
        let input = unsafe { &*(bytes.as_ptr() as *const [i8; INPUT_LEN]) };
        let started = cycles();
        match runtime.infer(&mut backend, input) {
            Ok(scores) => {
                let elapsed = cycles().wrapping_sub(started);
                let mut best = 0usize;
                for i in 1..scores.len() {
                    if scores[i] > scores[best] {
                        best = i;
                    }
                }
                writeln!(
                    uart,
                    "KWS FIXTURE {} class={} cycles={} scores={:?}\r",
                    label, best, elapsed, scores
                )
                .unwrap();
            }
            Err(e) => {
                writeln!(uart, "KWS FAIL {:?}\r", e).unwrap();
                loop {
                    core::hint::spin_loop();
                }
            }
        }
    }
    let input = unsafe {
        &*(include_bytes!("../models/mlperf-tiny/fixtures/zero.bin").as_ptr()
            as *const [i8; INPUT_LEN])
    };
    let mut times = [0u64; 21];
    for elapsed in &mut times {
        let started = cycles();
        runtime.infer(&mut backend, input).unwrap();
        *elapsed = cycles().wrapping_sub(started);
    }
    times[1..].sort_unstable();
    let median = times[11];
    let us = median * 1_000_000 / u64::from(clocks.cpu().0);
    writeln!(
        uart,
        "KWS MODEL_ONLY median_cycles={} median_us={} min_cycles={} max_cycles={} n=20\r",
        median, us, times[1], times[20]
    )
    .unwrap();
    lcd.fill_rect(10, 62, 300, 20, Color::BLACK).unwrap();
    Text::new(
        "EVALUATING 1000 INPUTS",
        Point::new(10, 74),
        MonoTextStyle::new(&FONT_6X10, Color::WHITE),
    )
    .draw(&mut lcd)
    .unwrap();
    let times = unsafe { &mut *core::ptr::addr_of_mut!(TIMES) };
    let mut correct = 0usize;
    let mut mismatches = 0usize;
    for i in 0..1000 {
        let bytes = &EVAL_DATA[i * INPUT_LEN..(i + 1) * INPUT_LEN];
        let input = unsafe { &*(bytes.as_ptr() as *const [i8; INPUT_LEN]) };
        let started = cycles();
        let scores = runtime.infer(&mut backend, input).unwrap();
        times[i] = cycles().wrapping_sub(started);
        let mut best = 0usize;
        for class in 1..scores.len() {
            if scores[class] > scores[best] {
                best = class;
            }
        }
        correct += usize::from(best as u8 == EVAL_LABELS[i]);
        mismatches += usize::from(best as u8 != EVAL_PREDICTIONS[i]);
        if (i + 1) % 100 == 0 {
            // Rendering follows the timed inference, so LCD work is excluded
            // from each model-only latency sample.
            lcd.fill_rect(10, 94, ((i + 1) * 300 / 1000) as u16, 10, Color::GREEN)
                .unwrap();
            lcd.fill_rect(10, 115, 300, 18, Color::BLACK).unwrap();
            let progress = format!("{}/1000  CORRECT {}", i + 1, correct);
            Text::new(
                &progress,
                Point::new(10, 127),
                MonoTextStyle::new(&FONT_6X10, Color::WHITE),
            )
            .draw(&mut lcd)
            .unwrap();
        }
    }
    times.sort_unstable();
    let eval_median = times[500];
    writeln!(uart,"KWS EVAL correct={}/1000 litert_mismatches={} median_cycles={} median_us={} p90_us={} p99_us={}\r",
        correct,mismatches,eval_median,eval_median*1_000_000/u64::from(clocks.cpu().0),
        times[899]*1_000_000/u64::from(clocks.cpu().0),
        times[989]*1_000_000/u64::from(clocks.cpu().0)).unwrap();
    lcd.fill_rect(10, 62, 300, 20, Color::BLACK).unwrap();
    let passed = correct >= 900 && mismatches == 0;
    Text::new(
        if passed {
            "QUALITY PASS"
        } else {
            "CHECK RESULTS"
        },
        Point::new(10, 77),
        MonoTextStyle::new(
            &FONT_10X20,
            if passed { Color::GREEN } else { Color::YELLOW },
        ),
    )
    .draw(&mut lcd)
    .unwrap();
    lcd.fill_rect(10, 115, 300, 100, Color::BLACK).unwrap();
    for (y, line) in [
        (136, format!("ACCURACY  {}/1000", correct)),
        (158, format!("LITERT DIFF  {}", mismatches)),
        (
            180,
            format!(
                "MEDIAN  {} us",
                eval_median * 1_000_000 / u64::from(clocks.cpu().0)
            ),
        ),
        (
            202,
            format!(
                "P99     {} us",
                times[989] * 1_000_000 / u64::from(clocks.cpu().0)
            ),
        ),
    ] {
        Text::new(
            &line,
            Point::new(10, y),
            MonoTextStyle::new(&FONT_10X20, Color::WHITE),
        )
        .draw(&mut lcd)
        .unwrap();
    }
    writeln!(uart, "READY KWS bench complete\r").unwrap();
    loop {
        core::hint::spin_loop();
    }
}
