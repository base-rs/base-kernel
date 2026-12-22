// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Thread stacks: fixed slots in `memory::STACK_REGION`, each with unmapped pages below its stack, so that an overflow faults instead of overwriting other memory.
//!
//! A slot's pages are mapped from the top down as stacks need them, and stay mapped: a finished thread's slot, with its memory, goes to the next thread. Mappings are never removed, so no CPU needs its TLB flushed.

use crate::memory::{self, STACK_REGION, STACK_REGION_SIZE};
use alloc::vec::Vec;
use core::alloc::Layout;
use spin::Mutex;

const PAGE_SIZE: usize = 4096;
/// Each slot's address space, of which at least the lowest page stays unmapped.
const SLOT_SIZE: usize = 64 << 20;
const SLOT_COUNT: usize = (STACK_REGION_SIZE as usize) / SLOT_SIZE;
const MINIMUM_SIZE: usize = 64 * 1024;

struct Slot {
    index: usize,
    /// Bytes mapped below the slot's top.
    mapped: usize,
}

struct Slots {
    free: Vec<Slot>,
    next: usize,
}

static SLOTS: Mutex<Slots> = Mutex::new(Slots {
    free: Vec::new(),
    next: 0,
});

/// A thread's stack; dropping it returns its slot for reuse.
pub struct Stack(Slot);

impl Stack {
    /// A stack of at least `size` bytes, or `None` if the size is too large or memory is exhausted.
    pub fn new(size: usize) -> Option<Self> {
        let size = size.max(MINIMUM_SIZE).checked_next_multiple_of(PAGE_SIZE)?;
        if size > SLOT_SIZE - PAGE_SIZE {
            return None;
        }
        let mut slot = {
            let mut slots = SLOTS.lock();
            match slots.free.pop() {
                Some(slot) => slot,
                None if slots.next < SLOT_COUNT => {
                    slots.next += 1;
                    Slot {
                        index: slots.next - 1,
                        mapped: 0,
                    }
                }
                None => return None,
            }
        };
        if slot.mapped < size {
            let extra = size - slot.mapped;
            let memory = memory::allocate(Layout::from_size_align(extra, PAGE_SIZE).ok()?);
            if memory.is_null() {
                SLOTS.lock().free.push(slot);
                return None;
            }
            let bottom = Self::top_of(&slot) - size as u64;
            for page in (0..extra).step_by(PAGE_SIZE) {
                if memory::map_stack_page(bottom + page as u64, memory as u64 + page as u64)
                    .is_err()
                {
                    // The pages mapped so far stay mapped, unused; the slot is not reused.
                    return None;
                }
            }
            slot.mapped = size;
        }
        Some(Self(slot))
    }

    fn top_of(slot: &Slot) -> u64 {
        STACK_REGION + ((slot.index + 1) * SLOT_SIZE) as u64
    }

    /// The stack's top, 16-byte aligned.
    pub fn top(&self) -> u64 {
        Self::top_of(&self.0)
    }
}

/// The top of the thread stack holding `address`, if it is in one: the memory from `address` to it is mapped, if `address` is a running thread's stack pointer, since a slot is mapped from its top down, as far as its thread's stack goes.
#[cfg(feature = "profiler")]
pub(crate) fn top_above(address: u64) -> Option<u64> {
    let offset = address.checked_sub(STACK_REGION)?;
    (offset < STACK_REGION_SIZE)
        .then(|| STACK_REGION + (offset / SLOT_SIZE as u64 + 1) * SLOT_SIZE as u64)
}

impl Drop for Stack {
    fn drop(&mut self) {
        SLOTS.lock().free.push(Slot {
            index: self.0.index,
            mapped: self.0.mapped,
        });
    }
}
