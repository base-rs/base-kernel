// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! KVM's paravirtual clock (kvmclock), which time is taken from on x86_64.
//!
//! KVM publishes how to convert the time-stamp counter to nanoseconds since the machine was made, and the wall-clock time then. When it marks the TSC stable across CPUs, the conversion taken at boot holds for the whole run, so reading the clock is a TSC read, a multiply and a shift.

use super::{cpuid, wrmsr};
use crate::time::Conversion;
use core::sync::atomic::{AtomicU32, Ordering, fence};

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

/// Register the clock with KVM, and return its conversion of the TSC.
///
/// # Safety
/// Call once, on the boot CPU.
pub unsafe fn init() -> Result<Conversion, &'static str> {
    if !has_kvmclock() {
        return Err("kvmclock is unavailable: base-kernel needs KVM");
    }
    // SAFETY: The structures are static, identity-mapped and suitably aligned.
    let (info, wall) = unsafe {
        wrmsr(MSR_KVM_SYSTEM_TIME_NEW, TIME_INFO.get() as u64 | 1);
        wrmsr(MSR_KVM_WALL_CLOCK_NEW, WALL_CLOCK.get() as u64);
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
    Ok(Conversion {
        counter: tsc,
        nanoseconds: system,
        multiplier: u64::from(multiplier),
        shift,
        wall: u64::from(seconds) * 1_000_000_000 + u64::from(nanoseconds),
    })
}

/// # Safety
/// `value` must be valid for a volatile read.
unsafe fn ptr_read<T: Copy>(value: &T) -> T {
    // SAFETY: Upheld by the caller.
    unsafe { core::ptr::read_volatile(value) }
}
