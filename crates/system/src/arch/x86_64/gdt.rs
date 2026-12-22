// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Per-CPU descriptor tables: the code segment, and a task-state segment whose interrupt stack catches faults that cannot run on the faulting stack, such as a thread overflowing into its guard page.

use crate::memory;
use alloc::boxed::Box;
use core::alloc::Layout;
use core::arch::asm;

pub const CODE_SELECTOR: u16 = 0x08;
const TSS_SELECTOR: u16 = 0x18;
/// The interrupt stack table entry that faults run on (see `exceptions`).
pub const FAULT_STACK: u16 = 1;
/// The interrupt stack table entry that interrupts run on, so that they never write below the interrupted code's stack pointer, where its red zone may be.
pub const INTERRUPT_STACK: u16 = 2;
/// The interrupt stack table entry that non-maskable interrupts run on, which the profiler's arrive as, anywhere, a fault's handling included, whose stack they must not overwrite.
pub const NMI_STACK: u16 = 3;
const STACK_SIZE: usize = 32 * 1024;

const CODE_64: u64 = 0x00AF_9A00_0000_FFFF;
const DATA: u64 = 0x00CF_9200_0000_FFFF;

#[repr(C, packed(4))]
struct TaskState {
    reserved0: u32,
    privilege_stacks: [u64; 3],
    reserved1: u64,
    interrupt_stacks: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    io_map_base: u16,
}

#[repr(C, align(16))]
struct Tables {
    gdt: [u64; 5],
    tss: TaskState,
}

#[repr(C, packed)]
struct Pointer {
    limit: u16,
    base: u64,
}

/// Build and load this CPU's descriptor tables.
pub fn init() -> Result<(), &'static str> {
    let layout = Layout::from_size_align(STACK_SIZE, 16).map_err(|_| "stack layout")?;
    let (fault_stack, interrupt_stack, nmi_stack) = (
        memory::allocate(layout),
        memory::allocate(layout),
        memory::allocate(layout),
    );
    if fault_stack.is_null() || interrupt_stack.is_null() || nmi_stack.is_null() {
        return Err("out of memory for the interrupt stacks");
    }
    let tables = Box::leak(Box::new(Tables {
        gdt: [0, CODE_64, DATA, 0, 0],
        tss: TaskState {
            reserved0: 0,
            privilege_stacks: [0; 3],
            reserved1: 0,
            interrupt_stacks: [
                fault_stack as u64 + STACK_SIZE as u64,
                interrupt_stack as u64 + STACK_SIZE as u64,
                nmi_stack as u64 + STACK_SIZE as u64,
                0,
                0,
                0,
                0,
            ],
            reserved2: 0,
            reserved3: 0,
            io_map_base: size_of::<TaskState>() as u16,
        },
    }));
    // A 16-byte available 64-bit TSS descriptor.
    let base = (&raw const tables.tss) as u64;
    let limit = size_of::<TaskState>() as u64 - 1;
    tables.gdt[3] = (limit & 0xFFFF)
        | ((base & 0xFF_FFFF) << 16)
        | (0x89 << 40)
        | (((limit >> 16) & 0xF) << 48)
        | (((base >> 24) & 0xFF) << 56);
    tables.gdt[4] = base >> 32;
    let pointer = Pointer {
        limit: (size_of::<[u64; 5]>() - 1) as u16,
        base: tables.gdt.as_ptr() as u64,
    };
    // SAFETY: The tables are leaked, so they live for the rest of the run; the code selector matches the boot code's, so the far return continues here.
    unsafe {
        asm!(
            "lgdt [{pointer}]",
            "push {code}",
            "lea {scratch}, [rip + 2f]",
            "push {scratch}",
            "retfq",
            "2:",
            "ltr {tss:x}",
            pointer = in(reg) &pointer,
            code = in(reg) u64::from(CODE_SELECTOR),
            scratch = out(reg) _,
            tss = in(reg) TSS_SELECTOR,
        );
    }
    Ok(())
}
