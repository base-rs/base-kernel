// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Thread stacks: fixed slots in `memory::STACK_REGION`, each with unmapped pages below its stack, so that an overflow faults instead of overwriting other memory.
//!
//! A slot's pages are mapped from the top down as stacks need them, and stay mapped: a finished thread's slot, with its memory, goes to the next thread. Mappings are never removed, so no CPU needs its TLB flushed. A new stack takes the free slot that best fits it: the least mapped of those mapped for its size, or else the most mapped, so that a stack maps memory only if no free slot is mapped for it, rather than whenever a large stack would otherwise take a small stack's slot while large slots stayed free.

use crate::memory::{self, STACK_REGION, STACK_REGION_SIZE};
use alloc::collections::BTreeMap;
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
    /// The indexes of free slots, by the bytes they have mapped. Emptied entries are kept, so that freeing a slot allocates only when its size's entry outgrows its peak, as a single list would, rather than as each size's last free slot comes and goes; there are as many entries as sizes of stack, few in practice.
    free: BTreeMap<usize, Vec<usize>>,
    next: usize,
}

impl Slots {
    /// The free slot that best fits a stack of `size` bytes, if any is free: the least mapped of those mapped for its size, which maps nothing; or else the most mapped, which maps the least. A stack then maps memory only if no free slot is mapped for it, and slots hold at most the most threads alive at once times the largest stack.
    fn take(&mut self, size: usize) -> Option<Slot> {
        let (&mapped, indexes) = match self
            .free
            .range_mut(size..)
            .find(|(_, indexes)| !indexes.is_empty())
        {
            Some(fitting) => fitting,
            None => self
                .free
                .iter_mut()
                .rev()
                .find(|(_, indexes)| !indexes.is_empty())?,
        };
        let index = indexes.pop().expect("a nonempty entry");
        Some(Slot { index, mapped })
    }

    /// Return a slot, with its mapped memory, for reuse.
    fn give(&mut self, slot: Slot) {
        self.free.entry(slot.mapped).or_default().push(slot.index);
    }
}

static SLOTS: Mutex<Slots> = Mutex::new(Slots {
    free: BTreeMap::new(),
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
            match slots.take(size) {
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
                SLOTS.lock().give(slot);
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
            #[cfg(feature = "profiler")]
            MAPPED[slot.index].store(size as u64, core::sync::atomic::Ordering::Release);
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

/// The mapped bottom and the top of the thread stack holding `address`, if it is in one: a slot is mapped from its top down, as far as its thread's stack goes, and between them.
#[cfg(feature = "profiler")]
pub(crate) fn bounds(address: u64) -> Option<(u64, u64)> {
    let offset = address.checked_sub(STACK_REGION)?;
    let index = usize::try_from(offset / SLOT_SIZE as u64).ok()?;
    let mapped = MAPPED
        .get(index)?
        .load(core::sync::atomic::Ordering::Acquire);
    let top = STACK_REGION + ((index + 1) * SLOT_SIZE) as u64;
    Some((top - mapped, top))
}

/// Each slot's bytes mapped below its top, for the profiler, which reads a thread's stack only where it is mapped: a thread overflowing its stack has its stack pointer below them, until its stack probe faults.
#[cfg(feature = "profiler")]
static MAPPED: [core::sync::atomic::AtomicU64; SLOT_COUNT] =
    [const { core::sync::atomic::AtomicU64::new(0) }; SLOT_COUNT];

impl Drop for Stack {
    fn drop(&mut self) {
        SLOTS.lock().give(Slot {
            index: self.0.index,
            mapped: self.0.mapped,
        });
    }
}
