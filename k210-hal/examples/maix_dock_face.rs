//! YOLOv2 face detection on the live GC0328 feed, SRAM boot only.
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
#[link_section = ".dma.camera2"]
static mut FRAME2: kendryte_k210::camera::FrameBuffer =
    kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.rgb1"]
static mut RGB1: kendryte_k210::camera::RgbBuffer = kendryte_k210::camera::RgbBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.rgb2"]
static mut RGB2: kendryte_k210::camera::RgbBuffer = kendryte_k210::camera::RgbBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut DMA: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
static mut KPU: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
static MODEL: &[u8] = include_bytes!("../models/face.kmodel");

#[cfg(target_arch = "riscv64")]
static mut INPUT: [u8; 320 * 240 * 3] = [0; 320 * 240 * 3];
#[cfg(target_arch = "riscv64")]
static mut MEMORY: [u8; 45000] = [0; 45000];
#[cfg(target_arch = "riscv64")]
static mut REFERENCE_MEMORY: [u8; 45000] = [0; 45000];
#[cfg(target_arch = "riscv64")]
static mut OUTPUT: [f32; kendryte_k210::yolo::OUTPUT_ELEMENTS] =
    [0.0; kendryte_k210::yolo::OUTPUT_ELEMENTS];
#[cfg(target_arch = "riscv64")]
static mut CANDIDATES: [kendryte_k210::yolo::Detection; kendryte_k210::yolo::CANDIDATES] =
    [kendryte_k210::yolo::Detection::EMPTY; kendryte_k210::yolo::CANDIDATES];

#[cfg(target_arch = "riscv64")]
static mut MULTILOAD_WEIGHTS: [u8; 65536] = [0; 65536];

#[cfg(target_arch = "riscv64")]
#[repr(C, align(256))]
struct ModelStorage([core::mem::MaybeUninit<u8>; 388864]);
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.model"]
static mut MODEL_STORAGE: ModelStorage = ModelStorage([core::mem::MaybeUninit::uninit(); 388864]);

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use embedded_graphics::{
        mono_font::{ascii::FONT_6X10, MonoTextStyle},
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
        yolo::{Detection, FaceDetector},
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap()
        .with_kpu_pll_390mhz()
        .unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nK210 YOLOV2 FACE CAMERA\r").unwrap();
    // SAFETY: static storage is initialized once, including final DMA burst
    // padding, then permanently borrowed as immutable model bytes. No cached
    // alias is used; hardware parameters remain valid even after a timeout.
    let model_bytes = unsafe {
        let target = &mut *core::ptr::addr_of_mut!(MODEL_STORAGE);
        for byte in &mut target.0 {
            byte.write(0);
        }
        core::ptr::copy_nonoverlapping(
            MODEL.as_ptr(),
            target.0.as_mut_ptr().cast::<u8>(),
            MODEL.len(),
        );
        core::slice::from_raw_parts(target.0.as_ptr().cast::<u8>(), target.0.len())
    };
    let model = Model::load_static_uncached(model_bytes).unwrap_or_else(|e| {
        writeln!(uart, "FAIL: model load {:?}\r", e).unwrap();
        panic!("model");
    });
    let input_width = model.input_tensor().width();
    let input_height = model.input_tensor().height();
    let output_len = input_width / 16 * (input_height / 16) * 30;
    writeln!(
        uart,
        "PASS FACE model v3 layers={} memory={} input={}x{}x3\r",
        model.layer_count(),
        model.memory_required(),
        input_width,
        input_height
    )
    .unwrap();
    // SAFETY: hart 1 is parked. Each static CPU buffer is borrowed once, for
    // this program's lifetime; only the CPU accesses these cached allocations.
    let (memory, input, output, candidates) = unsafe {
        (
            &mut *core::ptr::addr_of_mut!(MEMORY),
            &mut *core::ptr::addr_of_mut!(INPUT),
            &mut *core::ptr::addr_of_mut!(OUTPUT),
            &mut *core::ptr::addr_of_mut!(CANDIDATES),
        )
    };
    let mut runtime = Runtime::new(model, memory).unwrap();
    // SAFETY: separately reserved static CPU workspace, borrowed once. The
    // reference path checks direct parameter fetches against relocated copies.
    let reference_memory = unsafe { &mut *core::ptr::addr_of_mut!(REFERENCE_MEMORY) };
    let mut reference = Runtime::new(Model::load(MODEL).unwrap(), reference_memory).unwrap();
    let detector = FaceDetector::new(0.5, 0.3).unwrap();
    let mut detections = [Detection::EMPTY; 16];
    // SAFETY: startup parks hart 1; each static uncached allocation is handed
    // exclusively to its driver and never accessed through another alias.
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    // Check every channel across all three weight loads against exact sums
    // before trusting the pretrained network's later pointwise convolutions.
    {
        use kendryte_k210::kpu::{
            Activation, BatchNorm, Conv2d, Kernel, Pool, Quantization, Tensor,
        };
        // SAFETY: this static is borrowed once; Kpu copies it into its own
        // permanently reserved uncached workspace before accessing hardware.
        let weights = unsafe { &mut *core::ptr::addr_of_mut!(MULTILOAD_WEIGHTS) };
        for oc in 0..256 {
            for ic in 0..256 {
                weights[oc * 256 + ic] = u8::from(ic < oc % 32 + 1);
            }
        }
        let rgb_shape = Tensor::new(0, 320, 4, 3).unwrap();
        let bytes = rgb_shape.elements();
        for (i, value) in input[..bytes].iter_mut().enumerate() {
            *value = (i * 13) as u8;
        }
        kpu.upload(rgb_shape, &input[..bytes]).unwrap();
        kpu.download(rgb_shape, &mut input[bytes..2 * bytes])
            .unwrap();
        if input[..bytes] != input[bytes..2 * bytes] {
            writeln!(uart, "FAIL: RGB word upload readback\r").unwrap();
            panic!("RGB upload");
        }
        writeln!(uart, "PASS FACE KPU RGB word upload 3840 exact bytes\r").unwrap();
        let shape = Tensor::new(0, 20, 15, 256).unwrap();
        let conv = Conv2d::new(shape, 0x40000, 256, Kernel::Pointwise, Pool::None).unwrap();
        input[..shape.elements()].fill(1);
        kpu.upload(shape, &input[..shape.elements()]).unwrap();
        kpu.convolve(
            conv,
            weights,
            &[BatchNorm::identity(); 256],
            &Activation::relu(),
            Quantization::default(),
        )
        .unwrap_or_else(|e| {
            writeln!(uart, "FAIL: multi-load execution {:?}\r", e).unwrap();
            panic!("multi-load");
        });
        kpu.download(conv.output(), &mut input[..shape.elements()])
            .unwrap();
        for (i, &value) in input[..shape.elements()].iter().enumerate() {
            let expected = (i / 300 % 32 + 1) as u8;
            if value != expected {
                writeln!(
                    uart,
                    "FAIL: multi-load index={} expected={} actual={}\r",
                    i, expected, value
                )
                .unwrap();
                panic!("multi-load result");
            }
        }
        writeln!(
            uart,
            "PASS FACE KPU multi-load 65536 weights / 3 loads / 76800 exact outputs\r"
        )
        .unwrap();
    }
    writeln!(
        uart,
        "CLOCK cpu={} kpu={}\r",
        clocks.cpu().0,
        kpu.frequency().0
    )
    .unwrap();
    let data = SharedDataBus::new(p.DVP);
    let bus = MaixDockBus::new_shared(p.SPI0, &data, &io, &clocks, 15_000_000).unwrap();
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
    .unwrap()
    .into_rgb_pipeline(
        unsafe { &mut *core::ptr::addr_of_mut!(FRAME2) },
        unsafe { &mut *core::ptr::addr_of_mut!(RGB1) },
        unsafe { &mut *core::ptr::addr_of_mut!(RGB2) },
    )
    .unwrap();
    let mut frames = 0u32;
    let mut window_start = cycles();
    let mut window_frames = 0u32;
    loop {
        let start = cycles();
        let mut frame = camera.capture().unwrap();
        let captured = cycles();
        let hash = |frame: &kendryte_k210::camera::Frame<'_>| {
            frame
                .packed_words()
                .iter()
                .fold(2166136261u32, |h, &w| (h ^ w).wrapping_mul(16777619))
        };
        let isolated = if frames < 3 { Some(hash(&frame)) } else { None };
        // DVP produces unquantized planar RGB888 alongside the RGB565 display
        // frame. No CPU resizing or RGB565 expansion is needed.
        let camera_input = frame.rgb888().unwrap();
        let input_hash = camera_input
            .iter()
            .step_by(97)
            .fold(2166136261u32, |h, &x| {
                (h ^ u32::from(x)).wrapping_mul(16777619)
            });
        let converted = cycles();
        runtime.run(&mut kpu, camera_input).unwrap_or_else(|e| {
            writeln!(uart, "FAIL: face inference {:?}\r", e).unwrap();
            panic!("inference");
        });
        let inferred = cycles();
        if frames == 0 {
            reference.run(&mut kpu, camera_input).unwrap();
            if runtime.output(0).unwrap() != reference.output(0).unwrap() {
                writeln!(
                    uart,
                    "FAIL: resident model differs from relocated reference\r"
                )
                .unwrap();
                panic!("model equivalence");
            }
            writeln!(
                uart,
                "PASS FACE resident model 9000 floats bit-identical to reference\r"
            )
            .unwrap();
        }
        if let Some(before) = isolated {
            if before != hash(&frame) {
                writeln!(
                    uart,
                    "FAIL: completed frame changed during parallel capture\r"
                )
                .unwrap();
                panic!("pipeline isolation");
            }
        }
        runtime.output_f32(0, &mut output[..output_len]).unwrap();
        let count = detector
            .decode(&output[..output_len], candidates, &mut detections)
            .unwrap();
        let decoded = cycles();
        for &face in &detections[..count] {
            let (x, y, w, h) = face.rectangle(320, 240);
            if w == 0 || h == 0 {
                continue;
            }
            Rectangle::new(Point::new(x as i32, y as i32), Size::new(w, h))
                .into_styled(PrimitiveStyle::with_stroke(Color::YELLOW, 2))
                .draw(&mut frame)
                .unwrap();
            let mut label = Label::new();
            write!(label, "FACE {}%", (face.confidence * 100.0) as u32).unwrap();
            let label_y = y.saturating_sub(11).max(14);
            Rectangle::new(
                Point::new(x as i32, label_y as i32),
                Size::new(54.min(320 - x), 11),
            )
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(&mut frame)
            .unwrap();
            Text::new(
                label.as_str(),
                Point::new(x as i32, label_y as i32 + 9),
                MonoTextStyle::new(&FONT_6X10, Color::YELLOW),
            )
            .draw(&mut frame)
            .unwrap();
        }
        Rectangle::new(Point::zero(), Size::new(320, 13))
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(&mut frame)
            .unwrap();
        let mut label = Label::new();
        write!(label, "YOLOv2 FACES: {}", count).unwrap();
        Text::new(
            label.as_str(),
            Point::new(4, 10),
            MonoTextStyle::new(&FONT_6X10, Color::WHITE),
        )
        .draw(&mut frame)
        .unwrap();
        // Send the finished frame once: no camera pixels flash through labels.
        let rendered = cycles();
        lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
            .unwrap();
        frames += 1;
        window_frames += 1;
        let elapsed = cycles().wrapping_sub(start);
        if frames <= 3 || frames % 30 == 0 {
            let fps_x10 = u64::from(window_frames) * u64::from(clocks.cpu().0) * 10
                / cycles().wrapping_sub(window_start);
            writeln!(uart, "RATE fps_x10={} frames={}\r", fps_x10, window_frames).unwrap();
            window_start = cycles();
            window_frames = 0;
            let us = |a: u64, b: u64| b.wrapping_sub(a) * 1_000_000 / u64::from(clocks.cpu().0);
            writeln!(
                uart,
                "TIMING capture={} convert={} infer={} decode={} draw={} lcd={} us\r",
                us(start, captured),
                us(captured, converted),
                us(converted, inferred),
                us(inferred, decoded),
                us(decoded, rendered),
                us(rendered, start.wrapping_add(elapsed))
            )
            .unwrap();
            writeln!(
                uart,
                "FACE frame={} count={} best={} input_hash={:08x} ms={}\r",
                frames,
                count,
                if count == 0 {
                    0
                } else {
                    (detections[0].confidence * 1000.0) as u32
                },
                input_hash,
                elapsed * 1000 / u64::from(clocks.cpu().0)
            )
            .unwrap();
            for face in &detections[..count] {
                let (x, y, w, h) = face.rectangle(320, 240);
                writeln!(
                    uart,
                    "BOX x={} y={} w={} h={} score={}\r",
                    x,
                    y,
                    w,
                    h,
                    (face.confidence * 1000.0) as u32
                )
                .unwrap();
            }
        }
        if frames == 3 {
            writeln!(
                uart,
                "PASS FACE pipeline buffer isolation\r\nPASS FACE live camera inference\r\nREADY echo: YOLOv2 face camera running\r"
            )
            .unwrap();
        }
        while let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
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
