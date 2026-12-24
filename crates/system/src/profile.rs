// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A sampling profiler: each CPU's performance counter counts the cycles it runs, not halted, and interrupts it every `period` of them with a non-maskable interrupt, whose handler records the instruction it interrupted. Threads run with interrupts disabled, which a timer's interrupt would sample only in the idle loop, while a non-maskable one samples them wherever they are; and a CPU halted counts no cycles, so the samples are of the CPU used, the idle loop's polling included, and none of the time it waited halted.
//!
//! Each sample is the interrupted instruction and, where the interrupted code keeps frame pointers (built with `-C force-frame-pointers=yes`, as `cloud/gcp_bench.sh --profile` builds it), the return addresses of its callers, up to `DEPTH` in all, read from the frames' chain within the interrupted thread's stack, whose memory from the stack pointer up is mapped; code without them, as the prebuilt standard library's, may end the chain early, or give a frame that is not one, but within the stack, so that no read faults. A CPU interrupted on another stack, its idle loop's or the boot thread's, gives the instruction alone.
//!
//! `start` programs the counter of the CPU it runs on at once, and every other CPU's as its idle loop next passes (`attend`), so that a CPU running one thread that never yields is not sampled until it does; `stop` ends the sampling, each CPU's counter stopping at its next overflow or pass, and merges what each CPU recorded by address, for a host to name with the program's ELF (`bench/profile.py`). The counters are Intel's architectural performance monitoring's first general counter, counting unhalted core cycles, and AMD's first core counter (with `PerfCtrExtCore`), counting cycles not in halt; a CPU with neither, as a hypervisor may not offer them (GCE offers them on C4 machines and others, with `--performance-monitoring-unit`, and not on C3 ones), has no profiler.
//!
//! A non-maskable interrupt is the counter's if the counter overflowed: as its overflow status says, where the CPU has one (Intel's from version 2, AMD's with PerfMonV2), and otherwise as its value, past its top bit, does. One that is not stops the machine as any other exception does, as a hypervisor's diagnostic interrupt should; but while a profile is taken, and for a second after, it is counted as stray, and ignored, since a counter's may come late, after the counter was cleared or stopped; the idle loop says when a CPU's stray count grows.

use crate::arch::{cpuid, rdmsr, wrmsr};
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

/// The local APIC's performance counter entry, in x2APIC mode, delivering non-maskable interrupts, or masked.
const LVT_PERFORMANCE: u32 = 0x834;
const DELIVER_NMI: u64 = 0x400;
const MASKED: u64 = 1 << 16;

/// An event selector's bits: count in user and kernel mode, interrupt on overflow, enabled.
const USER: u64 = 1 << 16;
const KERNEL: u64 = 1 << 17;
const INTERRUPT: u64 = 1 << 20;
const ENABLE: u64 = 1 << 22;

/// A CPU's counter, as its vendor has it: the event selector, the counter, the event that counts cycles not halted, the counter's width, and, from Intel's version 2 and AMD's PerfMonV2 on, the global control, the overflow status, and the register that clears it.
#[derive(Clone, Copy, Debug)]
struct Counter {
    selector: u32,
    counter: u32,
    event: u64,
    width: u32,
    global: Option<Global>,
}

#[derive(Clone, Copy, Debug)]
struct Global {
    control: u32,
    status: u32,
    clear: u32,
}

/// The longest period: Intel's counter, written through its legacy register, takes 32 bits, sign-extended, so that a period must fit in 31.
const LONGEST_PERIOD: u64 = (1 << 31) - 1;

/// How long after a profile stops a non-maskable interrupt not the counter's is taken as stray, rather than stopping the machine.
const GRACE_NANOSECONDS: u64 = 1_000_000_000;

impl Counter {
    /// The CPU's, if it has one the profiler can use.
    fn detect() -> Result<Self, &'static str> {
        let vendor = cpuid(0, 0);
        let intel = (vendor.ebx, vendor.edx, vendor.ecx) == (0x756E_6547, 0x4965_6E69, 0x6C65_746E);
        let amd = (vendor.ebx, vendor.edx, vendor.ecx) == (0x6874_7541, 0x6974_6E65, 0x444D_4163);
        if intel {
            if vendor.eax < 0x0A {
                return Err("the CPU has no architectural performance monitoring");
            }
            let leaf = cpuid(0x0A, 0);
            let version = leaf.eax & 0xFF;
            let counters = (leaf.eax >> 8) & 0xFF;
            let width = (leaf.eax >> 16) & 0xFF;
            let events = (leaf.eax >> 24) & 0xFF;
            // EBX's bit 0 says the unhalted core cycles event is not available.
            if version == 0 || counters == 0 || width < 32 || events == 0 || leaf.ebx & 1 != 0 {
                return Err(
                    "the CPU's performance monitoring does not count cycles, as a hypervisor may not offer it",
                );
            }
            Ok(Self {
                selector: 0x186,
                counter: 0xC1,
                event: 0x3C,
                width,
                global: (version >= 2).then_some(Global {
                    control: 0x38F,
                    status: 0x38E,
                    clear: 0x390,
                }),
            })
        } else if amd {
            let extended = cpuid(0x8000_0000, 0).eax;
            // PerfCtrExtCore, the six core counters, whose registers a hypervisor without a PMU refuses.
            if extended < 0x8000_0001 || cpuid(0x8000_0001, 0).ecx & (1 << 23) == 0 {
                return Err(
                    "the CPU has no core performance counters, as a hypervisor may not offer them",
                );
            }
            let v2 = extended >= 0x8000_0022 && cpuid(0x8000_0022, 0).eax & 1 != 0;
            Ok(Self {
                selector: 0xC001_0200,
                counter: 0xC001_0201,
                event: 0x76,
                width: 48,
                global: v2.then_some(Global {
                    control: 0xC000_0301,
                    status: 0xC000_0300,
                    clear: 0xC000_0302,
                }),
            })
        } else {
            Err("the CPU is neither Intel's nor AMD's")
        }
    }

    /// The value that overflows after `period` counts.
    fn reload(&self, period: u64) -> u64 {
        period.wrapping_neg() & ((1 << self.width) - 1)
    }

    /// Whether the counter has overflowed since it was loaded: as its overflow status says, or, without one, as its top bit, which a reload value sets, is clear.
    fn overflowed(&self) -> bool {
        match self.global {
            Some(global) => rdmsr(global.status) & 1 != 0,
            None => rdmsr(self.counter) & (1 << (self.width - 1)) == 0,
        }
    }

    /// Count `period` cycles, then interrupt.
    fn arm(&self, period: u64) {
        // SAFETY: The registers `detect` found the CPU to have.
        unsafe {
            wrmsr(self.selector, 0);
            wrmsr(self.counter, self.reload(period));
            if let Some(global) = self.global {
                wrmsr(global.clear, 1);
                wrmsr(global.control, rdmsr(global.control) | 1);
            }
            wrmsr(LVT_PERFORMANCE, DELIVER_NMI);
            wrmsr(
                self.selector,
                self.event | USER | KERNEL | INTERRUPT | ENABLE,
            );
        }
    }

    /// Stop counting, and interrupting.
    fn disarm(&self) {
        // SAFETY: As for `arm`.
        unsafe {
            wrmsr(self.selector, 0);
            if let Some(global) = self.global {
                wrmsr(global.clear, 1);
            }
            wrmsr(LVT_PERFORMANCE, DELIVER_NMI | MASKED);
        }
    }

    /// After an overflow's interrupt: clear its status, and count `period` more, delivering the next, as the entry is masked on delivery.
    fn rearm(&self, period: u64) {
        // SAFETY: As for `arm`.
        unsafe {
            wrmsr(self.counter, self.reload(period));
            if let Some(global) = self.global {
                wrmsr(global.clear, 1);
            }
            wrmsr(LVT_PERFORMANCE, DELIVER_NMI);
        }
    }
}

/// A CPU's samples, written by its own non-maskable interrupts alone: their words, each sample's depth and then its addresses, and how many words there are; those it had no room for; interrupts it could not tell for its counter's, and how many of them its idle loop has said; whether its counter is armed; the profiler's generation it last looked at; and the profile it last armed for, whose samples it holds.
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

/// Begin a profile, sampling each CPU every `1/rate` s of the TSC's ticks of the cycles it runs, which, as its cores may be clocked faster than the TSC, it may take more than `rate` of a second: on this CPU at once, and on the others as their idle loops next pass. Fails if the CPU has no counter the profiler can use, or a profile is being taken.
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
    let cycles = crate::time::counter_at(now + 1_000_000_000) - crate::time::counter_at(now);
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

/// What a profile found: its rate and length; each CPU's samples, those it had no room for, and its interrupts it could not tell for its counter's; and the samples by stack, the instruction each interrupted and its callers' return addresses, innermost first.
pub struct Report {
    pub rate: u32,
    pub nanoseconds: u64,
    pub samples: Vec<u64>,
    pub dropped: Vec<u64>,
    pub stray: Vec<u64>,
    pub stacks: BTreeMap<Vec<u64>, u64>,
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
    let mut report = Report {
        rate,
        nanoseconds: crate::time::monotonic_nanoseconds() - since,
        samples: Vec::new(),
        dropped: Vec::new(),
        stray: Vec::new(),
        stacks: BTreeMap::new(),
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
                .map(|word| word.load(Ordering::Relaxed))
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
            "base-kernel: profile: cpu {index} has taken {stray} non-maskable interrupts not its counter's"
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

/// The non-maskable interrupt's handler, from `nmi_entry`, on the CPU's own stack for them, with the interrupted instruction's address: record it, if the CPU's counter overflowed, and count the next period. Returns whether the interrupt was the profiler's to take: false for one not the counter's, but while a profile is taken or just after, which then stops the machine as other exceptions do. It takes no lock, allocates nothing, and indexes nothing unchecked.
#[unsafe(no_mangle)]
extern "C" fn profile_nmi(address: u64, frame: u64, stack: u64) -> bool {
    let Some(Ok(profiler)) = PROFILER.get() else {
        return false;
    };
    let Some(buffer) = profiler.buffers.get(cpu::current_index()) else {
        return false;
    };
    let counter = &profiler.counter;
    if !buffer.armed.load(Ordering::Relaxed) || !counter.overflowed() {
        let lenient = ACTIVE.load(Ordering::Acquire)
            || crate::time::monotonic_nanoseconds().saturating_sub(STOPPED.load(Ordering::Relaxed))
                < GRACE_NANOSECONDS;
        if lenient {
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
