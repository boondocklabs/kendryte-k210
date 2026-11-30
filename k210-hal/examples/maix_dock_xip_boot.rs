//! ROM-loaded first stage for the Maix Dock XIP spectrum example.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    csrw mie, zero
    csrci mstatus, 8
    csrr t0, mhartid
    bnez t0, 1f
    la sp, __stack_top
    call xip_boot
1:
    wfi
    j 1b
"#
);

#[cfg(target_arch = "riscv64")]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(target_arch = "riscv64")]
#[no_mangle]
unsafe extern "C" fn xip_boot() -> ! {
    use core::{arch::asm, ptr};
    use kendryte_k210::pac::{SPI3, SYSCTL};

    const XIP: usize = 0x5400_0000;
    const HEADER: usize = XIP + 0x300;
    const ENTRY: usize = HEADER + 16;
    const DATA: usize = 0x8001_0000;
    const SPI3_XIP_EN: u32 = 1 << 15;
    const QUAD_OUTPUT: u32 = (1 << 22) | (8 << 13) | (2 << 9) | (6 << 4) | 2;

    // Parked hart 1 and disabled interrupts give this stage exclusive access.
    // Use the external 26 MHz clock at a conservative divider.
    let sys = &*SYSCTL::ptr();
    sys.clk_sel0.modify(|_, w| w.spi3_clk_sel().clear_bit());
    sys.clk_en_peri.modify(|_, w| w.spi3_clk_en().set_bit());
    sys.clk_th1.modify(|r, w| w.bits(r.bits() & 0x00ff_ffff));
    sys.peri_reset.modify(|_, w| w.spi3_reset().clear_bit());
    sys.peri.modify(|r, w| w.bits(r.bits() & !SPI3_XIP_EN));

    let spi = &*SPI3::ptr();
    spi.ser.write(|w| w.bits(0));
    spi.ssienr.write(|w| w.bits(0));
    spi.baudr.write(|w| w.bits(4));
    spi.rx_sample_delay.write(|w| w.bits(0));
    spi.endian.write(|w| w.bits(0));
    spi.imr.write(|w| w.bits(0));
    spi.dmacr.write(|w| w.bits(0));

    // Read status register 2 using single-line EEPROM read mode. This board
    // must already have Quad Enable set for the XIP read command.
    spi.ctrlr0.write(|w| w.bits(7 | (3 << 10)));
    spi.ctrlr1.write(|w| w.bits(0));
    spi.ssienr.write(|w| w.bits(1));
    spi.dr[0].write(|w| w.bits(0x35));
    spi.ser.write(|w| w.bits(1));
    while spi.rxflr.read().bits() == 0 {}
    let status = spi.dr[0].read().bits();
    while spi.sr.read().bits() & 1 != 0 {}
    spi.ser.write(|w| w.bits(0));
    spi.ssienr.write(|w| w.bits(0));
    if status & 2 == 0 {
        stop();
    }

    spi.xip_ctrl.write(|w| w.bits(QUAD_OUTPUT));
    spi.xip_incr_inst.write(|w| w.bits(0x6b));
    spi.xip_wrap_inst.write(|w| w.bits(0x6b));
    spi.xip_ser.write(|w| w.bits(1));
    spi.ssienr.write(|w| w.bits(1));
    sys.peri.modify(|r, w| w.bits(r.bits() | SPI3_XIP_EN));
    asm!("fence iorw, iorw", options(nostack));

    // The header is stored without byte swapping so it can also be read by
    // ordinary SPI. The application segments are stored in XIP word order.
    let read_header =
        |offset: usize| ptr::read_volatile((HEADER + offset) as *const u32).swap_bytes();
    if read_header(0) != u32::from_le_bytes(*b"KXIP") {
        stop();
    }
    let offset = read_header(4) as usize;
    let len = read_header(8) as usize;
    if offset <= ENTRY - XIP || (offset | len) % 4 != 0 || len > 0x460000 || offset + len > 0x480000
    {
        stop();
    }
    for i in (0..len).step_by(4) {
        let word = ptr::read_volatile((XIP + offset + i) as *const u32);
        ptr::write((DATA + i) as *mut u32, word);
    }
    asm!("fence rw, rw", "fence.i", "jr {entry}", entry = in(reg) ENTRY, options(noreturn));
}

#[cfg(target_arch = "riscv64")]
fn stop() -> ! {
    loop {
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) }
    }
}
