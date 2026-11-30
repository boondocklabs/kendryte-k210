//! Read-only SRAM diagnostic for the onboard flash's 1-1-4 Quad Output Fast Read.
//! The test never writes flash data or status registers.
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
fn cycle_count() -> u64 {
    let value: u64;
    // SAFETY: read-only machine cycle counter in the SRAM diagnostic.
    unsafe { core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack)) };
    value
}

#[cfg(target_arch = "riscv64")]
fn quad_read(
    regs: &kendryte_k210::pac::SPI3,
    offset: u32,
    out: &mut [u8],
) -> Result<(), &'static str> {
    if out.is_empty() || offset > 0x00ff_ffff {
        return Err("invalid quad read");
    }
    // SPI3 DFS=8 bits, TMOD=EEPROM read, FRF=quad. The 0x6B opcode and
    // 24-bit address use one line; only the returned data uses four lines.
    // The flash command requires eight dummy clocks after the address.
    regs.icr.read();
    unsafe {
        regs.ser.write(|w| w.bits(0));
        regs.ssienr.write(|w| w.bits(0));
        regs.ctrlr0.write(|w| w.bits(7 | (3 << 10) | (2 << 22)));
        regs.ctrlr1.write(|w| w.bits((out.len() - 1) as u32));
        regs.spi_ctrlr0
            .write(|w| w.bits((8 << 11) | (2 << 8) | (6 << 2)));
        regs.ssienr.write(|w| w.bits(1));
        regs.dr[0].write(|w| w.bits(0x6b));
        regs.dr[0].write(|w| w.bits(offset));
        regs.ser.write(|w| w.bits(1));
    }
    let start = cycle_count();
    let result = (|| {
        for b in out.iter_mut() {
            loop {
                if regs.risr.read().bits() & 0x0e != 0 {
                    return Err("SPI3 overrun");
                }
                if regs.rxflr.read().bits() != 0 {
                    *b = regs.dr[0].read().bits() as u8;
                    break;
                }
                if cycle_count().wrapping_sub(start) > 39_000_000 {
                    return Err("SPI3 timeout");
                }
            }
        }
        while regs.sr.read().bits() & 5 != 4 {
            if cycle_count().wrapping_sub(start) > 39_000_000 {
                return Err("SPI3 busy timeout");
            }
        }
        Ok(())
    })();
    unsafe {
        regs.ser.write(|w| w.bits(0));
        regs.ssienr.write(|w| w.bits(0));
    }
    result
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        flash::{Bus, Spi3},
        io::Io,
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    writeln!(uart, "\r\nK210 QSPI read-only diagnostic\r").unwrap();
    // SAFETY: startup runs from SRAM and parks hart 1; there are no XIP users.
    let mut bus = unsafe { Spi3::new(p.SPI3, &clocks, 10_000_000) }.unwrap();
    let mut id = [0; 3];
    let mut sr1 = [0];
    let mut sr2 = [0];
    const OFFSETS: [u32; 3] = [0, 0xf0, 0x1000];
    const SAMPLE_LEN: usize = 16;
    const ROUNDS: usize = 256;
    let mut reference = [[0; SAMPLE_LEN]; 3];
    bus.command(&[0x9f], &[], &mut id).unwrap();
    bus.command(&[0x05], &[], &mut sr1).unwrap();
    bus.command(&[0x35], &[], &mut sr2).unwrap();
    for (&offset, sample) in OFFSETS.iter().zip(&mut reference) {
        bus.command(
            &[
                0x03,
                (offset >> 16) as u8,
                (offset >> 8) as u8,
                offset as u8,
            ],
            &[],
            sample,
        )
        .unwrap();
    }
    writeln!(
        uart,
        "FLASH id={:02x?} sr1={:02x} sr2={:02x} hz={}\r",
        id,
        sr1[0],
        sr2[0],
        bus.frequency()
    )
    .unwrap();
    if sr2[0] & 0x02 == 0 {
        writeln!(uart, "SKIP QSPI: flash Quad Enable bit is clear\r").unwrap();
    } else {
        let mut long_reference = [0; 256];
        let mut long_quad = [0; 256];
        bus.command(&[0x03, 0, 0, 0xf0], &[], &mut long_reference)
            .unwrap();
        bus.read_quad(0xf0, &mut long_quad).unwrap();
        assert_eq!(long_quad, long_reference);
        let mut after_quad = [0; 16];
        bus.command(&[0x03, 0, 0, 0], &[], &mut after_quad).unwrap();
        assert_eq!(after_quad, reference[0]);
        writeln!(
            uart,
            "PASS QSPI default 65 MHz 256-byte chunked read and SPI restore\r"
        )
        .unwrap();
        let initial_hz = bus.frequency();
        let regs = bus.release();
        let source = initial_hz * regs.baudr.read().bits();
        writeln!(
            uart,
            "SPI3 source={} sample_delay={}\r",
            source,
            regs.rx_sample_delay.read().bits()
        )
        .unwrap();
        let mut fastest = 0;
        // The 390 MHz source and even divider 4 reach 97.5 MHz; divider 2
        // exceeds the K210's stated 100 MHz SPI3 limit. The short samples fit
        // the 32-entry RX FIFO without DMA, so this tests clock timing rather
        // than sustained transfer throughput.
        for (divider, sample_delay) in [
            (40, 0),
            (30, 0),
            (20, 0),
            (16, 0),
            (12, 0),
            (10, 0),
            (8, 0),
            (6, 0),
            (4, 0),
            (4, 1),
            (4, 2),
            (4, 3),
            (4, 4),
            (4, 5),
            (4, 6),
            (4, 7),
            (4, 8),
        ] {
            unsafe {
                regs.ser.write(|w| w.bits(0));
                regs.ssienr.write(|w| w.bits(0));
                regs.baudr.write(|w| w.bits(divider));
                regs.rx_sample_delay.write(|w| w.bits(sample_delay));
            }
            let hz = source / divider;
            let mut failure = None;
            for _ in 0..ROUNDS {
                for (&offset, expected) in OFFSETS.iter().zip(&reference) {
                    let mut quad = [0; SAMPLE_LEN];
                    match quad_read(&regs, offset, &mut quad) {
                        Ok(()) if quad == *expected => {}
                        Ok(()) => failure = Some((offset, "mismatch")),
                        Err(error) => failure = Some((offset, error)),
                    }
                    if failure.is_some() {
                        break;
                    }
                }
                if failure.is_some() {
                    break;
                }
            }
            if let Some((offset, reason)) = failure {
                writeln!(
                    uart,
                    "FAIL QSPI hz={} div={} delay={} offset={:06x} {}\r",
                    hz, divider, sample_delay, offset, reason
                )
                .unwrap();
            } else {
                fastest = hz;
                writeln!(
                    uart,
                    "PASS QSPI hz={} div={} delay={} {}x{}-byte reads\r",
                    hz,
                    divider,
                    sample_delay,
                    ROUNDS * OFFSETS.len(),
                    SAMPLE_LEN
                )
                .unwrap();
            }
        }
        writeln!(uart, "MAX QSPI verified_hz={}\r", fastest).unwrap();
    }
    writeln!(uart, "READY echo: QSPI diagnostic complete\r").unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
