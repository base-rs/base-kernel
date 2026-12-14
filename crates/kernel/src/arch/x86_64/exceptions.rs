//! The exception table: every CPU exception prints the fault and stops the virtual machine. Interrupts and recoverable faults come with later milestones.

use super::read_cr2;
use core::mem::size_of;

core::arch::global_asm!(
    r#"
    .pushsection .text.exceptions, "ax"
exception_stub_0:
    push 0
    push 0
    jmp exception_common
exception_stub_1:
    push 0
    push 1
    jmp exception_common
exception_stub_2:
    push 0
    push 2
    jmp exception_common
exception_stub_3:
    push 0
    push 3
    jmp exception_common
exception_stub_4:
    push 0
    push 4
    jmp exception_common
exception_stub_5:
    push 0
    push 5
    jmp exception_common
exception_stub_6:
    push 0
    push 6
    jmp exception_common
exception_stub_7:
    push 0
    push 7
    jmp exception_common
exception_stub_8:
    push 8
    jmp exception_common
exception_stub_9:
    push 0
    push 9
    jmp exception_common
exception_stub_10:
    push 10
    jmp exception_common
exception_stub_11:
    push 11
    jmp exception_common
exception_stub_12:
    push 12
    jmp exception_common
exception_stub_13:
    push 13
    jmp exception_common
exception_stub_14:
    push 14
    jmp exception_common
exception_stub_15:
    push 0
    push 15
    jmp exception_common
exception_stub_16:
    push 0
    push 16
    jmp exception_common
exception_stub_17:
    push 17
    jmp exception_common
exception_stub_18:
    push 0
    push 18
    jmp exception_common
exception_stub_19:
    push 0
    push 19
    jmp exception_common
exception_stub_20:
    push 0
    push 20
    jmp exception_common
exception_stub_21:
    push 21
    jmp exception_common
exception_stub_22:
    push 0
    push 22
    jmp exception_common
exception_stub_23:
    push 0
    push 23
    jmp exception_common
exception_stub_24:
    push 0
    push 24
    jmp exception_common
exception_stub_25:
    push 0
    push 25
    jmp exception_common
exception_stub_26:
    push 0
    push 26
    jmp exception_common
exception_stub_27:
    push 0
    push 27
    jmp exception_common
exception_stub_28:
    push 0
    push 28
    jmp exception_common
exception_stub_29:
    push 29
    jmp exception_common
exception_stub_30:
    push 30
    jmp exception_common
exception_stub_31:
    push 0
    push 31
    jmp exception_common

exception_common:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    call exception_handler
    ud2
    .popsection

    .pushsection .rodata.exceptions, "a"
    .balign 8
    .global exception_stubs
exception_stubs:
    .quad exception_stub_0
    .quad exception_stub_1
    .quad exception_stub_2
    .quad exception_stub_3
    .quad exception_stub_4
    .quad exception_stub_5
    .quad exception_stub_6
    .quad exception_stub_7
    .quad exception_stub_8
    .quad exception_stub_9
    .quad exception_stub_10
    .quad exception_stub_11
    .quad exception_stub_12
    .quad exception_stub_13
    .quad exception_stub_14
    .quad exception_stub_15
    .quad exception_stub_16
    .quad exception_stub_17
    .quad exception_stub_18
    .quad exception_stub_19
    .quad exception_stub_20
    .quad exception_stub_21
    .quad exception_stub_22
    .quad exception_stub_23
    .quad exception_stub_24
    .quad exception_stub_25
    .quad exception_stub_26
    .quad exception_stub_27
    .quad exception_stub_28
    .quad exception_stub_29
    .quad exception_stub_30
    .quad exception_stub_31
    .popsection
    "#
);

/// The registers saved by `exception_common`, then the vector and error code, then the CPU's interrupt frame.
#[repr(C)]
struct Frame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

const NAMES: [&str; 32] = [
    "divide error",
    "debug",
    "non-maskable interrupt",
    "breakpoint",
    "overflow",
    "bound range exceeded",
    "invalid opcode",
    "device not available",
    "double fault",
    "coprocessor segment overrun",
    "invalid TSS",
    "segment not present",
    "stack-segment fault",
    "general protection fault",
    "page fault",
    "reserved",
    "x87 floating-point exception",
    "alignment check",
    "machine check",
    "SIMD floating-point exception",
    "virtualization exception",
    "control protection exception",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "hypervisor injection exception",
    "VMM communication exception",
    "security exception",
    "reserved",
];

#[unsafe(no_mangle)]
extern "C" fn exception_handler(frame: &Frame) -> ! {
    let vector = frame.vector as usize;
    crate::console::print_fmt(format_args!(
        "\nbase-kernel: {} (vector {}, error {:#x}) at rip {:#x}, rsp {:#x}, cr2 {:#x}\n\
         rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rbp {:#x}\n\
         r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}\n",
        NAMES.get(vector).copied().unwrap_or("interrupt"),
        vector,
        frame.error,
        frame.rip,
        frame.rsp,
        read_cr2(),
        frame.rax,
        frame.rbx,
        frame.rcx,
        frame.rdx,
        frame.rsi,
        frame.rdi,
        frame.rbp,
        frame.r8,
        frame.r9,
        frame.r10,
        frame.r11,
        frame.r12,
        frame.r13,
        frame.r14,
        frame.r15,
    ));
    crate::exit::exit(crate::exit::FAULT_STATUS)
}

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u64,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Gate {
    offset_low: u16,
    selector: u16,
    options: u16,
    offset_middle: u16,
    offset_high: u32,
    reserved: u32,
}

static IDT: crate::BootCell<[Gate; 32]> = crate::BootCell::new(
    [Gate {
        offset_low: 0,
        selector: 0,
        options: 0,
        offset_middle: 0,
        offset_high: 0,
        reserved: 0,
    }; 32],
);

/// Install the exception table on this CPU.
pub fn init() {
    unsafe extern "C" {
        static exception_stubs: [u64; 32];
    }
    // SAFETY: Called once on the boot CPU before other CPUs start; the stubs are defined above.
    unsafe {
        let idt = &mut *IDT.get();
        for (gate, &stub) in idt.iter_mut().zip(exception_stubs.iter()) {
            *gate = Gate {
                offset_low: stub as u16,
                selector: 0x08,
                options: 0x8E00, // present, ring 0, interrupt gate
                offset_middle: (stub >> 16) as u16,
                offset_high: (stub >> 32) as u32,
                reserved: 0,
            };
        }
        let pointer = Pointer {
            limit: (size_of::<[Gate; 32]>() - 1) as u16,
            base: idt.as_ptr() as u64,
        };
        core::arch::asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
    }
}
