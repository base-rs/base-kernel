// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! A sampling profiler: each CPU's performance counter counts the cycles it runs, not halted, and interrupts it every `period` of them with an interrupt that threads take too, whose handler records the instruction it interrupted. Threads run with interrupts disabled, which a timer's interrupt would sample only in the idle loop, while the counter's samples them wherever they are: on x86_64, a non-maskable interrupt (`x86_64`); on aarch64, which has none, an interrupt whose priority is above the mask threads run behind, built with the profiler, IRQs unmasked (`aarch64`, `arch::gic`). A CPU halted counts no cycles, as x86_64's and Neoverse cores do (QEMU's emulated aarch64 counts on, the samples just after its `WFI` then the time it waited), so the samples are of the CPU used, the idle loop's polling included, and none of the time it waited halted.
//!
//! Each sample is the interrupted instruction and, where the interrupted code keeps frame pointers (built with `-C force-frame-pointers=yes`, as `cloud/gcp_bench.sh --profile` builds it), the return addresses of its callers, up to `DEPTH` in all, read from the frames' chain within the interrupted thread's stack, whose memory from the stack pointer up is mapped; code without them, as the prebuilt standard library's, may end the chain early, or give a frame that is not one, but within the stack, so that no read faults. A CPU interrupted on another stack, its idle loop's or the boot thread's, gives the instruction alone.
//!
//! `start` programs the counter of the CPU it runs on at once, and every other CPU's as its idle loop next passes (`attend`), so that a CPU running one thread that never yields is not sampled until it does; `stop` ends the sampling, each CPU's counter stopping at its next overflow or pass, and merges what each CPU recorded by address, for a host to name with the program's ELF (`bench/profile.py`). A CPU without a counter the profiler can use, as a hypervisor may not offer one, has no profiler.
//!
//! The interrupt is the counter's sample if the counter overflowed, as it says, and is armed. One whose counter overflowed while being armed or disarmed, as a CPU's idle loop or `stop` does while it may take the interrupt, is the counter's but no sample, and ignored. One whose counter did not overflow is counted as stray, and ignored, on aarch64 always, as its ID says it is the monitors' (`aarch64::IDENTIFIED`), and on x86_64 while a profile is taken, and for a second after, since a counter's may come late, after the counter was cleared or stopped; otherwise it stops the machine as any other exception does, as a hypervisor's diagnostic non-maskable interrupt should. The idle loop says when a CPU's stray count grows.

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "aarch64")]
use aarch64::quiet as quiet_monitors;
#[cfg(target_arch = "aarch64")]
use aarch64::{Counter, IDENTIFIED, LONGEST_PERIOD};
#[cfg(target_arch = "aarch64")]
pub(crate) use aarch64::{has_monitors, reset as reset_monitors};
#[cfg(target_arch = "x86_64")]
use x86_64::{Counter, IDENTIFIED, LONGEST_PERIOD};

use crate::cpu;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::{Mutex, Once};

/// The words each CPU keeps of a profile's samples, each a sample's depth and then its addresses: at 1,000 a second, 13 words each, 40 s of them.
const CAPACITY: usize = 1 << 19;

/// The most addresses a sample has: the instruction, and its callers'.
const DEPTH: usize = 24;

/// How long after a profile stops an interrupt not the counter's sample is taken as stray, rather than stopping the machine.
const GRACE_NANOSECONDS: u64 = 1_000_000_000;

/// A CPU's samples, written by its own counter's interrupts alone: their words, each sample's depth and then its addresses, and how many words there are; those it had no room for; interrupts it could not tell for its counter's, and how many of them its idle loop has said; whether its counter is armed; the profiler's generation it last looked at; and the profile it last armed for, whose samples it holds.
struct Buffer {
    samples: Box<[AtomicU64]>,
    count: AtomicUsize,
    dropped: AtomicU64,
    stray: AtomicU64,
    said: AtomicU64,
    armed: AtomicBool,
    generation: AtomicU64,
    profile: AtomicU64,
}

impl Buffer {
    /// A CPU's, its samples' words allocated fallibly, as a machine of many CPUs may not have room for every CPU's.
    fn new() -> Result<Self, &'static str> {
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(CAPACITY)
            .map_err(|_| "out of memory for the profile's samples")?;
        samples.extend((0..CAPACITY).map(|_| AtomicU64::new(0)));
        Ok(Self {
            samples: samples.into_boxed_slice(),
            count: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            stray: AtomicU64::new(0),
            said: AtomicU64::new(0),
            armed: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            profile: AtomicU64::new(0),
        })
    }
}

struct Profiler {
    counter: Counter,
    buffers: Box<[Buffer]>,
}

static PROFILER: Once<Result<Profiler, &'static str>> = Once::new();
/// Whether a profile is being taken, its counters' period, in cycles, and its generation, which each start and stop changes, for each CPU to see.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static PERIOD: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// When the profile began, its rate, and its generation, to report.
static BEGAN: Mutex<(u64, u32, u64)> = Mutex::new((0, 0, 0));
/// When the last profile stopped, after which, for `GRACE_NANOSECONDS`, a stray interrupt is still ignored.
static STOPPED: AtomicU64 = AtomicU64::new(0);

fn profiler() -> Result<&'static Profiler, &'static str> {
    PROFILER
        .call_once(|| {
            let counter = Counter::detect()?;
            let buffers = (0..cpu::count())
                .map(|_| Buffer::new())
                .collect::<Result<_, _>>()?;
            Ok(Profiler { counter, buffers })
        })
        .as_ref()
        .map_err(|error| *error)
}

/// Begin a profile, sampling each CPU every `1/rate` s of the cycles it runs, as its counter counts a second's (`Counter::cycles_per_second`), which, on x86_64, the TSC's ticks, a core clocked faster may exceed, taking more than `rate` a second: on this CPU at once, and on the others as their idle loops next pass. Fails if the CPU has no counter the profiler can use, or a profile is being taken.
pub fn start(rate: u32) -> Result<(), &'static str> {
    // Each CPU begins its own samples afresh as it arms (`attend`).
    profiler()?;
    if rate == 0 || rate > 100_000 {
        return Err("a profile's rate must be from 1 to 100,000 samples a second");
    }
    let mut began = BEGAN.lock();
    if ACTIVE.load(Ordering::Acquire) {
        return Err("a profile is being taken");
    }
    let now = crate::time::monotonic_nanoseconds();
    let cycles = profiler()?.counter.cycles_per_second();
    PERIOD.store(
        (cycles / u64::from(rate)).clamp(1_000, LONGEST_PERIOD),
        Ordering::Relaxed,
    );
    ACTIVE.store(true, Ordering::Release);
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    *began = (now, rate, generation);
    drop(began);
    attend(cpu::current_index());
    Ok(())
}

/// What a profile found: its rate and length; each CPU's samples, those it had no room for, and its interrupts it could not tell for its counter's; and the samples by stack, the instruction each interrupted and its callers' return addresses, innermost first, each as the program's ELF has it.
pub struct Report {
    pub rate: u32,
    pub nanoseconds: u64,
    pub samples: Vec<u64>,
    pub dropped: Vec<u64>,
    pub stray: Vec<u64>,
    pub stacks: BTreeMap<Vec<u64>, u64>,
    /// With `heap-statistics`, what the heap's caches have done since boot, as a table whose every line begins `heap:` (`memory::cache::statistics`).
    pub heap: Option<alloc::string::String>,
}

/// End the profile being taken, and report it; each CPU's counter stops at its next overflow, or as its idle loop next passes. Fails if none is.
pub fn stop() -> Result<Report, &'static str> {
    let profiler = profiler()?;
    let began = BEGAN.lock();
    if !ACTIVE.load(Ordering::Acquire) {
        return Err("no profile is being taken");
    }
    STOPPED.store(crate::time::monotonic_nanoseconds(), Ordering::Relaxed);
    ACTIVE.store(false, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    let (since, rate, generation) = *began;
    drop(began);
    attend(cpu::current_index());
    // The addresses as the program's ELF has them: on aarch64, whose image is linked at 0 (`arch/aarch64/link.ld`) and runs where it was placed, less where it runs; on x86_64, linked where it runs, as they are.
    let displacement = if cfg!(target_arch = "aarch64") {
        crate::memory::image().0
    } else {
        0
    };
    let mut report = Report {
        rate,
        nanoseconds: crate::time::monotonic_nanoseconds() - since,
        samples: Vec::new(),
        dropped: Vec::new(),
        stray: Vec::new(),
        stacks: BTreeMap::new(),
        #[cfg(feature = "heap-statistics")]
        heap: Some(crate::memory::cache::statistics::text()),
        #[cfg(not(feature = "heap-statistics"))]
        heap: None,
    };
    for buffer in profiler.buffers.iter() {
        // A CPU that did not arm for this profile holds none of its samples.
        if buffer.profile.load(Ordering::Acquire) != generation {
            report.samples.push(0);
            report.dropped.push(0);
            report.stray.push(0);
            continue;
        }
        let count = buffer.count.load(Ordering::Acquire).min(CAPACITY);
        let words = &buffer.samples[..count];
        let (mut at, mut samples) = (0, 0);
        while let Some(depth) = words
            .get(at)
            .map(|word| word.load(Ordering::Relaxed) as usize)
        {
            let Some(stack) = words.get(at + 1..at + 1 + depth) else {
                break;
            };
            let stack = stack
                .iter()
                .map(|word| word.load(Ordering::Relaxed).wrapping_sub(displacement))
                .collect();
            *report.stacks.entry(stack).or_default() += 1;
            samples += 1;
            at += 1 + depth;
        }
        report.samples.push(samples);
        report.dropped.push(buffer.dropped.load(Ordering::Relaxed));
        report.stray.push(buffer.stray.load(Ordering::Relaxed));
    }
    Ok(report)
}

/// From CPU `index`'s idle loop, or `start` and `stop` on it: arm or disarm its counter, if the profiler has started or stopped since it last looked, its samples begun afresh as it arms; and say when its stray interrupts have grown.
#[inline]
pub(crate) fn attend(index: usize) {
    let Some(Ok(profiler)) = PROFILER.get() else {
        return;
    };
    let Some(buffer) = profiler.buffers.get(index) else {
        return;
    };
    let stray = buffer.stray.load(Ordering::Relaxed);
    if stray != buffer.said.load(Ordering::Relaxed) {
        buffer.said.store(stray, Ordering::Relaxed);
        crate::kprintln!(
            "base-kernel: profile: cpu {index} has taken {stray} interrupts not its counter's samples"
        );
    }
    let generation = GENERATION.load(Ordering::Acquire);
    if buffer.generation.load(Ordering::Relaxed) == generation {
        return;
    }
    buffer.generation.store(generation, Ordering::Relaxed);
    // Unarmed while it changes, so that an interrupt meanwhile records nothing.
    buffer.armed.store(false, Ordering::Relaxed);
    if ACTIVE.load(Ordering::Acquire) {
        profiler.counter.disarm();
        // This CPU's own, which its interrupts alone write, the counter stopped.
        buffer.count.store(0, Ordering::Relaxed);
        buffer.dropped.store(0, Ordering::Relaxed);
        buffer.stray.store(0, Ordering::Relaxed);
        buffer.said.store(0, Ordering::Relaxed);
        buffer.profile.store(generation, Ordering::Release);
        profiler.counter.arm(PERIOD.load(Ordering::Relaxed));
        buffer.armed.store(true, Ordering::Relaxed);
    } else {
        profiler.counter.disarm();
    }
}

/// The counter's interrupt's handler, from x86_64's `nmi_entry`, on the CPU's own stack for non-maskable interrupts, or aarch64's `interrupt_entry`, on its exception stack, with the interrupted instruction's address, frame pointer and stack pointer: record it, if the CPU's counter overflowed, and count the next period. Returns whether the interrupt was the profiler's to take: false for one that may not be the counter's (on x86_64, but while a profile is taken or just after), which then stops the machine as other exceptions do. It takes no lock, allocates nothing, and indexes nothing unchecked.
#[unsafe(no_mangle)]
extern "C" fn profile_interrupt(address: u64, frame: u64, stack: u64) -> bool {
    let Some(Ok(profiler)) = PROFILER.get() else {
        // On aarch64, the monitors', before any profiler, or on a CPU without one: quieted, the cycle counter left counting for a calibration meanwhile.
        #[cfg(target_arch = "aarch64")]
        quiet_monitors();
        return IDENTIFIED;
    };
    let Some(buffer) = profiler.buffers.get(cpu::current_index()) else {
        #[cfg(target_arch = "aarch64")]
        quiet_monitors();
        return IDENTIFIED;
    };
    let counter = &profiler.counter;
    let overflowed = counter.overflowed();
    if !buffer.armed.load(Ordering::Relaxed) || !overflowed {
        counter.acknowledge();
        let lenient = IDENTIFIED
            || ACTIVE.load(Ordering::Acquire)
            || crate::time::monotonic_nanoseconds().saturating_sub(STOPPED.load(Ordering::Relaxed))
                < GRACE_NANOSECONDS;
        // The counter's, overflowed while it was being armed or disarmed, is no sample, but not stray either.
        if lenient && !overflowed {
            buffer.stray.fetch_add(1, Ordering::Relaxed);
        }
        return lenient;
    }
    if !ACTIVE.load(Ordering::Acquire) {
        buffer.armed.store(false, Ordering::Relaxed);
        counter.disarm();
        return true;
    }
    let mut addresses = [0; DEPTH];
    addresses[0] = address;
    let depth = 1 + callers(frame, stack, &mut addresses[1..]);
    let count = buffer.count.load(Ordering::Relaxed);
    if let Some(words) = buffer.samples.get(count..count + 1 + depth) {
        words[0].store(depth as u64, Ordering::Relaxed);
        for (word, &address) in words[1..].iter().zip(&addresses[..depth]) {
            word.store(address, Ordering::Relaxed);
        }
        buffer.count.store(count + 1 + depth, Ordering::Release);
    } else {
        buffer.dropped.fetch_add(1, Ordering::Relaxed);
    }
    counter.rearm(PERIOD.load(Ordering::Relaxed));
    true
}

/// Into `callers`, the return addresses of the frames' chain from `frame`, the interrupted frame pointer, within the thread stack holding `stack`, the interrupted stack pointer: each frame above the last, and within the stack's mapped memory, so that every read is of it, and the walk ends. Returns how many. A function interrupted between pushing its caller's frame pointer and setting its own gives its caller's caller, not its caller, as frame pointers' walks do.
fn callers(mut frame: u64, stack: u64, callers: &mut [u64]) -> usize {
    let Some((bottom, top)) = crate::thread::stack::bounds(stack) else {
        return 0;
    };
    // From the stack pointer, or the stack's mapped bottom, if a thread overflowing it has its stack pointer below.
    let (mut lowest, mut found) = (stack.max(bottom), 0);
    while found < callers.len()
        && frame >= lowest
        && frame.is_multiple_of(8)
        && frame.checked_add(16).is_some_and(|end| end <= top)
    {
        // SAFETY: Two words within the interrupted thread's stack, between its stack pointer and its top, which are mapped.
        let (next, returned) = unsafe {
            (
                core::ptr::read_volatile(frame as *const u64),
                core::ptr::read_volatile((frame + 8) as *const u64),
            )
        };
        if returned == 0 {
            break;
        }
        callers[found] = returned;
        found += 1;
        lowest = frame + 16;
        frame = next;
    }
    found
}
