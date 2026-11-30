//! SRAM diagnostic for memory-mapped reads and instruction fetch over SPI3.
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
const SPI3_BASE: usize = 0x5400_0000;

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::{arch::asm, fmt::Write, ptr};
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        flash::{Bus, Spi3},
        io::Io,
        pac,
        serial::Serial,
    };

    // Kendryte SDK sysctl_peri_t: setting spi3_xip_en switches the SPI3
    // bus window from controller registers to XIP transactions.
    const SYSCTL_PERI: *mut u32 = 0x5044_0058 as *mut u32;
    const SPI3_XIP_EN: u32 = 1 << 15;
    const QUAD_OUTPUT_XIP: u32 = (1 << 22) | (8 << 13) | (2 << 9) | (6 << 4) | 2;

    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    writeln!(uart, "\r\nK210 XIP diagnostic\r").unwrap();
    let peri = unsafe { ptr::read_volatile(SYSCTL_PERI) };
    assert_eq!(peri & SPI3_XIP_EN, 0, "SPI3 already mapped to flash");
    // SAFETY: the diagnostic runs from SRAM and startup parks hart 1.
    let mut bus = unsafe { Spi3::new(p.SPI3, &clocks, 10_000_000) }.unwrap();
    let mut status2 = [0];
    bus.command(&[0x35], &[], &mut status2).unwrap();
    if status2[0] & 2 == 0 {
        writeln!(uart, "SKIP XIP: flash Quad Enable is clear\r").unwrap();
    } else {
        let mut reference = [0; 32];
        bus.command(&[0x03, 0, 0, 0], &[], &mut reference).unwrap();
        // SPI3 presents each flash word most significant byte first. Find an
        // existing word that decodes as ret or c.ret after that byte ordering.
        let mut return_word = None;
        let mut chunk = [0; 64];
        for offset in (0..0xa000usize).step_by(chunk.len()) {
            let command = [0x03, 0, (offset >> 8) as u8, offset as u8];
            bus.command(&command, &[], &mut chunk).unwrap();
            if let Some((index, word)) = chunk
                .chunks_exact(4)
                .map(|bytes| u32::from_be_bytes(bytes.try_into().unwrap()))
                .enumerate()
                .find(|&(_, word)| word == 0x0000_8067 || word as u16 == 0x8082)
            {
                return_word = Some((offset + index * 4, word));
                break;
            }
        }
        let regs = bus.release();
        let ctrl = regs.xip_ctrl.read().bits();
        let incr = regs.xip_incr_inst.read().bits();
        let wrap = regs.xip_wrap_inst.read().bits();
        let select = regs.xip_ser.read().bits();
        unsafe {
            regs.xip_ctrl.write(|w| w.bits(QUAD_OUTPUT_XIP));
            regs.xip_incr_inst.write(|w| w.bits(0x6b));
            regs.xip_wrap_inst.write(|w| w.bits(0x6b));
            regs.xip_ser.write(|w| w.bits(1));
            regs.ssienr.write(|w| w.bits(1));
        }
        writeln!(uart, "READ XIP base={SPI3_BASE:08x} peri={peri:08x}\r").unwrap();
        let mut mapped = [0; 32];
        // SAFETY: the mux and SPI3 are exclusive to this diagnostic. While
        // selected, all accesses to the SPI3 window below are reads.
        unsafe {
            ptr::write_volatile(SYSCTL_PERI, peri | SPI3_XIP_EN);
            asm!("fence iorw, iorw", options(nostack));
            for (i, word) in mapped.chunks_exact_mut(4).enumerate() {
                word.copy_from_slice(
                    &ptr::read_volatile((SPI3_BASE + i * 4) as *const u32).to_be_bytes(),
                );
            }
            ptr::write_volatile(SYSCTL_PERI, peri);
            asm!("fence iorw, iorw", options(nostack));
        }
        writeln!(uart, "DATA mapped={mapped:02x?} spi={reference:02x?}\r").unwrap();
        if mapped == reference {
            writeln!(uart, "PASS XIP mapped data read (byte-swapped words)\r").unwrap();
            if let Some((offset, expected_word)) = return_word {
                let entry = SPI3_BASE + offset;
                writeln!(
                    uart,
                    "TRY XIP instruction fetch at {entry:08x} word={expected_word:08x}\r"
                )
                .unwrap();
                let result = unsafe {
                    ptr::write_volatile(SYSCTL_PERI, peri | SPI3_XIP_EN);
                    asm!("fence iorw, iorw", options(nostack));
                    let instruction = ptr::read_volatile(entry as *const u32);
                    let result = if instruction == expected_word {
                        Some(call_flash_return(entry))
                    } else {
                        None
                    };
                    ptr::write_volatile(SYSCTL_PERI, peri);
                    asm!("fence iorw, iorw", options(nostack));
                    result
                };
                match result {
                    Some(0) => writeln!(uart, "PASS XIP flash instruction returned to SRAM\r"),
                    Some(cause) => {
                        writeln!(uart, "FAIL XIP instruction trap mcause={:#x}\r", cause - 1)
                    }
                    None => writeln!(uart, "FAIL XIP mapped instruction differs from SPI\r"),
                }
                .unwrap();
            } else {
                writeln!(uart, "SKIP instruction fetch: no aligned ret found\r").unwrap();
            }
        } else {
            writeln!(uart, "FAIL XIP mapped data mismatch\r").unwrap();
        }

        unsafe {
            regs.ssienr.write(|w| w.bits(0));
            regs.xip_ctrl.write(|w| w.bits(ctrl));
            regs.xip_incr_inst.write(|w| w.bits(incr));
            regs.xip_wrap_inst.write(|w| w.bits(wrap));
            regs.xip_ser.write(|w| w.bits(select));
        }
    }
    writeln!(uart, "READY echo: XIP diagnostic complete\r").unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}

/// Call a verified ret instruction, with a temporary SRAM trap vector.
/// Return 0 on success or mcause + 1 if the fetch traps.
#[cfg(target_arch = "riscv64")]
unsafe fn call_flash_return(entry: usize) -> usize {
    let result;
    // Machine interrupts are disabled by startup. The trap vector and the
    // return address both reside in SRAM, including on an instruction fault.
    core::arch::asm!(
        "la t0, 3f",
        "csrrw t1, mtvec, t0",
        "li a0, 0",
        "fence.i",
        "jalr ra, 0({entry})",
        "2:",
        "csrw mtvec, t1",
        "j 4f",
        ".balign 4",
        "3:",
        "csrr a0, mcause",
        "addi a0, a0, 1",
        "la t0, 2b",
        "csrw mepc, t0",
        "mret",
        "4:",
        entry = in(reg) entry,
        out("t0") _,
        out("t1") _,
        out("ra") _,
        out("a0") result,
        options(nostack),
    );
    result
}
