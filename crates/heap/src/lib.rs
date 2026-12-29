// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.

//! A cache of free memory blocks for one CPU.
//!
//! The cache sits in front of an allocator that every CPU shares behind a lock. Allocating reuses a block that this CPU freed earlier, and freeing keeps the block for later, so most calls never take the lock.
//!
//! Blocks are grouped by size. Each [`SizeClass`] has its own list of free blocks, linked through the blocks themselves. An empty list takes a batch of blocks from the shared allocator, and a full list returns half of its blocks, so the lock is taken once per batch.
//!
//! A block may be freed on a different CPU from the one that allocated it. It stays in the cache of the CPU that freed it.

#![no_std]

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;

use core::alloc::Layout;
use core::iter;
use core::ptr::NonNull;

/// The largest block a cache keeps. The network stack's largest buffer is 64 KiB and a header, which this covers.
pub const LARGEST: usize = 128 << 10;

/// The largest block kept for layouts that need more than [`ALIGNMENT`].
pub const LARGEST_ALIGNED: usize = 4096;

/// The alignment of ordinary blocks.
pub const ALIGNMENT: usize = 16;

/// How many classes there are for ordinary blocks: every multiple of 16 bytes up to 128, then four sizes per doubling.
const ORDINARY: usize = 8 + 4 * (LARGEST.ilog2() - 7) as usize;
/// How many classes there are for blocks with a larger alignment: the powers of two from 32.
const ALIGNED: usize = (LARGEST_ALIGNED.ilog2() - 4) as usize;
const CLASSES: usize = ORDINARY + ALIGNED;

/// How much memory to move between a list and the shared allocator at once.
const BATCH_BYTES: usize = 32 << 10;
/// The fewest and the most blocks in a batch, whatever their size.
const BATCH_BLOCKS: (usize, usize) = (2, 64);
/// How many batches a list can hold.
const BATCHES: usize = 4;

/// The shared allocator behind a [`Cache`].
///
/// A source is a handle. Several sources, one in each CPU's cache, usually refer to the same allocator.
///
/// # Safety
///
/// `allocate` must pass at most `count` blocks to `take`. Each one must:
///
/// - be valid for reads and writes of the class's size, and have the class's alignment;
/// - not overlap any other block that is in use;
/// - stay valid until it is given back to `deallocate`.
///
/// The cache writes to free blocks and links them together, so breaking these rules corrupts memory.
pub unsafe trait Source {
    /// Allocate up to `count` blocks and pass each one to `take`. Stop early if memory runs out.
    fn allocate(&self, class: SizeClass, count: usize, take: impl FnMut(NonNull<u8>));

    /// Free `blocks`.
    ///
    /// # Safety
    ///
    /// Each block must have been allocated with the same `class`, by this source or another source for the same allocator. It must not be used again.
    unsafe fn deallocate(&self, class: SizeClass, blocks: impl Iterator<Item = NonNull<u8>>);
}

/// A block size, shared by all layouts that round up to it.
///
/// | Layout | Block sizes |
/// |---|---|
/// | Aligned to 16 bytes or less, up to [`LARGEST`] | Multiples of 16 up to 128, then four sizes per doubling. |
/// | Aligned to more than 16 bytes, up to [`LARGEST_ALIGNED`] in size and alignment | Powers of two, aligned to their own size. |
///
/// Other layouts have no class. Allocate those from the shared allocator directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeClass(usize);

impl SizeClass {
    /// The class for `layout`, or `None` if it is too large, needs too much alignment, or has no size.
    #[inline]
    pub const fn of(layout: Layout) -> Option<Self> {
        let (size, align) = (layout.size(), layout.align());
        if size == 0 || size > LARGEST {
            return None;
        }
        if align > ALIGNMENT {
            let needed = if size < align { align } else { size };
            if needed > LARGEST_ALIGNED {
                return None;
            }
            let power = needed.next_power_of_two().ilog2() as usize;
            return Some(Self(ORDINARY + power - 5));
        }
        if size <= 128 {
            return Some(Self(size.div_ceil(ALIGNMENT) - 1));
        }
        // The doubling that the last byte is in, and its quarter within that doubling.
        let last = size - 1;
        let doubling = last.ilog2() as usize;
        let quarter = (last >> (doubling - 2)) & 3;
        Some(Self(8 + 4 * (doubling - 7) + quarter))
    }

    /// The layout of the class's blocks. Its size is never zero.
    ///
    /// A block that is allocated without a cache, but may be freed into one, must be allocated with this layout.
    #[inline]
    pub const fn layout(self) -> Layout {
        let (size, align) = if self.0 >= ORDINARY {
            let size = 32 << (self.0 - ORDINARY);
            (size, size)
        } else if self.0 < 8 {
            ((self.0 + 1) * ALIGNMENT, ALIGNMENT)
        } else {
            let (doubling, quarter) = (7 + (self.0 - 8) / 4, (self.0 - 8) % 4);
            ((4 + quarter + 1) << (doubling - 2), ALIGNMENT)
        };
        match Layout::from_size_align(size, align) {
            Ok(layout) => layout,
            Err(_) => unreachable!(),
        }
    }

    /// How many blocks to move at once.
    const fn batch(self) -> usize {
        let blocks = BATCH_BYTES / self.layout().size();
        let (fewest, most) = BATCH_BLOCKS;
        if blocks < fewest {
            fewest
        } else if blocks > most {
            most
        } else {
            blocks
        }
    }
}

/// A free block. It stores the link to the next one in its own memory.
struct FreeBlock {
    next: Option<NonNull<FreeBlock>>,
}

/// The free blocks of one class. The block freed last is reused first, as it is the most likely to be in the CPU's data cache.
struct List {
    first: Option<NonNull<FreeBlock>>,
    /// How many more blocks the list can hold.
    room: usize,
}

impl List {
    #[inline]
    fn pop(&mut self) -> Option<NonNull<u8>> {
        let block = self.first?;
        // SAFETY: `push` wrote the link, and nothing else uses a block while it is in a list.
        self.first = unsafe { block.read() }.next;
        self.room += 1;
        Some(block.cast())
    }

    /// # Safety
    ///
    /// `block` must be a block of the list's class that nothing uses. The list must have room.
    #[inline]
    unsafe fn push(&mut self, block: NonNull<u8>) {
        let block = block.cast();
        // SAFETY: Every class's blocks are large enough for a link, and aligned for one.
        unsafe { block.write(FreeBlock { next: self.first }) };
        self.first = Some(block);
        self.room -= 1;
    }
}

/// One CPU's free blocks.
///
/// The cache owns its [`Source`], so a block it runs out of or has too many of always comes from, and returns to, the same allocator. Dropping the cache returns everything it holds.
pub struct Cache<S: Source> {
    source: S,
    lists: [List; CLASSES],
}

// SAFETY: Nothing else refers to the free blocks, so they can move to another thread with the cache.
unsafe impl<S: Source + Send> Send for Cache<S> {}

impl<S: Source> Cache<S> {
    /// An empty cache of `source`'s blocks.
    pub const fn new(source: S) -> Self {
        let mut lists = [const {
            List {
                first: None,
                room: 0,
            }
        }; CLASSES];
        let mut class = 0;
        while class < CLASSES {
            lists[class].room = BATCHES * SizeClass(class).batch();
            class += 1;
        }
        Self { source, lists }
    }

    /// Allocate a block. Returns `None` if the cache has none and the source is out of memory.
    #[inline]
    pub fn allocate(&mut self, class: SizeClass) -> Option<NonNull<u8>> {
        match self.lists[class.0].pop() {
            Some(block) => Some(block),
            None => self.refill(class),
        }
    }

    /// Free a block, and keep it to allocate again. If the class's list is full, half of the list goes back to the source first.
    ///
    /// # Safety
    ///
    /// `block` must have been allocated with the same `class`, by this cache's source or another source for the same allocator, directly or through a cache. It must not be used again.
    #[inline]
    pub unsafe fn deallocate(&mut self, class: SizeClass, block: NonNull<u8>) {
        if self.lists[class.0].room == 0 {
            self.release(class, BATCHES / 2 * class.batch());
        }
        // SAFETY: The caller guarantees the block, and there is room now.
        unsafe { self.lists[class.0].push(block) };
    }

    /// Return every block to the source, so that other CPUs can use the memory.
    #[cold]
    pub fn clear(&mut self) {
        for class in 0..CLASSES {
            self.release(SizeClass(class), usize::MAX);
        }
    }

    /// Take a batch of blocks from the source, and return one of them.
    #[cold]
    #[inline(never)]
    fn refill(&mut self, class: SizeClass) -> Option<NonNull<u8>> {
        let list = &mut self.lists[class.0];
        self.source.allocate(class, class.batch(), |block| {
            // SAFETY: The source guarantees the block. The list was empty, and has room for several batches.
            unsafe { list.push(block) };
        });
        list.pop()
    }

    /// Return up to `count` blocks to the source.
    #[cold]
    #[inline(never)]
    fn release(&mut self, class: SizeClass, count: usize) {
        let list = &mut self.lists[class.0];
        if list.first.is_none() {
            return;
        }
        let blocks = iter::from_fn(|| list.pop()).take(count);
        // SAFETY: Every block in the list is of this class and from this source's allocator, and `pop` removes it from the list.
        unsafe { self.source.deallocate(class, blocks) };
    }
}

impl<S: Source> Drop for Cache<S> {
    fn drop(&mut self) {
        self.clear();
    }
}
