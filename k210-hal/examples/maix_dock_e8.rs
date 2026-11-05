//! Rotating E8 root lattice on the Maix Dock LCD. SRAM only; no flash writes.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[path = "support/e8.rs"]
mod e8;
#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;

// On a host, write a preview from the exact same renderer as the board.
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    use embedded_graphics::pixelcolor::{Rgb565, RgbColor};
    use std::io::Write;
    let path = std::env::args()
        .nth(1)
        .expect("supply an output .ppm path, or build for riscv64imac-unknown-none-elf");
    let mut frame = e8::Frame::new();
    let time = std::env::args()
        .nth(2)
        .map(|s| s.parse().expect("preview time in seconds"))
        .unwrap_or(3.0);
    frame.render(&e8::Lattice::new(), time);
    let mut file = std::fs::File::create(path).unwrap();
    write!(file, "P6\n320 240\n255\n").unwrap();
    for word in frame.words {
        for pixel in [(word >> 16) as u16, word as u16] {
            let c = Rgb565::from(embedded_graphics::pixelcolor::raw::RawU16::new(pixel));
            file.write_all(&[
                (u16::from(c.r()) * 255 / 31) as u8,
                (u16::from(c.g()) * 255 / 63) as u8,
                (u16::from(c.b()) * 255 / 31) as u8,
            ])
            .unwrap();
        }
    }
}

#[cfg(target_arch = "riscv64")]
#[link_section = ".dma"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma"]
static mut FRAME: core::mem::MaybeUninit<e8::Frame> = core::mem::MaybeUninit::uninit();
// Keep read/modify/write rasterization in cached RAM. Only the completed frame
// is copied to the separate uncached DMA buffer; never alias the two regions.
#[cfg(target_arch = "riscv64")]
static mut RENDER_FRAME: core::mem::MaybeUninit<e8::Frame> = core::mem::MaybeUninit::uninit();

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        clint::Clint,
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::Dma,
        io::Io,
        lcd::{Lcd, MaixDockBus},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    let timer = Clint::new(p.CLINT, &clocks);
    let bus = MaixDockBus::new(p.SPI0, p.DVP, &io, &clocks, 10_000_000).unwrap();
    let wr_hz = bus.frequency();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    // SAFETY: hart 0 exclusively owns these disjoint linker-reserved buffers.
    // Initialize in place to avoid placing 150 KiB temporaries on the stack.
    let (frame, staging, workspace) = unsafe {
        let ptr = core::ptr::addr_of_mut!(RENDER_FRAME).cast::<e8::Frame>();
        let staging = core::ptr::addr_of_mut!(FRAME).cast::<e8::Frame>();
        core::ptr::write_bytes(ptr, 0, 1);
        core::ptr::write_bytes(staging, 0, 1);
        (
            &mut *ptr,
            &mut *staging,
            &mut *core::ptr::addr_of_mut!(WORKSPACE),
        )
    };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    dma.set_timeout_us(500_000).unwrap();
    let lattice = e8::Lattice::new();
    writeln!(
        uart,
        "\r\nE8 roots={} edges={} cpu={} LCD_WR={}\r",
        e8::ROOTS,
        e8::EDGES,
        clocks.cpu().0,
        wr_hz
    )
    .unwrap();
    let start = timer.now();
    let hz = u64::from(timer.frequency().0);
    let mut frames = 0u32;
    let mut report_tick = start;
    let mut report_frames = 0u32;
    let mut max_work = 0u64;
    let mut overruns = 0u32;
    loop {
        let tick = timer.now();
        let time = ((tick - start) % (hz * 3600)) as f32 / hz as f32;
        frame.render(&lattice, time);
        let (x, y, width, height, words) = if frames == 0 {
            staging.words.copy_from_slice(&frame.words);
            (0, 0, 320, 240, staging.words.len())
        } else {
            frame.copy_view(&mut staging.words[..e8::VIEW_WORDS]);
            (
                e8::VIEW_X as u16,
                e8::VIEW_Y as u16,
                e8::VIEW_SIZE as u16,
                e8::VIEW_SIZE as u16,
                e8::VIEW_WORDS,
            )
        };
        lcd.blit_words_dma(x, y, width, height, &staging.words[..words], &mut dma)
            .unwrap();
        let presented = timer.now();
        frames = frames.wrapping_add(1);
        if frames == 1 {
            writeln!(
                uart,
                "PASS LCD init E8 roots=240 edges=6720 DMA\r\nREADY echo: E8 animation running\r"
            )
            .unwrap();
            // Exclude initial full-screen setup/announcement from animation FPS.
            report_tick = timer.now();
            report_frames = 1;
            continue;
        }
        let work = presented - tick;
        max_work = max_work.max(work);
        if work > hz / 30 {
            overruns += 1;
        }
        if frames % 30 == 0 {
            let fps_milli =
                u64::from(frames - 1 - report_frames) * hz * 1000 / (tick - report_tick);
            report_tick = tick;
            report_frames = frames - 1;
            writeln!(
                uart,
                "E8 frame={} fps_milli={} max_us={} late={}\r",
                frames,
                fps_milli,
                max_work * 1_000_000 / hz,
                overruns
            )
            .unwrap();
            max_work = 0;
        }
        while let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, byte)).unwrap();
        }
        // Limit to 30 FPS when rendering/transfer finishes early.
        while timer.now() - tick < hz / 30 {
            core::hint::spin_loop();
        }
    }
}
