// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! x86-64 support: boot, CPU registers and instructions, exceptions.

pub mod apic;
mod boot;
pub mod exceptions;
pub mod gdt;
pub mod ioapic;
pub mod smp;
pub mod switch;

use core::arch::asm;

/// Write a byte to an I/O port.
#[inline]
pub fn outb(port: u16, value: u8) {
    // SAFETY: Port I/O has no memory effects; callers choose ports of devices they own.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags))
    };
}

/// Write a 32-bit value to an I/O port.
#[inline]
pub fn outl(port: u16, value: u32) {
    // SAFETY: As for `outb`.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags))
    };
}

/// Write a 16-bit value to an I/O port.
#[inline]
pub fn outw(port: u16, value: u16) {
    // SAFETY: As for `outb`.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags))
    };
}

/// Read a 16-bit value from an I/O port.
#[inline]
pub fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: As for `outb`.
    unsafe {
        asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack, preserves_flags))
    };
    value
}

/// Read a 32-bit value from an I/O port.
#[inline]
pub fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: As for `outb`.
    unsafe {
        asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags))
    };
    value
}

/// Read a byte from an I/O port.
#[inline]
pub fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: As for `outb`.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags))
    };
    value
}

#[inline]
pub fn rdmsr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: Reading an MSR has no memory effects; callers read MSRs that exist.
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags))
    };
    (u64::from(high) << 32) | u64::from(low)
}

/// # Safety
/// The MSR and value must be valid, and the write must not break invariants the kernel relies on.
#[inline]
pub unsafe fn wrmsr(msr: u32, value: u64) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags));
    }
}

#[inline]
pub fn rdtsc() -> u64 {
    // SAFETY: Reading the time-stamp counter has no side effects.
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub struct Cpuid {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

#[inline]
pub fn cpuid(leaf: u32, subleaf: u32) -> Cpuid {
    let result = core::arch::x86_64::__cpuid_count(leaf, subleaf);
    Cpuid {
        eax: result.eax,
        ebx: result.ebx,
        ecx: result.ecx,
        edx: result.edx,
    }
}

/// How many low bits of an x2APIC ID number the hyperthreads of one core (CPUID leaf 0xB's first level, of SMT), if the processor says.
pub fn thread_bits() -> Option<u32> {
    if cpuid(0, 0).eax < 0x0B {
        return None;
    }
    let level = cpuid(0x0B, 0);
    // The level's type, 1 for SMT, and the shift to the next level's ID.
    ((level.ecx >> 8) & 0xFF == 1).then_some(level.eax & 0x1F)
}

/// Whether the processor supports 1 GiB pages.
pub fn has_gigabyte_pages() -> bool {
    cpuid(0x8000_0001, 0).edx & (1 << 26) != 0
}

/// A random 64-bit value from the processor's random number generator.
pub fn rdrand() -> Option<u64> {
    for _ in 0..10 {
        let mut value = 0;
        // SAFETY: The target enables `rdrand`; the hypervisor exposes it with `-cpu host`.
        if unsafe { core::arch::x86_64::_rdrand64_step(&mut value) } == 1 {
            return Some(value);
        }
    }
    None
}

/// # Safety
/// `pml4` must be the physical address of a valid level-4 page table mapping the running code and data.
pub unsafe fn load_page_table(pml4: u64) {
    // SAFETY: Upheld by the caller.
    unsafe { asm!("mov cr3, {}", in(reg) pml4, options(nostack, preserves_flags)) };
}

pub fn read_cr2() -> u64 {
    let value: u64;
    // SAFETY: Reading CR2 has no side effects.
    unsafe { asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Stop this CPU until the next interrupt, with interrupts enabled.
#[inline]
pub fn halt() {
    // SAFETY: Halting only waits for an interrupt.
    unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
}

/// Enable the instructions that read and write the FS and GS bases directly, which make switching thread-locals cheap.
pub fn enable_fsgsbase() -> Result<(), &'static str> {
    if cpuid(7, 0).ebx & 1 == 0 {
        return Err("the CPU lacks FSGSBASE");
    }
    // SAFETY: Setting CR4.FSGSBASE only enables instructions.
    unsafe {
        asm!(
            "mov {tmp}, cr4",
            "or {tmp}, {bit}",
            "mov cr4, {tmp}",
            tmp = out(reg) _,
            bit = const 1 << 16,
            options(nomem, nostack),
        );
    }
    Ok(())
}

/// Set the FS base, which the standard library's thread-locals are addressed from.
///
/// # Safety
/// `base` must point at a valid thread control block for the running thread.
#[inline]
pub unsafe fn set_fs_base(base: u64) {
    // SAFETY: Upheld by the caller; `enable_fsgsbase` ran on this CPU.
    unsafe { asm!("wrfsbase {}", in(reg) base, options(nostack, preserves_flags)) };
}

/// Set the GS base, which addresses this CPU's data.
///
/// # Safety
/// `base` must point at this CPU's data, which must outlive its use.
pub unsafe fn set_gs_base(base: u64) {
    // SAFETY: Upheld by the caller; `enable_fsgsbase` ran on this CPU.
    unsafe { asm!("wrgsbase {}", in(reg) base, options(nostack, preserves_flags)) };
}

#[inline]
pub fn gs_base() -> u64 {
    let base: u64;
    // SAFETY: Reading the GS base has no side effects.
    unsafe { asm!("rdgsbase {}", out(reg) base, options(nomem, nostack, preserves_flags)) };
    base
}

/// Enable interrupts, which run on the interrupt stack (see `gdt`). Only the idle loop enables them.
#[inline]
pub fn enable_interrupts() {
    // SAFETY: The interrupt handlers preserve every register and the flags, and run on their own stack. Not `nomem`: handlers change memory.
    unsafe { asm!("sti", options(nostack)) };
}

#[inline]
pub fn disable_interrupts() {
    // SAFETY: Disabling interrupts only defers them. Not `nomem`: a compiler barrier, like `enable_interrupts`.
    unsafe { asm!("cli", options(nostack)) };
}

/// Enable interrupts for exactly one `hlt`, then disable them again.
///
/// Whether the CPU has MONITOR and MWAIT: which GCE's C4 machines, and KVM with `-overcommit cpu-pm=on`, give guests to wait in without exiting; others may advertise them without (see `scheduler`).
pub fn has_mwait() -> bool {
    cpuid(1, 0).ecx & (1 << 3) != 0
}

/// Arm the CPU's monitor on the cache line holding `address`, a write to which ends `wait_for_write_or_interrupt`.
#[inline]
pub fn monitor(address: *const u8) {
    // SAFETY: MONITOR only arms address monitoring; the address need only be mapped, which a reference's is.
    unsafe {
        asm!("monitor", in("rax") address, in("ecx") 0, in("edx") 0, options(nostack, preserves_flags))
    };
}

/// As `wait_for_interrupt`, but in MWAIT, which a write to the line `monitor` armed ends too, so that another CPU wakes this one by writing, without an interrupt; and which, under a hypervisor that lets it, waits without exiting to it. In C1, the shallowest of its states.
#[inline(never)]
pub fn wait_for_write_or_interrupt() {
    // SAFETY: As for `wait_for_interrupt`.
    unsafe { asm!("sti", "mwait", "cli", in("eax") 0, in("ecx") 0) };
}

/// Threads always run with interrupts disabled: a CPU takes interrupts only here, while idle. `sti` takes effect after the following instruction, so an interrupt that became pending before this call still ends the halt. A separate function, so that no caller keeps data in the red zone that the interrupt frame would overwrite.
#[inline(never)]
pub fn wait_for_interrupt() {
    // SAFETY: The interrupt handlers preserve every register they use and return here.
    // Not `nomem`: other CPUs change memory while this one halts.
    unsafe { asm!("sti", "hlt", "cli") };
}
