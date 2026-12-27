// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Device interrupts: each wakes one thread, or runs one kernel handler.
//!
//! A thread registers for a vector on its own CPU and points its device there (MSI-X). When the device interrupts, the vector's stub records it, and the idle loop unparks the thread. Interrupts only arrive while the CPU is idle (see `arch::wait_for_interrupt`), so a busy CPU sees them when it next idles. A handler, for the kernel's own devices behind an I/O APIC, runs in the idle loop with interrupts disabled, so that it can quiet a level-triggered source before the CPU takes interrupts again.

use crate::cpu::{self, Cpu};
use crate::thread::{Thread, scheduler};
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

/// One bit each in `Cpu::interrupts`.
pub const DEVICE_VECTORS: usize = 64;

/// A device vector registered to wake a thread or run a handler; dropping it frees the vector. A handler's must not be dropped while its device may interrupt: an interrupt taken but not yet handled would never be acknowledged, and would hold back its priority and those below.
pub struct Registration {
    cpu: usize,
    slot: usize,
    pub vector: u32,
    /// The CPU's identity to the interrupt controller (`cpu::Cpu::hardware_id`).
    pub hardware_id: u32,
}

/// What a device vector does.
pub(crate) enum Target {
    Wake(Arc<Thread>),
    Run(fn()),
    /// Nothing, but that it was raised.
    Record,
}

/// Allocate a device vector on `thread`'s CPU that wakes `thread`. Returns `None` if that CPU's vectors are all in use.
pub fn register(thread: Arc<Thread>) -> Option<Registration> {
    let index = thread.cpu;
    allocate(index, Target::Wake(thread))
}

/// Allocate a device vector on CPU `index` that runs `handler` in its idle loop, with interrupts disabled, and is acknowledged only once it has run, so that the handler can quiet a level-triggered source first. Returns `None` if that CPU's vectors are all in use. Keep the registration for as long as the device may interrupt.
pub fn register_handler(index: usize, handler: fn()) -> Option<Registration> {
    allocate(index, Target::Run(handler))
}

/// Allocate a device vector on CPU `index` that does nothing but record that it was raised: for a device's interrupts to be delivered to until a thread takes them, rather than left pending in masked MSI-X entries, which a device may not deliver once routed. Returns `None` if that CPU's vectors are all in use.
pub fn register_recorder(index: usize) -> Option<Registration> {
    allocate(index, Target::Record)
}

fn allocate(index: usize, target: Target) -> Option<Registration> {
    let cpu = &cpu::all()[index];
    let mut threads = cpu.interrupt_threads.lock();
    let slot = threads.iter().position(Option::is_none)?;
    if matches!(target, Target::Run(_)) {
        cpu.late_eoi.fetch_or(1 << slot, Ordering::Release);
    }
    // Cleared before the vector is used, so that its first interrupt is not forgotten.
    cpu.interrupted.fetch_and(!(1 << slot), Ordering::Relaxed);
    threads[slot] = Some(target);
    Some(Registration {
        cpu: index,
        slot,
        vector: crate::arch::device_vector(index, slot),
        hardware_id: cpu.hardware_id,
    })
}

impl Registration {
    /// The slot of its CPU's device vectors, which an interrupt controller that routes interrupts to slots, as aarch64's GIC routes SPIs, is given.
    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
    pub(crate) fn slot(&self) -> usize {
        self.slot
    }

    /// Whether the vector has been raised since it was registered: so that a device's first interrupt can be said, and a device that never interrupts told from a slow one.
    pub fn has_interrupted(&self) -> bool {
        cpu::all()[self.cpu].interrupted.load(Ordering::Relaxed) & (1 << self.slot) != 0
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let cpu = &cpu::all()[self.cpu];
        cpu.interrupt_threads.lock()[self.slot] = None;
        cpu.late_eoi.fetch_and(!(1 << self.slot), Ordering::Release);
    }
}

/// Wake the threads and run the handlers whose vectors were raised on `cpu`; called by its idle loop. Returns whether any were.
pub(crate) fn dispatch(cpu: &Cpu) -> bool {
    let pending = cpu.interrupts.swap(0, Ordering::Acquire);
    if pending == 0 {
        return false;
    }
    // Read first, so that a vector raised before, as nearly all are, costs a load rather than an atomic read-modify-write.
    if cpu.interrupted.load(Ordering::Relaxed) & pending != pending {
        cpu.interrupted.fetch_or(pending, Ordering::Relaxed);
    }
    // The vectors whose stubs left them in service: one acknowledgement each.
    let late = pending & cpu.late_eoi.load(Ordering::Acquire);
    // Threads woken under the lock, which only queues them, so that none is cloned into a list to wake after; handlers, which may register vectors themselves, run after it.
    let mut handlers = 0u64;
    {
        let registered = cpu.interrupt_threads.lock();
        for slot in slots(pending) {
            match &registered[slot] {
                Some(Target::Wake(thread)) => scheduler::unpark(thread),
                Some(Target::Run(_)) => handlers |= 1 << slot,
                Some(Target::Record) | None => {}
            }
        }
    }
    // A handler's vector is in service until acknowledged, which holds it, and vectors of its priority and below, back, until its source is quiet.
    for slot in slots(handlers) {
        let handler = match &cpu.interrupt_threads.lock()[slot] {
            Some(Target::Run(handler)) => Some(*handler),
            _ => None,
        };
        if let Some(handler) = handler {
            handler();
        }
    }
    crate::arch::end_late_interrupts(late);
    true
}

/// The slots whose bits are set in `bits`, lowest first.
fn slots(mut bits: u64) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        let slot = bits.trailing_zeros() as usize;
        bits &= bits.wrapping_sub(1);
        (slot < DEVICE_VECTORS).then_some(slot)
    })
}
