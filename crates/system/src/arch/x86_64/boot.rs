// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PVH entry: QEMU (and Firecracker, Cloud Hypervisor) load the image's segments at their physical addresses and start the CPU at the address in the `XEN_ELFNOTE_PHYS32_ENTRY` note, in 32-bit protected mode with paging disabled and `ebx` holding the physical address of the `hvm_start_info` structure.
//!
//! The entry identity-maps the first 4 GiB with 2 MiB pages, enables SSE (Rust code may use it), switches to 64-bit mode and calls `kernel_main` on the boot stack. The image is linked at a fixed address below 2 GiB, so 32-bit absolute addresses reach every symbol.
//!
//! A second entry, for our UEFI loader (`crates/boot`), is named by a note of our own (`BaseKernel`, type 1): it starts in 64-bit mode, as UEFI leaves the CPU, with paging on through an identity map, interrupts off, and `rdi` holding the start information's physical address, below 4 GiB. It builds the same page tables in 64-bit code, loads them and the same descriptor table, and joins the PVH entry in 64-bit mode.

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

    .pushsection .note.BaseKernel, "a", @note
    .balign 4
    .long 11                    # name size
    .long 8                     # descriptor size
    .long 1                     # the 64-bit entry
    .asciz "BaseKernel"
    .balign 4
    .quad entry64_start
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
    .global entry64_start
entry64_start:
    cli
    cld
    movl %edi, boot_start_info
    movq $boot_stack_top, %rsp

    # The same tables as above.
    movq $boot_pdpt, %rax
    orq $0x3, %rax
    movq %rax, boot_pml4
    movq $boot_pd, %rax
    orq $0x3, %rax
    movq $boot_pdpt, %rdi
    movl $4, %ecx
4:
    movq %rax, (%rdi)
    addq $0x1000, %rax
    addq $8, %rdi
    decl %ecx
    jnz 4b

    movq $boot_pd, %rdi
    xorq %rcx, %rcx
5:
    movq %rcx, %rax
    shlq $21, %rax
    orq $0x83, %rax
    movq %rax, (%rdi,%rcx,8)
    incq %rcx
    cmpq $2048, %rcx
    jne 5b

    # Our tables, which identity-map this code as UEFI's did; first, so that clearing PCIDE below finds no process-context identifier in CR3.
    movq $boot_pml4, %rax
    movq %rax, %cr3
    # CR4 as the PVH entry leaves it, PAE, OSFXSR and OSXMMEXCPT, rather than whatever the firmware set: no global pages, which this write flushes, nor PCIDs, SMEP, SMAP, CET or protection keys. The loader refused five-level paging, which cannot be left in long mode.
    movq $((1 << 5) | (1 << 9) | (1 << 10)), %rax
    movq %rax, %cr4

    # EFER: no-execute (long mode is on already).
    movl $0xC0000080, %ecx
    rdmsr
    orl $(1 << 11), %eax
    wrmsr

    # CR0 set whole, rather than the firmware's: paging, protection, monitor coprocessor, extension type, and native numeric errors; caches on, no write protection (after CR4 has cleared CET, as it must be), x87 emulation or task switch.
    movq $((1 << 31) | (1 << 5) | (1 << 4) | (1 << 1) | 1), %rax
    movq %rax, %cr0

    # No FS or GS base from the firmware: a GS base is taken to mean that the CPU's data is set up.
    xorl %eax, %eax
    xorl %edx, %edx
    movl $0xC0000100, %ecx
    wrmsr
    movl $0xC0000101, %ecx
    wrmsr
    movl $0xC0000102, %ecx
    wrmsr

    # Our descriptor table, then its code segment, by a far return.
    lgdt boot_gdt_pointer64
    pushq $0x08
    movq $long_mode_start, %rax
    pushq %rax
    lretq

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
    # In 64-bit mode, `lgdt` reads an 8-byte base.
    .balign 4
boot_gdt_pointer64:
    .word boot_gdt_end - boot_gdt - 1
    .quad boot_gdt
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
