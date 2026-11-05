//! Real MNIST kmodel v3 on the live GC0328 feed, SRAM boot only.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(any(target_arch = "riscv64", test))]
#[path = "support/mnist.rs"]
mod mnist;
#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.camera"]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut DMA: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
static mut KPU: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
static MODEL: &[u8] = include_bytes!("../models/mnist.kmodel");

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use embedded_graphics::{
        mono_font::{ascii::FONT_10X20, ascii::FONT_6X10, MonoTextStyle},
        pixelcolor::raw::RawU16,
        prelude::*,
        primitives::{PrimitiveStyle, Rectangle},
        text::Text,
    };
    use kendryte_k210::{
        camera::Camera,
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::Dma,
        io::Io,
        kmodel::{Model, Runtime},
        kpu::Kpu,
        lcd::{Color, Lcd, MaixDockBus, SharedDataBus},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    // The loader need not start PLL1. Use oscillator bypass, without changing
    // CPU or camera/LCD clocks; both KPU and AI SRAM then run at 26 MHz.
    p.SYSCTL.pll1.modify(|r, w| unsafe {
        w.bits((r.bits() | (1 << 23) | (1 << 25) | (1 << 21)) & !(1 << 20))
    });
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nK210 KMODEL CAMERA MNIST\r").unwrap();
    let model = Model::load(MODEL).unwrap_or_else(|e| {
        writeln!(uart, "FAIL: model load {:?}\r", e).unwrap();
        panic!("model");
    });
    writeln!(
        uart,
        "PASS KMODEL v3 layers={} memory={} input=28x28x1\r",
        model.layer_count(),
        model.memory_required()
    )
    .unwrap();
    let mut memory = [0u8; 14112];
    let mut runtime = Runtime::new(model, &mut memory).unwrap();
    // SAFETY: startup parks hart 1; each static uncached allocation is handed
    // exclusively to its driver and never accessed through another alias.
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    let mut probabilities = [0f32; 10];
    let samples = include_bytes!("../tests/data/mnist-images.bin");
    let labels = include_bytes!("../tests/data/mnist-labels.bin");
    for i in 0..8 {
        runtime
            .run(&mut kpu, &samples[i * 784..(i + 1) * 784])
            .unwrap_or_else(|e| {
                writeln!(uart, "FAIL: inference sample={} {:?}\r", i, e).unwrap();
                panic!("inference");
            });
        runtime.output_f32(0, &mut probabilities).unwrap();
        let (class, confidence) = prediction(&probabilities);
        writeln!(
            uart,
            "MNIST sample={} expected={} predicted={} confidence={}\r",
            i,
            labels[i],
            class,
            (confidence * 1000.0) as u32
        )
        .unwrap();
        if class != usize::from(labels[i]) {
            writeln!(uart, "FAIL: labeled model prediction\r").unwrap();
            panic!("prediction");
        }
    }
    writeln!(uart, "PASS KMODEL labeled samples 8/8\r").unwrap();
    let data = SharedDataBus::new(p.DVP);
    let bus = MaixDockBus::new_shared(p.SPI0, &data, &io, &clocks, 10_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    let mut dma = Dma::new(
        p.DMAC,
        unsafe { &mut *core::ptr::addr_of_mut!(DMA) },
        &clocks,
    )
    .unwrap();
    let mut camera = Camera::new_gc0328(
        &data,
        p.I2C2,
        &io,
        &clocks,
        unsafe { &mut *core::ptr::addr_of_mut!(FRAME) },
        &mut delay,
    )
    .unwrap();
    let mut gray = [0u8; 784];
    let mut input = [0u8; 784];
    let mut frames = 0u32;
    loop {
        let start = cycles();
        let mut frame = camera.capture().unwrap();
        // Average each 6x6 block of the central 168x168 crop into 28x28 luma.
        for y in 0..28 {
            for x in 0..28 {
                let mut sum = 0u32;
                for yy in 0..6 {
                    for xx in 0..6 {
                        let p = frame.pixel(76 + x * 6 + xx, 36 + y * 6 + yy).unwrap();
                        let r = u32::from(p >> 11) * 255 / 31;
                        let g = u32::from((p >> 5) & 63) * 255 / 63;
                        let b = u32::from(p & 31) * 255 / 31;
                        sum += (77 * r + 150 * g + 29 * b) >> 8;
                    }
                }
                gray[y * 28 + x] = (sum / 36) as u8;
            }
        }
        let has_digit = mnist::prepare(&gray, &mut input);
        runtime.run(&mut kpu, &input).unwrap_or_else(|e| {
            writeln!(uart, "FAIL: camera model {:?}\r", e).unwrap();
            panic!("model");
        });
        runtime.output_f32(0, &mut probabilities).unwrap();
        let (class, confidence) = prediction(&probabilities);
        Rectangle::new(Point::new(75, 35), Size::new(170, 170))
            .into_styled(PrimitiveStyle::with_stroke(Color::YELLOW, 1))
            .draw(&mut frame)
            .unwrap();
        Rectangle::new(Point::new(0, 0), Size::new(320, 25))
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(&mut frame)
            .unwrap();
        let mut label = Label::new();
        if has_digit {
            write!(label, "DIGIT {}  {}%", class, (confidence * 100.0) as u32).unwrap();
        } else {
            write!(label, "SHOW ONE DIGIT").unwrap();
        }
        Text::new(
            label.as_str(),
            Point::new(6, 20),
            MonoTextStyle::new(&FONT_10X20, Color::WHITE),
        )
        .draw(&mut frame)
        .unwrap();
        // Compose every overlay into the captured image before the single
        // DMA transfer. Camera pixels can never flash through the UI bars.
        frame
            .draw_iter((0..56 * 56).map(|p| {
                let g = u16::from(input[(p / 56 / 2) * 28 + (p % 56 / 2)]);
                let rgb = ((g * 31 / 255) << 11) | ((g * 63 / 255) << 5) | (g * 31 / 255);
                Pixel(
                    Point::new(5 + (p % 56) as i32, 174 + (p / 56) as i32),
                    RawU16::new(rgb).into(),
                )
            }))
            .unwrap();
        Rectangle::new(Point::new(0, 230), Size::new(320, 10))
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(&mut frame)
            .unwrap();
        Text::new(
            "BLACK DIGIT ON WHITE / INSIDE BOX",
            Point::new(4, 239),
            MonoTextStyle::new(&FONT_6X10, Color::WHITE),
        )
        .draw(&mut frame)
        .unwrap();
        lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
            .unwrap();
        frames += 1;
        let elapsed = cycles().wrapping_sub(start);
        if frames <= 3 || frames % 8 == 0 {
            writeln!(
                uart,
                "INFER frame={} digit={} confidence={} ink={} input_hash={:08x} ms={}\r",
                frames,
                class,
                (confidence * 1000.0) as u32,
                has_digit,
                input.iter().fold(2166136261u32, |h, &x| (h ^ u32::from(x))
                    .wrapping_mul(16777619)),
                elapsed * 1000 / u64::from(clocks.cpu().0)
            )
            .unwrap();
        }
        if frames == 3 {
            writeln!(
                uart,
                "PASS KMODEL live camera inference\r\nREADY echo: MNIST camera running\r"
            )
            .unwrap();
        }
        while let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
#[cfg(target_arch = "riscv64")]
fn prediction(values: &[f32; 10]) -> (usize, f32) {
    values
        .iter()
        .copied()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap()
}
#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let value;
    unsafe {
        core::arch::asm!("rdcycle {}",out(reg)value,options(nomem,nostack));
    }
    value
}
#[cfg(target_arch = "riscv64")]
struct Label {
    bytes: [u8; 48],
    used: usize,
}
#[cfg(target_arch = "riscv64")]
impl Label {
    fn new() -> Self {
        Self {
            bytes: [0; 48],
            used: 0,
        }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.used]).unwrap()
    }
}
#[cfg(target_arch = "riscv64")]
impl core::fmt::Write for Label {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if self.used + s.len() > 48 {
            return Err(core::fmt::Error);
        }
        self.bytes[self.used..self.used + s.len()].copy_from_slice(s.as_bytes());
        self.used += s.len();
        Ok(())
    }
}
