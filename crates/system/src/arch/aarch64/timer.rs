// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The generic timer: its virtual counter (`CNTVCT_EL0`), at the frequency `CNTFRQ_EL0` says, is the clock, from about 0 when the machine was made, as KVM offsets it; and its virtual timer (`CNTV_CVAL_EL0`), which interrupts as its PPI (`INTERRUPT`, the device tree's) once the counter reaches a deadline, the idle loop's. The wall clock is a PL031's, where the device tree has one, read once at boot.

use crate::time::Conversion;
use core::arch::asm;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The virtual timer's interrupt: PPI 11, as QEMU, Firecracker and Cloud Hypervisor give it, and the SBSA recommends, unless the device tree says another.
pub static INTERRUPT: AtomicU32 = AtomicU32::new(27);

/// The PL031's registers, where the device tree has one; 0 otherwise.
pub static REAL_TIME_CLOCK: AtomicU64 = AtomicU64::new(0);

/// The control register: enabled; and, set, the interrupt masked.
const ENABLE: u64 = 1;

/// The counter's conversion to time, at the frequency `CNTFRQ_EL0` says, and the wall clock from the PL031, if there is one.
///
/// # Safety
/// Call once, on the boot CPU, after `memory::init`, which maps the PL031's registers as device memory.
pub unsafe fn init() -> Result<Conversion, &'static str> {
    let frequency: u64;
    // SAFETY: Reading the register has no side effects.
    unsafe {
        asm!("mrs {}, cntfrq_el0", out(reg) frequency, options(nomem, nostack, preserves_flags))
    };
    if frequency == 0 {
        return Err("the generic timer has no frequency (CNTFRQ_EL0 is 0)");
    }
    // Nanoseconds per tick, in 32.32 fixed point: `((ticks << 0) * multiplier) >> 32`.
    let multiplier = ((1_000_000_000u128 << 32) / u128::from(frequency)) as u64;
    let clock = REAL_TIME_CLOCK.load(Ordering::Relaxed);
    let wall = if clock == 0 {
        0
    } else {
        // SAFETY: The device tree names the PL031 there, which `memory::init` mapped; its data register (RTCDR), at 0, is seconds since the Unix epoch.
        let seconds = u64::from(unsafe { super::read32(clock as usize) });
        let since_boot = ((u128::from(super::counter()) * u128::from(multiplier)) >> 32) as u64;
        (seconds * 1_000_000_000).saturating_sub(since_boot)
    };
    Ok(Conversion {
        counter: 0,
        nanoseconds: 0,
        multiplier,
        shift: 0,
        wall,
    })
}

/// Interrupt at `deadline`, in monotonic nanoseconds, or not at all. On the running CPU, which alone sees its timer.
pub fn set_deadline(deadline: Option<u64>) {
    match deadline {
        // SAFETY: The virtual timer's registers are this CPU's.
        Some(deadline) => unsafe {
            asm!(
                "msr cntv_cval_el0, {value}",
                "msr cntv_ctl_el0, {control}",
                "isb",
                value = in(reg) crate::time::counter_at(deadline),
                control = in(reg) ENABLE,
                options(nomem, nostack, preserves_flags),
            )
        },
        // SAFETY: As above.
        None => unsafe {
            asm!(
                "msr cntv_ctl_el0, xzr",
                "isb",
                options(nomem, nostack, preserves_flags)
            )
        },
    }
}
