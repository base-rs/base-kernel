// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Per-CPU data, addressed through a register of each CPU's own (`arch::cpu_base`): x86_64's GS base, aarch64's `TPIDR_EL1`.

use crate::arch;
use crate::thread::Thread;
use crate::thread::scheduler::Queue;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use spin::{Mutex, Once};

/// A CPU's data: what other CPUs use to give it work, on cache lines of its own, then what it uses as it runs, which other CPUs touch only to set up its interrupts or to read its idle time, so that giving it work does not take from it the lines it reads as it runs (the adjacent-line prefetcher pairs lines, hence 128 bytes).
#[repr(C, align(128))]
pub struct Cpu {
    pub(crate) wake: Wake,
    pub index: usize,
    /// The CPU's identity to the interrupt controller: its x2APIC ID on x86_64, its MPIDR's affinity fields on aarch64 (`arch::hardware_id`). Read by another CPU only to interrupt this one, halted, which costs far more than the line.
    pub hardware_id: u32,
    /// The idle loop's saved stack pointer, while a thread runs.
    pub(crate) idle_stack_pointer: UnsafeCell<u64>,
    /// The running thread, which the idle loop keeps alive; null in the idle loop.
    pub(crate) current: Cell<*const Thread>,
    /// Device vectors raised since the idle loop last looked, one bit per slot (`arch::device_vector`); set by the interrupt stubs.
    pub(crate) interrupts: AtomicU64,
    /// Device vectors raised at least once since they were registered, which the idle loop marks as it looks.
    pub(crate) interrupted: AtomicU64,
    /// Device vectors that run kernel handlers, which the idle loop acknowledges after running them, rather than their stubs.
    pub(crate) late_eoi: AtomicU64,
    /// The time the idle loop has spent waiting for work, polling or halted, in nanoseconds, to the end of its last wait: what of the CPU no thread or device used; and when the wait it is in began, or 0 while it is not waiting. Written by this CPU alone.
    pub(crate) idle_nanoseconds: AtomicU64,
    pub(crate) idle_since: AtomicU64,
    /// Memory this CPU freed and can allocate again without the heap's lock (`memory::cache`). Use it through `memory::cache::with_cache`.
    #[cfg(feature = "heap-cache")]
    pub(crate) free_blocks: UnsafeCell<crate::memory::cache::FreeBlocks>,
    /// Marked by another CPU that found the heap exhausted, so that this one returns its free blocks, and by this one's idle loop as it waits, so that the other knows it answers once the wait ends (`memory::cache::reclaim`, `base_kernel_thread::idle`).
    #[cfg(feature = "heap-cache")]
    pub(crate) heap_cache_request: AtomicU8,
    /// Whether this CPU is using its cache, so that a debug build stops at a handler that allocates or frees meanwhile.
    #[cfg(all(feature = "heap-cache", debug_assertions))]
    pub(crate) heap_cache_entered: Cell<bool>,
    /// The requests for this CPU's free blocks, counted by the CPUs that make them, and the latest it has answered, by that count (`base_kernel_thread::idle::answer`).
    #[cfg(feature = "heap-cache")]
    pub(crate) heap_cache_requests: AtomicU64,
    #[cfg(feature = "heap-cache")]
    pub(crate) heap_cache_answered: AtomicU64,
    /// What this CPU's cache has done, for tuning it; written by this CPU alone, and read by any, beside the cache (`memory::cache::statistics`).
    #[cfg(feature = "heap-statistics")]
    pub(crate) heap_statistics: base_kernel_heap::statistics::Statistics,
    /// The thread to wake, or handler to run, for each device vector.
    pub(crate) interrupt_threads:
        Mutex<[Option<crate::interrupt::Target>; crate::interrupt::DEVICE_VECTORS]>,
}

/// What another CPU uses to give a CPU work (`scheduler::enqueue`), together, as it uses all of it, and which the CPU's idle loop waits on the writes to (`arch::monitor`).
#[repr(C, align(128))]
pub(crate) struct Wake {
    /// Runnable threads and timed waits, for the threads placed on this CPU.
    pub(crate) queue: Mutex<Queue>,
    /// Counts threads made ready, so that a polling idle loop sees new work without taking `queue`.
    pub(crate) enqueued: AtomicU64,
    /// `scheduler::BUSY`, `POLLING`, `HALTED` or `WAITING`: whether giving this CPU work needs an interrupt, which only `HALTED` does. Changed to an idle state only under `queue`.
    pub(crate) idle: AtomicU8,
}

// SAFETY: `idle_stack_pointer`, `current`, `free_blocks` and `heap_cache_entered` are accessed only by their own CPU; everything else is synchronized.
unsafe impl Sync for Cpu {}

// SAFETY: As for `Sync`: the table is built on the boot CPU, and each CPU uses its own cells.
unsafe impl Send for Cpu {}

static CPUS: Once<Box<[Cpu]>> = Once::new();

/// Record the CPUs by hardware ID, the boot CPU first.
pub fn init(hardware_ids: Vec<u32>) {
    CPUS.call_once(|| {
        hardware_ids
            .into_iter()
            .enumerate()
            .map(|(index, hardware_id)| Cpu {
                wake: Wake {
                    queue: Mutex::new(Queue::new()),
                    enqueued: AtomicU64::new(0),
                    idle: AtomicU8::new(0),
                },
                index,
                hardware_id,
                idle_stack_pointer: UnsafeCell::new(0),
                current: Cell::new(core::ptr::null()),
                interrupts: AtomicU64::new(0),
                interrupted: AtomicU64::new(0),
                late_eoi: AtomicU64::new(0),
                idle_nanoseconds: AtomicU64::new(0),
                idle_since: AtomicU64::new(0),
                #[cfg(feature = "heap-cache")]
                free_blocks: UnsafeCell::new(crate::memory::cache::free_blocks()),
                #[cfg(feature = "heap-cache")]
                heap_cache_request: AtomicU8::new(0),
                #[cfg(all(feature = "heap-cache", debug_assertions))]
                heap_cache_entered: Cell::new(false),
                #[cfg(feature = "heap-cache")]
                heap_cache_requests: AtomicU64::new(0),
                #[cfg(feature = "heap-cache")]
                heap_cache_answered: AtomicU64::new(0),
                #[cfg(feature = "heap-statistics")]
                heap_statistics: base_kernel_heap::statistics::Statistics::new(),
                interrupt_threads: Mutex::new([const { None }; crate::interrupt::DEVICE_VECTORS]),
            })
            .collect()
    });
}

pub fn all() -> &'static [Cpu] {
    CPUS.get().map_or(&[], |cpus| cpus)
}

/// `Cpu::idle_since` while a wait's time is being counted.
const ENDING: u64 = u64::MAX;

/// The time every CPU's idle loop has spent waiting for work, polling or halted, in nanoseconds, all told, to now, the waits they are in included, as Linux's `/proc/stat` counts them: with `count` and the monotonic clock, how busy the CPUs were over a while.
pub fn idle_nanoseconds() -> u64 {
    all().iter().map(Cpu::idle_nanoseconds).sum()
}

impl Cpu {
    /// The time its idle loop has spent waiting, to now: its waits ended, and the one it is in, read so that they agree, as a wait that ends or begins meanwhile, or is ending, is read again.
    fn idle_nanoseconds(&self) -> u64 {
        loop {
            let since = self.idle_since.load(Ordering::Acquire);
            if since == ENDING {
                core::hint::spin_loop();
                continue;
            }
            let ended = self.idle_nanoseconds.load(Ordering::Acquire);
            core::sync::atomic::fence(Ordering::Acquire);
            if self.idle_since.load(Ordering::Relaxed) == since {
                let waiting = if since == 0 {
                    0
                } else {
                    crate::time::monotonic_nanoseconds().saturating_sub(since)
                };
                return ended + waiting;
            }
        }
    }

    /// Begin a wait for work, at `now`, and return it.
    pub(crate) fn begin_idle(&self) -> u64 {
        let now = crate::time::monotonic_nanoseconds().max(1);
        self.idle_since.store(now, Ordering::Release);
        now
    }

    /// End the wait begun at `since`: its time counted, and the CPU no longer waiting; marked as ending first, so that a reader never takes the new count with the wait's start.
    pub(crate) fn end_idle(&self, since: u64) {
        let waited = crate::time::monotonic_nanoseconds().saturating_sub(since);
        self.idle_since.store(ENDING, Ordering::Relaxed);
        core::sync::atomic::fence(Ordering::Release);
        // Only this CPU writes either, so a load and a store do.
        self.idle_nanoseconds.store(
            self.idle_nanoseconds.load(Ordering::Relaxed) + waited,
            Ordering::Release,
        );
        self.idle_since.store(0, Ordering::Release);
    }
}

pub fn count() -> usize {
    all().len().max(1)
}

/// Make `cpu` the running CPU's data.
///
/// # Safety
/// Call once on each CPU, with that CPU's entry, after `arch::prepare` or `arch::prepare_application_processor` has made `arch::set_cpu_base` usable.
pub unsafe fn enter(cpu: &'static Cpu) {
    // SAFETY: The CPU table lives for the rest of the run.
    unsafe { arch::set_cpu_base(cpu as *const Cpu as u64) };
}

/// The running CPU's data.
#[inline]
pub fn current() -> &'static Cpu {
    // SAFETY: `enter` set the base to this CPU's entry, which lives for the rest of the run.
    unsafe { &*(arch::cpu_base() as *const Cpu) }
}

/// The running CPU's index.
#[inline]
pub fn current_index() -> usize {
    current().index
}
