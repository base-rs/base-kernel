// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The profiler's counter on x86_64: Intel's architectural performance monitoring's first general counter, counting unhalted core cycles, and AMD's first core counter (with `PerfCtrExtCore`), counting cycles not in halt, each interrupting by the local APIC's performance counter entry as a non-maskable interrupt; a CPU with neither, as a hypervisor may not offer them (GCE offers them on C4 machines and others, with `--performance-monitoring-unit`, and not on C3 ones), has no profiler.

use crate::arch::{cpuid, rdmsr, wrmsr};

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
pub struct Counter {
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

/// A non-maskable interrupt may be any of the machine's, not the counter's alone: one not a sample may be fatal.
pub const IDENTIFIED: bool = false;

/// The longest period: Intel's counter, written through its legacy register, takes 32 bits, sign-extended, so that a period must fit in 31.
pub const LONGEST_PERIOD: u64 = (1 << 31) - 1;

impl Counter {
    /// The CPU's, if it has one the profiler can use.
    pub fn detect() -> Result<Self, &'static str> {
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
    pub fn overflowed(&self) -> bool {
        match self.global {
            Some(global) => rdmsr(global.status) & 1 != 0,
            None => rdmsr(self.counter) & (1 << (self.width - 1)) == 0,
        }
    }

    /// Count `period` cycles, then interrupt.
    pub fn arm(&self, period: u64) {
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
    pub fn disarm(&self) {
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
    /// After an interrupt not taken as a sample: nothing, as a non-maskable interrupt is an edge's, which does not come again until the counter overflows again.
    pub fn acknowledge(&self) {}

    /// The cycles counted in a second: as many as the TSC's ticks, which a core clocked faster than the TSC exceeds.
    pub fn cycles_per_second(&self) -> u64 {
        let now = crate::time::monotonic_nanoseconds();
        crate::time::counter_at(now + 1_000_000_000) - crate::time::counter_at(now)
    }

    pub fn rearm(&self, period: u64) {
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
