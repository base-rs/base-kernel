// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Starting the application processors.
//!
//! A started CPU begins in real mode at the page its startup IPI names. The trampoline below is copied to `TRAMPOLINE` (below 1 MiB, where the heap never reaches), moves through protected mode into long mode on the kernel's page tables, and calls the entry with the CPU's index on its own stack. CPUs start one at a time, so one copy of the parameters serves them all.

use super::apic;
use crate::time;
use core::sync::atomic::{AtomicBool, Ordering};

const TRAMPOLINE: u64 = 0x8000;

core::arch::global_asm!(
    r#"
    .set AP_BASE, 0x8000
    .pushsection .rodata.ap_trampoline, "a"
    .global ap_trampoline_start
    .code16
ap_trampoline_start:
    cli
    cld
    xorw %ax, %ax
    movw %ax, %ds
    lgdtl AP_BASE + (ap_gdt_pointer - ap_trampoline_start)
    movl %cr0, %eax
    orl $1, %eax
    movl %eax, %cr0
    ljmpl $0x18, $(AP_BASE + (ap_protected - ap_trampoline_start))

    .code32
ap_protected:
    movw $0x20, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    # CR4: PAE, OSFXSR, OSXMMEXCPT.
    movl %cr4, %eax
    orl $((1 << 5) | (1 << 9) | (1 << 10)), %eax
    movl %eax, %cr4
    movl AP_BASE + (ap_page_table - ap_trampoline_start), %eax
    movl %eax, %cr3
    # EFER: long mode, no-execute.
    movl $0xC0000080, %ecx
    rdmsr
    orl $((1 << 8) | (1 << 11)), %eax
    wrmsr
    # CR0: paging, monitor coprocessor; clear x87 emulation.
    movl %cr0, %eax
    andl $~(1 << 2), %eax
    orl $((1 << 31) | (1 << 1)), %eax
    movl %eax, %cr0
    ljmp $0x08, $(AP_BASE + (ap_long - ap_trampoline_start))

    .code64
ap_long:
    xorl %eax, %eax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    movw %ax, %fs
    movw %ax, %gs
    movq AP_BASE + (ap_stack - ap_trampoline_start), %rsp
    movq AP_BASE + (ap_cpu - ap_trampoline_start), %rdi
    movq AP_BASE + (ap_entry - ap_trampoline_start), %rax
    xorq %rbp, %rbp
    callq *%rax
1:
    hlt
    jmp 1b

    .balign 8
ap_gdt:
    .quad 0
    .quad 0x00af9a000000ffff    # 0x08: 64-bit code
    .quad 0x00cf92000000ffff    # 0x10: data
    .quad 0x00cf9a000000ffff    # 0x18: 32-bit code
    .quad 0x00cf92000000ffff    # 0x20: 32-bit data
ap_gdt_end:
ap_gdt_pointer:
    .word ap_gdt_end - ap_gdt - 1
    .long AP_BASE + (ap_gdt - ap_trampoline_start)

    .balign 8
    .global ap_page_table, ap_stack, ap_cpu, ap_entry
ap_page_table:
    .quad 0
ap_stack:
    .quad 0
ap_cpu:
    .quad 0
ap_entry:
    .quad 0
    .global ap_trampoline_end
ap_trampoline_end:
    .code64
    .popsection
    "#,
    options(att_syntax)
);

unsafe extern "C" {
    static ap_trampoline_start: u8;
    static ap_trampoline_end: u8;
    static ap_page_table: u64;
    static ap_stack: u64;
    static ap_cpu: u64;
    static ap_entry: u64;
}

/// Set by a started CPU once it runs on its own stack, so the next can be started.
pub static STARTED: AtomicBool = AtomicBool::new(false);

/// The address in the trampoline's copy that corresponds to `symbol` in the image.
fn in_copy(symbol: *const u64) -> *mut u64 {
    (TRAMPOLINE + (symbol as u64 - (&raw const ap_trampoline_start) as u64)) as *mut u64
}

/// Start the CPU with this x2APIC ID, running `entry(index)` on the stack whose top is `stack_top`. Returns whether it started within a second.
///
/// # Safety
/// Call from the boot CPU, one CPU at a time, with `page_table` the kernel's level-4 table (below 4 GiB).
pub unsafe fn start(
    apic_id: u32,
    index: usize,
    stack_top: u64,
    page_table: u64,
    entry: extern "C" fn(usize) -> !,
) -> bool {
    // SAFETY: The trampoline page is identity-mapped RAM below 1 MiB that nothing else uses; the image's copy is read-only data.
    unsafe {
        let start = &raw const ap_trampoline_start;
        let length = (&raw const ap_trampoline_end) as usize - start as usize;
        core::ptr::copy_nonoverlapping(start, TRAMPOLINE as *mut u8, length);
        in_copy(&raw const ap_page_table).write_volatile(page_table);
        in_copy(&raw const ap_stack).write_volatile(stack_top);
        in_copy(&raw const ap_cpu).write_volatile(index as u64);
        in_copy(&raw const ap_entry).write_volatile(entry as usize as u64);
    }
    STARTED.store(false, Ordering::SeqCst);

    // INIT, then the startup IPI, repeated once as the specification recommends.
    apic::send_init(apic_id);
    time::spin_for(10_000_000);
    for _ in 0..2 {
        apic::send_startup(apic_id, (TRAMPOLINE >> 12) as u8);
        let deadline = time::monotonic_nanoseconds() + 200_000;
        while time::monotonic_nanoseconds() < deadline {
            if STARTED.load(Ordering::Acquire) {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    let deadline = time::monotonic_nanoseconds() + 1_000_000_000;
    while time::monotonic_nanoseconds() < deadline {
        if STARTED.load(Ordering::Acquire) {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}
