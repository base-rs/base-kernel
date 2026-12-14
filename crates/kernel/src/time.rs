// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Time from KVM's paravirtual clock (kvmclock).
//!
//! KVM publishes how to convert the time-stamp counter to nanoseconds since boot, and the wall-clock time at boot. When it marks the TSC stable across CPUs, the conversion taken at boot holds for the whole run, so reading the clock is a TSC read, a multiply and a shift.

use crate::arch::{self, cpuid, rdtsc};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

const MSR_KVM_WALL_CLOCK_NEW: u32 = 0x4B56_4D00;
const MSR_KVM_SYSTEM_TIME_NEW: u32 = 0x4B56_4D01;
const KVM_FEATURE_CLOCKSOURCE2: u32 = 1 << 3;
const PVCLOCK_TSC_STABLE: u8 = 1 << 0;

#[repr(C, align(32))]
struct TimeInfo {
    version: AtomicU32,
    pad0: u32,
    tsc_timestamp: u64,
    system_time: u64,
    tsc_to_system_mul: u32,
    tsc_shift: i8,
    flags: u8,
    pad: [u8; 2],
}

#[repr(C, align(4))]
struct WallClock {
    version: AtomicU32,
    seconds: u32,
    nanoseconds: u32,
}

static TIME_INFO: crate::BootCell<TimeInfo> = crate::BootCell::new(TimeInfo {
    version: AtomicU32::new(0),
    pad0: 0,
    tsc_timestamp: 0,
    system_time: 0,
    tsc_to_system_mul: 0,
    tsc_shift: 0,
    flags: 0,
    pad: [0; 2],
});

static WALL_CLOCK: crate::BootCell<WallClock> = crate::BootCell::new(WallClock {
    version: AtomicU32::new(0),
    seconds: 0,
    nanoseconds: 0,
});

/// The conversion from TSC to nanoseconds since boot, fixed after `init`.
static TSC_BASE: AtomicU64 = AtomicU64::new(0);
static NANOSECONDS_BASE: AtomicU64 = AtomicU64::new(0);
static MULTIPLIER: AtomicU64 = AtomicU64::new(0);
static SHIFT: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds since the Unix epoch at system time zero.
static WALL_BASE: AtomicU64 = AtomicU64::new(0);

fn has_kvmclock() -> bool {
    let signature = cpuid(0x4000_0000, 0);
    let vendor = [signature.ebx, signature.ecx, signature.edx];
    vendor == [0x4B4D_564B, 0x564B_4D56, 0x0000_004D] // "KVMKVMKVM\0\0\0"
        && cpuid(0x4000_0001, 0).eax & KVM_FEATURE_CLOCKSOURCE2 != 0
}

/// Read a pvclock structure consistently: KVM makes the version odd while it updates it.
fn read_versioned<T>(version: &AtomicU32, read: impl Fn() -> T) -> T {
    loop {
        let before = version.load(Ordering::Acquire);
        let value = read();
        fence(Ordering::Acquire);
        if before & 1 == 0 && version.load(Ordering::Relaxed) == before {
            return value;
        }
    }
}

/// Register the clock with KVM and fix the conversion.
///
/// # Safety
/// Call once, on the boot CPU, before the clock is read.
pub unsafe fn init() -> Result<(), &'static str> {
    if !has_kvmclock() {
        return Err("kvmclock is unavailable: base-kernel needs KVM");
    }
    // SAFETY: The structures are static, identity-mapped and suitably aligned.
    let (info, wall) = unsafe {
        arch::wrmsr(MSR_KVM_SYSTEM_TIME_NEW, TIME_INFO.get() as u64 | 1);
        arch::wrmsr(MSR_KVM_WALL_CLOCK_NEW, WALL_CLOCK.get() as u64);
        (&*TIME_INFO.get(), &*WALL_CLOCK.get())
    };
    let (tsc, system, multiplier, shift, flags) = read_versioned(&info.version, || {
        // SAFETY: KVM writes these fields; the version check makes the copy consistent.
        unsafe {
            (
                ptr_read(&info.tsc_timestamp),
                ptr_read(&info.system_time),
                ptr_read(&info.tsc_to_system_mul),
                ptr_read(&info.tsc_shift),
                ptr_read(&info.flags),
            )
        }
    });
    if flags & PVCLOCK_TSC_STABLE == 0 {
        crate::kprintln!("base-kernel: warning: kvmclock does not report a stable TSC");
    }
    let (seconds, nanoseconds) = read_versioned(&wall.version, || {
        // SAFETY: As above.
        unsafe { (ptr_read(&wall.seconds), ptr_read(&wall.nanoseconds)) }
    });
    TSC_BASE.store(tsc, Ordering::Relaxed);
    NANOSECONDS_BASE.store(system, Ordering::Relaxed);
    MULTIPLIER.store(u64::from(multiplier), Ordering::Relaxed);
    SHIFT.store(shift as u8 as u64, Ordering::Relaxed);
    WALL_BASE.store(
        u64::from(seconds) * 1_000_000_000 + u64::from(nanoseconds),
        Ordering::Relaxed,
    );
    Ok(())
}

/// # Safety
/// `value` must be valid for a volatile read.
unsafe fn ptr_read<T: Copy>(value: &T) -> T {
    // SAFETY: Upheld by the caller.
    unsafe { core::ptr::read_volatile(value) }
}

/// Nanoseconds since boot.
#[inline]
pub fn monotonic_nanoseconds() -> u64 {
    let delta = rdtsc().wrapping_sub(TSC_BASE.load(Ordering::Relaxed));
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

/// The TSC value at which the monotonic clock reads `nanoseconds`, for the TSC-deadline timer.
pub fn tsc_at(nanoseconds: u64) -> u64 {
    let base = NANOSECONDS_BASE.load(Ordering::Relaxed);
    let multiplier = MULTIPLIER.load(Ordering::Relaxed).max(1);
    let delta = u128::from(nanoseconds.saturating_sub(base));
    // Invert `nanoseconds = ((tsc << shift) * multiplier) >> 32`, rounding up so the deadline is never early.
    let shifted = ((delta << 32) + u128::from(multiplier) - 1) / u128::from(multiplier);
    let shift = SHIFT.load(Ordering::Relaxed) as u8 as i8;
    let ticks = if shift >= 0 {
        shifted >> shift
    } else {
        shifted << -shift
    };
    TSC_BASE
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
