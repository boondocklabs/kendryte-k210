//! Direct machine trap adapter for the interrupt hardware test. Rust handler
//! obeys the integer C ABI; this saves all FP state for the workspace LP64 ABI.
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    r#"
.section .text.hal_trap, "ax"
.balign 4
.global hal_trap_entry
hal_trap_entry:
addi sp, sp, -416
sd ra, 0(sp)
sd t0, 8(sp)
sd t1, 16(sp)
sd t2, 24(sp)
sd a0, 32(sp)
sd a1, 40(sp)
sd a2, 48(sp)
sd a3, 56(sp)
sd a4, 64(sp)
sd a5, 72(sp)
sd a6, 80(sp)
sd a7, 88(sp)
sd t3, 96(sp)
sd t4, 104(sp)
sd t5, 112(sp)
sd t6, 120(sp)
csrr t0, mepc
sd t0, 128(sp)
csrr t0, mstatus
sd t0, 136(sp)
csrr t0, fcsr
sd t0, 144(sp)
fsd f0, 160(sp)
fsd f1, 168(sp)
fsd f2, 176(sp)
fsd f3, 184(sp)
fsd f4, 192(sp)
fsd f5, 200(sp)
fsd f6, 208(sp)
fsd f7, 216(sp)
fsd f8, 224(sp)
fsd f9, 232(sp)
fsd f10, 240(sp)
fsd f11, 248(sp)
fsd f12, 256(sp)
fsd f13, 264(sp)
fsd f14, 272(sp)
fsd f15, 280(sp)
fsd f16, 288(sp)
fsd f17, 296(sp)
fsd f18, 304(sp)
fsd f19, 312(sp)
fsd f20, 320(sp)
fsd f21, 328(sp)
fsd f22, 336(sp)
fsd f23, 344(sp)
fsd f24, 352(sp)
fsd f25, 360(sp)
fsd f26, 368(sp)
fsd f27, 376(sp)
fsd f28, 384(sp)
fsd f29, 392(sp)
fsd f30, 400(sp)
fsd f31, 408(sp)
csrr a0, mcause
csrr a1, mepc
csrr a2, mtval
call hal_machine_trap
fld f0, 160(sp)
fld f1, 168(sp)
fld f2, 176(sp)
fld f3, 184(sp)
fld f4, 192(sp)
fld f5, 200(sp)
fld f6, 208(sp)
fld f7, 216(sp)
fld f8, 224(sp)
fld f9, 232(sp)
fld f10, 240(sp)
fld f11, 248(sp)
fld f12, 256(sp)
fld f13, 264(sp)
fld f14, 272(sp)
fld f15, 280(sp)
fld f16, 288(sp)
fld f17, 296(sp)
fld f18, 304(sp)
fld f19, 312(sp)
fld f20, 320(sp)
fld f21, 328(sp)
fld f22, 336(sp)
fld f23, 344(sp)
fld f24, 352(sp)
fld f25, 360(sp)
fld f26, 368(sp)
fld f27, 376(sp)
fld f28, 384(sp)
fld f29, 392(sp)
fld f30, 400(sp)
fld f31, 408(sp)
ld t0, 144(sp)
csrw fcsr, t0
ld t0, 128(sp)
csrw mepc, t0
ld t0, 136(sp)
csrw mstatus, t0
ld ra, 0(sp)
ld t0, 8(sp)
ld t1, 16(sp)
ld t2, 24(sp)
ld a0, 32(sp)
ld a1, 40(sp)
ld a2, 48(sp)
ld a3, 56(sp)
ld a4, 64(sp)
ld a5, 72(sp)
ld a6, 80(sp)
ld a7, 88(sp)
ld t3, 96(sp)
ld t4, 104(sp)
ld t5, 112(sp)
ld t6, 120(sp)
addi sp, sp, 416
mret
.balign 4
.global hal_test_clobber_fp
hal_test_clobber_fp:
csrw fcsr, zero
fmv.d.x f0, zero
fmv.d.x f1, zero
fmv.d.x f2, zero
fmv.d.x f3, zero
fmv.d.x f4, zero
fmv.d.x f5, zero
fmv.d.x f6, zero
fmv.d.x f7, zero
fmv.d.x f8, zero
fmv.d.x f9, zero
fmv.d.x f10, zero
fmv.d.x f11, zero
fmv.d.x f12, zero
fmv.d.x f13, zero
fmv.d.x f14, zero
fmv.d.x f15, zero
fmv.d.x f16, zero
fmv.d.x f17, zero
fmv.d.x f18, zero
fmv.d.x f19, zero
fmv.d.x f20, zero
fmv.d.x f21, zero
fmv.d.x f22, zero
fmv.d.x f23, zero
fmv.d.x f24, zero
fmv.d.x f25, zero
fmv.d.x f26, zero
fmv.d.x f27, zero
fmv.d.x f28, zero
fmv.d.x f29, zero
fmv.d.x f30, zero
fmv.d.x f31, zero
ret
.balign 4
.global hal_test_fp_context
hal_test_fp_context:
li t2, 0x5f
csrw fcsr, t2
li t0, 0x3ff123456789abcd
fmv.d.x f0, t0
fmv.d.x f1, t0
fmv.d.x f2, t0
fmv.d.x f3, t0
fmv.d.x f4, t0
fmv.d.x f5, t0
fmv.d.x f6, t0
fmv.d.x f7, t0
fmv.d.x f8, t0
fmv.d.x f9, t0
fmv.d.x f10, t0
fmv.d.x f11, t0
fmv.d.x f12, t0
fmv.d.x f13, t0
fmv.d.x f14, t0
fmv.d.x f15, t0
fmv.d.x f16, t0
fmv.d.x f17, t0
fmv.d.x f18, t0
fmv.d.x f19, t0
fmv.d.x f20, t0
fmv.d.x f21, t0
fmv.d.x f22, t0
fmv.d.x f23, t0
fmv.d.x f24, t0
fmv.d.x f25, t0
fmv.d.x f26, t0
fmv.d.x f27, t0
fmv.d.x f28, t0
fmv.d.x f29, t0
fmv.d.x f30, t0
fmv.d.x f31, t0
lw t1, 0(a0)
1:
lw t2, 0(a0)
bne t1, t2, 2f
rdcycle t2
bgeu t2, a1, 4f
j 1b
2:
csrr t2, fcsr
li t1, 0x5f
bne t1, t2, 3f
fmv.x.d t2, f0
bne t2, t0, 3f
fmv.x.d t2, f1
bne t2, t0, 3f
fmv.x.d t2, f2
bne t2, t0, 3f
fmv.x.d t2, f3
bne t2, t0, 3f
fmv.x.d t2, f4
bne t2, t0, 3f
fmv.x.d t2, f5
bne t2, t0, 3f
fmv.x.d t2, f6
bne t2, t0, 3f
fmv.x.d t2, f7
bne t2, t0, 3f
fmv.x.d t2, f8
bne t2, t0, 3f
fmv.x.d t2, f9
bne t2, t0, 3f
fmv.x.d t2, f10
bne t2, t0, 3f
fmv.x.d t2, f11
bne t2, t0, 3f
fmv.x.d t2, f12
bne t2, t0, 3f
fmv.x.d t2, f13
bne t2, t0, 3f
fmv.x.d t2, f14
bne t2, t0, 3f
fmv.x.d t2, f15
bne t2, t0, 3f
fmv.x.d t2, f16
bne t2, t0, 3f
fmv.x.d t2, f17
bne t2, t0, 3f
fmv.x.d t2, f18
bne t2, t0, 3f
fmv.x.d t2, f19
bne t2, t0, 3f
fmv.x.d t2, f20
bne t2, t0, 3f
fmv.x.d t2, f21
bne t2, t0, 3f
fmv.x.d t2, f22
bne t2, t0, 3f
fmv.x.d t2, f23
bne t2, t0, 3f
fmv.x.d t2, f24
bne t2, t0, 3f
fmv.x.d t2, f25
bne t2, t0, 3f
fmv.x.d t2, f26
bne t2, t0, 3f
fmv.x.d t2, f27
bne t2, t0, 3f
fmv.x.d t2, f28
bne t2, t0, 3f
fmv.x.d t2, f29
bne t2, t0, 3f
fmv.x.d t2, f30
bne t2, t0, 3f
fmv.x.d t2, f31
bne t2, t0, 3f
li a0, 1
csrw fcsr, zero
ret
3:
li a0, 0
csrw fcsr, zero
ret
4:
li a0, 2
csrw fcsr, zero
ret
"#
);
