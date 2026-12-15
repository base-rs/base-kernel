// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The local x2APIC: inter-processor interrupts and the TSC-deadline timer.
//!
//! Interrupts only wake idle CPUs (see `wait_for_interrupt`), so the vectors below carry no work: their handlers acknowledge the interrupt and return to the idle loop, which then looks for work.

use super::{cpuid, rdmsr, wrmsr};

pub const TIMER_VECTOR: u8 = 0x40;
pub const WAKE_VECTOR: u8 = 0x41;
pub const SPURIOUS_VECTOR: u8 = 0xFF;

const IA32_APIC_BASE: u32 = 0x1B;
const IA32_TSC_DEADLINE: u32 = 0x6E0;
const X2APIC_ID: u32 = 0x802;
const X2APIC_SPURIOUS: u32 = 0x80F;
const X2APIC_ICR: u32 = 0x830;
const X2APIC_LVT_TIMER: u32 = 0x832;

/// Enable this CPU's x2APIC with the TSC-deadline timer.
pub fn init() -> Result<(), &'static str> {
    let features = cpuid(1, 0).ecx;
    if features & (1 << 21) == 0 {
        return Err("the CPU lacks an x2APIC");
    }
    if features & (1 << 24) == 0 {
        return Err("the CPU lacks the TSC-deadline timer");
    }
    // SAFETY: Enabling the x2APIC and programming its timer and spurious vector affect only interrupt delivery, which the idle loop expects.
    unsafe {
        wrmsr(
            IA32_APIC_BASE,
            rdmsr(IA32_APIC_BASE) | (1 << 11) | (1 << 10),
        );
        wrmsr(X2APIC_SPURIOUS, (1 << 8) | u64::from(SPURIOUS_VECTOR));
        wrmsr(X2APIC_LVT_TIMER, u64::from(TIMER_VECTOR) | (0b10 << 17));
    }
    Ok(())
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

/// Interrupt this CPU when the TSC reaches `tsc`; zero disarms the timer.
/// Acknowledge the interrupt in service with the highest priority.
pub fn end_of_interrupt() {
    // SAFETY: Writing zero to the x2APIC's EOI register only ends the interrupt in service.
    unsafe { wrmsr(0x80B, 0) };
}

pub fn set_deadline(tsc: u64) {
    // SAFETY: Arming the timer only delivers `TIMER_VECTOR`.
    unsafe { wrmsr(IA32_TSC_DEADLINE, tsc) };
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
