OUTPUT_ARCH(riscv)
ENTRY(_start)
SECTIONS {
    . = 0x80200000;
    .text : { *(.text.entry) . = ALIGN(4); *(.text.trap) *(.text .text.*) }
    .rodata : { *(.rodata .rodata.* .srodata .srodata.*) }
    .data : { *(.data .data.* .sdata .sdata.*) }
    .bss (NOLOAD) : ALIGN(8) {
        __bss_start = .;
        *(.bss .bss.* .sbss .sbss.*)
        . = ALIGN(8);
        __bss_end = .;
    }
    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
}
