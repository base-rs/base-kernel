// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Device interrupts: each wakes one thread.
//!
//! A thread registers for a vector on its own CPU and points its device there (MSI-X). When the device interrupts, the vector's stub records it, and the idle loop unparks the thread. Interrupts only arrive while the CPU is idle (see `arch::wait_for_interrupt`), so a busy CPU sees them when it next idles.

use crate::cpu::{self, Cpu};
use crate::thread::{Thread, scheduler};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

/// Device vectors run from here, after the APIC's own vectors.
pub const FIRST_DEVICE_VECTOR: u8 = 0x50;
/// One bit each in `Cpu::interrupts`.
pub const DEVICE_VECTORS: usize = 64;

/// A device vector registered to wake a thread; dropping it frees the vector.
pub struct Registration {
    cpu: usize,
    slot: usize,
    pub vector: u8,
    pub apic_id: u32,
}

/// Allocate a device vector on `thread`'s CPU that wakes `thread`. Returns `None` if that CPU's vectors are all in use.
pub fn register(thread: Arc<Thread>) -> Option<Registration> {
    let index = thread.cpu;
    let cpu = &cpu::all()[index];
    let mut threads = cpu.interrupt_threads.lock();
    let slot = threads.iter().position(Option::is_none)?;
    threads[slot] = Some(thread);
    Some(Registration {
        cpu: index,
        slot,
        vector: FIRST_DEVICE_VECTOR + slot as u8,
        apic_id: cpu.apic_id,
    })
}

impl Drop for Registration {
    fn drop(&mut self) {
        cpu::all()[self.cpu].interrupt_threads.lock()[self.slot] = None;
    }
}

/// Wake the threads whose vectors were raised on `cpu`; called by its idle loop. Returns whether any were.
pub(crate) fn dispatch(cpu: &Cpu) -> bool {
    let pending = cpu.interrupts.swap(0, Ordering::Acquire);
    if pending == 0 {
        return false;
    }
    let threads: Vec<Arc<Thread>> = {
        let registered = cpu.interrupt_threads.lock();
        (0..DEVICE_VECTORS)
            .filter(|slot| pending & (1 << slot) != 0)
            .filter_map(|slot| registered[slot].clone())
            .collect()
    };
    for thread in &threads {
        scheduler::unpark(thread);
    }
    true
}
