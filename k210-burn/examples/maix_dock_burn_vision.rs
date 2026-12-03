//! Live fixed-weight Burn vision model: KPU edge filters, Flex scores, LCD preview.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(target_arch = "riscv64")]
extern crate alloc;

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}

#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;

#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.camera"]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut DMA_WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();

#[cfg(target_arch = "riscv64")]
mod heap {
    use linked_list_allocator::LockedHeap;

    const SIZE: usize = 512 * 1024;
    #[repr(align(16))]
    struct Memory([u8; SIZE]);
    static mut MEMORY: Memory = Memory([0; SIZE]);

    #[global_allocator]
    static ALLOCATOR: LockedHeap = LockedHeap::empty();

    pub fn init() {
        // SAFETY: the startup parks hart 1 and this static region is handed to
        // the allocator once, before Burn makes its first allocation.
        unsafe {
            ALLOCATOR
                .lock()
                .init(core::ptr::addr_of_mut!(MEMORY.0).cast::<u8>(), SIZE);
        }
    }
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use alloc::{format, vec::Vec};
    use burn::tensor::{ops::ConvOptions, Device, Tensor, TensorData};
    use core::fmt::Write;
    use embedded_graphics::{
        mono_font::{ascii::FONT_10X20, MonoTextStyle},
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
        kpu::Kpu,
        lcd::{Color, Lcd, MaixDockBus, SharedDataBus},
        pac,
        serial::Serial,
    };

    heap::init();
    use k210_burn::{Route, Router};
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap()
        .with_kpu_pll_390mhz()
        .unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart = Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
        .unwrap_or_else(|_| panic!("UART initialization"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nBURN KPU LIVE VISION\r").unwrap();
    let kpu_workspace = unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) };
    let mut kpu = Kpu::new(p.KPU, kpu_workspace, &clocks, &mut delay).unwrap();
    let kpu_hz = kpu.frequency().0;
    let mut router = Router::new(&mut kpu);
    let device = Device::flex();
    let weights = Tensor::<4>::from_data(TensorData::new(edge_weights(), [4, 1, 3, 3]), &device);
    let options = ConvOptions::new([1, 1], [1, 1], [1, 1], 1);
    writeln!(uart, "PASS Burn model initialized, KPU clock={}\r", kpu_hz).unwrap();

    let data = SharedDataBus::new(p.DVP);
    let bus = MaixDockBus::new_shared(p.SPI0, &data, &io, &clocks, 15_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    let dma_workspace = unsafe { &mut *core::ptr::addr_of_mut!(DMA_WORKSPACE) };
    let mut dma = Dma::new(p.DMAC, dma_workspace, &clocks).unwrap();
    let camera_buffer = unsafe { &mut *core::ptr::addr_of_mut!(FRAME) };
    let mut camera =
        Camera::new_gc0328(&data, p.I2C2, &io, &clocks, camera_buffer, &mut delay).unwrap();
    writeln!(uart, "PASS Burn camera and LCD initialized\r").unwrap();

    let mut frames = 0u32;
    loop {
        let start = cycles();
        let mut frame = camera.capture().unwrap();
        // Sample the central 128x128 crop into 16x16 luminance values [0,15].
        // Three positive taps per filter keep KPU results below 255.
        let mut samples = Vec::with_capacity(16 * 16);
        for y in 0..16 {
            for x in 0..16 {
                let mut sum = 0u32;
                for yy in 0..8 {
                    for xx in 0..8 {
                        let pixel = frame.pixel(96 + x * 8 + xx, 56 + y * 8 + yy).unwrap();
                        let red = u32::from(pixel >> 11) * 255 / 31;
                        let green = u32::from((pixel >> 5) & 63) * 255 / 63;
                        let blue = u32::from(pixel & 31) * 255 / 31;
                        sum += (77 * red + 150 * green + 29 * blue) >> 8;
                    }
                }
                samples.push(((sum / 64) / 16) as f32);
            }
        }
        let input = Tensor::<4>::from_data(TensorData::new(samples, [1, 1, 16, 16]), &device);
        let (features, route) = router
            .conv2d(input, weights.clone(), None, options.clone())
            .unwrap();
        assert_eq!(route, Route::Kpu);

        // Burn Flex computes directional differences and spatial means.
        let left = features.clone().slice([0..1, 0..1, 0..16, 0..16]);
        let right = features.clone().slice([0..1, 1..2, 0..16, 0..16]);
        let top = features.clone().slice([0..1, 2..3, 0..16, 0..16]);
        let bottom = features.slice([0..1, 3..4, 0..16, 0..16]);
        let vertical: f32 = (right - left).abs().mean().into_scalar();
        let horizontal: f32 = (bottom - top).abs().mean().into_scalar();
        let label = if vertical < 1.0 && horizontal < 1.0 {
            "LOW DETAIL"
        } else if vertical > horizontal * 1.25 {
            "VERTICAL EDGE"
        } else if horizontal > vertical * 1.25 {
            "HORIZONTAL EDGE"
        } else {
            "MIXED EDGES"
        };

        Rectangle::new(Point::new(96, 56), Size::new(128, 128))
            .into_styled(PrimitiveStyle::with_stroke(Color::YELLOW, 1))
            .draw(&mut frame)
            .unwrap();
        Rectangle::new(Point::new(0, 0), Size::new(320, 28))
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(&mut frame)
            .unwrap();
        Text::new(
            label,
            Point::new(6, 21),
            MonoTextStyle::new(&FONT_10X20, Color::WHITE),
        )
        .draw(&mut frame)
        .unwrap();
        Rectangle::new(Point::new(0, 214), Size::new(320, 26))
            .into_styled(PrimitiveStyle::with_fill(Color::BLACK))
            .draw(&mut frame)
            .unwrap();
        let scores = format!(
            "V:{:02} H:{:02}  BURN + KPU",
            vertical as u32, horizontal as u32
        );
        Text::new(
            &scores,
            Point::new(6, 235),
            MonoTextStyle::new(&FONT_10X20, Color::WHITE),
        )
        .draw(&mut frame)
        .unwrap();
        lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
            .unwrap();

        frames += 1;
        if frames <= 3 || frames.is_multiple_of(16) {
            let ms = cycles().wrapping_sub(start) * 1000 / u64::from(clocks.cpu().0);
            writeln!(
                uart,
                "VISION frame={} route={:?} vertical={} horizontal={} label={} ms={}\r",
                frames,
                route,
                (vertical * 100.0) as u32,
                (horizontal * 100.0) as u32,
                label,
                ms
            )
            .unwrap();
        }
        if frames == 3 {
            writeln!(
                uart,
                "PASS Burn live camera KPU vision and LCD\r\nREADY echo: Burn vision running\r"
            )
            .unwrap();
        }
        while let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, byte)).unwrap();
        }
    }
}

#[cfg(target_arch = "riscv64")]
fn edge_weights() -> alloc::vec::Vec<f32> {
    let mut weights = alloc::vec![0.0f32; 4 * 9];
    for y in 0..3 {
        weights[y * 3] = 1.0; // left column
        weights[9 + y * 3 + 2] = 1.0; // right column
    }
    for x in 0..3 {
        weights[18 + x] = 1.0; // top row
        weights[27 + 6 + x] = 1.0; // bottom row
    }
    weights
}

#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let value;
    // SAFETY: read-only machine cycle counter in machine mode.
    unsafe {
        core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack));
    }
    value
}
