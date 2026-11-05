//! Embassy full-resolution YOLOv2 faces: async RGB pipeline, KPU and LCD DMA.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.camera")]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.camera2")]
static mut FRAME2: kendryte_k210::camera::FrameBuffer =
    kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.rgb1")]
static mut RGB1: kendryte_k210::camera::RgbBuffer = kendryte_k210::camera::RgbBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.rgb2")]
static mut RGB2: kendryte_k210::camera::RgbBuffer = kendryte_k210::camera::RgbBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut DMA: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.kpu")]
static mut KPU: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
static MODEL: &[u8] = include_bytes!("../../k210-hal/models/face.kmodel");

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
#[unsafe(link_section = ".dma.model")]
static mut MODEL_STORAGE: ModelStorage = ModelStorage([core::mem::MaybeUninit::uninit(); 388864]);

#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.lcd")]
static mut LCD: kendryte_k210::lcd::FrameBuffer = kendryte_k210::lcd::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        fmt::Write as _,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            camera::Camera,
            clock::{Clocks, Hertz},
            delay::Delay,
            dma::Dma,
            gpio::{Output, Pin},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::{Io, Pull},
            kmodel::{Model, Runtime},
            kpu::Kpu,
            lcd::{Color, Lcd, MaixDockBus, SharedDataBus},
            pac,
            serial::Serial,
            yolo::{Detection, FaceDetector},
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
    use embedded_hal::digital::{OutputPin, PinState};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    // SAFETY: the installed dispatcher services sources 24,25,27,28 on hart 0.
    unsafe impl interrupt::Binding<hal::dma::InterruptHandler> for Irqs {}
    unsafe impl interrupt::Binding<hal::camera::InterruptHandler> for Irqs {}
    unsafe impl interrupt::Binding<hal::kpu::InterruptHandler> for Irqs {}
    unsafe extern "C" {
        fn hal_trap_entry();
    }
    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _: usize, _: usize) {
        match interrupt::decode_cause(cause) {
            #[cfg(feature = "dual-hart")]
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            Cause::External => {
                let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = plic.claim().unwrap() {
                    match claim.source().id() {
                        24 => hal::camera::InterruptHandler::on_interrupt(),
                        25 => hal::kpu::InterruptHandler::on_interrupt(),
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("unexpected PLIC source"),
                    }
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    use super::{Label, micros};
    use embedded_graphics::{
        mono_font::{MonoTextStyle, ascii::FONT_6X10},
        prelude::*,
        primitives::{PrimitiveStyle, Rectangle},
        text::Text,
    };
    fn enable_source(id: u8) {
        critical_section::with(|_| {
            let p = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
            let s = Source::new(id).unwrap();
            p.set_priority(s, 3).unwrap();
            p.enable(s);
        });
    }
    fn mask_source(id: u8) {
        critical_section::with(|_| {
            unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() }
                .disable(Source::new(id).unwrap());
        });
    }
    #[embassy_kendryte::task]
    async fn heartbeat(mut led: Pin<'static, 'static, Output>) {
        loop {
            Timer::after_millis(2).await;
            let n = BEATS.fetch_add(1, Ordering::Relaxed);
            if n.is_multiple_of(250) {
                led.set_low().unwrap();
            }
            if n % 250 == 125 {
                led.set_high().unwrap();
            }
        }
    }
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::SPI0, pac::DVP, pac::I2C2, pac::KPU),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut uart: Serial<'static, 'static>,
        dma: Dma<'static, 'static>,
    ) {
        let (spi0, dvp, i2c, kpu_token) = peripherals;
        let mut dma = dma.into_async(Irqs);
        let mut delay = Delay::new(clocks);
        writeln!(uart, "\r\nK210 EMBASSY FACE CAMERA\r").unwrap();
        // SAFETY: static storage is initialized once, including final DMA burst
        // padding, then permanently borrowed as immutable model bytes. No cached
        // alias is used; hardware parameters remain valid even after a timeout.
        let model_bytes = unsafe {
            let target = &mut *core::ptr::addr_of_mut!(super::MODEL_STORAGE);
            for byte in &mut target.0 {
                byte.write(0);
            }
            core::ptr::copy_nonoverlapping(
                super::MODEL.as_ptr(),
                target.0.as_mut_ptr().cast::<u8>(),
                super::MODEL.len(),
            );
            core::slice::from_raw_parts(target.0.as_ptr().cast::<u8>(), target.0.len())
        };
        assert_eq!(
            &model_bytes[..super::MODEL.len()],
            super::MODEL,
            "resident model copy differs"
        );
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
                &mut *core::ptr::addr_of_mut!(super::MEMORY),
                &mut *core::ptr::addr_of_mut!(super::INPUT),
                &mut *core::ptr::addr_of_mut!(super::OUTPUT),
                &mut *core::ptr::addr_of_mut!(super::CANDIDATES),
            )
        };
        let mut runtime = Runtime::new(model, memory).unwrap();
        // SAFETY: separately reserved static CPU workspace, borrowed once. The
        // reference path checks direct parameter fetches against relocated copies.
        let reference_memory = unsafe { &mut *core::ptr::addr_of_mut!(super::REFERENCE_MEMORY) };
        let mut reference =
            Runtime::new(Model::load(super::MODEL).unwrap(), reference_memory).unwrap();
        let detector = FaceDetector::new(0.5, 0.3).unwrap();
        let mut detections = [Detection::EMPTY; 16];
        // SAFETY: startup parks hart 1; each static uncached allocation is handed
        // exclusively to its driver and never accessed through another alias.
        let mut kpu = Kpu::new(
            kpu_token,
            unsafe { &mut *core::ptr::addr_of_mut!(super::KPU) },
            clocks,
            &mut delay,
        )
        .unwrap();
        for (i, b) in input.iter_mut().enumerate() {
            *b = (i.wrapping_mul(13) ^ (i / 256)) as u8;
        }
        reference.run(&mut kpu, input).unwrap();
        let mut kpu = kpu.into_async(Irqs).unwrap();
        enable_source(25);
        with_timeout(
            Duration::from_secs(1),
            runtime.run_async(&mut kpu, &mut dma, input),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            runtime.output(0).unwrap(),
            reference.output(0).unwrap(),
            "async differs from blocking golden"
        );
        writeln!(uart, "PASS EMBASSY FACE async/blocking model equivalence\r").unwrap();
        // Check every channel across all three weight loads against exact sums
        // before trusting the pretrained network's later pointwise convolutions.
        {
            use kendryte_k210::kpu::{
                Activation, BatchNorm, Conv2d, Kernel, Pool, Quantization, Tensor,
            };
            // SAFETY: this static is borrowed once; Kpu copies it into its own
            // permanently reserved uncached workspace before accessing hardware.
            let weights = unsafe { &mut *core::ptr::addr_of_mut!(super::MULTILOAD_WEIGHTS) };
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
            .await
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
        let data = SharedDataBus::new(dvp);
        // Faster pixel streams; Async LCD keeps commands/arguments at <=10 MHz.
        let bus = MaixDockBus::new_shared(spi0, &data, io, clocks, 15_000_000).unwrap();
        let staging = unsafe { &mut *core::ptr::addr_of_mut!(super::LCD) };
        let mut lcd = with_timeout(
            Duration::from_secs(2),
            Lcd::new_async(bus, staging, &mut dma, &mut embassy_time::Delay),
        )
        .await
        .unwrap()
        .unwrap();
        with_timeout(Duration::from_millis(500), lcd.clear(&mut dma, Color::BLUE))
            .await
            .unwrap()
            .unwrap();
        writeln!(uart, "DISPLAY blue splash sent\r").unwrap();
        Timer::after_millis(500).await;
        let mut camera = Camera::new_gc0328(
            &data,
            i2c,
            io,
            clocks,
            unsafe { &mut *core::ptr::addr_of_mut!(super::FRAME) },
            &mut delay,
        )
        .unwrap()
        .into_rgb_pipeline(
            unsafe { &mut *core::ptr::addr_of_mut!(super::FRAME2) },
            unsafe { &mut *core::ptr::addr_of_mut!(super::RGB1) },
            unsafe { &mut *core::ptr::addr_of_mut!(super::RGB2) },
        )
        .unwrap()
        .into_async(Irqs)
        .unwrap();
        enable_source(24);
        with_timeout(
            Duration::from_millis(500),
            lcd.clear(&mut dma, Color::GREEN),
        )
        .await
        .unwrap()
        .unwrap();
        writeln!(uart, "DISPLAY green splash after camera init\r").unwrap();
        Timer::after_millis(500).await;
        assert!(
            with_timeout(Duration::from_millis(1), camera.capture())
                .await
                .is_err()
        );
        writeln!(uart, "PASS EMBASSY FACE cancelled capture collection\r").unwrap();
        let mut progress = (0u32, 0u32, 0u32);
        let mut frames = 0u32;
        let mut window_start = micros();
        let mut window_frames = 0u32;
        loop {
            let start = micros();
            let mut frame = with_timeout(Duration::from_secs(2), camera.capture())
                .await
                .unwrap()
                .unwrap();
            let captured = micros();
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
            let converted = micros();
            if frames == 0 {
                mask_source(25);
                assert!(
                    with_timeout(
                        Duration::from_millis(2),
                        runtime.run_async(&mut kpu, &mut dma, camera_input)
                    )
                    .await
                    .is_err()
                );
                assert!(matches!(
                    runtime.output(0),
                    Err(hal::kmodel::Error::OutputIndex)
                ));
                enable_source(25);
                with_timeout(Duration::from_secs(1), kpu.finish_pending())
                    .await
                    .unwrap()
                    .unwrap();
                writeln!(uart, "PASS EMBASSY FACE cancelled inference collection\r").unwrap();
            }
            with_timeout(
                Duration::from_secs(1),
                runtime.run_async(&mut kpu, &mut dma, camera_input),
            )
            .await
            .unwrap()
            .unwrap_or_else(|e| {
                writeln!(uart, "FAIL: face inference {:?}\r", e).unwrap();
                panic!("inference");
            });
            let inferred = micros();
            if frames == 0 {
                with_timeout(
                    Duration::from_secs(1),
                    reference.run_async(&mut kpu, &mut dma, camera_input),
                )
                .await
                .unwrap()
                .unwrap();
                let input_after = camera_input
                    .iter()
                    .step_by(97)
                    .fold(2166136261u32, |h, &x| {
                        (h ^ u32::from(x)).wrapping_mul(16777619)
                    });
                assert_eq!(
                    input_hash, input_after,
                    "RGB input changed during inference"
                );
                if runtime.output(0).unwrap() != reference.output(0).unwrap() {
                    let actual = runtime.output(0).unwrap();
                    let expected = reference.output(0).unwrap();
                    let mut differences = 0;
                    for (i, (a, b)) in actual
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(expected.as_chunks::<4>().0.iter())
                        .enumerate()
                    {
                        if a != b {
                            if differences < 12 {
                                writeln!(
                                    uart,
                                    "DIFF index={} direct={} copied={}\r",
                                    i,
                                    f32::from_le_bytes(*a),
                                    f32::from_le_bytes(*b)
                                )
                                .unwrap();
                            }
                            differences += 1;
                        }
                    }
                    writeln!(uart,"FAIL: resident/reference differences={} input={:08x}/{:08x} frame_hash={:?}/{:08x} dvp={:?} kpu_irq={}\r",differences,input_hash,input_after,isolated,hash(&frame),hal::camera::interrupt_counts(),hal::kpu::interrupt_count()).unwrap();
                    panic!("model equivalence");
                }
                writeln!(
                    uart,
                    "PASS FACE resident model 9000 floats bit-identical to reference\r"
                )
                .unwrap();
            }
            if let Some(before) = isolated
                && before != hash(&frame)
            {
                writeln!(
                    uart,
                    "FAIL: completed frame changed during parallel capture\r"
                )
                .unwrap();
                panic!("pipeline isolation");
            }
            runtime.output_f32(0, &mut output[..output_len]).unwrap();
            let count = detector
                .decode(&output[..output_len], candidates, &mut detections)
                .unwrap();
            let decoded = micros();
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
            let rendered = micros();
            if frames < 3 {
                writeln!(
                    uart,
                    "DISPLAY frame={} word0={:08x} text={:08x}\r",
                    frames,
                    frame.packed_words()[0],
                    frame.packed_words()[4 * 160 + 8]
                )
                .unwrap();
            }
            with_timeout(
                Duration::from_millis(500),
                lcd.blit_words_dma(&mut dma, 0, 0, 320, 240, frame.packed_words()),
            )
            .await
            .unwrap()
            .unwrap();
            frames += 1;
            window_frames += 1;
            let elapsed = micros().wrapping_sub(start);
            if frames <= 3 || frames.is_multiple_of(30) {
                let now = (
                    hal::kpu::interrupt_count(),
                    BEATS.load(Ordering::Relaxed),
                    embassy_kendryte::idle_count(),
                );
                assert!(
                    now.0.wrapping_sub(progress.0) > 0
                        && now.1.wrapping_sub(progress.1) > 0
                        && now.2.wrapping_sub(progress.2) > 0
                );
                progress = now;
                writeln!(
                    uart,
                    "ASYNC IRQ dvp={:?} kpu={} dma={} beats={} idle={}\r",
                    hal::camera::interrupt_counts(),
                    now.0,
                    hal::dma::interrupt_count(),
                    now.1,
                    now.2
                )
                .unwrap();
                let fps_x10 =
                    u64::from(window_frames) * 10_000_000 / micros().wrapping_sub(window_start);
                writeln!(uart, "RATE fps_x10={} frames={}\r", fps_x10, window_frames).unwrap();
                window_start = micros();
                window_frames = 0;
                let us = |a: u64, b: u64| b.wrapping_sub(a);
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
                    "ASYNC FACE frame={} count={} best={} input_hash={:08x} ms={}\r",
                    frames,
                    count,
                    if count == 0 {
                        0
                    } else {
                        (detections[0].confidence * 1000.0) as u32
                    },
                    input_hash,
                    elapsed / 1000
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
                "PASS FACE pipeline buffer isolation\r\nPASS EMBASSY FACE live async camera/KPU/LCD\r\nREADY echo: YOLOv2 face camera running\r"
            )
            .unwrap();
            }
            while let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                while embedded_hal_nb::serial::Write::write(&mut uart, b).is_err() {
                    embassy_futures::yield_now().await;
                }
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(
            Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
                .unwrap()
                .with_kpu_pll_390mhz()
                .unwrap(),
        );
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("uart"));
        writeln!(uart, "\r\nK210 EMBASSY FACE BOOT\r").unwrap();
        let led = io
            .gpio::<0, 12>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::DMA) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for id in [27, 28] {
            let src = Source::new(id).unwrap();
            plic.set_priority(src, 3).unwrap();
            plic.enable(src);
        }
        unsafe {
            *core::ptr::addr_of_mut!(PLIC) = Some(plic);
            embassy_kendryte::init(hal::clint::Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat(led).unwrap());
            s.spawn(run((p.SPI0, p.DVP, p.I2C2, p.KPU), clocks, io, uart, dma).unwrap());
        })
    }
}

#[cfg(target_arch = "riscv64")]
fn micros() -> u64 {
    embassy_time::Instant::now().as_micros()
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
