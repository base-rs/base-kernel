// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Time: a counter of the architecture's (`arch::counter`), which rises steadily and at the same rate on every CPU, converted to nanoseconds since the machine started as the architecture's clock says at boot (`arch::clock`): on x86_64, kvmclock's conversion of the time-stamp counter (`arch::kvmclock`); on aarch64, the generic timer's virtual counter, at the frequency it says. Reading the clock is a counter read, a multiply and a shift.

use crate::arch;
use core::sync::atomic::{AtomicU64, Ordering};

/// How the architecture's counter converts to time: at `counter`, the monotonic clock read `nanoseconds`, and it advances `((ticks << shift) * multiplier) >> 32` nanoseconds in `ticks`, a negative shift shifting right; and the wall clock, in nanoseconds since the Unix epoch, read `wall` when the monotonic clock read 0.
pub struct Conversion {
    pub counter: u64,
    pub nanoseconds: u64,
    pub multiplier: u64,
    pub shift: i8,
    pub wall: u64,
}

/// The conversion from the counter to nanoseconds since boot, fixed after `init`.
static COUNTER_BASE: AtomicU64 = AtomicU64::new(0);
static NANOSECONDS_BASE: AtomicU64 = AtomicU64::new(0);
static MULTIPLIER: AtomicU64 = AtomicU64::new(0);
static SHIFT: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds since the Unix epoch at system time zero.
static WALL_BASE: AtomicU64 = AtomicU64::new(0);

/// Take the architecture's clock, and fix the conversion.
///
/// # Safety
/// Call once, on the boot CPU, before the clock is read.
pub unsafe fn init() -> Result<(), &'static str> {
    // SAFETY: Upheld by the caller.
    let conversion = unsafe { arch::clock() }?;
    COUNTER_BASE.store(conversion.counter, Ordering::Relaxed);
    NANOSECONDS_BASE.store(conversion.nanoseconds, Ordering::Relaxed);
    MULTIPLIER.store(conversion.multiplier, Ordering::Relaxed);
    SHIFT.store(conversion.shift as u8 as u64, Ordering::Relaxed);
    WALL_BASE.store(conversion.wall, Ordering::Relaxed);
    Ok(())
}

/// Nanoseconds since boot.
#[inline]
pub fn monotonic_nanoseconds() -> u64 {
    let delta = arch::counter().wrapping_sub(COUNTER_BASE.load(Ordering::Relaxed));
    let shift = SHIFT.load(Ordering::Relaxed) as u8 as i8;
    let delta = if shift >= 0 {
        delta << shift
    } else {
        delta >> -shift
    };
    let scaled = (u128::from(delta) * u128::from(MULTIPLIER.load(Ordering::Relaxed))) >> 32;
    NANOSECONDS_BASE.load(Ordering::Relaxed) + scaled as u64
}

/// Nanoseconds since the Unix epoch.
#[inline]
pub fn realtime_nanoseconds() -> u64 {
    WALL_BASE.load(Ordering::Relaxed) + monotonic_nanoseconds()
}

/// The counter's value when the monotonic clock reads `nanoseconds`, for a deadline timer that takes the counter's: x86_64's TSC-deadline timer, aarch64's virtual timer.
pub fn counter_at(nanoseconds: u64) -> u64 {
    let base = NANOSECONDS_BASE.load(Ordering::Relaxed);
    let multiplier = MULTIPLIER.load(Ordering::Relaxed).max(1);
    let delta = u128::from(nanoseconds.saturating_sub(base));
    // Invert `nanoseconds = ((ticks << shift) * multiplier) >> 32`, rounding up so the deadline is never early.
    let shifted = ((delta << 32) + u128::from(multiplier) - 1) / u128::from(multiplier);
    let shift = SHIFT.load(Ordering::Relaxed) as u8 as i8;
    let ticks = if shift >= 0 {
        shifted >> shift
    } else {
        shifted << -shift
    };
    COUNTER_BASE
        .load(Ordering::Relaxed)
        .saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX))
}

/// Busy-wait for `nanoseconds`, for start-up delays before threads run.
pub fn spin_for(nanoseconds: u64) {
    let deadline = monotonic_nanoseconds().saturating_add(nanoseconds);
    while monotonic_nanoseconds() < deadline {
        core::hint::spin_loop();
    }
}
