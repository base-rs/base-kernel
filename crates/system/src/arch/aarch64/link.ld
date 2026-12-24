/* Released under the MIT License. */
/* Copyright, 2026, by Samuel Williams. */

/*
 * The aarch64 image, linked at 0 as a static position-independent executable and flattened to a Linux arm64 Image (`crates/image`): the Image header, which `boot.rs` writes at `_start`, is its first byte, and the ELF's own headers are in no loaded segment, as the Image has no room for them. So the entry finds its relocations, `tls.rs` the thread-locals' template and `memory.rs` the image's bounds by the symbols here rather than through the ELF header.
 */

ENTRY(_start)

SECTIONS
{
    . = 0;
    __image_start = .;
    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    }

    . = ALIGN(4096);
    .rodata : { *(.rodata .rodata.*) }
    .eh_frame_hdr : { *(.eh_frame_hdr) }
    .eh_frame : { KEEP(*(.eh_frame)) }
    .gcc_except_table : { *(.gcc_except_table .gcc_except_table.*) }
    .rela.dyn : {
        __rela_start = .;
        *(.rela.dyn) *(.rela.*)
        __rela_end = .;
    }

    . = ALIGN(4096);
    .data.rel.ro : { *(.data.rel.ro .data.rel.ro.*) }
    .dynamic : { *(.dynamic) }
    .got : { *(.got) *(.got.plt) }
    .data : { *(.data .data.*) }

    /* The thread-locals' template: what each thread's block starts as, `__tdata_start` to `__tdata_end`, then zeros to `__tbss_end`; and its alignment, written where `tls.rs` reads it. */
    . = ALIGN(64);
    .tdata : {
        __tdata_start = .;
        *(.tdata .tdata.*)
        __tdata_end = .;
    }
    .tbss : {
        *(.tbss .tbss.*)
        __tbss_end = .;
    }
    .tls_alignment : {
        . = ALIGN(8);
        __tls_alignment = .;
        QUAD(MAX(ALIGNOF(.tdata), ALIGNOF(.tbss)))
    }

    /* The boot tables and stacks, in use while the entry clears the rest: before it, so that `.bss.*` does not take them in. */
    . = ALIGN(4096);
    .bss.boot (NOLOAD) : { *(.bss.boot) }
    .bss (NOLOAD) : {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }
    . = ALIGN(4096);
    _end = .;

    /DISCARD/ : { *(.comment) *(.note.GNU-stack) }
}
