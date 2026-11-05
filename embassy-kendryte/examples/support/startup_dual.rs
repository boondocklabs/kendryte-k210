#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    r#"
    .section .text.entry, "ax"
    .global _start
_start:
    csrw mie, zero
    csrci mstatus, 8
    csrr t0, mhartid
    bnez t0, k210_secondary_wait
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    li tp, 0
    la sp, __stack_top
    # K210 implements RV64IMAFDC. Enable FP state before hard-float Rust runs.
    li t0, 0x6000
    csrs mstatus, t0
    csrw fcsr, zero
    la t0, __bss_start
    la t1, __bss_end
1:
    bgeu t0, t1, 2f
    sd zero, 0(t0)
    addi t0, t0, 8
    j 1b
2:
    fence.i
    call rust_main
3:
    wfi
    j 3b
"#
);

#[cfg(target_arch = "riscv64")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    use core::fmt::Write;
    struct Console;
    impl core::fmt::Write for Console {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            unsafe {
                let uart = &*kendryte_k210::pac::UARTHS::ptr();
                for byte in s.bytes() {
                    while uart.txdata.read().bits() & (1 << 31) != 0 {}
                    uart.txdata.write(|w| w.bits(u32::from(byte)));
                }
            }
            Ok(())
        }
    }
    unsafe {
        core::arch::asm!("csrci mstatus, 8", options(nostack));
    }
    let _ = writeln!(
        Console,
        "\r\nFAIL: dual-core hart={} {}\r",
        kendryte_k210::interrupt::hart(),
        info
    );
    loop {
        core::hint::spin_loop();
    }
}
