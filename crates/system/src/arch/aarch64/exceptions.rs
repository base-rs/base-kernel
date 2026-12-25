// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Exceptions, at EL1: the vector table (`VBAR_EL1`), whose first group, for exceptions taken from code on `SP_EL0`, as every thread and idle loop runs, is the one the kernel uses; the second, from code on `SP_EL1`, the exception stack, would be a fault while handling one.
//!
//! Faults save every register on the CPU's exception stack, where a thread's stack overflow can still be reported, and report them, as x86_64's do, before the machine stops. IRQs, taken only while the CPU is idle, are taken and ended in assembly, but for the profiler's, taken in threads too, built with it (`gic`), which `profile` takes, its handler's registers saved here: an LPI, one of a slot's (`gic::LPIS_PER_SLOT`), or an SPI a slot was routed (`gic::route_spi`), sets its slot's bit in the CPU's pending interrupts (`cpu::Cpu::interrupts`), which the idle loop dispatches; the virtual timer's is quieted by turning the timer off, which the idle loop arms again; the wake SGI only wakes.

use crate::cpu::Cpu;
use core::arch::asm;
use core::mem::offset_of;

/// What `save_and_report` saved: x0 to x30, then `SP_EL0`, `ELR_EL1`, `SPSR_EL1`, `ESR_EL1` and `FAR_EL1`.
#[repr(C)]
pub struct Frame {
    registers: [u64; 31],
    stack_pointer: u64,
    link: u64,
    status: u64,
    syndrome: u64,
    address: u64,
}

core::arch::global_asm!(
    r#"
    .macro report kind
    .balign 0x80
    sub     sp, sp, #(36 * 8)
    stp     x0, x1, [sp]
    mov     x0, #\kind
    b       save_and_report
    .endm

    .pushsection .text.vectors, "ax"
    .balign 0x800
    .global exception_vectors
exception_vectors:
    // From EL1 on SP_EL0: threads and idle loops.
    report  0
    .balign 0x80
    b       interrupt_entry
    report  2
    report  3
    // From EL1 on SP_EL1: within an exception's handling.
    report  4
    report  5
    report  6
    report  7
    // From EL0, which never runs.
    report  8
    report  9
    report  10
    report  11
    report  12
    report  13
    report  14
    report  15

save_and_report:
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    mrs     x1, sp_el0
    stp     x30, x1, [sp, #240]
    mrs     x1, elr_el1
    mrs     x2, spsr_el1
    stp     x1, x2, [sp, #256]
    mrs     x1, esr_el1
    mrs     x2, far_el1
    stp     x1, x2, [sp, #272]
    mov     x1, sp
    mov     x29, #0
    bl      exception_handler
1:
    wfi
    b       1b

interrupt_entry:
    stp     x0, x1, [sp, #-32]!
    stp     x2, x3, [sp, #16]
    mrs     x0, icc_iar1_el1
    and     x0, x0, #0xffffff
    // 1020 to 1023 are special: none to take.
    sub     x1, x0, #1020
    cmp     x1, #4
    b.lo    5f
    msr     icc_eoir1_el1, x0
    .if {profiling}
    // The performance monitors' overflow: the profiler's, taken in a thread too.
    adrp    x1, {sampled}
    ldr     w1, [x1, :lo12:{sampled}]
    cmp     x0, x1
    b.eq    10f
    .endif
    // An LPI: this CPU's slot of its block.
    mov     x1, #{first_lpi}
    cmp     x0, x1
    b.hs    2f
    // An SPI routed to a slot.
    cmp     x0, #{first_spi}
    b.lo    3f
    cmp     x0, #{spi_end}
    b.hs    4f
    adrp    x1, SPI_SLOTS
    add     x1, x1, :lo12:SPI_SLOTS
    sub     x2, x0, #{first_spi}
    ldrb    w2, [x1, x2]
    cbz     w2, 4f
    sub     x2, x2, #1
    b       6f
2:
    sub     x2, x0, x1
    lsr     x2, x2, #{slot_shift}
    and     x2, x2, #({vectors} - 1)
    mrs     x1, tpidr_el1
    mov     x3, #1
    lsl     x2, x3, x2
    add     x1, x1, #{pending}
7:
    ldxr    x3, [x1]
    orr     x3, x3, x2
    stxr    w0, x3, [x1]
    cbnz    w0, 7b
    // An LPI has no active state to end.
    b       5f
3:
    // A PPI or SGI: the virtual timer's, turned off, so that its level falls; the wake SGI, which only wakes.
    adrp    x1, {timer}
    ldr     w1, [x1, :lo12:{timer}]
    cmp     x0, x1
    b.ne    4f
    msr     cntv_ctl_el0, xzr
    isb
4:
    msr     icc_dir_el1, x0
    b       5f
6:
    // A slot's SPI: its bit set; deactivated now unless a handler's, which `gic::end_late_interrupts` deactivates.
    mrs     x1, tpidr_el1
    mov     x3, #1
    lsl     x2, x3, x2
    ldr     x3, [x1, #{late}]
    tst     x3, x2
    b.ne    8f
    msr     icc_dir_el1, x0
8:
    add     x1, x1, #{pending}
9:
    ldxr    x3, [x1]
    orr     x3, x3, x2
    stxr    w0, x3, [x1]
    cbnz    w0, 9b
5:
    ldp     x2, x3, [sp, #16]
    ldp     x0, x1, [sp], #32
    eret
    .if {profiling}
10:
    // The registers the profiler's handler may change, beyond the four saved: x4 to x18, the frame pointer and the link register, the SIMD registers and their controls and status; and the interrupt, in x0.
    sub     sp, sp, #672
    stp     x4, x5, [sp]
    stp     x6, x7, [sp, #16]
    stp     x8, x9, [sp, #32]
    stp     x10, x11, [sp, #48]
    stp     x12, x13, [sp, #64]
    stp     x14, x15, [sp, #80]
    stp     x16, x17, [sp, #96]
    stp     x18, x0, [sp, #112]
    stp     x29, x30, [sp, #128]
    stp     q0, q1, [sp, #160]
    stp     q2, q3, [sp, #192]
    stp     q4, q5, [sp, #224]
    stp     q6, q7, [sp, #256]
    stp     q8, q9, [sp, #288]
    stp     q10, q11, [sp, #320]
    stp     q12, q13, [sp, #352]
    stp     q14, q15, [sp, #384]
    stp     q16, q17, [sp, #416]
    stp     q18, q19, [sp, #448]
    stp     q20, q21, [sp, #480]
    stp     q22, q23, [sp, #512]
    stp     q24, q25, [sp, #544]
    stp     q26, q27, [sp, #576]
    stp     q28, q29, [sp, #608]
    stp     q30, q31, [sp, #640]
    mrs     x1, fpcr
    mrs     x2, fpsr
    stp     x1, x2, [sp, #144]
    // The interrupted instruction, frame pointer and stack pointer, a thread's or an idle loop's.
    mrs     x0, elr_el1
    mov     x1, x29
    mrs     x2, sp_el0
    bl      profile_interrupt
    ldp     x1, x2, [sp, #144]
    msr     fpcr, x1
    msr     fpsr, x2
    ldp     q0, q1, [sp, #160]
    ldp     q2, q3, [sp, #192]
    ldp     q4, q5, [sp, #224]
    ldp     q6, q7, [sp, #256]
    ldp     q8, q9, [sp, #288]
    ldp     q10, q11, [sp, #320]
    ldp     q12, q13, [sp, #352]
    ldp     q14, q15, [sp, #384]
    ldp     q16, q17, [sp, #416]
    ldp     q18, q19, [sp, #448]
    ldp     q20, q21, [sp, #480]
    ldp     q22, q23, [sp, #512]
    ldp     q24, q25, [sp, #544]
    ldp     q26, q27, [sp, #576]
    ldp     q28, q29, [sp, #608]
    ldp     q30, q31, [sp, #640]
    ldp     x29, x30, [sp, #128]
    ldp     x18, x1, [sp, #112]
    // Deactivated once the handler has cleared the overflow, as the interrupt is a level's, which would otherwise come again at once.
    msr     icc_dir_el1, x1
    ldp     x16, x17, [sp, #96]
    ldp     x14, x15, [sp, #80]
    ldp     x12, x13, [sp, #64]
    ldp     x10, x11, [sp, #48]
    ldp     x8, x9, [sp, #32]
    ldp     x6, x7, [sp, #16]
    ldp     x4, x5, [sp]
    add     sp, sp, #672
    cbnz    w0, 5b
    // Not the profiler's to take: reported as any IRQ out of place is, the machine stopped.
    ldp     x2, x3, [sp, #16]
    ldp     x0, x1, [sp], #32
    sub     sp, sp, #(36 * 8)
    stp     x0, x1, [sp]
    mov     x0, #1
    b       save_and_report
    .endif
    .popsection
    "#,
    first_lpi = const super::gic::FIRST_LPI,
    first_spi = const super::gic::FIRST_SPI,
    spi_end = const super::gic::SPI_END,
    vectors = const crate::interrupt::DEVICE_VECTORS,
    slot_shift = const super::gic::LPIS_PER_SLOT.trailing_zeros(),
    pending = const offset_of!(Cpu, interrupts),
    late = const offset_of!(Cpu, late_eoi),
    timer = sym super::timer::INTERRUPT,
    profiling = const cfg!(feature = "profiler") as u32,
    sampled = sym super::gic::PERFORMANCE_MONITOR,
);

unsafe extern "C" {
    static exception_vectors: u8;
}

/// What each group's four kinds of exception are.
const KINDS: [&str; 4] = ["synchronous exception", "IRQ", "FIQ", "SError"];
const GROUPS: [&str; 4] = [
    "",
    " within an exception's handling",
    " from EL0",
    " from EL0 in AArch32",
];

/// What an exception class of `ESR_EL1` is.
fn class(syndrome: u64) -> &'static str {
    match syndrome >> 26 {
        0x00 => "unknown instruction",
        0x01 => "WFI or WFE trapped",
        0x07 => "floating point trapped",
        0x0E => "illegal execution state",
        0x15 => "SVC",
        0x18 => "system register access trapped",
        0x20 | 0x21 => "instruction abort",
        0x22 => "PC alignment fault",
        0x24 | 0x25 => "data abort",
        0x26 => "SP alignment fault",
        0x2F => "SError",
        0x3C => "BRK",
        _ => "exception",
    }
}

#[unsafe(no_mangle)]
extern "C" fn exception_handler(kind: u64, frame: &Frame) -> ! {
    let (group, which) = (kind as usize / 4, kind as usize % 4);
    // TPIDR_EL1 addresses this CPU's data once `cpu::enter` has run.
    let cpu = if super::cpu_base() != 0 {
        crate::cpu::current_index() as isize
    } else {
        -1
    };
    let stacks =
        crate::memory::STACK_REGION..crate::memory::STACK_REGION + crate::memory::STACK_REGION_SIZE;
    let abort = matches!(frame.syndrome >> 26, 0x24 | 0x25);
    let note = if abort && stacks.contains(&frame.address) {
        ": a thread overflowed its stack"
    } else {
        ""
    };
    let described = if which == 0 {
        class(frame.syndrome)
    } else {
        KINDS[which]
    };
    let registers = &frame.registers;
    crate::console::print_fmt(format_args!(
        "\nbase-kernel: cpu {}: {}{}{} (ESR {:#x}) at pc {:#x}, sp {:#x}, far {:#x}, spsr {:#x}\n\
         x0 {:#x} x1 {:#x} x2 {:#x} x3 {:#x} x4 {:#x} x5 {:#x} x6 {:#x} x7 {:#x}\n\
         x8 {:#x} x9 {:#x} x10 {:#x} x11 {:#x} x12 {:#x} x13 {:#x} x14 {:#x} x15 {:#x}\n\
         x16 {:#x} x17 {:#x} x18 {:#x} x19 {:#x} x20 {:#x} x21 {:#x} x22 {:#x} x23 {:#x}\n\
         x24 {:#x} x25 {:#x} x26 {:#x} x27 {:#x} x28 {:#x} x29 {:#x} x30 {:#x}\n",
        cpu,
        described,
        GROUPS[group.min(3)],
        note,
        frame.syndrome,
        frame.link,
        frame.stack_pointer,
        frame.address,
        frame.status,
        registers[0],
        registers[1],
        registers[2],
        registers[3],
        registers[4],
        registers[5],
        registers[6],
        registers[7],
        registers[8],
        registers[9],
        registers[10],
        registers[11],
        registers[12],
        registers[13],
        registers[14],
        registers[15],
        registers[16],
        registers[17],
        registers[18],
        registers[19],
        registers[20],
        registers[21],
        registers[22],
        registers[23],
        registers[24],
        registers[25],
        registers[26],
        registers[27],
        registers[28],
        registers[29],
        registers[30],
    ));
    crate::exit::exit(crate::exit::FAULT_STATUS)
}

/// Take exceptions through the kernel's vectors, on the boot CPU, before anything can fault.
pub fn init() {
    load();
}

/// Take exceptions through the kernel's vectors, on this CPU, and SErrors, asynchronous aborts such as a bad device access's, which are reported rather than left pending.
pub fn load() {
    // SAFETY: The table is the kernel's, aligned to 2 KiB as `VBAR_EL1` needs.
    unsafe {
        asm!("msr vbar_el1, {}", "isb", "msr daifclr, #4", in(reg) &raw const exception_vectors, options(nostack, preserves_flags))
    };
}
