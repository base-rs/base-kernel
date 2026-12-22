// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The interrupt descriptor table: every CPU exception prints the fault and stops the virtual machine, and the APIC's vectors (`apic`) acknowledge their interrupt and return to the idle loop.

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
    .global exception_stub_2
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

    # Taken only at `wait_for_interrupt`'s `hlt`: acknowledge and return.
    .global apic_interrupt
apic_interrupt:
    push rax
    push rcx
    push rdx
    mov ecx, 0x80B
    xor eax, eax
    xor edx, edx
    wrmsr
    pop rdx
    pop rcx
    pop rax
    iretq

    .global spurious_interrupt
spurious_interrupt:
    iretq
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

#[cfg(feature = "profiler")]
core::arch::global_asm!(
    r#"
    .pushsection .text.exceptions, "ax"
    # A non-maskable interrupt, on its own stack: the profiler's, if `profile_nmi` takes it, which interrupts any code, so that every register it may change is kept, the SSE state too (the kernel enables no other); otherwise, as the exception it is.
    .global nmi_entry
nmi_entry:
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    # The interrupted instruction, frame pointer and stack pointer: the CPU's frame's RIP and RSP, above the 9 registers saved.
    mov rdi, [rsp + 72]
    mov rsi, rbp
    mov rdx, [rsp + 96]
    push rbp
    mov rbp, rsp
    sub rsp, 512
    and rsp, -16
    fxsave [rsp]
    # The direction the calling convention has, which the interrupted code, as a backward copy, may have reversed; `iretq` restores its flags.
    cld
    call profile_nmi
    fxrstor [rsp]
    mov rsp, rbp
    pop rbp
    test al, al
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    jz exception_stub_2
    iretq
    .popsection
    "#
);

// Device vectors: each stub records its vector in the CPU's pending mask (`Cpu::interrupts`, through the GS base), acknowledges the interrupt and returns; the idle loop wakes the thread registered for the vector. A vector that runs a kernel handler (`Cpu::late_eoi`) is acknowledged by the idle loop instead, after the handler has quieted its source, so that a level-triggered source is not delivered again meanwhile. The stubs are 16 bytes apart, from `device_interrupt_stubs`.
core::arch::global_asm!(
    r#"
    .pushsection .text.device_interrupts, "ax"
    .balign 16
    .global device_interrupt_stubs
device_interrupt_stubs:
    .set vector, 0
    .rept {count}
    .balign 16
    push rax
    mov eax, vector
    jmp device_interrupt_common
    .set vector, vector + 1
    .endr

device_interrupt_common:
    push rcx
    push rdx
    lock bts qword ptr gs:[{pending}], rax
    bt qword ptr gs:[{late}], rax
    jc 2f
    mov ecx, 0x80B
    xor eax, eax
    xor edx, edx
    wrmsr
2:
    pop rdx
    pop rcx
    pop rax
    iretq
    .popsection
    "#,
    count = const crate::interrupt::DEVICE_VECTORS,
    pending = const core::mem::offset_of!(crate::cpu::Cpu, interrupts),
    late = const core::mem::offset_of!(crate::cpu::Cpu, late_eoi),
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
    let address = read_cr2();
    // The GS base addresses this CPU's data once `cpu::enter` has run.
    let cpu = if super::gs_base() != 0 {
        crate::cpu::current_index() as isize
    } else {
        -1
    };
    let stacks =
        crate::memory::STACK_REGION..crate::memory::STACK_REGION + crate::memory::STACK_REGION_SIZE;
    let note = if vector == 14 && stacks.contains(&address) {
        ": a thread overflowed its stack"
    } else {
        ""
    };
    crate::console::print_fmt(format_args!(
        "\nbase-kernel: cpu {}: {}{} (vector {}, error {:#x}) at rip {:#x}, rsp {:#x}, cr2 {:#x}\n\
         rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rbp {:#x}\n\
         r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}\n",
        cpu,
        NAMES.get(vector).copied().unwrap_or("interrupt"),
        note,
        vector,
        frame.error,
        frame.rip,
        frame.rsp,
        address,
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

const EMPTY_GATE: Gate = Gate {
    offset_low: 0,
    selector: 0,
    options: 0,
    offset_middle: 0,
    offset_high: 0,
    reserved: 0,
};

static IDT: crate::BootCell<[Gate; 256]> = crate::BootCell::new([EMPTY_GATE; 256]);

/// An interrupt gate (interrupts stay disabled) to `handler`, on interrupt stack `stack` if nonzero.
fn gate(handler: u64, stack: u16) -> Gate {
    Gate {
        offset_low: handler as u16,
        selector: super::gdt::CODE_SELECTOR,
        options: 0x8E00 | stack, // present, ring 0, interrupt gate
        offset_middle: (handler >> 16) as u16,
        offset_high: (handler >> 32) as u32,
        reserved: 0,
    }
}

/// Build the table on the boot CPU and load it.
pub fn init() {
    unsafe extern "C" {
        static exception_stubs: [u64; 32];
        fn apic_interrupt();
        fn spurious_interrupt();
        fn device_interrupt_stubs();
    }
    // SAFETY: Called once on the boot CPU before other CPUs start; the stubs are defined above.
    unsafe {
        let idt = &mut *IDT.get();
        for (vector, (entry, &stub)) in idt.iter_mut().zip(exception_stubs.iter()).enumerate() {
            // Faults that may come from a broken stack run on the CPU's fault stack: double fault, page fault, machine check; and a non-maskable interrupt on a stack of its own, as it may arrive while a fault runs on that one.
            let stack = match vector {
                2 => super::gdt::NMI_STACK,
                8 | 14 | 18 => super::gdt::FAULT_STACK,
                _ => 0,
            };
            *entry = gate(stub, stack);
        }
        // Interrupts run on the interrupt stack: they may arrive while the idle loop polls.
        let interrupt = super::gdt::INTERRUPT_STACK;
        idt[usize::from(super::apic::TIMER_VECTOR)] =
            gate(apic_interrupt as *const () as u64, interrupt);
        idt[usize::from(super::apic::WAKE_VECTOR)] =
            gate(apic_interrupt as *const () as u64, interrupt);
        for index in 0..crate::interrupt::DEVICE_VECTORS {
            let stub = device_interrupt_stubs as *const () as u64 + 16 * index as u64;
            idt[usize::from(crate::interrupt::FIRST_DEVICE_VECTOR) + index] = gate(stub, interrupt);
        }
        // With the profiler, non-maskable interrupts may be its samples.
        #[cfg(feature = "profiler")]
        {
            unsafe extern "C" {
                fn nmi_entry();
            }
            idt[2] = gate(nmi_entry as *const () as u64, super::gdt::NMI_STACK);
        }
        idt[usize::from(super::apic::SPURIOUS_VECTOR)] = gate(
            spurious_interrupt as *const () as u64,
            super::gdt::INTERRUPT_STACK,
        );
    }
    load();
}

/// Load the table on this CPU.
pub fn load() {
    let pointer = Pointer {
        limit: (size_of::<[Gate; 256]>() - 1) as u16,
        base: IDT.get() as u64,
    };
    // SAFETY: The table is static and complete before any CPU loads it.
    unsafe {
        core::arch::asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags))
    };
}
