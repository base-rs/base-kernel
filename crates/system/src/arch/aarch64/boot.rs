// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The Linux arm64 Image entry (Linux's `Documentation/arch/arm64/booting.rst`), which QEMU's `virt` machine, Firecracker and Cloud Hypervisor start the kernel through: the image, flattened from the ELF so that its header is the first byte (`link.ld`), is placed at a 2 MiB aligned address in RAM, wherever the monitor chooses, and started at its first instruction with the MMU off, at EL2 or EL1, and `x0` holding the device tree's physical address.
//!
//! The entry drops to EL1 from EL2, enables floating point, which Rust code uses, and builds the boot translation tables: every gigabyte of the first 512 GiB as device memory, but those holding the image and the device tree, which are normal. With the MMU and caches on, it applies the image's relative relocations, as it is linked at 0 and runs wherever it was placed, clears its zero-initialized data, and calls `kernel_main` with the device tree's address, threads' stack, `SP_EL0`, and exceptions', `SP_EL1`, each a boot stack of its own. `memory::init` then replaces the tables with the identity map, RAM normal and the rest device memory, as the device tree says.
//!
//! An application processor started by PSCI's `CPU_ON` (`smp`) enters at `secondary_entry`, also with the MMU off, and `x0` holding its start block: it drops to EL1 the same way, loads the kernel's tables, and calls its entry on its own stacks.

core::arch::global_asm!(
    r#"
    .pushsection .text.boot, "ax"
    .global _start
_start:
    // The Image header: the branch over it, the offset from a 2 MiB boundary to place the image at (none), its size in memory, zero-initialized data and boot stacks included, and its flags: little-endian, 4 KiB pages, placed anywhere in RAM.
    b       primary_entry
    .long   0
    .quad   0
    .quad   _end - _start
    .quad   0xA
    .quad   0
    .quad   0
    .quad   0
    .ascii  "ARM\x64"
    .long   0

primary_entry:
    // The kernel is built for LSE's atomics and RCpc's load-acquire (`.cargo/config.toml`), which a CPU without them would fault on at its first lock, with no console to say so: it stops here instead, before any Rust runs. The UEFI loader checks too, and says why.
    mrs     x1, id_aa64isar0_el1
    ubfx    x1, x1, #20, #4
    cmp     x1, #2
    b.lo    unsupported
    mrs     x1, id_aa64isar1_el1
    ubfx    x1, x1, #20, #4
    cbz     x1, unsupported
    mov     x19, x0
    bl      enter_el1
    msr     daifset, #0xf
    msr     spsel, #1
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0
    isb

    // The boot tables: level 0's first entry points at level 1, whose 512 gigabytes are device memory, but for those holding the image's first and last bytes and the device tree, which are normal.
    adrp    x0, boot_level0
    add     x0, x0, :lo12:boot_level0
    adrp    x1, boot_level1
    add     x1, x1, :lo12:boot_level1
    orr     x2, x1, #3
    str     x2, [x0]
    mov     x3, #1
1:
    str     xzr, [x0, x3, lsl #3]
    add     x3, x3, #1
    cmp     x3, #512
    b.ne    1b
    adrp    x4, __image_start
    lsr     x4, x4, #30
    adrp    x5, _end
    lsr     x5, x5, #30
    lsr     x6, x19, #30
    mov     x3, #0
2:
    lsl     x7, x3, #30
    cmp     x3, x4
    b.eq    3f
    cmp     x3, x5
    b.eq    3f
    cmp     x3, x6
    b.eq    3f
    // Device-nGnRE (attribute 1), accessed, never executed; not global, as are all the boot tables' entries, so that none can match the kernel's tables', loaded under another ASID (`paging::load`), which map the same addresses in other sizes.
    mov     x8, #0xc05
    movk    x8, #0x60, lsl #48
    b       4f
3:
    // Normal (attribute 0), inner shareable, accessed, not executed at EL0, not global.
    mov     x8, #0xf01
    movk    x8, #0x40, lsl #48
4:
    orr     x8, x8, x7
    str     x8, [x1, x3, lsl #3]
    add     x3, x3, #1
    cmp     x3, #512
    b.ne    2b
    // Written with the MMU off, past any cache: lines of them cached before would be found instead by walks through the cache, so they are invalidated.
    dmb     sy
    mrs     x2, ctr_el0
    ubfx    x2, x2, #16, #4
    mov     x3, #4
    lsl     x2, x3, x2
    add     x3, x0, #(2 * 4096)
5:
    dc      ivac, x0
    add     x0, x0, x2
    cmp     x0, x3
    b.lo    5b
    dsb     sy
    adrp    x0, boot_level0
    add     x0, x0, :lo12:boot_level0
    bl      enable_mmu

    // The image's relative relocations, against where it was placed.
    adrp    x0, __image_start
    add     x0, x0, :lo12:__image_start
    adrp    x1, __rela_start
    add     x1, x1, :lo12:__rela_start
    adrp    x2, __rela_end
    add     x2, x2, :lo12:__rela_end
6:
    cmp     x1, x2
    b.hs    7f
    ldp     x3, x4, [x1], #16
    ldr     x5, [x1], #8
    // R_AARCH64_RELATIVE; the image has no others.
    cmp     w4, #1027
    b.ne    6b
    add     x5, x5, x0
    str     x5, [x0, x3]
    b       6b
7:
    adrp    x0, __bss_start
    add     x0, x0, :lo12:__bss_start
    adrp    x1, __bss_end
    add     x1, x1, :lo12:__bss_end
8:
    cmp     x0, x1
    b.hs    9f
    stp     xzr, xzr, [x0], #16
    b       8b
9:
    adrp    x0, BOOT_DEVICE_TREE
    str     x19, [x0, :lo12:BOOT_DEVICE_TREE]
    // Exceptions vectored before any Rust runs, which the console's reading of the device tree is.
    adrp    x0, exception_vectors
    add     x0, x0, :lo12:exception_vectors
    msr     vbar_el1, x0
    isb
    adrp    x0, boot_exception_stack_top
    add     x0, x0, :lo12:boot_exception_stack_top
    mov     sp, x0
    msr     spsel, #0
    adrp    x0, boot_stack_top
    add     x0, x0, :lo12:boot_stack_top
    mov     sp, x0
    msr     tpidr_el1, xzr
    mov     x29, #0
    mov     x30, #0
    mov     x0, x19
    bl      kernel_main
10:
    wfi
    b       10b

    // An application processor's entry, with `x0` its start block (`smp::Start`): the kernel's tables, its stack, its exception stack, its index and its entry.
    .global secondary_entry
secondary_entry:
    mov     x19, x0
    bl      enter_el1
    msr     daifset, #0xf
    msr     spsel, #1
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0
    isb
    ldr     x0, [x19]
    bl      enable_mmu
    ldr     x0, [x19, #16]
    mov     sp, x0
    msr     spsel, #0
    ldr     x0, [x19, #8]
    mov     sp, x0
    msr     tpidr_el1, xzr
    mov     x29, #0
    mov     x30, #0
    ldr     x1, [x19, #32]
    ldr     x0, [x19, #24]
    blr     x1
11:
    wfi
    b       11b

    // A CPU without the atomics the kernel is built for waits here for ever, its interrupts masked, halted rather than spinning, as an emulator's `wfe` would.
unsupported:
    wfi
    b       unsupported

    // From EL2, if entered there, to EL1, returning to the caller there: EL1 in AArch64, with the counter and the virtual timer, its GICv3 system registers if the CPU has them, floating point untrapped, and its MMU off. At EL1 already, return.
enter_el1:
    mrs     x0, CurrentEL
    cmp     x0, #(2 << 2)
    b.ne    2f
    mov     x0, #(1 << 31)
    msr     hcr_el2, x0
    mov     x0, #3
    msr     cnthctl_el2, x0
    msr     cntvoff_el2, xzr
    mrs     x0, id_aa64pfr0_el1
    ubfx    x0, x0, #24, #4
    cbz     x0, 1f
    // ICC_SRE_EL2: system registers, and EL1's use of its own (SRE and Enable).
    mrs     x0, s3_4_c12_c9_5
    mov     x1, #0x9
    orr     x0, x0, x1
    msr     s3_4_c12_c9_5, x0
    isb
1:
    // EL1's reads of its ID registers find the CPU's own, which `hardware_id` and the GIC go by; and its performance counters all its own, untrapped.
    mrs     x0, midr_el1
    msr     vpidr_el2, x0
    mrs     x0, mpidr_el1
    msr     vmpidr_el2, x0
    mrs     x0, pmcr_el0
    ubfx    x0, x0, #11, #5
    msr     mdcr_el2, x0
    mov     x0, #0x33ff
    msr     cptr_el2, x0
    msr     hstr_el2, xzr
    mov     x0, #0x0800
    movk    x0, #0x30d0, lsl #16
    msr     sctlr_el1, x0
    mov     x0, #0x3c5
    msr     spsr_el2, x0
    adr     x0, 2f
    msr     elr_el2, x0
    eret
2:
    ret

    // Turn the MMU on with the translation table at `x0`: the memory attributes `paging::MAIR` names; 48-bit addresses through `TTBR0_EL1` alone, walked through the caches, inner shareable, with 4 KiB pages, and as many physical address bits as the CPU has, up to 48; then caches on, alignment unchecked.
enable_mmu:
    mov     x1, #0x04ff
    msr     mair_el1, x1
    // T1SZ 16 too, though TTBR1 is never walked.
    mov     x1, #0x3510
    movk    x1, #0x0090, lsl #16
    mrs     x2, id_aa64mmfr0_el1
    and     x2, x2, #0xf
    mov     x3, #5
    cmp     x2, x3
    csel    x2, x3, x2, hi
    bfi     x1, x2, #32, #3
    msr     tcr_el1, x1
    msr     ttbr0_el1, x0
    isb
    tlbi    vmalle1
    dsb     nsh
    isb
    mov     x1, #0x181d
    movk    x1, #0x30d0, lsl #16
    msr     sctlr_el1, x1
    isb
    ret
    .popsection

    // Outside the zero-initialized data the entry clears, as the boot tables are in use by then.
    .pushsection .bss.boot, "aw", @nobits
    .balign 4096
boot_level0:
    .skip 4096
boot_level1:
    .skip 4096
    .balign 16
boot_stack:
    .skip 1 << 20
boot_stack_top:
boot_exception_stack:
    .skip 64 << 10
boot_exception_stack_top:
    .popsection
    "#
);
