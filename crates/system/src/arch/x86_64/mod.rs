// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! x86-64 support: boot, CPU registers and instructions, exceptions.

pub mod apic;
mod boot;
pub mod exceptions;
pub mod gdt;
pub mod ioapic;
pub mod kvmclock;
pub mod paging;
pub mod serial;

const DEBUG_EXIT_PORT: u16 = 0xF4;
const I8042_COMMAND: u16 = 0x64;
const I8042_RESET: u8 = 0xFE;

/// Copy `count` bytes from `source` to `destination`, first to last.
///
/// # Safety
/// Both ranges must be valid for `count` bytes, and the destination must not start inside the source after its start.
#[inline(always)]
pub unsafe fn copy_forward(destination: *mut u8, source: *const u8, count: usize) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("rep movsb", inout("rcx") count => _, inout("rdi") destination => _, inout("rsi") source => _, options(nostack, preserves_flags));
    }
}

/// Copy `count` bytes, at least one, from `source` to `destination`, last to first, for a destination that starts inside the source.
///
/// # Safety
/// Both ranges must be valid for `count` bytes, and `count` nonzero.
#[inline(always)]
pub unsafe fn copy_backward(destination: *mut u8, source: *const u8, count: usize) {
    // SAFETY: Upheld by the caller; the direction flag is clear again after.
    unsafe {
        asm!(
            "std",
            "rep movsb",
            "cld",
            inout("rcx") count => _,
            inout("rdi") destination.add(count - 1) => _,
            inout("rsi") source.add(count - 1) => _,
            options(nostack),
        );
    }
}

/// Set `count` bytes at `destination` to `value`.
///
/// # Safety
/// The range must be valid for `count` bytes.
#[inline(always)]
pub unsafe fn fill(destination: *mut u8, value: u8, count: usize) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("rep stosb", inout("rcx") count => _, inout("rdi") destination => _, in("al") value, options(nostack, preserves_flags));
    }
}

/// This CPU's x2APIC ID, from CPUID's leaf 0xB, which every CPU with an x2APIC, as the kernel requires, has.
#[inline]
pub fn hardware_id() -> u32 {
    cpuid(0xB, 0).edx
}

/// The memory-mapped PCI configuration spaces, from ACPI's MCFG; none without one.
pub fn pci_segments() -> alloc::vec::Vec<crate::drivers::pci::PciSegment> {
    crate::acpi::pci_segments()
}

/// Whether an MSI message can reach the CPU of x2APIC ID `hardware_id`: in physical destination mode, without interrupt remapping, IDs to 255 alone.
pub fn check_msi_target(hardware_id: u32) -> Result<(), &'static str> {
    if hardware_id > 0xFF {
        return Err("MSI-X cannot address APIC IDs above 255 without interrupt remapping");
    }
    Ok(())
}

/// The MSI message, its address and data, that delivers `vector` to the CPU of x2APIC ID `hardware_id`, from any function's any entry: the local APIC's address range, in physical destination mode (`check_msi_target`).
pub fn msi_message(
    requester: crate::drivers::pci::Requester,
    entry: u16,
    hardware_id: u32,
    vector: u32,
) -> Result<(u64, u32), &'static str> {
    let _ = (requester, entry);
    check_msi_target(hardware_id)?;
    Ok((u64::from(0xFEE0_0000u32 | (hardware_id << 12)), vector))
}

/// Report the program's exit `status` to QEMU's `isa-debug-exit` device, which ends QEMU with `2 × (status + 1) + 1`; to nothing, without it.
pub fn report_exit(status: i32) {
    outl(DEBUG_EXIT_PORT, (status as u32).wrapping_add(1));
}

/// Enter ACPI soft-off, if the machine has it.
pub fn power_off() {
    crate::power::off();
}

pub use apic::{send_wake, set_deadline};

/// Device vectors run from here, after the APIC's own (`apic::TIMER_VECTOR`, `WAKE_VECTOR`).
const FIRST_DEVICE_VECTOR: u32 = 0x50;

/// The vector of device slot `slot` on CPU `cpu`: each CPU's vectors are its own, so every CPU's slots are the same vectors.
#[inline]
pub const fn device_vector(cpu: usize, slot: usize) -> u32 {
    let _ = cpu;
    FIRST_DEVICE_VECTOR + slot as u32
}

/// Acknowledge the device interrupts of this CPU's slots in `slots`, one bit each, which their stubs left in service, for handlers that have now run (`interrupt::dispatch`): the local APIC's acknowledges the highest in service, which, as they are acknowledged only once all their handlers have run, and no other vector stays in service, is always one of them, so one acknowledgement each is all it takes.
#[inline]
pub fn end_late_interrupts(slots: u64) {
    for _ in 0..slots.count_ones() {
        apic::end_of_interrupt();
    }
}

/// Reset the machine through the keyboard controller's pulse of the reset line, which Firecracker stops on.
pub fn reset() {
    outb(I8042_COMMAND, I8042_RESET);
}
mod setup;
pub mod smp;
pub mod switch;

pub use kvmclock::init as clock;
pub use setup::{
    boot_info, cpus, prepare, prepare_application_processor, start_interrupts, start_platform,
};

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

/// A counter that rises steadily, at the same rate on every CPU: the time-stamp counter, which kvmclock converts to time.
#[inline]
pub fn counter() -> u64 {
    rdtsc()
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

/// A random 64-bit value from the processor's random number generator.
pub fn random() -> Option<u64> {
    for _ in 0..10 {
        let mut value = 0;
        // SAFETY: The target enables `rdrand`; the hypervisor exposes it with `-cpu host`.
        if unsafe { core::arch::x86_64::_rdrand64_step(&mut value) } == 1 {
            return Some(value);
        }
    }
    None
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
pub unsafe fn set_thread_pointer(base: u64) {
    // SAFETY: Upheld by the caller; `enable_fsgsbase` ran on this CPU.
    unsafe { asm!("wrfsbase {}", in(reg) base, options(nostack, preserves_flags)) };
}

/// Set the GS base, which addresses this CPU's data.
///
/// # Safety
/// `base` must point at this CPU's data, which must outlive its use.
pub unsafe fn set_cpu_base(base: u64) {
    // SAFETY: Upheld by the caller; `enable_fsgsbase` ran on this CPU.
    unsafe { asm!("wrgsbase {}", in(reg) base, options(nostack, preserves_flags)) };
}

#[inline]
pub fn cpu_base() -> u64 {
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
/// Why idle CPUs halt rather than wait in MWAIT, where `has_monitor` says they cannot.
pub const WITHOUT_MONITOR: &str = "the CPU has no MWAIT";

/// Whether the CPU has MONITOR and MWAIT: which GCE's C4 machines, and KVM with `-overcommit cpu-pm=on`, give guests to wait in without exiting; others may advertise them without (see `scheduler`).
pub fn has_monitor() -> bool {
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
