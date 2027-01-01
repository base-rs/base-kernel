// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026-2027, by Samuel Williams.

//! A cache of free memory blocks for one CPU.
//!
//! The cache sits in front of an allocator that every CPU shares behind a lock. Allocating reuses a block that this CPU freed earlier, and freeing keeps the block for later, so most calls never take the lock.
//!
//! Blocks are grouped by size. Each [`SizeClass`] has its own list of free blocks, linked through the blocks themselves. An empty list takes a batch of blocks from the shared allocator, and a full list returns half of its blocks, so the lock is taken once per batch. The blocks of a batch are linked, or gathered, outside the lock, which is held only to hand them over.
//!
//! A block may be freed on a different CPU from the one that allocated it. It stays in the cache of the CPU that freed it.
//!
//! The classes go up to [`LARGEST`], which sizes the cache. A [`Limit`], fixed once before anything is allocated, says which of them are cached: those of blocks up to 64 KiB by default ([`Limit::DEFAULT`]). Layouts of the others, and every larger one, bypass the cache with their own size, unrounded. [`Resize`] says how a reallocation keeps to the same rules. A [`Record`] counts what a cache does, for tuning the limit ([`statistics`]); the default, `()`, counts nothing and costs nothing.

#![no_std]

#[cfg(test)]
extern crate std;

// Kani's proofs, in `kani.rs` as Loom's models are in `loom.rs`, under another name: Kani's contracts, expanded here, name its crate as `kani`.
#[cfg(kani)]
#[path = "kani.rs"]
mod proofs;
pub mod statistics;
#[cfg(test)]
mod tests;

use core::alloc::Layout;
use core::fmt;
use core::ptr::NonNull;

pub use statistics::Record;

/// The largest block any limit caches, which sizes every cache's lists. The network stack's largest buffer is 64 KiB and a header, which this covers.
pub const LARGEST: usize = 128 << 10;

/// The largest block cached by default ([`Limit::DEFAULT`]), which takes in a buffer of 64 KiB, as a server may read each connection into: about 6.19 MiB of free blocks at most for each CPU.
pub const DEFAULT_LARGEST: usize = 64 << 10;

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
/// The most blocks moved under one use of the source: half of a full list of the smallest blocks.
const MOST_MOVED: usize = BATCHES / 2 * BATCH_BLOCKS.1;

/// The shared allocator behind a [`Cache`].
///
/// A source is a handle. Several sources, one in each CPU's cache, usually refer to the same allocator.
///
/// # Safety
///
/// `allocate` must return at most the length of `blocks`, and each block it writes to the start of `blocks`, as many as it returns, must:
///
/// - be valid for reads and writes of the class's size, and have the class's alignment;
/// - not overlap any other block that is in use;
/// - stay valid until it is given back to `deallocate`.
///
/// The cache writes to free blocks and links them together, so breaking these rules corrupts memory.
pub unsafe trait Source {
    /// Allocate a block of `class` for each element of `blocks`, in order, and return how many it allocated: fewer if memory runs out.
    fn allocate(&self, class: SizeClass, blocks: &mut [NonNull<u8>]) -> usize;

    /// Free `blocks`.
    ///
    /// # Safety
    ///
    /// Each block must have been allocated with the same `class`, by this source or another source for the same allocator, and appear once. None may be used again.
    unsafe fn deallocate(&self, class: SizeClass, blocks: &[NonNull<u8>]);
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
    /// The class for `layout`, whether a limit caches it or not, or `None` if it is too large, needs too much alignment, or has no size.
    #[inline]
    #[cfg_attr(kani, kani::ensures(|class: &Option<Self>| proofs::is_class_of(layout, *class)))]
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

    /// The class's place among them all, which is below `CLASSES`, so that indexing a cache's lists by it needs no check.
    #[inline]
    const fn index(self) -> usize {
        // SAFETY: Every class is made by `of`, `all` or a limit, below `CLASSES`.
        unsafe { core::hint::assert_unchecked(self.0 < CLASSES) };
        self.0
    }

    /// Every class: the ordinary ones by size, then the aligned ones by size.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..CLASSES).map(Self)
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
        // SAFETY: Every class's alignment is a power of two, and its size, at most `LARGEST`, a multiple of it.
        unsafe { Layout::from_size_align_unchecked(size, align) }
    }

    /// The size of the class's blocks.
    #[inline]
    pub const fn size(self) -> usize {
        self.layout().size()
    }

    /// How many blocks a cache holds at most: `BATCHES` batches.
    const fn most(self) -> usize {
        BATCHES * self.batch()
    }

    /// How many blocks to move at once.
    const fn batch(self) -> usize {
        let blocks = BATCH_BYTES / self.size();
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

/// Which classes are cached: those whose blocks are at most a largest size, of each kind, ordinary and aligned, or none.
///
/// A limit must be fixed before any block it would apply to is allocated, and never change: a block's class, and so whether it was rounded to the class's size, follows from its layout and the limit alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    /// The classes cached, a bit each, by their index: so that whether one is costs a shift and a test of a value loaded once.
    classes: u64,
}

const _: () = assert!(
    CLASSES <= u64::BITS as usize,
    "a limit has a bit for each class"
);

impl Limit {
    /// No class is cached: every layout comes from the shared allocator with its own size.
    pub const OFF: Self = Self { classes: 0 };

    /// The classes of blocks up to [`DEFAULT_LARGEST`].
    pub const DEFAULT: Self = Self::up_to(DEFAULT_LARGEST);

    /// The classes of blocks up to `largest` bytes, as far as [`LARGEST`].
    pub const fn up_to(largest: usize) -> Self {
        let mut classes = 0;
        let mut class = 0;
        while class < CLASSES {
            if SizeClass(class).size() <= largest {
                classes |= 1 << class;
            }
            class += 1;
        }
        Self { classes }
    }

    /// The limit a kernel parameter's value names: `off`, or the largest block to cache, in bytes or, with `K`, KiB (`4K`, `16K`, `64K`), from 16 bytes to [`LARGEST`]; sizes in MiB, with `M`, are all too large. A size between classes caches those below it.
    pub fn parse(value: &[u8]) -> Result<Self, ParseError> {
        if value == b"off" {
            return Ok(Self::OFF);
        }
        let (digits, unit) = match value {
            [digits @ .., b'K'] => (digits, 1 << 10),
            [digits @ .., b'M'] => (digits, 1 << 20),
            digits => (digits, 1),
        };
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return Err(ParseError::Malformed);
        }
        let largest = digits
            .iter()
            .try_fold(0usize, |number, &digit| {
                number
                    .checked_mul(10)?
                    .checked_add(usize::from(digit - b'0'))
            })
            .and_then(|number| number.checked_mul(unit))
            .ok_or(ParseError::Large)?;
        match largest {
            0..ALIGNMENT => Err(ParseError::Small),
            ALIGNMENT..=LARGEST => Ok(Self::up_to(largest)),
            _ => Err(ParseError::Large),
        }
    }

    /// The class of `layout` if this limit caches it.
    #[inline]
    pub const fn class(self, layout: Layout) -> Option<SizeClass> {
        match SizeClass::of(layout) {
            Some(class) if self.caches(class) => Some(class),
            _ => None,
        }
    }

    /// Whether this limit caches `class`.
    #[inline]
    pub const fn caches(self, class: SizeClass) -> bool {
        self.classes >> class.index() & 1 != 0
    }

    /// The largest block cached, or 0 if none is.
    pub fn largest(self) -> usize {
        SizeClass::all()
            .filter(|&class| self.caches(class))
            .map(SizeClass::size)
            .max()
            .unwrap_or(0)
    }

    /// The most memory one CPU's cache holds in free blocks under this limit.
    pub fn most_bytes(self) -> usize {
        SizeClass::all()
            .filter(|&class| self.caches(class))
            .map(|class| class.most() * class.size())
            .sum()
    }
}

/// The value of the kernel parameter `heap-cache=` on `command_line`, for [`Limit::parse`]: of the last, if there are several, among the command line's words before `--`, the kernel's parameters, as against the program's arguments after it; words are split at ASCII whitespace.
pub fn parameter(command_line: &[u8]) -> Option<&[u8]> {
    let end = command_line
        .windows(2)
        .position(|window| window == b"--")
        .unwrap_or(command_line.len());
    command_line[..end]
        .split(u8::is_ascii_whitespace)
        .filter_map(|word| word.strip_prefix(b"heap-cache="))
        .next_back()
}

/// Why a value of a kernel parameter is not a [`Limit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Neither `off` nor a size.
    Malformed,
    /// Smaller than the smallest block.
    Small,
    /// Larger than [`LARGEST`].
    Large,
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Malformed => {
                "give `off`, or the largest block to cache in bytes or KiB, as `16K`"
            }
            Self::Small => "the smallest block is 16 bytes; give `off` to cache none",
            Self::Large => "the cache is built for blocks of up to 128K",
        })
    }
}

/// How [`GlobalAlloc::realloc`](core::alloc::GlobalAlloc::realloc) changes a block from one layout to another, under a limit, so that every block of a cached class keeps the class's layout and every other block its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resize {
    /// Both layouts have the same cached class, whose block fits either: keep the block as it is.
    Keep,
    /// Neither layout has a cached class, and neither has no size: the block is the shared allocator's own, which may grow or shrink it where it is.
    InPlace,
    /// Allocate a block for the new layout, copy, and free the old one; also if resizing in place fails.
    Move,
}

impl Resize {
    /// How to change a block of layout `old` into one of layout `new`, under `limit`.
    #[inline]
    pub const fn of(old: Layout, new: Layout, limit: Limit) -> Self {
        match (limit.class(old), limit.class(new)) {
            (Some(old), Some(new)) if old.0 == new.0 => Self::Keep,
            (None, None) if old.size() != 0 && new.size() != 0 => Self::InPlace,
            _ => Self::Move,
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

/// One CPU's free blocks, and what it counts of them.
///
/// The cache owns its [`Source`], so a block it runs out of or has too many of always comes from, and returns to, the same allocator. Dropping the cache returns everything it holds.
pub struct Cache<S: Source, R: Record = ()> {
    source: S,
    lists: [List; CLASSES],
    record: R,
}

// SAFETY: Nothing else refers to the free blocks, so they can move to another thread with the cache.
unsafe impl<S: Source + Send, R: Record + Send> Send for Cache<S, R> {}

impl<S: Source, R: Record> Cache<S, R> {
    /// An empty cache of `source`'s blocks, which counts with `record`.
    pub const fn new(source: S, record: R) -> Self {
        let mut lists = [const {
            List {
                first: None,
                room: 0,
            }
        }; CLASSES];
        let mut class = 0;
        while class < CLASSES {
            lists[class].room = SizeClass(class).most();
            class += 1;
        }
        Self {
            source,
            lists,
            record,
        }
    }

    /// Count an allocation of `layout` that bypassed the cache, which has no cached class.
    pub fn bypassed(&mut self, layout: Layout) {
        self.record.bypassed(layout);
    }

    /// How many free blocks of `class` the cache holds.
    fn held(&self, class: SizeClass) -> usize {
        class.most() - self.lists[class.index()].room
    }

    /// Allocate a block of `class`, for `requested` bytes. Returns `None` if the cache has none and the source is out of memory.
    #[inline]
    pub fn allocate(&mut self, class: SizeClass, requested: usize) -> Option<NonNull<u8>> {
        let (block, hit) = match self.lists[class.index()].pop() {
            Some(block) => (block, true),
            None => (self.refill(class)?, false),
        };
        self.record.allocated(class, requested, hit);
        Some(block)
    }

    /// Free a block, and keep it to allocate again. If the class's list is full, half of the list goes back to the source first.
    ///
    /// # Safety
    ///
    /// `block` must have been allocated with the same `class`, by this cache's source or another source for the same allocator, directly or through a cache. It must not be used again.
    #[inline]
    pub unsafe fn deallocate(&mut self, class: SizeClass, block: NonNull<u8>) {
        if self.lists[class.index()].room == 0 {
            self.release(class, class.most() / 2);
        }
        // SAFETY: The caller guarantees the block, and there is room now.
        unsafe { self.lists[class.index()].push(block) };
        self.record.freed(class);
    }

    /// Return every block to the source, so that other CPUs can use the memory.
    #[cold]
    pub fn clear(&mut self) {
        for class in SizeClass::all() {
            self.release(class, usize::MAX);
        }
    }

    /// Return the blocks beyond one batch of each class to the source, so that a CPU that sleeps keeps less memory from the others, and still allocates its next batch of each without the lock.
    #[cold]
    pub fn trim(&mut self) {
        for class in SizeClass::all() {
            let surplus = self.held(class).saturating_sub(class.batch());
            if surplus > 0 {
                self.release(class, surplus);
            }
        }
    }

    /// Take a batch of blocks from the source, and return one of them.
    #[cold]
    #[inline(never)]
    fn refill(&mut self, class: SizeClass) -> Option<NonNull<u8>> {
        let mut blocks = [NonNull::dangling(); BATCH_BLOCKS.1];
        let blocks = &mut blocks[..class.batch()];
        let count = self.source.allocate(class, blocks);
        self.record.took(class, count);
        let list = &mut self.lists[class.index()];
        for &block in &blocks[..count] {
            // SAFETY: The source guarantees the block. The list was empty, and has room for several batches.
            unsafe { list.push(block) };
        }
        list.pop()
    }

    /// Return up to `count` blocks to the source, as many as `MOST_MOVED` at a time.
    #[cold]
    #[inline(never)]
    fn release(&mut self, class: SizeClass, mut count: usize) {
        let list = &mut self.lists[class.index()];
        while count > 0 && list.first.is_some() {
            let mut blocks = [NonNull::dangling(); MOST_MOVED];
            let taken = blocks
                .iter_mut()
                .take(count)
                .map_while(|slot| list.pop().map(|block| *slot = block))
                .count();
            count -= taken;
            // SAFETY: Every block in the list is of this class and from this source's allocator, and `pop` removed each from the list.
            unsafe { self.source.deallocate(class, &blocks[..taken]) };
            self.record.returned(class, taken);
        }
    }
}

impl<S: Source, R: Record> Drop for Cache<S, R> {
    fn drop(&mut self) {
        self.clear();
    }
}
