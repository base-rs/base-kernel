// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A sampling profiler: each CPU's performance counter counts the cycles it runs, not halted, and interrupts it every `period` of them with a non-maskable interrupt, whose handler records the instruction it interrupted. Threads run with interrupts disabled, which a timer's interrupt would sample only in the idle loop, while a non-maskable one samples them wherever they are; and a CPU halted counts no cycles, so the samples are of the CPU used, the idle loop's polling included, and none of the time it waited halted.
//!
//! `start` programs the counter of the CPU it runs on at once, and every other CPU's as its idle loop next passes (`attend`); `stop` ends the sampling, each CPU's counter stopping at its next overflow or pass, and merges what each CPU recorded by address, for a host to name with the program's ELF (`bench/profile.py`). The counters are Intel's architectural performance monitoring's first general counter, counting unhalted core cycles, and AMD's first core counter (with `PerfCtrExtCore`), counting cycles not in halt; a CPU with neither, as a hypervisor may not offer them (GCE offers them on C4 machines and others, with `--performance-monitoring-unit`, and not on C3 ones), has no profiler.
//!
//! Once a CPU has sampled, a non-maskable interrupt it cannot tell for its counter's is counted and ignored, as one may arrive after its counter was stopped; before, it stops the machine as any other exception does.

use crate::arch::{cpuid, rdmsr, wrmsr};
use crate::cpu;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::{Mutex, Once};

/// The samples each CPU keeps, of a profile: at 1,000 a second, 131 s of them.
const CAPACITY: usize = 1 << 17;

/// The local APIC's performance counter entry, in x2APIC mode, delivering non-maskable interrupts, or masked.
const LVT_PERFORMANCE: u32 = 0x834;
const DELIVER_NMI: u64 = 0x400;
const MASKED: u64 = 1 << 16;

/// An event selector's bits: count in user and kernel mode, interrupt on overflow, enabled.
const USER: u64 = 1 << 16;
const KERNEL: u64 = 1 << 17;
const INTERRUPT: u64 = 1 << 20;
const ENABLE: u64 = 1 << 22;

/// A CPU's counter, as its vendor has it: the event selector, the counter, the event that counts cycles not halted, the counter's width, and, from Intel's version 2 and AMD's PerfMonV2 on, the global control and the register that clears an overflow's status.
#[derive(Clone, Copy, Debug)]
struct Counter {
    selector: u32,
    counter: u32,
    event: u64,
    width: u32,
    global: Option<(u32, u32)>,
}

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
                global: (version >= 2).then_some((0x38F, 0x390)),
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
                global: v2.then_some((0xC000_0301, 0xC000_0302)),
            })
        } else {
            Err("the CPU is neither Intel's nor AMD's")
        }
    }

    /// The value that overflows after `period` counts.
    fn reload(&self, period: u64) -> u64 {
        period.wrapping_neg() & ((1 << self.width) - 1)
    }

    /// Whether the counter, loaded with a reload value, whose top bit is set, has overflowed since.
    fn overflowed(&self) -> bool {
        rdmsr(self.counter) & (1 << (self.width - 1)) == 0
    }

    /// Count `period` cycles, then interrupt.
    fn arm(&self, period: u64) {
        // SAFETY: The registers `detect` found the CPU to have.
        unsafe {
            wrmsr(self.selector, 0);
            wrmsr(self.counter, self.reload(period));
            if let Some((control, clear)) = self.global {
                wrmsr(clear, 1);
                wrmsr(control, rdmsr(control) | 1);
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
            wrmsr(LVT_PERFORMANCE, DELIVER_NMI | MASKED);
        }
    }

    /// After an overflow's interrupt: clear its status, and count `period` more, delivering the next, as the entry is masked on delivery.
    fn rearm(&self, period: u64) {
        // SAFETY: As for `arm`.
        unsafe {
            wrmsr(self.counter, self.reload(period));
            if let Some((_, clear)) = self.global {
                wrmsr(clear, 1);
            }
            wrmsr(LVT_PERFORMANCE, DELIVER_NMI);
        }
    }
}

/// A CPU's samples, written by its own non-maskable interrupts alone: the addresses, and how many there are; those it had no room for; interrupts it could not tell for its counter's; whether its counter is armed, and for which of the profiler's generations; and whether it has ever sampled.
struct Buffer {
    samples: Box<[AtomicU64]>,
    count: AtomicUsize,
    dropped: AtomicU64,
    stray: AtomicU64,
    armed: AtomicBool,
    generation: AtomicU64,
    used: AtomicBool,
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
/// When the profile began, and its rate, to report.
static BEGAN: Mutex<(u64, u32)> = Mutex::new((0, 0));

fn profiler() -> Result<&'static Profiler, &'static str> {
    PROFILER
        .call_once(|| {
            let counter = Counter::detect()?;
            let buffers = (0..cpu::count())
                .map(|_| Buffer {
                    samples: (0..CAPACITY).map(|_| AtomicU64::new(0)).collect(),
                    count: AtomicUsize::new(0),
                    dropped: AtomicU64::new(0),
                    stray: AtomicU64::new(0),
                    armed: AtomicBool::new(false),
                    generation: AtomicU64::new(0),
                    used: AtomicBool::new(false),
                })
                .collect();
            Ok(Profiler { counter, buffers })
        })
        .as_ref()
        .map_err(|error| *error)
}

/// Begin a profile, sampling each CPU every `1/rate` s of the TSC's ticks of the cycles it runs, which, as its cores may be clocked faster than the TSC, it may take more than `rate` of a second: on this CPU at once, and on the others as their idle loops next pass. Fails if the CPU has no counter the profiler can use, or a profile is being taken.
pub fn start(rate: u32) -> Result<(), &'static str> {
    let profiler = profiler()?;
    if rate == 0 || rate > 100_000 {
        return Err("a profile's rate must be from 1 to 100,000 samples a second");
    }
    let mut began = BEGAN.lock();
    if ACTIVE.load(Ordering::Acquire) {
        return Err("a profile is being taken");
    }
    let now = crate::time::monotonic_nanoseconds();
    let cycles = crate::time::tsc_at(now + 1_000_000_000) - crate::time::tsc_at(now);
    PERIOD.store((cycles / u64::from(rate)).max(1_000), Ordering::Relaxed);
    for buffer in profiler.buffers.iter() {
        buffer.count.store(0, Ordering::Relaxed);
        buffer.dropped.store(0, Ordering::Relaxed);
        buffer.stray.store(0, Ordering::Relaxed);
    }
    *began = (now, rate);
    ACTIVE.store(true, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    drop(began);
    attend(cpu::current_index());
    Ok(())
}

/// What a profile found: its rate and length; each CPU's samples, those it had no room for, and its interrupts it could not tell for its counter's; and the samples by address, the instructions they interrupted.
pub struct Report {
    pub rate: u32,
    pub nanoseconds: u64,
    pub samples: Vec<u64>,
    pub dropped: Vec<u64>,
    pub stray: Vec<u64>,
    pub addresses: BTreeMap<u64, u64>,
}

/// End the profile being taken, and report it; each CPU's counter stops at its next overflow, or as its idle loop next passes. Fails if none is.
pub fn stop() -> Result<Report, &'static str> {
    let profiler = profiler()?;
    let began = BEGAN.lock();
    if !ACTIVE.load(Ordering::Acquire) {
        return Err("no profile is being taken");
    }
    ACTIVE.store(false, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    let (since, rate) = *began;
    drop(began);
    attend(cpu::current_index());
    let mut report = Report {
        rate,
        nanoseconds: crate::time::monotonic_nanoseconds() - since,
        samples: Vec::new(),
        dropped: Vec::new(),
        stray: Vec::new(),
        addresses: BTreeMap::new(),
    };
    for buffer in profiler.buffers.iter() {
        let count = buffer.count.load(Ordering::Acquire);
        for sample in &buffer.samples[..count] {
            *report
                .addresses
                .entry(sample.load(Ordering::Relaxed))
                .or_default() += 1;
        }
        report.samples.push(count as u64);
        report.dropped.push(buffer.dropped.load(Ordering::Relaxed));
        report.stray.push(buffer.stray.load(Ordering::Relaxed));
    }
    Ok(report)
}

/// From CPU `index`'s idle loop, or `start` and `stop` on it: arm or disarm its counter, if the profiler has started or stopped since it last looked.
#[inline]
pub(crate) fn attend(index: usize) {
    let Some(Ok(profiler)) = PROFILER.get() else {
        return;
    };
    let generation = GENERATION.load(Ordering::Acquire);
    let buffer = &profiler.buffers[index];
    if buffer.generation.load(Ordering::Relaxed) == generation {
        return;
    }
    buffer.generation.store(generation, Ordering::Relaxed);
    // Unarmed while it changes, so that an interrupt meanwhile is taken as stray, rather than as a sample.
    buffer.armed.store(false, Ordering::Relaxed);
    if ACTIVE.load(Ordering::Acquire) {
        buffer.used.store(true, Ordering::Relaxed);
        profiler.counter.arm(PERIOD.load(Ordering::Relaxed));
        buffer.armed.store(true, Ordering::Relaxed);
    } else {
        profiler.counter.disarm();
    }
}

/// The non-maskable interrupt's handler, from `nmi_entry`, on the CPU's own stack for them, with the interrupted instruction's address: record it, if the CPU's counter overflowed, and count the next period. Returns whether the interrupt was the profiler's to take: false, before this CPU has sampled, for any, which then stops the machine as other exceptions do.
#[unsafe(no_mangle)]
extern "C" fn profile_nmi(address: u64) -> bool {
    let Some(Ok(profiler)) = PROFILER.get() else {
        return false;
    };
    let buffer = &profiler.buffers[cpu::current_index()];
    if !buffer.used.load(Ordering::Relaxed) {
        return false;
    }
    let counter = &profiler.counter;
    if !buffer.armed.load(Ordering::Relaxed) || !counter.overflowed() {
        buffer.stray.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    if !ACTIVE.load(Ordering::Acquire) {
        buffer.armed.store(false, Ordering::Relaxed);
        counter.disarm();
        return true;
    }
    let count = buffer.count.load(Ordering::Relaxed);
    if count < CAPACITY {
        buffer.samples[count].store(address, Ordering::Relaxed);
        buffer.count.store(count + 1, Ordering::Release);
    } else {
        buffer.dropped.fetch_add(1, Ordering::Relaxed);
    }
    counter.rearm(PERIOD.load(Ordering::Relaxed));
    true
}
