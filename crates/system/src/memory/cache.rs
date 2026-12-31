// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Each CPU's cache of free blocks in front of the heap (`base_kernel_heap`), built with the `heap-cache` feature (`design/per-cpu-heap-cache.md`).
//!
//! A CPU's cache is its own: only its CPU reaches it, through `with_cache`, while a thread runs with interrupts masked until it blocks, or the idle loop runs between its waits, and no interrupt or exception handler allocates or frees (`context/architecture.md`), which a debug build checks.
//!
//! Which layouts are cached is fixed once by the kernel parameter `heap-cache=` (`configure`), before the heap holds any block that outlives it, and never changes, so that a block is always freed with the layout it was allocated with: its class's, if the limit caches the class, and its own otherwise.

use super::HEAP;
use crate::cpu::Cpu;
use base_kernel_heap::statistics::Bytes;
use base_kernel_heap::{Cache, Limit, Resize, SizeClass, Source};
use core::alloc::Layout;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;

/// What each CPU's cache counts: nothing, or, with `heap-statistics`, its CPU's `Cpu::heap_statistics`.
#[cfg(not(feature = "heap-statistics"))]
pub(crate) type Counts = ();
#[cfg(feature = "heap-statistics")]
pub(crate) type Counts = statistics::Counted;

/// A CPU's cache.
pub(crate) type FreeBlocks = Cache<HeapSource, Counts>;

/// An empty cache, for a CPU's entry.
pub(crate) fn free_blocks() -> FreeBlocks {
    #[cfg(not(feature = "heap-statistics"))]
    return Cache::new(HeapSource, ());
    #[cfg(feature = "heap-statistics")]
    return Cache::new(HeapSource, statistics::Counted);
}

/// Which layouts the caches take: none until `configure` fixes it, and never changed since.
static LIMIT: crate::BootCell<Limit> = crate::BootCell::new(Limit::OFF);

/// Whether `configure` has fixed `LIMIT`.
static CONFIGURED: crate::BootCell<bool> = crate::BootCell::new(false);

/// The value of the `heap-cache=` that `configure` fixed `LIMIT` by, if any, for `report`.
static PARAMETER: crate::BootCell<Option<&'static [u8]>> = crate::BootCell::new(None);

#[inline]
fn limit() -> Limit {
    // SAFETY: Written by `configure` alone, on the boot CPU, before any other starts.
    unsafe { *LIMIT.get() }
}

/// Fix the caches' limit, from the last `heap-cache=` of the kernel parameters, the words before `--` of `command_line` (`base_kernel_heap::parameter`): by default, blocks up to 64 KiB; `off`, none; or a largest block, up to 128 KiB. The first call fixes it, and later ones do nothing. `report` says what it chose, as the console may not be up yet, and fails the boot for a value it cannot parse, the caches off until then.
///
/// # Safety
/// Call on the boot CPU, before any other starts, and before the heap holds any block that outlives the call: until then, nothing is cached or rounded, and after it a cached layout's block has its class's size, which a block allocated before would not.
pub(crate) unsafe fn configure(command_line: &'static [u8]) {
    // SAFETY: Upheld by the caller.
    if unsafe { CONFIGURED.get().replace(true) } {
        return;
    }
    let value = base_kernel_heap::parameter(command_line);
    let limit = match value.map(Limit::parse) {
        None => Limit::DEFAULT,
        Some(Ok(limit)) => limit,
        Some(Err(_)) => Limit::OFF,
    };
    // SAFETY: Upheld by the caller.
    unsafe {
        PARAMETER.get().write(value);
        LIMIT.get().write(limit);
    }
}

/// Say what `configure` chose for a `heap-cache=`, once the console is up, which it may not have been then: on aarch64, booted with a device tree, `configure` runs as the console looks for its UART in the tree. For a value it could not parse, say why, and fail the boot.
///
/// # Safety
/// Call once, on the boot CPU, after `configure`, before the heap is given the RAM that the command line may lie in, as on x86_64's PVH, which does not reserve it.
#[inline(never)]
pub(crate) unsafe fn report() {
    // SAFETY: Upheld by the caller: `configure` wrote it, on this CPU, and the command line is still as it was.
    let Some(value) = (unsafe { *PARAMETER.get() }) else {
        return;
    };
    match Limit::parse(value) {
        Ok(Limit::OFF) => crate::kprintln!(
            "base-kernel: no heap cache, as `heap-cache={}` asks",
            value.escape_ascii()
        ),
        Ok(limit) => crate::kprintln!(
            "base-kernel: heap cache of blocks up to {}, at most {} a CPU, as `heap-cache={}` asks",
            Bytes(limit.largest() as u64),
            Bytes(limit.most_bytes() as u64),
            value.escape_ascii()
        ),
        Err(error) => {
            crate::kprintln!(
                "base-kernel: cannot parse heap-cache={}: {error}",
                value.escape_ascii()
            );
            crate::exit::exit(crate::exit::ABORT_STATUS)
        }
    }
}

/// The heap, as the source of each CPU's cache. Its lock is held only to hand blocks over: the cache links a batch it takes, and gathers one it returns, outside it.
pub(crate) struct HeapSource;

// SAFETY: A block from the heap has the size and alignment it was allocated with, and belongs to its user alone until it is freed.
unsafe impl Source for HeapSource {
    fn allocate(&self, class: SizeClass, blocks: &mut [NonNull<u8>]) -> usize {
        let layout = class.layout();
        let mut heap = HEAP.lock();
        for (count, slot) in blocks.iter_mut().enumerate() {
            // SAFETY: The size of a class's layout is never zero.
            let Some(block) = (unsafe { heap.0.allocate(layout) }) else {
                return count;
            };
            *slot = block;
        }
        blocks.len()
    }

    unsafe fn deallocate(&self, class: SizeClass, blocks: &[NonNull<u8>]) {
        let layout = class.layout();
        let mut heap = HEAP.lock();
        for block in blocks {
            // SAFETY: The caller guarantees that the block came from the heap with this layout.
            unsafe { heap.0.deallocate(block.as_ptr(), layout) };
        }
    }
}

/// Run `operation` on this CPU's cache of free blocks, having returned them all first if another CPU asked (`reclaim`). Returns `None` early in boot, before the CPU has one.
///
/// `operation` must not allocate, free or switch threads.
#[inline]
fn with_cache<T>(operation: impl FnOnce(&mut FreeBlocks) -> T) -> Option<T> {
    let cpu = crate::arch::cpu_base() as *const Cpu;
    if cpu.is_null() {
        return None;
    }
    // SAFETY: `cpu::enter` set the base to this CPU's entry, which is never freed.
    let cpu = unsafe { &*cpu };
    #[cfg(debug_assertions)]
    if cpu.heap_cache_entered.replace(true) {
        entered_again(cpu);
    }
    // SAFETY: Nothing else uses the cache at the same time. Only this function reaches it, on its own CPU, and `operation` neither blocks nor allocates. Threads run with interrupts masked until they block, and the idle loop takes them only as it waits, outside any allocation; and no interrupt or exception handler allocates or frees (`context/architecture.md`): not the profiler's, which threads take too, as x86_64's non-maskable interrupt and aarch64's above the priority mask that threads then run behind; which `entered_again` checks in a debug build.
    let cache = unsafe { &mut *cpu.free_blocks.get() };
    if cpu.heap_cache_reclaimed.load(Ordering::Relaxed) {
        give_back(cpu, cache);
    }
    let result = operation(cache);
    #[cfg(debug_assertions)]
    cpu.heap_cache_entered.set(false);
    Some(result)
}

/// A handler allocated or freed while its CPU used its cache, which would corrupt it: say so, and stop.
#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
fn entered_again(cpu: &Cpu) -> ! {
    crate::kprintln!(
        "base-kernel: cpu {}'s heap cache was entered again, by an interrupt or exception handler that allocated or freed",
        cpu.index
    );
    crate::exit::exit(crate::exit::FAULT_STATUS)
}

/// Return every block of `cache`, `cpu`'s, to the heap, as another CPU that found it exhausted asked (`reclaim`), and say so.
#[cold]
#[inline(never)]
fn give_back(cpu: &Cpu, cache: &mut FreeBlocks) {
    cache.clear();
    cpu.heap_cache_reclaimed.store(false, Ordering::Release);
}

/// Allocate memory. Returns null when there is none left.
///
/// The layouts the limit caches come from this CPU's cache, with their class's size. The rest come from the heap, with their own, under its lock.
#[inline]
pub fn allocate(layout: Layout) -> *mut u8 {
    let Some(class) = limit().class(layout) else {
        #[cfg(feature = "heap-statistics")]
        if layout.size() != 0 {
            with_cache(|cache| cache.bypassed(layout));
        }
        return allocate_from_heap(layout);
    };
    match with_cache(|cache| cache.allocate(class, layout.size())) {
        Some(Some(block)) => block.as_ptr(),
        // Before this CPU has its cache, or with no memory left: the block may still be freed into a cache, so it has the class's layout.
        _ => allocate_from_heap(class.layout()),
    }
}

/// Allocate from the heap itself. If it is exhausted, have every CPU return its cached blocks to it (`reclaim`), and try again: unless the caches are off, and so hold none, or the block is larger than all the heap's memory together, which no blocks returned would make room for.
#[inline(never)]
fn allocate_from_heap(layout: Layout) -> *mut u8 {
    if layout.size() == 0 {
        return ptr::without_provenance_mut(layout.align());
    }
    // SAFETY: The size is nonzero.
    let allocate = || unsafe { HEAP.lock().0.allocate(layout) };
    allocate()
        .or_else(|| {
            if limit() == Limit::OFF || layout.size() > super::heap_bytes() {
                return None;
            }
            reclaim();
            allocate()
        })
        .map_or(ptr::null_mut(), NonNull::as_ptr)
}

/// How long a CPU that found the heap exhausted waits for the others to return their free blocks, in turns of a spin loop: a few milliseconds at most.
const RECLAIM_SPINS: u32 = 1 << 16;

/// Have every CPU return its free blocks to the heap: this one at once, and each other one at its next allocation or free of a cached class's block (with `heap-statistics`, at any allocation, which `with_cache` counts), or pass of its idle loop, for which it is woken if it idles; and wait for them, a while.
///
/// What an allocation that fails after this is sure of: this CPU's free blocks were all returned, and every other CPU's too, unless it neither allocated nor freed a cached class's block, nor passed through its idle loop, within the wait, as a thread that spins without allocating may not, its blocks then staying with it. Blocks in use stay in use.
#[cold]
#[inline(never)]
fn reclaim() {
    with_cache(FreeBlocks::clear);
    // Null early in boot, before this CPU has an entry, when it is the only CPU anyway.
    let current = crate::arch::cpu_base() as *const Cpu;
    let others = || {
        crate::cpu::all()
            .iter()
            .filter(move |cpu| !ptr::eq(*cpu, current))
    };
    for cpu in others() {
        base_kernel_thread::idle::ask(&cpu.heap_cache_reclaimed);
        crate::thread::scheduler::nudge(cpu);
    }
    for _ in 0..RECLAIM_SPINS {
        if others().all(|cpu| !cpu.heap_cache_reclaimed.load(Ordering::Acquire)) {
            return;
        }
        // Another CPU out of memory may be waiting for this one's.
        with_cache(|_| ());
        core::hint::spin_loop();
    }
}

/// From CPU `cpu`'s idle loop, on each pass: return its free blocks if another CPU asked (`reclaim`).
///
/// Relaxed: a request made before a poll, or a wait in MWAIT, that its nudge ended (`thread::scheduler::nudge`) is seen by the pass after, which follows the loop's acquiring load of the count that saw the nudge; one made while it halts, by `halting`, or the pass after the interrupt that ends the halt (`base_kernel_thread::idle::asked_before_halting`).
#[inline]
pub(crate) fn idle(cpu: &Cpu) {
    if cpu.heap_cache_reclaimed.load(Ordering::Relaxed) {
        with_cache(|_| ());
    }
}

/// From CPU `cpu`'s idle loop as it is about to halt or wait, having said so: return its free blocks if another CPU asked (`reclaim`), as it looks sequentially consistently, so that it sees the request, or the CPU asking sees it halting and interrupts it (`base_kernel_thread::idle::asked_before_halting`); and otherwise those beyond one batch of each class, so that a CPU that sleeps keeps little memory from the others (`Cache::trim`).
///
/// With the caches off, nothing asks, and there is nothing to trim.
#[inline]
pub(crate) fn halting(cpu: &Cpu) {
    if limit() == Limit::OFF {
        return;
    }
    let asked = base_kernel_thread::idle::asked_before_halting(&cpu.heap_cache_reclaimed);
    // If asked, `with_cache` returns them, its own load seeing the flag that this one saw.
    with_cache(|cache| {
        if !asked {
            cache.trim();
        }
    });
}

/// # Safety
/// `pointer` must have been allocated with `layout` and not freed.
#[inline]
pub unsafe fn deallocate(pointer: *mut u8, layout: Layout) {
    let Some(block) = NonNull::new(pointer) else {
        return;
    };
    let layout = match limit().class(layout) {
        // SAFETY: The caller guarantees the block, and `allocate` gives every layout of a cached class the class's own.
        Some(class) if with_cache(|cache| unsafe { cache.deallocate(class, block) }).is_some() => {
            return;
        }
        Some(class) => class.layout(),
        None => layout,
    };
    // SAFETY: As above.
    unsafe { deallocate_to_heap(pointer, layout) };
}

/// # Safety
/// `pointer` must have been allocated from the heap with `layout`, and not freed.
#[inline(never)]
unsafe fn deallocate_to_heap(pointer: *mut u8, layout: Layout) {
    if layout.size() != 0 {
        // SAFETY: Upheld by the caller.
        unsafe { HEAP.lock().0.deallocate(pointer, layout) };
    }
}

/// # Safety
/// As for `deallocate`; `new_size` must be nonzero.
pub unsafe fn reallocate(pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
        return ptr::null_mut();
    };
    let in_place = match Resize::of(layout, new_layout, limit()) {
        Resize::Keep => true,
        // SAFETY: The caller guarantees the allocation. It has no cached class, so it has its own layout in the heap.
        Resize::InPlace => unsafe {
            HEAP.lock()
                .0
                .try_realloc_in_place(pointer, layout, new_size)
        },
        Resize::Move => false,
    };
    if in_place {
        return pointer;
    }
    let new = allocate(new_layout);
    if !new.is_null() {
        // SAFETY: Both allocations are valid for the smaller size and do not overlap.
        unsafe {
            ptr::copy_nonoverlapping(pointer, new, layout.size().min(new_size));
            deallocate(pointer, layout);
        }
    }
    new
}

/// With `heap-statistics`: each CPU's counts, and their table.
#[cfg(feature = "heap-statistics")]
pub(crate) mod statistics {
    use base_kernel_heap::SizeClass;
    use base_kernel_heap::statistics::{Record, Report, Totals};
    use core::alloc::Layout;

    /// What each CPU's cache tells, counted in its CPU's `Cpu::heap_statistics`, beside the cache rather than in it, so that another CPU reads the counts without touching the cache.
    pub(crate) struct Counted;

    /// This CPU's counts. Only a CPU with its entry has a cache to count.
    fn counts() -> &'static base_kernel_heap::statistics::Statistics {
        &crate::cpu::current().heap_statistics
    }

    impl Record for Counted {
        fn allocated(&mut self, class: SizeClass, requested: usize, hit: bool) {
            counts().allocated(class, requested, hit);
        }

        fn freed(&mut self, class: SizeClass) {
            counts().freed(class);
        }

        fn took(&mut self, class: SizeClass, blocks: usize) {
            counts().took(class, blocks);
        }

        fn returned(&mut self, class: SizeClass, blocks: usize) {
            counts().returned(class, blocks);
        }

        fn bypassed(&mut self, layout: Layout) {
            counts().bypassed(layout);
        }
    }

    fn totals() -> Totals {
        Totals::of(crate::cpu::all().iter().map(|cpu| &cpu.heap_statistics))
    }

    /// Every CPU's counts, summed, as a table with a suggestion of the largest block to cache, each line beginning `heap:`, on the console, at exit.
    pub(crate) fn print() {
        let totals = totals();
        crate::console::print_regardless(format_args!(
            "{}",
            Report {
                totals: &totals,
                limit: super::limit(),
            }
        ));
    }

    /// The same table, for the profiler's report.
    #[cfg(feature = "profiler")]
    pub(crate) fn text() -> alloc::string::String {
        let totals = totals();
        alloc::format!(
            "{}",
            Report {
                totals: &totals,
                limit: super::limit(),
            }
        )
    }
}
