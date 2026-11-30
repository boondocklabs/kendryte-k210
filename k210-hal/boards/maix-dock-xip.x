/* Flash addresses must match kprog's XIP image format. */
OUTPUT_ARCH(riscv)
ENTRY(_start)
MEMORY {
    XIP (rx) : ORIGIN = 0x54000310, LENGTH = 0x47fcf0
    RAM (rw) : ORIGIN = 0x80010000, LENGTH = 0x470000
    DMA (rw) : ORIGIN = 0x40480000, LENGTH = 1536K
}
PHDRS {
    code PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
    dma PT_LOAD FLAGS(6);
}
SECTIONS {
    .text : ALIGN(8) {
        KEEP(*(.text.entry))
        *(.text .text.*)
        . = ALIGN(4);
    } > XIP :code
    /* Data reads of all widths use ordinary SRAM byte ordering. */
    .data : ALIGN(8) {
        __global_pointer$ = . + 0x800;
        *(.srodata .srodata.* .rodata .rodata.*)
        *(.sdata .sdata.* .data .data.*)
        . = ALIGN(8);
    } > RAM AT> XIP :data
    .bss (NOLOAD) : ALIGN(8) {
        __bss_start = .;
        *(.sbss .sbss.* .bss .bss.* COMMON)
        . = ALIGN(8);
        __bss_end = .;
    } > RAM :data
    .dma (NOLOAD) : ALIGN(64) { *(.dma .dma.*) } > DMA :dma
    __stack_top = ORIGIN(RAM) + LENGTH(RAM);
    ASSERT(__bss_end <= __stack_top - 64K, "RAM image overlaps stack")
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr) }
}
