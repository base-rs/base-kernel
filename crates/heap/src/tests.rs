// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Tests of the size classes, limits and statistics, and of caches in front of an allocator that checks how each block is used.

use crate::statistics::{Bytes, Report, Statistics, Totals};
use crate::{
    ALIGNMENT, Cache, DEFAULT_LARGEST, LARGEST, LARGEST_ALIGNED, Limit, MOST_MOVED, ParseError,
    Record, Resize, SizeClass, Source, parameter,
};
use core::alloc::Layout;
use core::ptr::NonNull;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::format;
use std::string::ToString;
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

    /// The bytes of the blocks it has handed out.
    fn bytes(&self) -> usize {
        self.blocks
            .borrow()
            .values()
            .map(|class| class.size())
            .sum()
    }

    /// How many times the heap was used since the last call.
    fn uses(&self) -> usize {
        self.uses.take()
    }
}

// SAFETY: Blocks come from the standard library's allocator, with the class's layout, and are freed only here.
unsafe impl Source for &Heap {
    fn allocate(&self, class: SizeClass, blocks: &mut [NonNull<u8>]) -> usize {
        self.uses.set(self.uses.get() + 1);
        let count = blocks.len().min(self.left.get());
        for slot in &mut blocks[..count] {
            self.left.set(self.left.get() - 1);
            // SAFETY: A class's size is never zero.
            let block = NonNull::new(unsafe { std::alloc::alloc(class.layout()) }).unwrap();
            self.blocks
                .borrow_mut()
                .insert(block.as_ptr() as usize, class);
            *slot = block;
        }
        count
    }

    unsafe fn deallocate(&self, class: SizeClass, blocks: &[NonNull<u8>]) {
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

/// Every class `limit` caches, by the layouts of every size, ordinary and aligned.
fn cached_classes(limit: Limit) -> Vec<SizeClass> {
    let mut classes: Vec<_> = (1..=LARGEST)
        .map(|size| layout(size, 1))
        .chain((5..=LARGEST_ALIGNED.ilog2()).map(|power| layout(1, 1 << power)))
        .filter_map(|layout| limit.class(layout))
        .collect();
    classes.dedup();
    classes
}

/// The most bytes a cache holds for `limit`, measured: for each class it caches, as many blocks as any list holds allocated and then all freed, the most it held at once.
fn most_held(limit: Limit) -> usize {
    cached_classes(limit)
        .into_iter()
        .map(|class| {
            let heap = Heap::new(usize::MAX);
            let mut cache = Cache::new(&heap, ());
            // No list holds more than four batches of 64 blocks.
            let mut blocks: Vec<_> = (0..300)
                .map(|_| cache.allocate(class, 1).unwrap())
                .collect();
            let mut most = 0;
            while let Some(block) = blocks.pop() {
                // SAFETY: Allocated above, and not used after.
                unsafe { cache.deallocate(class, block) };
                most = most.max(heap.bytes() - blocks.len() * class.size());
            }
            most
        })
        .sum()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "slow, and the cache's unsafe code is covered by the others"
)]
fn holds_a_bounded_amount_of_memory() {
    // The bounds `design/per-cpu-heap-cache.md` gives, summed there by class: four batches of 64 blocks for each class up to 512 bytes, and of 32 KiB, or of two blocks, for each larger one.
    for (largest, bound) in [
        (DEFAULT_LARGEST, 6_490_624),
        (16 << 10, 3_934_720),
        (4096, 2_976_256),
        (LARGEST, 9_898_496),
        (16, 4096),
    ] {
        let limit = Limit::up_to(largest);
        assert_eq!(most_held(limit), bound, "{largest}");
        assert_eq!(limit.most_bytes(), bound, "{largest}");
    }
    assert_eq!(Limit::OFF.most_bytes(), 0);
    assert_eq!(cached_classes(Limit::OFF), []);
}

#[test]
fn limits_cache_the_classes_up_to_a_size() {
    assert_eq!(Limit::DEFAULT, Limit::up_to(DEFAULT_LARGEST));
    for (largest, cached) in [
        (DEFAULT_LARGEST, DEFAULT_LARGEST),
        (5000, 4096),
        (16, 16),
        (32, 32),
        (LARGEST, LARGEST),
        (10 * LARGEST, LARGEST),
    ] {
        let limit = Limit::up_to(largest);
        assert_eq!(limit.largest(), cached, "{largest}");
        assert!(limit.class(layout(cached, 1)).is_some());
        assert_eq!(limit.class(layout(cached + 1, 1)), None);
    }
    assert_eq!(Limit::OFF.largest(), 0);
    assert_eq!(Limit::OFF.class(layout(16, 1)), None);
    // Aligned blocks are cached up to the same size.
    assert!(Limit::up_to(64).class(layout(64, 64)).is_some());
    assert_eq!(Limit::up_to(64).class(layout(65, 64)), None);
}

#[test]
fn finds_the_last_kernel_parameter_before_the_program_s_arguments() {
    for (command_line, value) in [
        ("", None),
        ("heap-cache=16K", Some("16K")),
        ("ip=10.0.0.2/24 heap-cache=4K env=A=B", Some("4K")),
        ("heap-cache=4K heap-cache=off", Some("off")),
        ("heap-cache=4K\theap-cache=8K\n", Some("8K")),
        ("heap-cache=4K -- heap-cache=8K", Some("4K")),
        ("heap-cache=4K --heap-cache=8K", Some("4K")),
        ("-- heap-cache=8K", None),
        ("xheap-cache=8K heap-cache", None),
        ("heap-cache=", Some("")),
    ] {
        assert_eq!(
            parameter(command_line.as_bytes()),
            value.map(str::as_bytes),
            "{command_line:?}"
        );
    }
}

#[test]
fn parses_the_kernel_parameter() {
    for (value, limit) in [
        ("off", Ok(Limit::OFF)),
        ("16", Ok(Limit::up_to(16))),
        ("5000", Ok(Limit::up_to(4096))),
        ("4K", Ok(Limit::up_to(4096))),
        ("16K", Ok(Limit::up_to(16 << 10))),
        ("64K", Ok(Limit::DEFAULT)),
        ("128K", Ok(Limit::up_to(LARGEST))),
        ("", Err(ParseError::Malformed)),
        ("K", Err(ParseError::Malformed)),
        ("16k", Err(ParseError::Malformed)),
        ("-16", Err(ParseError::Malformed)),
        ("on", Err(ParseError::Malformed)),
        ("0", Err(ParseError::Small)),
        ("15", Err(ParseError::Small)),
        ("129K", Err(ParseError::Large)),
        ("1M", Err(ParseError::Large)),
        ("M", Err(ParseError::Malformed)),
        ("131073", Err(ParseError::Large)),
        ("99999999999999999999", Err(ParseError::Large)),
        ("99999999999999999K", Err(ParseError::Large)),
    ] {
        assert_eq!(Limit::parse(value.as_bytes()), limit, "{value}");
    }
    assert_eq!(
        ParseError::Malformed.to_string(),
        "give `off`, or the largest block to cache in bytes or KiB, as `16K`"
    );
    assert_eq!(
        ParseError::Small.to_string(),
        "the smallest block is 16 bytes; give `off` to cache none"
    );
    assert_eq!(
        ParseError::Large.to_string(),
        "the cache is built for blocks of up to 128K"
    );
}

#[test]
fn resizes_within_a_class_or_the_shared_allocator() {
    let limit = Limit::up_to(16 << 10);
    for (old, new, resize) in [
        // One class holds 100 to 112 bytes.
        (layout(100, 8), layout(112, 8), Resize::Keep),
        (layout(100, 8), layout(113, 8), Resize::Move),
        // Neither is cached up to 16 KiB.
        (layout(20 << 10, 8), layout(30 << 10, 8), Resize::InPlace),
        (layout(200 << 10, 8), layout(20 << 10, 8), Resize::InPlace),
        // One is cached and the other is not.
        (layout(20 << 10, 8), layout(100, 8), Resize::Move),
        (layout(100, 8), layout(20 << 10, 8), Resize::Move),
        (layout(0, 8), layout(20 << 10, 8), Resize::Move),
        (layout(20 << 10, 8), layout(0, 8), Resize::Move),
    ] {
        assert_eq!(Resize::of(old, new, limit), resize, "{old:?} {new:?}");
    }
    // Without a cache, every block is the shared allocator's.
    assert_eq!(
        Resize::of(layout(100, 8), layout(112, 8), Limit::OFF),
        Resize::InPlace
    );
    assert_eq!(
        Resize::of(
            layout(20 << 10, 8),
            layout(30 << 10, 8),
            Limit::up_to(LARGEST)
        ),
        Resize::Move
    );
}

#[test]
fn reuses_the_block_freed_last() {
    let heap = Heap::new(usize::MAX);
    let mut cache = Cache::new(&heap, ());
    let class = class(100, 8);
    let first = cache.allocate(class, 100).unwrap();
    let second = cache.allocate(class, 100).unwrap();
    assert_ne!(first, second);
    assert_eq!((heap.uses(), heap.blocks()), (1, class.batch()));
    // SAFETY: Both blocks were allocated above and are not used after.
    unsafe {
        cache.deallocate(class, first);
        cache.deallocate(class, second);
    }
    assert_eq!(cache.allocate(class, 100), Some(second));
    assert_eq!(cache.allocate(class, 100), Some(first));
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
        let limit = class.most();
        let heap = Heap::new(usize::MAX);
        let mut cache = Cache::new(&heap, ());
        let blocks: Vec<_> = (0..3 * limit)
            .map(|_| cache.allocate(class, size).unwrap())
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
        // At most `MOST_MOVED` at a time, and empty lists do not use the heap.
        assert_eq!(heap.uses(), limit.div_ceil(MOST_MOVED));
    }
}

#[test]
fn trims_to_a_batch_of_each_class() {
    let heap = Heap::new(usize::MAX);
    let mut cache = Cache::new(&heap, ());
    let (small, large, unused) = (class(16, 8), class(5000, 8), class(300, 8));
    for class in [small, large] {
        let blocks: Vec<_> = (0..class.most())
            .map(|_| cache.allocate(class, 1).unwrap())
            .collect();
        for block in blocks {
            // SAFETY: Allocated above, and not used after.
            unsafe { cache.deallocate(class, block) };
        }
    }
    heap.uses();
    cache.trim();
    assert_eq!(heap.blocks(), small.batch() + large.batch());
    // The small class's surplus, three batches of 64, goes back in two uses; the large one's in one.
    assert_eq!(heap.uses(), 3);
    assert_eq!(cache.held(unused), 0);
    cache.trim();
    assert_eq!(heap.uses(), 0, "lists of a batch or less are kept");
}

#[test]
fn survives_running_out_of_memory() {
    let heap = Heap::new(3);
    let mut cache = Cache::new(&heap, ());
    let (small, large) = (class(64, 8), class(500, 8));
    let blocks: Vec<_> = (0..3).map(|_| cache.allocate(small, 64).unwrap()).collect();
    assert_eq!(cache.allocate(small, 64), None);
    // SAFETY: Allocated above, and not used after.
    unsafe { cache.deallocate(small, blocks[0]) };
    // The free block is of another class, so it only helps once the heap has it back.
    assert_eq!(cache.allocate(large, 500), None);
    cache.clear();
    let block = cache.allocate(large, 500).unwrap();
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
    let mut caches = [Cache::new(&heap, ()), Cache::new(&heap, ())];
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
            let block = cache.allocate(class, wanted.size()).unwrap();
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

#[test]
fn counts_what_each_cache_does() {
    let heap = Heap::new(usize::MAX);
    let statistics = [Statistics::new(), Statistics::default()];
    let mut caches = [
        Cache::new(&heap, &statistics[0]),
        Cache::new(&heap, &statistics[1]),
    ];
    let small = class(100, 8);
    // Two batches' worth, the second batch taken on a miss, freed on the other CPU, which fills and returns half.
    let blocks: Vec<_> = (0..small.batch() + 1)
        .map(|_| caches[0].allocate(small, 100).unwrap())
        .collect();
    for block in blocks {
        // SAFETY: Allocated above, and not used after.
        unsafe { caches[1].deallocate(small, block) };
    }
    caches[0].bypassed(layout(20 << 10, 8));
    caches[1].bypassed(layout(200 << 10, 8));
    caches[1].bypassed(layout(64, 2 * LARGEST_ALIGNED));
    let totals = Totals::of(statistics.iter());
    let counts = totals.classes[small.0];
    assert_eq!((counts.hits, counts.misses), (small.batch() as u64 - 1, 2));
    assert_eq!(counts.requested, 100 * (small.batch() as u64 + 1));
    assert_eq!(
        (counts.refills, counts.taken),
        (2, 2 * small.batch() as u64)
    );
    assert_eq!((counts.releases, counts.returned), (0, 0));
    assert_eq!(totals.classes[class(20 << 10, 8).0].bypassed, 1);
    assert_eq!((totals.larger, totals.cpus), (2, 2));
    // The first CPU held a batch at most; the second, every block it freed.
    assert_eq!(
        totals.most_held,
        ((small.batch() + 1) * small.size()) as u64
    );
    caches[1].clear();
    let totals = Totals::of(statistics.iter());
    assert_eq!(totals.classes[small.0].releases, 1);
    assert_eq!(totals.classes[small.0].returned, small.batch() as u64 + 1);
}

#[test]
fn reports_counts_and_suggests_a_largest_block() {
    let heap = Heap::new(usize::MAX);
    let statistics = Statistics::new();
    let mut cache = Cache::new(&heap, &statistics);
    let small = class(100, 8);
    let block = cache.allocate(small, 100).unwrap();
    // SAFETY: Allocated above, and not used after.
    unsafe { cache.deallocate(small, block) };
    let aligned = class(64, 64);
    let block = cache.allocate(aligned, 40).unwrap();
    // SAFETY: As above.
    unsafe { cache.deallocate(aligned, block) };
    let totals = Totals::of([&statistics].into_iter());
    let report = Report {
        totals: &totals,
        limit: Limit::DEFAULT,
    }
    .to_string();
    let lines: Vec<_> = report.lines().collect();
    assert_eq!(
        lines[0],
        "heap: cache of blocks up to 64 KiB, at most 6.19 MiB per CPU; the most one of 1 CPUs held, 11 KiB"
    );
    assert!(lines[1].starts_with("heap:      block  allocations"));
    assert_eq!(
        lines[2],
        format!(
            "heap:      112 B {:>12} {:>12} {:>10} {:>9} {:>9} {:>10} {:>10} {:>11}",
            1, 0, 1, 1, 0, 0, 0, "12 B"
        )
    );
    assert!(lines[3].starts_with("heap:       64 B") && lines[3].ends_with("24 B aligned"));
    assert!(lines[4].starts_with("heap:     larger            0"));
    assert_eq!(
        lines[5],
        "heap: about 2 acquisitions of the lock: each batch taken or returned, and each bypassing allocation and its release"
    );
    assert_eq!(
        lines[6],
        "heap: 100.0% of allocations fit in blocks of up to 512 B; caching up to 512 B (heap-cache=512) would hold at most 1016 KiB per CPU rather than 6.19 MiB, taking the lock no more often"
    );
    let off = Report {
        totals: &totals,
        limit: Limit::OFF,
    }
    .to_string();
    assert!(off.starts_with("heap: no cache, as `heap-cache=off` asks\n"));
    assert!(off.contains("caching up to 512 B (heap-cache=512) would avoid about 4 lock acquisitions, for at most 1016 KiB per CPU rather than 0 B"));
    let empty = Totals::of(core::iter::empty());
    assert_eq!(empty.suggest(Limit::DEFAULT), None);
    assert!(
        Report {
            totals: &empty,
            limit: Limit::DEFAULT
        }
        .to_string()
        .ends_with("heap: no allocations of up to 128 KiB to suggest a size from\n")
    );
}

/// Totals of `counts` allocations of each size, none of them cached.
fn bypassed(counts: &[(usize, u64)]) -> Totals {
    let mut totals = Totals::of(core::iter::empty());
    for &(size, count) in counts {
        match SizeClass::of(layout(size, 8)) {
            Some(class) => totals.classes[class.0].bypassed += count,
            None => totals.larger += count,
        }
    }
    totals
}

#[test]
fn suggests_the_smallest_size_that_holds_nearly_every_allocation() {
    // 93% up to 4 KiB, all but 1% up to 64 KiB.
    let totals = bypassed(&[(1000, 930), (40 << 10, 60), (100 << 10, 10), (1 << 20, 5)]);
    let suggestion = totals.suggest(Limit::up_to(16 << 10)).unwrap();
    assert_eq!(
        (suggestion.holding, suggestion.largest, suggestion.current),
        (64 << 10, 64 << 10, 16 << 10)
    );
    assert_eq!((suggestion.fitting, suggestion.allocations), (990, 1005));
    assert_eq!((suggestion.avoided, suggestion.added), (120, 0));
    assert_eq!(
        suggestion.to_string(),
        "98.5% of allocations fit in blocks of up to 64 KiB; caching up to 64 KiB (heap-cache=64K) would avoid about 120 lock acquisitions, for at most 6.19 MiB per CPU rather than 3.75 MiB"
    );
    // The default, where it holds them all.
    let totals = bypassed(&[(1000, 10), (40 << 10, 990)]);
    assert_eq!(
        totals.suggest(Limit::DEFAULT).unwrap().to_string(),
        "100.0% of allocations fit in blocks of up to 64 KiB; caching up to 64 KiB, as now, suits them"
    );
}

#[test]
fn suggests_a_smaller_limit_only_if_it_takes_the_lock_rarely_more() {
    // Of 1000 allocations, 4 of 10 KiB: caching up to 1 KiB would take the lock 8 more times, under 1% of them.
    let totals = bypassed(&[(1000, 996), (10 << 10, 4)]);
    let suggestion = totals.suggest(Limit::up_to(LARGEST)).unwrap();
    assert_eq!(
        (suggestion.holding, suggestion.largest, suggestion.added),
        (1024, 1024, 8)
    );
    assert!(suggestion.to_string().ends_with(
        "caching up to 1 KiB (heap-cache=1K) would hold at most 1.61 MiB per CPU rather than 9.44 MiB, for about 8 more lock acquisitions"
    ));
    // 5 of them, 10 more times, 1%: not worth it.
    let totals = bypassed(&[(1000, 995), (10 << 10, 5)]);
    let suggestion = totals.suggest(Limit::up_to(LARGEST)).unwrap();
    assert_eq!(
        (suggestion.holding, suggestion.largest, suggestion.added),
        (1024, LARGEST, 10)
    );
    assert_eq!(
        suggestion.to_string(),
        "99.5% of allocations fit in blocks of up to 1 KiB, but caching only up to 1 KiB would take the lock about 10 more times, 1.0% of allocations; caching up to 128 KiB, as now, suits them"
    );
}

#[test]
fn suggests_a_larger_limit_only_if_it_takes_the_lock_much_less() {
    // Of 1000 allocations, 900 larger than any class, 95 of 1000 bytes and 5 of 20 KiB, which caching up to 32 KiB would take the lock 10 fewer times for: 1%, worth it, for 4,786,688 bytes per CPU, 16 KiB's 3,934,720 and 8 blocks each of 20, 24, 28 and 32 KiB.
    let totals = bypassed(&[(1000, 95), (20 << 10, 5), (1 << 20, 900)]);
    let suggestion = totals.suggest(Limit::up_to(16 << 10)).unwrap();
    assert_eq!(
        (suggestion.holding, suggestion.largest, suggestion.avoided),
        (32 << 10, 32 << 10, 10)
    );
    assert!(suggestion.to_string().ends_with(
        "caching up to 32 KiB (heap-cache=32K) would avoid about 10 lock acquisitions, for at most 4.56 MiB per CPU rather than 3.75 MiB"
    ));
    // One more larger allocation, and the same 10 are under 1% of them: not worth the memory.
    let totals = bypassed(&[(1000, 95), (20 << 10, 5), (1 << 20, 901)]);
    let suggestion = totals.suggest(Limit::up_to(16 << 10)).unwrap();
    assert_eq!(
        (suggestion.holding, suggestion.largest, suggestion.avoided),
        (32 << 10, 16 << 10, 10)
    );
    assert_eq!(
        suggestion.to_string(),
        "9.9% of allocations fit in blocks of up to 32 KiB, but caching up to 32 KiB would avoid only about 10 lock acquisitions, 0.9% of allocations, for at most 4.56 MiB per CPU rather than 3.75 MiB; caching up to 16 KiB, as now, suits them"
    );
    // With no cache, the same: caching nothing suits them.
    let totals = bypassed(&[(500, 4), (1 << 20, 996)]);
    assert_eq!(
        totals.suggest(Limit::OFF).unwrap().to_string(),
        "0.4% of allocations fit in blocks of up to 512 B, but caching up to 512 B would avoid only about 8 lock acquisitions, 0.8% of allocations, for at most 1016 KiB per CPU rather than 0 B; caching nothing, as now, suits them"
    );
}

#[test]
fn shows_sizes_in_bytes_kib_and_mib() {
    for (bytes, shown) in [
        (0, "0 B"),
        (1023, "1023 B"),
        (1024, "1 KiB"),
        (1536, "1.5 KiB"),
        (1025, "1 KiB"),
        (3_934_720, "3.75 MiB"),
        (0x10_0000 + 0x10_0000 / 100, "1.01 MiB"),
    ] {
        assert_eq!(Bytes(bytes).to_string(), shown);
    }
}

#[test]
fn records_nothing_by_default() {
    let mut record = ();
    let class = class(16, 8);
    record.allocated(class, 16, true);
    record.freed(class);
    record.took(class, 1);
    record.returned(class, 1);
    record.bypassed(layout(16, 8));
}
