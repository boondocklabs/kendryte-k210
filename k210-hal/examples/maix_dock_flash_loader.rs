//! Temporary SRAM-resident flash writer for the Rust host tool.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(not(target_arch = "riscv64"))]
fn main() {}

#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;

#[cfg(target_arch = "riscv64")]
fn crc32(mut state: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        state ^= u32::from(byte);
        for _ in 0..8 {
            state = (state >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(state & 1)));
        }
    }
    state
}

#[cfg(target_arch = "riscv64")]
fn read_exact(uart: &mut kendryte_k210::serial::Serial<'_, '_>, out: &mut [u8]) {
    for byte in out {
        *byte = nb::block!(embedded_hal_nb::serial::Read::read(uart)).unwrap();
    }
}

#[cfg(target_arch = "riscv64")]
fn fail(uart: &mut kendryte_k210::serial::Serial<'_, '_>, reason: &str) -> ! {
    use core::fmt::Write;
    let _ = writeln!(uart, "FAIL {reason}");
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(target_arch = "riscv64")]
fn fail_error<E: core::fmt::Debug>(
    uart: &mut kendryte_k210::serial::Serial<'_, '_>,
    stage: &str,
    error: E,
) -> ! {
    use core::fmt::Write;
    let _ = writeln!(uart, "FAIL {stage}: {error:?}");
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        flash::{Flash, Spi3, ERASE_SIZE},
        io::Io,
        pac,
        serial::Serial,
    };

    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115_200).unwrap_or_else(|_| panic!("UART"));
    // ROM ISP may leave a byte in UARTHS RX. The host waits for the banner
    // before sending the image header, so discard inherited bytes now.
    while embedded_hal_nb::serial::Read::read(&mut uart).is_ok() {}
    // SAFETY: this image runs from SRAM and startup parks hart 1.
    let bus = unsafe { Spi3::new(p.SPI3, &clocks, 10_000_000) }.unwrap();
    let mut flash = Flash::new(bus, Delay::new(&clocks));
    let info = flash
        .init()
        .unwrap_or_else(|error| fail_error(&mut uart, "init", error));
    uart.write_all(b"K210FL1\n");

    // The ROM-to-application UART handoff can deliver a stray 0xff after our
    // banner. Synchronize on the header magic instead of assuming byte zero.
    let mut matched = 0usize;
    for _ in 0..64 {
        let byte = nb::block!(embedded_hal_nb::serial::Read::read(&mut uart)).unwrap();
        matched = if byte == b"KFL1"[matched] {
            matched + 1
        } else {
            usize::from(byte == b'K')
        };
        if matched == 4 {
            break;
        }
    }
    if matched != 4 {
        fail(&mut uart, "missing image header magic");
    }
    let mut header = [0; 16];
    header[..4].copy_from_slice(b"KFL1");
    read_exact(&mut uart, &mut header[4..]);
    let length = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let expected = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if header[12..] != [0; 4] || length < 38 || length > info.capacity || length > 0x480000 + 37 {
        fail_error(&mut uart, "invalid image header", header);
    }
    let erase_end = (length as usize).div_ceil(ERASE_SIZE) * ERASE_SIZE;
    if erase_end > info.capacity as usize {
        fail(&mut uart, "image exceeds flash capacity");
    }
    uart.write_all(b"READY");
    flash
        .erase(0, erase_end as u32)
        .unwrap_or_else(|error| fail_error(&mut uart, "erase", error));
    uart.write_all(b"ERASED");

    let mut chunk = [0u8; 1024];
    let mut sent = 0u32;
    while sent < length {
        let mut frame = [0u8; 6];
        read_exact(&mut uart, &mut frame);
        let count = u16::from_le_bytes(frame[..2].try_into().unwrap()) as usize;
        let check = u32::from_le_bytes(frame[2..].try_into().unwrap());
        if count == 0 || count > chunk.len() || count as u32 > length - sent {
            fail(&mut uart, "invalid chunk length");
        }
        read_exact(&mut uart, &mut chunk[..count]);
        if !crc32(!0, &chunk[..count]) != check {
            fail(&mut uart, "chunk CRC mismatch");
        }
        flash
            .program(sent, &chunk[..count])
            .unwrap_or_else(|error| fail_error(&mut uart, "program", error));
        sent += count as u32;
        uart.write_all(b"K");
    }
    let mut actual = !0u32;
    let mut offset = 0u32;
    while offset < length {
        let count = (length - offset).min(chunk.len() as u32) as usize;
        flash
            .read(offset, &mut chunk[..count])
            .unwrap_or_else(|error| fail_error(&mut uart, "readback", error));
        actual = crc32(actual, &chunk[..count]);
        offset += count as u32;
    }
    actual = !actual;
    if actual != expected {
        fail(&mut uart, "image CRC mismatch");
    }
    uart.write_all(b"PASS");
    uart.write_all(&actual.to_le_bytes());
    loop {
        core::hint::spin_loop();
    }
}
