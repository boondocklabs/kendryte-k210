//! Live pretrained UltraFace camera inference with LCD overlay and FPS timing.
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
#[link_section = ".dma.camera"]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.camera-spare"]
static mut FRAME_SPARE: kendryte_k210::camera::FrameBuffer =
    kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut DMA_WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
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
#[no_mangle]
extern "C" fn rust_main() -> ! {
    heap::init();
    use core::fmt::Write;
    use embedded_graphics::{
        mono_font::{ascii::FONT_6X10, MonoTextStyle},
        prelude::*,
        primitives::{PrimitiveStyle, Rectangle},
        text::Text,
    };
    use k210_burn::ultraface::{Detection, Runtime};
    use kendryte_k210::{
        camera::Camera,
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::Dma,
        io::Io,
        kpu::Kpu,
        lcd::{Color, Lcd, MaixDockBus, SharedDataBus},
        pac,
        serial::Serial,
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
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    let mut runtime = Runtime::new(unsafe { &mut *core::ptr::addr_of_mut!(ARENA) }, unsafe {
        &mut *core::ptr::addr_of_mut!(SCRATCH)
    })
    .unwrap();
    let shared = SharedDataBus::new(p.DVP);
    let bus = MaixDockBus::new_shared(p.SPI0, &shared, &io, &clocks, 15_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    let mut dma = Dma::new(
        p.DMAC,
        unsafe { &mut *core::ptr::addr_of_mut!(DMA_WORKSPACE) },
        &clocks,
    )
    .unwrap();
    let mut camera = Camera::new_gc0328(
        &shared,
        p.I2C2,
        &io,
        &clocks,
        unsafe { &mut *core::ptr::addr_of_mut!(FRAME) },
        &mut delay,
    )
    .unwrap();
    camera.set_mirror_flip(true, true).unwrap();
    let mut camera = camera
        .into_pipeline(unsafe { &mut *core::ptr::addr_of_mut!(FRAME_SPARE) })
        .unwrap();
    writeln!(uart, "ULTRAFACE LIVE START KPU={}\r", kpu.frequency().0).unwrap();
    let mut frame_number = 0u32;
    let mut window_start = cycles();
    let mut window_frames = 0u32;
    loop {
        let start = cycles();
        let mut frame = camera.capture().unwrap();
        let captured = cycles();
        let input = runtime.input_mut();
        for y in 0..128 {
            for x in 0..128 {
                let pixel = frame.pixel(40 + x * 240 / 128, y * 240 / 128).unwrap();
                let at = (y * 128 + x) * 3;
                input[at] = (u32::from(pixel >> 11) * 255 / 31) as u8;
                input[at + 1] = (u32::from((pixel >> 5) & 63) * 255 / 63) as u8;
                input[at + 2] = (u32::from(pixel & 31) * 255 / 31) as u8;
            }
        }
        let converted = cycles();
        if let Err(error) = runtime.invoke(&mut k210_burn::QuantizedKpu::new(&mut kpu)) {
            writeln!(uart, "ULTRAFACE LIVE FAIL {:?}\r", error).unwrap();
            loop {
                core::hint::spin_loop();
            }
        }
        let inferred = cycles();
        let mut faces = [Detection::EMPTY; 32];
        let count = runtime.decode(0.5, &mut faces).unwrap();
        let decoded = cycles();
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
        let drawn = cycles();
        lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
            .unwrap();
        let displayed = cycles();
        frame_number += 1;
        window_frames += 1;
        if frame_number <= 3 || frame_number.is_multiple_of(16) {
            let hz = u64::from(clocks.cpu().0);
            let us = |a: u64, b: u64| b.wrapping_sub(a) * 1_000_000 / hz;
            let fps_x10 = u64::from(window_frames) * hz * 10 / displayed.wrapping_sub(window_start);
            writeln!(uart,"ULTRAFACE LIVE frame={} faces={} fps_x10={} capture={} convert={} infer={} decode={} draw={} lcd={} us\r",
                frame_number,count,fps_x10,us(start,captured),us(captured,converted),us(converted,inferred),us(inferred,decoded),us(decoded,drawn),us(drawn,displayed)).unwrap();
            window_start = cycles();
            window_frames = 0;
            if frame_number == 48 {
                writeln!(uart, "ULTRAFACE LIVE END\r").unwrap();
            }
        }
    }
}
