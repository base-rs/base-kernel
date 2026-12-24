// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Starting the application processors, through PSCI's `CPU_ON`: each starts at `secondary_entry` (`boot`) with its MMU and caches off, and reads its start block, which the boot CPU cleaned to the point of coherence so that the read, past the caches, finds it.

use super::psci;
use crate::{memory, time};
use alloc::boxed::Box;
use core::alloc::Layout;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

/// Each CPU's exception stack, `SP_EL1`.
const EXCEPTION_STACK_SIZE: usize = 64 << 10;

/// What `secondary_entry` reads, at these offsets: the kernel's translation table, the CPU's stack's and exception stack's tops, its index, and its entry.
#[repr(C)]
struct Start {
    page_table: u64,
    stack_top: u64,
    exception_stack_top: u64,
    index: u64,
    entry: u64,
}

unsafe extern "C" {
    static secondary_entry: u8;
}

/// Set by a started CPU once it runs on its own stack, so the next can be started.
pub static STARTED: AtomicBool = AtomicBool::new(false);

/// Clean the lines holding `bytes` to the point of coherence, where a reader past the caches finds them.
fn clean(bytes: *const u8, length: usize) {
    let types: u64;
    // SAFETY: Reading the cache type register has no side effects.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) types, options(nomem, nostack, preserves_flags)) };
    let line = 4usize << ((types >> 16) & 0xF);
    let start = bytes as usize & !(line - 1);
    for address in (start..bytes as usize + length).step_by(line) {
        // SAFETY: Cleaning a line writes it back, changing nothing it holds.
        unsafe { asm!("dc cvac, {}", in(reg) address, options(nostack, preserves_flags)) };
    }
    // SAFETY: A barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// Start the CPU of `hardware_id`, running `entry(index)` on the stack whose top is `stack_top`. Returns whether it started within a second.
///
/// # Safety
/// Call from the boot CPU, one CPU at a time, with `page_table` the kernel's translation table.
pub unsafe fn start(
    hardware_id: u32,
    index: usize,
    stack_top: u64,
    page_table: u64,
    entry: extern "C" fn(usize) -> !,
) -> bool {
    let exception_stack =
        memory::allocate(Layout::from_size_align(EXCEPTION_STACK_SIZE, 16).expect("a layout"));
    if exception_stack.is_null() {
        return false;
    }
    // Kept for the machine's life, as the CPU's exception stack is.
    let start = Box::leak(Box::new(Start {
        page_table,
        stack_top,
        exception_stack_top: exception_stack as u64 + EXCEPTION_STACK_SIZE as u64,
        index: index as u64,
        entry: entry as usize as u64,
    }));
    clean(
        core::ptr::from_ref(start).cast(),
        core::mem::size_of::<Start>(),
    );
    STARTED.store(false, Ordering::SeqCst);
    let result = psci::cpu_on(
        super::mpidr(hardware_id),
        (&raw const secondary_entry) as u64,
        core::ptr::from_ref(start) as u64,
    );
    if result != 0 {
        crate::kprintln!("base-kernel: PSCI's CPU_ON failed, with {result}");
        return false;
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
