// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The profiler's counter on aarch64: each CPU's cycle counter (`PMCCNTR_EL0`, of Arm's architected performance monitors, PMUv3), counting its cycles at EL1 and EL0, not the hypervisor's at EL2 (`PMCCFILTR_EL0`), though, on a machine of its own, the firmware's at EL3 unless it forbids it (`MDCR_EL3.SCCD`), and, while in `WFI`, as the implementation does (Neoverse cores count none, QEMU's emulation counts on), its overflow at 64 bits (`PMCR_EL0.LC`) interrupting as the firmware's PPI (`gic::PERFORMANCE_MONITOR`), whose priority is above the mask threads run behind, built with the profiler. A CPU without the monitors, as a hypervisor may not offer them (GCE offers them on C4A machines, with `--performance-monitoring-unit`), or whose firmware names no interrupt for them, has no profiler.
//!
//! The counter counts the core's cycles, not the generic timer's, whose frequency is the machine's and may be a small part of the core's, so that it is timed against the timer, once, to give a profile its rate.

use crate::arch::gic;
use core::arch::asm;
use core::sync::atomic::Ordering;

/// The longest period: any the counter, of 64 bits, holds.
pub const LONGEST_PERIOD: u64 = 1 << 62;

/// The cycle counter's bit in the counters' enable, interrupt enable and overflow registers.
const CYCLES: u64 = 1 << 31;

/// `PMCR_EL0`: the counters enabled, the event counters and the cycle counter reset, and the cycle counter overflowing at 64 bits; and with each, the cycle counter counting every cycle, not every 64th (`D`), even where counting is prohibited (`DP`), as the firmware may have left them.
const CONTROL_ENABLE: u64 = 1;
const CONTROL_RESET_EVENTS: u64 = 1 << 1;
const CONTROL_RESET_CYCLES: u64 = 1 << 2;
const CONTROL_LONG_CYCLES: u64 = 1 << 6;

/// Every counter's bit, the cycle counter's and the event counters', in the counters' enable, interrupt enable and overflow registers; and the instruction counter's, where the CPU has one (`FEAT_PMUv3_ICNTR`, `ID_AA64DFR1_EL1.PMICNTR`), whose bit is otherwise reserved.
const ALL: u64 = 0xFFFF_FFFF;
const INSTRUCTIONS: u64 = 1 << 32;

/// Every counter the CPU has, by its bit (`ALL`).
fn counters() -> u64 {
    let features: u64;
    // SAFETY: An ID register, always readable at EL1, and zero where reserved.
    unsafe {
        asm!("mrs {}, id_aa64dfr1_el1", out(reg) features, options(nomem, nostack, preserves_flags))
    };
    if (features >> 36) & 0xF != 0 {
        ALL | INSTRUCTIONS
    } else {
        ALL
    }
}

/// The cycles a second a calibration may find: below or above, the counter was disturbed while it was timed, or does not count the core's cycles.
const PLAUSIBLE_CYCLES_PER_SECOND: core::ops::RangeInclusive<u64> = 10_000_000..=20_000_000_000;

/// The interrupt is the monitors' own, by its ID, which the GIC gives it alone: one not a sample is quieted, never fatal.
pub const IDENTIFIED: bool = true;

/// Whether the CPU has Arm's architected performance monitors, as a hypervisor may not offer them.
pub fn has_monitors() -> Result<(), &'static str> {
    let features: u64;
    // SAFETY: An ID register, always readable at EL1.
    unsafe {
        asm!("mrs {}, id_aa64dfr0_el1", out(reg) features, options(nomem, nostack, preserves_flags))
    };
    match (features >> 8) & 0xF {
        0 => Err("the CPU has no performance monitors, as a hypervisor may not offer them"),
        0xF => Err("the CPU's performance monitors are not Arm's architected ones"),
        _ => Ok(()),
    }
}

/// Before the CPU takes the monitors' interrupt (`gic::init_cpu`), or after one with no profiler to take it: every counter stopped, none interrupting, and no overflow, as the firmware, whose state the architecture leaves unknown at reset, may have left them, which would otherwise interrupt as soon as the CPU took the interrupt, as a level's, again and again; as Linux's `armv8pmu_reset`. For a CPU with the monitors (`has_monitors`).
pub fn reset() {
    // SAFETY: The monitors' registers, which the CPU has.
    unsafe {
        asm!(
            "msr pmcntenclr_el0, {all}",
            "msr pmintenclr_el1, {all}",
            "msr pmovsclr_el0, {all}",
            "msr pmcr_el0, {control}",
            "isb",
            all = in(reg) counters(),
            control = in(reg) CONTROL_RESET_EVENTS | CONTROL_RESET_CYCLES | CONTROL_LONG_CYCLES,
            options(nostack)
        )
    };
}

/// After the monitors' interrupt with no profiler to take it, which `reset` should have made impossible: every counter's interrupt disabled and overflow cleared, so that it does not come again, and every counter but the cycle counter stopped, which, and the monitors' control, are left as they were, for a calibration (`Counter::detect`) that may be timing it meanwhile.
pub fn quiet() {
    let all = counters();
    // SAFETY: The monitors' registers, which the CPU has (`gic::PERFORMANCE_MONITOR` is set for one alone).
    unsafe {
        asm!(
            "msr pmcntenclr_el0, {others}",
            "msr pmintenclr_el1, {all}",
            "msr pmovsclr_el0, {all}",
            "isb",
            others = in(reg) all & !CYCLES,
            all = in(reg) all,
            options(nostack)
        )
    };
}

/// How long the counter is timed for.
const CALIBRATION_NANOSECONDS: u64 = 2_000_000;

#[derive(Clone, Copy, Debug)]
pub struct Counter {
    cycles_per_second: u64,
}

impl Counter {
    /// The CPU's, if it has the monitors and an interrupt for them, timed against the generic timer on this CPU.
    pub fn detect() -> Result<Self, &'static str> {
        has_monitors()?;
        if gic::PERFORMANCE_MONITOR.load(Ordering::Relaxed) == gic::NO_INTERRUPT {
            return Err(
                "the firmware names no interrupt for the performance monitors, or the GIC cannot give it a priority above the others'",
            );
        }
        let counter = Self {
            cycles_per_second: 0,
        };
        counter.count();
        let (began, first) = (crate::time::monotonic_nanoseconds(), cycles());
        while crate::time::monotonic_nanoseconds() - began < CALIBRATION_NANOSECONDS {
            core::hint::spin_loop();
        }
        let (ended, last) = (crate::time::monotonic_nanoseconds(), cycles());
        counter.disarm();
        if last <= first {
            return Err("the CPU's cycle counter does not count");
        }
        let cycles_per_second =
            u128::from(last - first) * 1_000_000_000 / u128::from(ended - began);
        match u64::try_from(cycles_per_second) {
            Ok(cycles_per_second) if PLAUSIBLE_CYCLES_PER_SECOND.contains(&cycles_per_second) => {
                Ok(Self { cycles_per_second })
            }
            _ => Err(
                "the CPU's cycle counter, timed against the generic timer, counted a rate no core runs at",
            ),
        }
    }

    /// The cycles counted in a second, as timed.
    pub fn cycles_per_second(&self) -> u64 {
        self.cycles_per_second
    }

    /// Whether the counter has overflowed since it was loaded.
    pub fn overflowed(&self) -> bool {
        let status: u64;
        // SAFETY: The monitors' overflow status, which `detect` found the CPU to have.
        unsafe {
            asm!("mrs {}, pmovsset_el0", out(reg) status, options(nomem, nostack, preserves_flags))
        };
        status & CYCLES != 0
    }

    /// The counter cleared of what it was doing, and counting this CPU's cycles at EL1 and EL0, without interrupting.
    fn count(&self) {
        // SAFETY: The monitors' registers, which `detect` found the CPU to have; the cycle counter alone of its counters is changed.
        unsafe {
            asm!(
                "msr pmcntenclr_el0, {cycles}",
                "msr pmintenclr_el1, {cycles}",
                "msr pmovsclr_el0, {cycles}",
                "msr pmccfiltr_el0, xzr",
                "msr pmcr_el0, {control}",
                "msr pmcntenset_el0, {cycles}",
                "isb",
                cycles = in(reg) CYCLES,
                control = in(reg) CONTROL_ENABLE | CONTROL_LONG_CYCLES,
                options(nostack)
            )
        };
    }

    /// Count `period` cycles, then interrupt.
    pub fn arm(&self, period: u64) {
        self.count();
        // SAFETY: As for `count`.
        unsafe {
            asm!(
                "msr pmcntenclr_el0, {cycles}",
                "msr pmccntr_el0, {reload}",
                "msr pmovsclr_el0, {cycles}",
                "msr pmintenset_el1, {cycles}",
                "msr pmcntenset_el0, {cycles}",
                "isb",
                cycles = in(reg) CYCLES,
                reload = in(reg) period.wrapping_neg(),
                options(nostack)
            )
        };
    }

    /// Stop counting, and interrupting, the overflow cleared, so that the interrupt, a level's, falls.
    pub fn disarm(&self) {
        // SAFETY: As for `count`.
        unsafe {
            asm!(
                "msr pmcntenclr_el0, {cycles}",
                "msr pmintenclr_el1, {cycles}",
                "msr pmovsclr_el0, {cycles}",
                "isb",
                cycles = in(reg) CYCLES,
                options(nostack)
            )
        };
    }

    /// After an interrupt not taken as a sample, as when the counter overflowed while it was being armed: every counter's overflow cleared, so that the interrupt, a level's, does not come again at once, the counter left counting.
    pub fn acknowledge(&self) {
        // SAFETY: As for `count`; the event counters, which `reset` stopped, are not the profiler's.
        unsafe { asm!("msr pmovsclr_el0, {}", "isb", in(reg) counters(), options(nostack)) };
    }

    /// After an overflow's interrupt: count `period` more, the overflow cleared.
    pub fn rearm(&self, period: u64) {
        // SAFETY: As for `count`.
        unsafe {
            asm!(
                "msr pmccntr_el0, {reload}",
                "msr pmovsclr_el0, {cycles}",
                "isb",
                cycles = in(reg) CYCLES,
                reload = in(reg) period.wrapping_neg(),
                options(nostack)
            )
        };
    }
}

/// The cycle counter's value.
fn cycles() -> u64 {
    let value: u64;
    // SAFETY: The cycle counter, which `detect` found the CPU to have.
    unsafe {
        asm!("mrs {}, pmccntr_el0", out(reg) value, options(nomem, nostack, preserves_flags))
    };
    value
}
