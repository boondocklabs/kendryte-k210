//! Live GC0328 QVGA camera preview, loaded into SRAM without touching flash.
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
#[link_section = ".dma.workspace"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        camera::Camera,
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::Dma,
        io::Io,
        lcd::{Lcd, MaixDockBus, SharedDataBus},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut delay = Delay::new(&clocks);
    writeln!(uart, "\r\nK210 HAL CAMERA GC0328 cpu={}\r", clocks.cpu().0).unwrap();
    let data = SharedDataBus::new(p.DVP);
    let bus = MaixDockBus::new_shared(p.SPI0, &data, &io, &clocks, 10_000_000).unwrap();
    let mut lcd = Lcd::new(bus, &mut delay).unwrap();
    // SAFETY: hart 1 parked by startup; this static uncached buffer is handed
    // permanently to Camera, and is never accessed through any other alias.
    let buffer = unsafe { &mut *core::ptr::addr_of_mut!(FRAME) };
    // SAFETY: single-hart, exclusive workspace in linker-reserved uncached SRAM.
    let workspace = unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) };
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    let mut camera = match Camera::new_gc0328(&data, p.I2C2, &io, &clocks, buffer, &mut delay) {
        Ok(c) => c,
        Err(e) => {
            writeln!(uart, "FAIL: camera init {:?}\r", e).unwrap();
            panic!("camera init");
        }
    };
    writeln!(
        uart,
        "PASS CAMERA sensor=GC0328 id=0x9d xclk={}\r",
        camera.xclk_hz()
    )
    .unwrap();
    let mut frames = 0u32;
    let mut previous = cycle_count();
    loop {
        let frame = match camera.capture() {
            Ok(f) => f,
            Err(e) => {
                writeln!(uart, "FAIL: capture {:?}\r", e).unwrap();
                panic!("camera capture");
            }
        };
        let mut hash = 2166136261u32;
        for value in frame.pixels().step_by(97) {
            hash = (hash ^ u32::from(value)).wrapping_mul(16777619);
        }
        lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
            .unwrap_or_else(|e| {
                writeln!(uart, "FAIL: LCD DMA {:?}\r", e).unwrap();
                panic!("LCD DMA");
            });
        frames += 1;
        if frames == 3 {
            writeln!(uart,"PASS CAMERA RGB565 capture and LCD preview DMA\r\nREADY echo: live camera preview running\r").unwrap();
        }
        if frames % 8 == 0 || frames <= 3 {
            let now = cycle_count();
            let elapsed = now.wrapping_sub(previous);
            let count = if frames <= 3 {
                1
            } else if frames == 8 {
                5
            } else {
                8
            };
            let fps10 = (u64::from(clocks.cpu().0) * 10 * count)
                .checked_div(elapsed)
                .unwrap_or(0);
            writeln!(
                uart,
                "CAMERA frame={} hash={:08x} fps10={}\r",
                frames, hash, fps10
            )
            .unwrap();
            previous = now;
        }
        while let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, byte)).unwrap();
        }
    }
}

#[cfg(target_arch = "riscv64")]
fn cycle_count() -> u64 {
    let cycles;
    // SAFETY: read-only machine cycle counter in machine mode.
    unsafe {
        core::arch::asm!("rdcycle {}", out(reg) cycles, options(nomem, nostack));
    }
    cycles
}
