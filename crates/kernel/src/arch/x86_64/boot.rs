// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PVH entry: QEMU (and Firecracker, Cloud Hypervisor) load the image's segments at their physical addresses and start the CPU at the address in the `XEN_ELFNOTE_PHYS32_ENTRY` note, in 32-bit protected mode with paging disabled and `ebx` holding the physical address of the `hvm_start_info` structure.
//!
//! The entry identity-maps the first 4 GiB with 2 MiB pages, enables SSE (Rust code may use it), switches to 64-bit mode and calls `kernel_main` on the boot stack. The image is linked at a fixed address below 2 GiB, so 32-bit absolute addresses reach every symbol.

core::arch::global_asm!(
    r#"
    .pushsection .note.Xen, "a", @note
    .balign 4
    .long 4                     # name size
    .long 4                     # descriptor size
    .long 18                    # XEN_ELFNOTE_PHYS32_ENTRY
    .asciz "Xen"
    .balign 4
    .long pvh_start
    .balign 4
    .popsection

    .pushsection .text.boot, "ax"
    .global _start
    .global pvh_start
    .code32
_start:
pvh_start:
    cli
    cld
    movl %ebx, boot_start_info
    movl $boot_stack_top, %esp

    # PML4[0] -> PDPT; PDPT[0..4] -> four page directories of 2 MiB pages covering 4 GiB.
    movl $boot_pdpt, %eax
    orl $0x3, %eax
    movl %eax, boot_pml4
    movl $boot_pd, %eax
    orl $0x3, %eax
    movl $boot_pdpt, %edi
    movl $4, %ecx
1:
    movl %eax, (%edi)
    movl $0, 4(%edi)
    addl $0x1000, %eax
    addl $8, %edi
    decl %ecx
    jnz 1b

    movl $boot_pd, %edi
    xorl %ecx, %ecx
2:
    movl %ecx, %eax
    shll $21, %eax
    orl $0x83, %eax             # present, writable, 2 MiB page
    movl %eax, (%edi,%ecx,8)
    movl $0, 4(%edi,%ecx,8)
    incl %ecx
    cmpl $2048, %ecx
    jne 2b

    # CR4: PAE, OSFXSR, OSXMMEXCPT.
    movl %cr4, %eax
    orl $((1 << 5) | (1 << 9) | (1 << 10)), %eax
    movl %eax, %cr4
    movl $boot_pml4, %eax
    movl %eax, %cr3

    # EFER: long mode, no-execute.
    movl $0xC0000080, %ecx
    rdmsr
    orl $((1 << 8) | (1 << 11)), %eax
    wrmsr

    # CR0: paging, protection, monitor coprocessor; clear x87 emulation.
    movl %cr0, %eax
    andl $~(1 << 2), %eax
    orl $((1 << 31) | (1 << 1) | 1), %eax
    movl %eax, %cr0

    lgdt boot_gdt_pointer
    ljmp $0x08, $long_mode_start

    .code64
long_mode_start:
    xorl %eax, %eax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movq $boot_stack_top, %rsp
    xorq %rbp, %rbp
    movl boot_start_info, %edi
    call kernel_main
3:
    hlt
    jmp 3b
    .popsection

    .pushsection .rodata.boot, "a"
    .balign 16
boot_gdt:
    .quad 0
    .quad 0x00af9a000000ffff    # 0x08: 64-bit code, ring 0
    .quad 0x00cf92000000ffff    # 0x10: data
boot_gdt_end:
    .balign 4
boot_gdt_pointer:
    .word boot_gdt_end - boot_gdt - 1
    .long boot_gdt
    .popsection

    .pushsection .bss.boot, "aw", @nobits
    .balign 4096
boot_pml4:
    .skip 4096
boot_pdpt:
    .skip 4096
boot_pd:
    .skip 4096 * 4
    .balign 16
boot_stack:
    .skip 1 << 20
boot_stack_top:
    .balign 8
boot_start_info:
    .skip 8
    .popsection
    "#,
    options(att_syntax)
);
