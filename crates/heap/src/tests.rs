// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.

//! Tests of the size classes, and of caches in front of an allocator that checks how each block is used.

use crate::{ALIGNMENT, BATCHES, CLASSES, Cache, LARGEST, LARGEST_ALIGNED, SizeClass, Source};
use core::alloc::Layout;
use core::ptr::NonNull;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::vec::Vec;

fn layout(size: usize, align: usize) -> Layout {
    Layout::from_size_align(size, align).unwrap()
}

fn class(size: usize, align: usize) -> SizeClass {
    SizeClass::of(layout(size, align)).unwrap()
}

/// An allocator that records every block it has handed out.
struct Heap {
    blocks: RefCell<BTreeMap<usize, SizeClass>>,
    /// How many more blocks it can allocate.
    left: Cell<usize>,
    /// How many times a cache has used it, which is how often the kernel would take its lock.
    uses: Cell<usize>,
}

impl Heap {
    fn new(left: usize) -> Self {
        Self {
            blocks: RefCell::default(),
            left: Cell::new(left),
            uses: Cell::default(),
        }
    }

    fn blocks(&self) -> usize {
        self.blocks.borrow().len()
    }

    /// How many times the heap was used since the last call.
    fn uses(&self) -> usize {
        self.uses.take()
    }
}

// SAFETY: Blocks come from the standard library's allocator, with the class's layout, and are freed only here.
unsafe impl Source for &Heap {
    fn allocate(&self, class: SizeClass, count: usize, mut take: impl FnMut(NonNull<u8>)) {
        self.uses.set(self.uses.get() + 1);
        for _ in 0..count.min(self.left.get()) {
            self.left.set(self.left.get() - 1);
            // SAFETY: A class's size is never zero.
            let block = NonNull::new(unsafe { std::alloc::alloc(class.layout()) }).unwrap();
            self.blocks
                .borrow_mut()
                .insert(block.as_ptr() as usize, class);
            take(block);
        }
    }

    unsafe fn deallocate(&self, class: SizeClass, blocks: impl Iterator<Item = NonNull<u8>>) {
        self.uses.set(self.uses.get() + 1);
        for block in blocks {
            let block = block.as_ptr();
            let allocated = self.blocks.borrow_mut().remove(&(block as usize));
            assert_eq!(allocated, Some(class), "freed twice, or as another class");
            self.left.set(self.left.get() + 1);
            // SAFETY: Allocated above with this layout.
            unsafe { std::alloc::dealloc(block, class.layout()) };
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "slow, and all of it safe code")]
fn ordinary_blocks_fit_with_little_waste() {
    let mut last = 0;
    for size in 1..=LARGEST {
        let class = class(size, 1);
        let block = class.layout();
        assert!(block.size() >= size && block.align() == ALIGNMENT);
        // At most a quarter larger, or rounded up to the next 16 bytes.
        let waste = block.size() - size;
        assert!(waste < 16 || waste * 4 <= size, "{size}: {block:?}");
        // The classes are in order of size, with none skipped.
        assert!(class.0 == last || class.0 == last + 1);
        assert_eq!(SizeClass::of(block), Some(class));
        last = class.0;
    }
}

#[test]
fn aligned_blocks_are_powers_of_two() {
    let mut align = 2 * ALIGNMENT;
    while align <= LARGEST_ALIGNED {
        for size in [1, 40, align - 1, align, align + 1, LARGEST_ALIGNED] {
            let block = SizeClass::of(layout(size, align)).map(SizeClass::layout);
            let wanted = size.max(align).next_power_of_two();
            let fits = wanted <= LARGEST_ALIGNED;
            assert_eq!(block, fits.then(|| layout(wanted, wanted)));
        }
        align *= 2;
    }
}

#[test]
fn other_layouts_have_no_class() {
    for layout in [
        layout(0, 8),
        layout(LARGEST + 1, 8),
        layout(LARGEST_ALIGNED + 1, 64),
        layout(8, 2 * LARGEST_ALIGNED),
    ] {
        assert_eq!(SizeClass::of(layout), None);
    }
}

#[test]
fn holds_a_bounded_amount_of_memory() {
    let most: usize = (0..CLASSES)
        .map(|class| BATCHES * SizeClass(class).batch() * SizeClass(class).layout().size())
        .sum();
    // The limit that `design/per-cpu-heap-cache.md` gives.
    assert!(most <= 10 << 20, "{most} bytes");
}

#[test]
fn reuses_the_block_freed_last() {
    let heap = Heap::new(usize::MAX);
    let mut cache = Cache::new(&heap);
    let class = class(100, 8);
    let first = cache.allocate(class).unwrap();
    let second = cache.allocate(class).unwrap();
    assert_ne!(first, second);
    assert_eq!((heap.uses(), heap.blocks()), (1, class.batch()));
    // SAFETY: Both blocks were allocated above and are not used after.
    unsafe {
        cache.deallocate(class, first);
        cache.deallocate(class, second);
    }
    assert_eq!(cache.allocate(class), Some(second));
    assert_eq!(cache.allocate(class), Some(first));
    assert_eq!(heap.uses(), 0);
    // SAFETY: As above.
    unsafe {
        cache.deallocate(class, first);
        cache.deallocate(class, second);
    }
    drop(cache);
    assert_eq!(heap.blocks(), 0, "dropping the cache frees its blocks");
}

#[test]
fn moves_blocks_in_batches_up_to_a_limit() {
    let sizes: &[usize] = if cfg!(miri) {
        &[5000, LARGEST]
    } else {
        &[16, 100, 5000, 70_000, LARGEST]
    };
    for &size in sizes {
        let class = class(size, 8);
        let limit = BATCHES * class.batch();
        let heap = Heap::new(usize::MAX);
        let mut cache = Cache::new(&heap);
        let blocks: Vec<_> = (0..3 * limit)
            .map(|_| cache.allocate(class).unwrap())
            .collect();
        assert_eq!(heap.uses(), (3 * limit).div_ceil(class.batch()));
        for block in blocks {
            // SAFETY: Allocated above, and not used after.
            unsafe { cache.deallocate(class, block) };
        }
        // The first `limit` blocks fill the list. After that, half of it is returned for every half that is freed.
        assert_eq!(heap.uses(), 2 * limit / (limit / 2));
        assert_eq!(heap.blocks(), limit);
        cache.clear();
        assert_eq!(heap.blocks(), 0);
        assert_eq!(heap.uses(), 1, "empty lists do not use the heap");
    }
}

#[test]
fn survives_running_out_of_memory() {
    let heap = Heap::new(3);
    let mut cache = Cache::new(&heap);
    let (small, large) = (class(64, 8), class(500, 8));
    let blocks: Vec<_> = (0..3).map(|_| cache.allocate(small).unwrap()).collect();
    assert_eq!(cache.allocate(small), None);
    // SAFETY: Allocated above, and not used after.
    unsafe { cache.deallocate(small, blocks[0]) };
    // The free block is of another class, so it only helps once the heap has it back.
    assert_eq!(cache.allocate(large), None);
    cache.clear();
    let block = cache.allocate(large).unwrap();
    // SAFETY: As above.
    unsafe {
        cache.deallocate(large, block);
        cache.deallocate(small, blocks[1]);
        cache.deallocate(small, blocks[2]);
    }
}

#[test]
fn blocks_never_overlap() {
    // Two caches in front of one heap, which free each other's blocks. Every block is filled, and must be unchanged when it is freed.
    let heap = Heap::new(usize::MAX);
    let mut caches = [Cache::new(&heap), Cache::new(&heap)];
    let mut live: Vec<(NonNull<u8>, Layout, u8)> = Vec::new();
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut random = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    // Miri checks each access, and is much slower.
    let steps = if cfg!(miri) { 300 } else { 60_000 };
    for step in 0..steps {
        let cache = &mut caches[random(2)];
        // Allocate more than is freed for a while, then the reverse.
        let share = if step * 3 % steps < steps / 2 { 60 } else { 40 };
        if live.is_empty() || random(100) < share {
            let size = 1 << random(17);
            let wanted = layout(1 + random(size), 1 << random(9));
            let Some(class) = SizeClass::of(wanted) else {
                continue;
            };
            let block = cache.allocate(class).unwrap();
            assert!(block.as_ptr().addr().is_multiple_of(wanted.align()));
            let byte = step as u8;
            // SAFETY: The block is at least as large as the layout.
            unsafe { block.write_bytes(byte, wanted.size()) };
            live.push((block, wanted, byte));
        } else {
            let (block, wanted, byte) = live.swap_remove(random(live.len()));
            // SAFETY: These bytes were written when the block was allocated.
            let bytes = unsafe { NonNull::slice_from_raw_parts(block, wanted.size()).as_ref() };
            assert!(bytes.iter().all(|&found| found == byte));
            // SAFETY: Allocated above, and not used after.
            unsafe { cache.deallocate(SizeClass::of(wanted).unwrap(), block) };
        }
    }
    for (block, wanted, _) in live {
        // SAFETY: As above.
        unsafe { caches[0].deallocate(SizeClass::of(wanted).unwrap(), block) };
    }
    drop(caches);
    assert_eq!(heap.blocks(), 0, "every block went back to the heap once");
}
