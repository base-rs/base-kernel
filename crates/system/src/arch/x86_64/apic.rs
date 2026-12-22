// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The local x2APIC: inter-processor interrupts and its timer.
//!
//! The timer runs in TSC-deadline mode where the CPU offers it, armed with the TSC value at which to fire. Where it does not, as on GCP's E2 machines, whose hypervisor hides it, the timer runs one-shot, armed with a count of its own ticks, whose rate the boot CPU measures against the clock (`time`) once, over `CALIBRATION`.
//!
//! Interrupts only wake idle CPUs (see `wait_for_interrupt`), so the vectors below carry no work: their handlers acknowledge the interrupt and return to the idle loop, which then looks for work.

use super::{cpuid, rdmsr, wrmsr};
use crate::time;
use core::sync::atomic::{AtomicU64, Ordering};

pub const TIMER_VECTOR: u8 = 0x40;
pub const WAKE_VECTOR: u8 = 0x41;
pub const SPURIOUS_VECTOR: u8 = 0xFF;

const IA32_APIC_BASE: u32 = 0x1B;
const IA32_TSC_DEADLINE: u32 = 0x6E0;
const X2APIC_ID: u32 = 0x802;
const X2APIC_SPURIOUS: u32 = 0x80F;
const X2APIC_ICR: u32 = 0x830;
const X2APIC_LVT_TIMER: u32 = 0x832;
const X2APIC_TIMER_INITIAL: u32 = 0x838;
const X2APIC_TIMER_CURRENT: u32 = 0x839;
const X2APIC_TIMER_DIVIDE: u32 = 0x83E;
/// The timer's modes, and its mask, in its local vector table entry; and its divider's setting for dividing by one.
const TIMER_ONE_SHOT: u64 = 0b00 << 17;
const TIMER_TSC_DEADLINE: u64 = 0b10 << 17;
const TIMER_MASKED: u64 = 1 << 16;
const DIVIDE_BY_ONE: u64 = 0b1011;
/// How long the one-shot timer's rate is measured over, in nanoseconds.
const CALIBRATION: u64 = 10_000_000;

/// The one-shot timer's ticks per nanosecond, a 32.32 fixed-point number, once the boot CPU has measured it; zero with the TSC-deadline timer.
static TICKS_PER_NANOSECOND: AtomicU64 = AtomicU64::new(0);

/// Enable this CPU's x2APIC with its timer: in TSC-deadline mode, if the CPU offers it and the image has it (`timer-tsc-deadline`), or else one-shot (`timer-apic-oneshot`), its rate measured on the first CPU to start, the boot CPU, once the clock runs.
pub fn init() -> Result<(), &'static str> {
    let features = cpuid(1, 0).ecx;
    if features & (1 << 21) == 0 {
        return Err("the CPU lacks an x2APIC");
    }
    let offered = features & (1 << 24) != 0;
    let deadline = offered && cfg!(feature = "timer-tsc-deadline");
    if !deadline && !cfg!(feature = "timer-apic-oneshot") {
        return Err(
            "the CPU lacks the TSC-deadline timer, and this image was built without `timer-apic-oneshot`",
        );
    }
    // SAFETY: Enabling the x2APIC and programming its timer and spurious vector affect only interrupt delivery, which the idle loop expects.
    unsafe {
        wrmsr(
            IA32_APIC_BASE,
            rdmsr(IA32_APIC_BASE) | (1 << 11) | (1 << 10),
        );
        wrmsr(X2APIC_SPURIOUS, (1 << 8) | u64::from(SPURIOUS_VECTOR));
        if deadline {
            wrmsr(
                X2APIC_LVT_TIMER,
                u64::from(TIMER_VECTOR) | TIMER_TSC_DEADLINE,
            );
        } else {
            wrmsr(X2APIC_TIMER_DIVIDE, DIVIDE_BY_ONE);
            if TICKS_PER_NANOSECOND.load(Ordering::Relaxed) == 0 {
                calibrate();
            }
            wrmsr(X2APIC_LVT_TIMER, u64::from(TIMER_VECTOR) | TIMER_ONE_SHOT);
        }
    }
    Ok(())
}

/// The longest a reading of the timer's count, between two of the clock, may take: a pause by the host within one would skew it.
const SAMPLE_WINDOW: u64 = 50_000;

/// The timer's count, with the clock's time halfway through reading it, taken where reading took less than `SAMPLE_WINDOW`, or the last of a hundred tries.
fn sample() -> (u64, u64) {
    let mut reading = (0, 0);
    for _ in 0..100 {
        let before = time::monotonic_nanoseconds();
        let count = rdmsr(X2APIC_TIMER_CURRENT);
        let after = time::monotonic_nanoseconds();
        reading = (before + (after - before) / 2, count);
        if after - before < SAMPLE_WINDOW {
            break;
        }
    }
    reading
}

/// Measure the one-shot timer's rate against the clock, its interrupt masked, over `CALIBRATION`, between readings of each taken together (`sample`).
///
/// # Safety
/// The clock runs, and the timer is this CPU's to program.
unsafe fn calibrate() {
    // SAFETY: Upheld by the caller; masked, the timer delivers nothing.
    unsafe {
        wrmsr(
            X2APIC_LVT_TIMER,
            u64::from(TIMER_VECTOR) | TIMER_ONE_SHOT | TIMER_MASKED,
        );
        wrmsr(X2APIC_TIMER_INITIAL, u64::from(u32::MAX));
    }
    let (start, first) = sample();
    while time::monotonic_nanoseconds() - start < CALIBRATION {
        core::hint::spin_loop();
    }
    let (end, last) = sample();
    // SAFETY: As above.
    unsafe { wrmsr(X2APIC_TIMER_INITIAL, 0) };
    let (ticks, elapsed) = (first - last, (end - start).max(1));
    let rate = ((u128::from(ticks) << 32) / u128::from(elapsed)).max(1);
    TICKS_PER_NANOSECOND.store(rate as u64, Ordering::Relaxed);
    let reason = if cpuid(1, 0).ecx & (1 << 24) == 0 {
        "the CPU lacks the TSC-deadline timer"
    } else {
        "this image was built without `timer-tsc-deadline`"
    };
    crate::kprintln!(
        "base-kernel: {reason}; the local APIC's timer runs one-shot, at {} MHz",
        ticks * 1_000 / elapsed
    );
}

/// This CPU's x2APIC ID.
pub fn id() -> u32 {
    rdmsr(X2APIC_ID) as u32
}

/// Mask the legacy 8259 interrupt controllers, which the x2APIC replaces.
pub fn disable_legacy_pic() {
    super::outb(0x21, 0xFF);
    super::outb(0xA1, 0xFF);
}

/// Acknowledge the interrupt in service with the highest priority.
pub fn end_of_interrupt() {
    // SAFETY: Writing zero to the x2APIC's EOI register only ends the interrupt in service.
    unsafe { wrmsr(0x80B, 0) };
}

/// Interrupt this CPU when the monotonic clock reaches `deadline`, in nanoseconds, never before; `None` disarms the timer. The one-shot timer, armed for at most its counter's range, may wake the CPU earlier, which then arms it again. The TSC-deadline timer is not written again for the deadline it is armed for, while it is yet to come, nor disarmed again, since each write is an exit to the hypervisor; it disarms itself as it fires.
pub fn set_deadline(deadline: Option<u64>) {
    let rate = TICKS_PER_NANOSECOND.load(Ordering::Relaxed);
    if cfg!(feature = "timer-tsc-deadline") && rate == 0 {
        let tsc = deadline.map_or(0, time::tsc_at);
        let armed = &crate::cpu::current().timer_deadline;
        let current = armed.get();
        // Armed for this deadline, which the TSC has not reached; or disarmed, by a write or by firing.
        if tsc == current && (tsc == 0 || super::rdtsc() < tsc) {
            return;
        }
        armed.set(tsc);
        // SAFETY: Arming the timer only delivers `TIMER_VECTOR`.
        unsafe { wrmsr(IA32_TSC_DEADLINE, tsc) };
        return;
    }
    // A count of ticks rounded up, so as not to be early, and at least one, which fires at once for a deadline passed; zero stops the timer.
    let count = deadline.map_or(0, |deadline| {
        let delta = deadline.saturating_sub(time::monotonic_nanoseconds());
        let ticks = (u128::from(delta) * u128::from(rate)).div_ceil(1 << 32);
        ticks.clamp(1, u128::from(u32::MAX)) as u64
    });
    // SAFETY: As above.
    unsafe { wrmsr(X2APIC_TIMER_INITIAL, count) };
}

/// Wake the CPU with this x2APIC ID from `wait_for_interrupt`.
pub fn send_wake(apic_id: u32) {
    // SAFETY: A fixed interrupt of `WAKE_VECTOR`, which every CPU handles.
    unsafe {
        wrmsr(
            X2APIC_ICR,
            (u64::from(apic_id) << 32) | (1 << 14) | u64::from(WAKE_VECTOR),
        )
    };
}

/// Send INIT to the CPU with this x2APIC ID, the first step of starting it.
pub fn send_init(apic_id: u32) {
    // SAFETY: Starting a CPU that is not running.
    unsafe {
        wrmsr(
            X2APIC_ICR,
            (u64::from(apic_id) << 32) | (1 << 14) | (0b101 << 8),
        )
    };
}

/// Send a startup IPI: the CPU begins in real mode at `page * 4096`.
pub fn send_startup(apic_id: u32, page: u8) {
    // SAFETY: As for `send_init`.
    unsafe {
        wrmsr(
            X2APIC_ICR,
            (u64::from(apic_id) << 32) | (1 << 14) | (0b110 << 8) | u64::from(page),
        )
    };
}
