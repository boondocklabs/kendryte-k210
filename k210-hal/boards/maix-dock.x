/* K210 ROM UART and SPI flash boot both copy firmware to 0x80000000. */
OUTPUT_ARCH(riscv)
ENTRY(_start)
MEMORY { RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 0x480000
         DMA (rw) : ORIGIN = 0x40480000, LENGTH = 1536K }
SECTIONS {
    .text : ALIGN(8) {
        KEEP(*(.text.entry))
        *(.text .text.*)
    } > RAM
    .rodata : ALIGN(8) { *(.srodata .srodata.* .rodata .rodata.*) } > RAM
    .data : ALIGN(8) {
        __global_pointer$ = . + 0x800;
        *(.sdata .sdata.* .data .data.*)
    } > RAM
    .bss (NOLOAD) : ALIGN(8) {
        __bss_start = .;
        *(.sbss .sbss.* .bss .bss.* COMMON)
        . = ALIGN(8);
        __bss_end = .;
    } > RAM
    .dma (NOLOAD) : ALIGN(64) { *(.dma .dma.*) } > DMA
    __stack_top = ORIGIN(RAM) + LENGTH(RAM);
    ASSERT(__bss_end <= __stack_top - 64K, "RAM image overlaps stack")
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr) }
}
