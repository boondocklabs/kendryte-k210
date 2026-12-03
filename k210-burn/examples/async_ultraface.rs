//! Interrupt-driven camera capture overlapping KPU inference and LCD DMA.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/heap.rs"]
mod heap;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;

#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.camera")]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.camera-spare")]
static mut FRAME_SPARE: kendryte_k210::camera::FrameBuffer =
    kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut DMA_WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.kpu")]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
static mut ARENA: [u8; k210_burn::ultraface::ARENA_BYTES] = [0; k210_burn::ultraface::ARENA_BYTES];
#[cfg(target_arch = "riscv64")]
static mut SCRATCH: [u8; k210_burn::ultraface::SCRATCH_BYTES] =
    [0; k210_burn::ultraface::SCRATCH_BYTES];

#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let value;
    unsafe {
        core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack));
    }
    value
}

#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::fmt::Write;
    use embassy_kendryte::{
        hal::{
            self,
            camera::Camera,
            clock::{Clocks, Hertz},
            delay::Delay,
            dma::Dma,
            interrupt::{self, Cause, Machine, Plic, Source},
            io::Io,
            kpu::Kpu,
            lcd::{Color, Lcd, MaixDockBus, SharedDataBus},
            pac,
            serial::Serial,
        },
        Executor,
    };
    use embedded_graphics::{
        mono_font::{ascii::FONT_6X10, MonoTextStyle},
        prelude::*,
        primitives::{PrimitiveStyle, Rectangle},
        text::Text,
    };
    use k210_burn::ultraface::{Detection, Runtime};
    use static_cell::StaticCell;

    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    // SAFETY: source 24 is dispatched below before global interrupts are enabled.
    unsafe impl interrupt::Binding<hal::camera::InterruptHandler> for Irqs {}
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
                        _ => panic!("unexpected PLIC source"),
                    }
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::SPI0, pac::DVP, pac::I2C2, pac::KPU, pac::DMAC),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut uart: Serial<'static, 'static>,
    ) {
        let (spi0, dvp, i2c, kpu_token, dmac) = peripherals;
        let mut delay = Delay::new(clocks);
        let mut kpu = Kpu::new(
            kpu_token,
            unsafe { &mut *core::ptr::addr_of_mut!(super::KPU_WORKSPACE) },
            clocks,
            &mut delay,
        )
        .unwrap();
        let mut runtime = Runtime::new(
            unsafe { &mut *core::ptr::addr_of_mut!(super::ARENA) },
            unsafe { &mut *core::ptr::addr_of_mut!(super::SCRATCH) },
        )
        .unwrap();
        let shared = SharedDataBus::new(dvp);
        let bus = MaixDockBus::new_shared(spi0, &shared, io, clocks, 15_000_000).unwrap();
        let mut lcd = Lcd::new(bus, &mut delay).unwrap();
        let mut dma = Dma::new(
            dmac,
            unsafe { &mut *core::ptr::addr_of_mut!(super::DMA_WORKSPACE) },
            clocks,
        )
        .unwrap();
        let mut camera = Camera::new_gc0328(
            &shared,
            i2c,
            io,
            clocks,
            unsafe { &mut *core::ptr::addr_of_mut!(super::FRAME) },
            &mut delay,
        )
        .unwrap();
        camera.set_mirror_flip(true, true).unwrap();
        let mut camera = camera
            .into_pipeline(unsafe { &mut *core::ptr::addr_of_mut!(super::FRAME_SPARE) })
            .unwrap()
            .into_async(Irqs)
            .unwrap();
        interrupt::disable_global();
        critical_section::with(|_| {
            let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
            let source = Source::new(24).unwrap();
            plic.set_priority(source, 3).unwrap();
            plic.enable(source);
        });
        unsafe {
            interrupt::enable_global();
        }
        writeln!(uart, "ULTRAFACE PIPELINE START KPU={}\r", kpu.frequency().0).unwrap();
        let mut frame_number = 0u32;
        let mut window_start = super::cycles();
        let mut window_frames = 0u32;
        loop {
            let start = super::cycles();
            let mut frame = camera.capture().await.unwrap();
            let captured = super::cycles();
            let input = runtime.input_mut();
            let words = frame.packed_words();
            for y in 0..128 {
                let source_row = (y * 15 / 8) * 320;
                for x in 0..128 {
                    let source_index = source_row + 40 + x * 15 / 8;
                    let word = words[source_index / 2];
                    let pixel = if source_index & 1 == 0 {
                        (word >> 16) as u16
                    } else {
                        word as u16
                    };
                    let at = (y * 128 + x) * 3;
                    let red = (pixel >> 11) as u8;
                    let green = ((pixel >> 5) & 63) as u8;
                    let blue = (pixel & 31) as u8;
                    input[at] = (red << 3) | (red >> 2);
                    input[at + 1] = (green << 2) | (green >> 4);
                    input[at + 2] = (blue << 3) | (blue >> 2);
                }
            }
            let converted = super::cycles();
            if let Err(error) = runtime.invoke(&mut k210_burn::QuantizedKpu::new(&mut kpu)) {
                writeln!(uart, "ULTRAFACE PIPELINE FAIL {:?}\r", error).unwrap();
                loop {
                    core::hint::spin_loop();
                }
            }
            let inferred = super::cycles();
            let mut faces = [Detection::EMPTY; 32];
            let count = runtime.decode(0.5, &mut faces).unwrap();
            let decoded = super::cycles();
            for face in &faces[..count] {
                let left = (40.0 + face.x1 * 240.0) as i32;
                let top = (face.y1 * 240.0) as i32;
                let width = ((face.x2 - face.x1) * 240.0) as u32;
                let height = ((face.y2 - face.y1) * 240.0) as u32;
                if width > 0 && height > 0 {
                    Rectangle::new(Point::new(left, top), Size::new(width, height))
                        .into_styled(PrimitiveStyle::with_stroke(Color::YELLOW, 2))
                        .draw(&mut frame)
                        .unwrap();
                }
            }
            Rectangle::new(Point::zero(), Size::new(320, 13))
                .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
                .draw(&mut frame)
                .unwrap();
            Text::new(
                "ULTRAFACE",
                Point::new(4, 10),
                MonoTextStyle::new(&FONT_6X10, Color::WHITE),
            )
            .draw(&mut frame)
            .unwrap();
            let drawn = super::cycles();
            lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
                .unwrap();
            let displayed = super::cycles();
            frame_number += 1;
            window_frames += 1;
            if frame_number <= 3 || frame_number.is_multiple_of(16) {
                let hz = u64::from(clocks.cpu().0);
                let us = |a: u64, b: u64| b.wrapping_sub(a) * 1_000_000 / hz;
                let fps_x10 =
                    u64::from(window_frames) * hz * 10 / displayed.wrapping_sub(window_start);
                writeln!(uart,"ULTRAFACE PIPELINE frame={} faces={} fps_x10={} capture={} convert={} infer={} decode={} draw={} lcd={} us\r",
                    frame_number,count,fps_x10,us(start,captured),us(captured,converted),us(converted,inferred),us(inferred,decoded),us(decoded,drawn),us(drawn,displayed)).unwrap();
                window_start = super::cycles();
                window_frames = 0;
                if frame_number == 128 {
                    writeln!(uart, "ULTRAFACE PIPELINE END\r").unwrap();
                }
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        super::heap::init();
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(
            Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
                .unwrap()
                .with_kpu_pll_390mhz()
                .unwrap(),
        );
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("uart"));
        let plic = Plic::new(p.PLIC).unwrap();
        unsafe {
            *core::ptr::addr_of_mut!(PLIC) = Some(plic);
            embassy_kendryte::init(hal::clint::Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|spawner| {
            spawner.spawn(run((p.SPI0, p.DVP, p.I2C2, p.KPU, p.DMAC), clocks, io, uart).unwrap());
        })
    }
}
