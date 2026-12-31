// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! aarch64: the CPU's own instructions and registers, and the steps of booting on QEMU's `virt` machine, Firecracker and Cloud Hypervisor, which start the kernel as a Linux arm64 Image (`boot`) with a device tree.
//!
//! The kernel runs at EL1, with every thread on `SP_EL0` and exceptions on `SP_EL1`, a stack of each CPU's own (`exceptions`), so that a thread's stack overflow, which faults on its guard page, can still be reported. Interrupts come through a GICv3 (`gic`), the clock and deadlines from the generic timer's virtual counter (`timer`), and the CPUs start and the machine stops through PSCI (`psci`).

use core::arch::asm;

mod boot;
pub mod exceptions;
pub mod gic;
pub mod its;
pub mod paging;
pub mod psci;
pub mod serial;
mod setup;
#[cfg(feature = "heap-cache")]
pub(crate) use setup::device_tree_command_line;
pub mod smp;
pub mod switch;
pub mod timer;

pub use gic::{device_vector, end_late_interrupts, send_wake};
pub use setup::{
    boot_info, cpus, prepare, prepare_application_processor, start_interrupts, start_platform,
};
pub use timer::{init as clock, set_deadline};

/// Device vectors run from here: GICv3's first LPI, each CPU's 64 slots in a block of their own, each slot's `gic::LPIS_PER_SLOT` LPIs together (`gic::device_vector`).
pub const FIRST_DEVICE_VECTOR: u32 = gic::FIRST_LPI;

/// The generic timer's virtual counter, which rises steadily, at the same rate on every CPU, from about 0 when the machine was made: read after the instructions before, as Linux's `arch_timer_read_cntvct_el0` does, so that a time taken after an event is not read before it.
#[inline]
pub fn counter() -> u64 {
    let value: u64;
    // SAFETY: Reading the counter has no side effects.
    unsafe {
        asm!("isb", "mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack, preserves_flags))
    };
    value
}

/// A random 64-bit value from the processor's random number generator (`RNDR`, FEAT_RNG), where it has one.
pub fn random() -> Option<u64> {
    let features: u64;
    // SAFETY: Reading the ID register has no side effects.
    unsafe {
        asm!("mrs {}, id_aa64isar0_el1", out(reg) features, options(nomem, nostack, preserves_flags))
    };
    if (features >> 60) & 0xF == 0 {
        return None;
    }
    for _ in 0..10 {
        let (value, failed): (u64, u64);
        // SAFETY: `RNDR` exists, as the ID register says; it sets Z when it has no value yet.
        unsafe {
            asm!("mrs {value}, s3_3_c2_c4_0", "cset {failed}, eq", value = out(reg) value, failed = out(reg) failed, options(nomem, nostack))
        };
        if failed == 0 {
            return Some(value);
        }
    }
    None
}

/// Set `TPIDR_EL1`, which addresses this CPU's data.
///
/// # Safety
/// `base` must point at this CPU's data, which must outlive its use.
#[inline]
pub unsafe fn set_cpu_base(base: u64) {
    // SAFETY: Upheld by the caller; EL0 cannot read the register.
    unsafe { asm!("msr tpidr_el1, {}", in(reg) base, options(nomem, nostack, preserves_flags)) };
}

/// `TPIDR_EL1`: the address of this CPU's data, once `set_cpu_base` has been called; 0 before, as the boot code sets it.
#[inline]
pub fn cpu_base() -> u64 {
    let base: u64;
    // SAFETY: Reading the register has no side effects.
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) base, options(nomem, nostack, preserves_flags)) };
    base
}

/// Set `TPIDR_EL0`, the thread pointer, which the code's thread-locals are addressed from.
///
/// # Safety
/// `base` must point at a valid thread control block for the running thread.
#[inline]
pub unsafe fn set_thread_pointer(base: u64) {
    // SAFETY: Upheld by the caller.
    unsafe { asm!("msr tpidr_el0, {}", in(reg) base, options(nomem, nostack, preserves_flags)) };
}

/// Take IRQs, which run on the CPU's exception stack. Only the idle loop takes them; built with the profiler, threads take the profiler's alone, its priority above the mask they run behind (`gic::PRIORITY_MASKED`), which this lifts, and `disable_interrupts` puts back, IRQs staying unmasked.
#[inline]
pub fn enable_interrupts() {
    #[cfg(not(feature = "profiler"))]
    // SAFETY: The handlers preserve every register and return here. Not `nomem`: handlers change memory.
    unsafe {
        asm!("msr daifclr, #2", options(nostack))
    };
    #[cfg(feature = "profiler")]
    {
        // SAFETY: As above.
        unsafe { asm!("msr icc_pmr_el1, {}", in(reg) gic::PRIORITY_UNMASKED, options(nostack)) };
        // Where the redistributors filter by the mask they last saw, so that one it held back comes now.
        if gic::MASK_HINTS.load(core::sync::atomic::Ordering::Relaxed) {
            // SAFETY: A barrier.
            unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
        }
    }
}

#[inline]
pub fn disable_interrupts() {
    #[cfg(not(feature = "profiler"))]
    // SAFETY: Masking IRQs only defers them. Not `nomem`: a compiler barrier, like `enable_interrupts`.
    unsafe {
        asm!("msr daifset, #2", options(nostack))
    };
    // A write to the priority mask synchronizes itself: no interrupt it masks is taken after it.
    #[cfg(feature = "profiler")]
    // SAFETY: As above.
    unsafe {
        asm!("msr icc_pmr_el1, {}", in(reg) gic::PRIORITY_MASKED, options(nostack))
    };
}

/// Why idle CPUs halt rather than wait for a write (`has_monitor`).
pub const WITHOUT_MONITOR: &str = "WFE would only yield to the hypervisor";

/// Whether the idle loop should wait for a write to a line (`monitor`, `wait_for_write_or_interrupt`) rather than for an interrupt: not on aarch64, though every CPU can, through its exclusive monitor and `WFE`, as KVM traps `WFE` when the vCPU shares its CPU, and QEMU's emulation does always, each making it a yield that returns at once; so that an idle CPU would never halt. It waits in `WFI`, woken by the wake SGI.
pub fn has_monitor() -> bool {
    false
}

/// Arm the exclusive monitor on the line holding `address`, eight bytes aligned to eight: a write to it by another CPU clears the monitor, which ends `wait_for_write_or_interrupt`.
#[inline]
pub fn monitor(address: *const u8) {
    // SAFETY: A load of eight aligned, mapped bytes, a reference's, whose value is discarded.
    unsafe {
        asm!("ldaxr {discarded}, [{address}]", address = in(reg) address, discarded = out(reg) _, options(nostack, preserves_flags))
    };
}

/// Wait in `WFE` until another CPU writes the line `monitor` armed, an IRQ is taken, or an event; with IRQs taken meanwhile. An exception's return sets the event register, so that an IRQ taken before `WFE` still ends it.
#[inline(never)]
pub fn wait_for_write_or_interrupt() {
    #[cfg(not(feature = "profiler"))]
    // SAFETY: The handlers preserve every register and return here. Not `nomem`: other CPUs change memory meanwhile.
    unsafe {
        asm!(
            "msr daifclr, #2",
            "wfe",
            "msr daifset, #2",
            options(nostack)
        )
    };
    // Built with the profiler, behind the priority mask, which is lifted instead.
    #[cfg(feature = "profiler")]
    // SAFETY: As above.
    unsafe {
        asm!(
            "msr icc_pmr_el1, {unmasked}",
            // The mask lifted made visible to the redistributors, where they filter by it (`gic::MASK_HINTS`), before the wait.
            "dsb sy",
            "wfe",
            "msr icc_pmr_el1, {masked}",
            unmasked = in(reg) gic::PRIORITY_UNMASKED,
            masked = in(reg) gic::PRIORITY_MASKED,
            options(nostack)
        )
    };
}

/// Threads always run with IRQs masked: a CPU takes them only here, while idle. `WFI` ends when an IRQ is pending, masked or not, so one pending before the call still ends it; it is then taken in the moment IRQs are unmasked after, which the `isb` makes certain, before they are masked again. Built with the profiler, threads run behind the priority mask instead, IRQs unmasked, and an IRQ the mask holds back is not one `WFI` ends for: so that the wait masks IRQs, and lifts the priority mask, as it begins, and puts both back after.
#[inline(never)]
pub fn wait_for_interrupt() {
    #[cfg(not(feature = "profiler"))]
    // SAFETY: As for `wait_for_write_or_interrupt`.
    unsafe {
        asm!(
            "dsb sy",
            "wfi",
            "msr daifclr, #2",
            "isb",
            "msr daifset, #2",
            options(nostack)
        )
    };
    #[cfg(feature = "profiler")]
    // SAFETY: As above.
    unsafe {
        asm!(
            "msr daifset, #2",
            "msr icc_pmr_el1, {unmasked}",
            "dsb sy",
            "wfi",
            "msr daifclr, #2",
            "isb",
            "msr daifset, #2",
            "msr icc_pmr_el1, {masked}",
            "msr daifclr, #2",
            unmasked = in(reg) gic::PRIORITY_UNMASKED,
            masked = in(reg) gic::PRIORITY_MASKED,
            options(nostack)
        )
    };
}

/// Wait for an interrupt with IRQs masked, for a CPU that has stopped: built with the profiler, but for its interrupt, which is taken, and returns.
#[inline]
pub fn halt() {
    // SAFETY: `WFI` only waits.
    unsafe { asm!("wfi", options(nomem, nostack, preserves_flags)) };
}

/// The number of low bits of a CPU's hardware ID that number its threads within a core: none, as the CPUs the port runs on, Neoverse cores included, have one thread each, and the device tree does not say otherwise.
pub fn thread_bits() -> Option<u32> {
    None
}

/// This CPU's identity to the interrupt controller: its MPIDR's affinity fields, Aff3 to Aff0, a byte each, from the highest, as the device tree's `/cpus` nodes give them (`reg`) and GICv3 addresses CPUs by.
#[inline]
pub fn hardware_id() -> u32 {
    let mpidr: u64;
    // SAFETY: Reading the register has no side effects.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack, preserves_flags)) };
    affinity(mpidr)
}

/// An MPIDR's affinity fields, as a hardware ID: Aff3 (bits 32 to 39) above Aff2, Aff1 and Aff0 (bits 0 to 23).
pub const fn affinity(mpidr: u64) -> u32 {
    ((mpidr & 0xFF_FFFF) | ((mpidr >> 8) & 0xFF00_0000)) as u32
}

/// The MPIDR value of a hardware ID, as PSCI and the device tree take it.
pub const fn mpidr(hardware_id: u32) -> u64 {
    let id = hardware_id as u64;
    (id & 0xFF_FFFF) | ((id & 0xFF00_0000) << 8)
}

/// Copy `count` bytes from `source` to `destination`, first to last, sixteen bytes at a time and then one at a time, in assembly, which the compiler cannot turn back into a call to `memcpy`.
///
/// # Safety
/// Both ranges must be valid for `count` bytes, in memory mapped as normal memory, and the destination must not start inside the source after its start.
#[inline]
pub unsafe fn copy_forward(destination: *mut u8, source: *const u8, count: usize) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!(
            "cmp {count}, #16",
            "b.lo 2f",
            "1:",
            "ldp {a}, {b}, [{source}], #16",
            "stp {a}, {b}, [{destination}], #16",
            "sub {count}, {count}, #16",
            "cmp {count}, #16",
            "b.hs 1b",
            "2:",
            "cbz {count}, 4f",
            "3:",
            "ldrb {a:w}, [{source}], #1",
            "strb {a:w}, [{destination}], #1",
            "subs {count}, {count}, #1",
            "b.ne 3b",
            "4:",
            destination = inout(reg) destination => _,
            source = inout(reg) source => _,
            count = inout(reg) count => _,
            a = out(reg) _,
            b = out(reg) _,
            options(nostack),
        );
    }
}

/// Copy `count` bytes, at least one, from `source` to `destination`, last to first, for a destination that starts inside the source.
///
/// # Safety
/// As for `copy_forward`, but for the overlap; `count` must be nonzero.
#[inline]
pub unsafe fn copy_backward(destination: *mut u8, source: *const u8, count: usize) {
    // SAFETY: Upheld by the caller; both pointers start one past their range's end and move down.
    unsafe {
        asm!(
            "cmp {count}, #16",
            "b.lo 2f",
            "1:",
            "ldp {a}, {b}, [{source}, #-16]!",
            "stp {a}, {b}, [{destination}, #-16]!",
            "sub {count}, {count}, #16",
            "cmp {count}, #16",
            "b.hs 1b",
            "2:",
            "cbz {count}, 4f",
            "3:",
            "ldrb {a:w}, [{source}, #-1]!",
            "strb {a:w}, [{destination}, #-1]!",
            "subs {count}, {count}, #1",
            "b.ne 3b",
            "4:",
            destination = inout(reg) destination.add(count) => _,
            source = inout(reg) source.add(count) => _,
            count = inout(reg) count => _,
            a = out(reg) _,
            b = out(reg) _,
            options(nostack),
        );
    }
}

/// Set `count` bytes at `destination` to `value`, sixteen at a time and then one at a time.
///
/// # Safety
/// The range must be valid for `count` bytes, in memory mapped as normal memory.
#[inline]
pub unsafe fn fill(destination: *mut u8, value: u8, count: usize) {
    let pattern = u64::from(value) * 0x0101_0101_0101_0101;
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!(
            "cmp {count}, #16",
            "b.lo 2f",
            "1:",
            "stp {pattern}, {pattern}, [{destination}], #16",
            "sub {count}, {count}, #16",
            "cmp {count}, #16",
            "b.hs 1b",
            "2:",
            "cbz {count}, 4f",
            "3:",
            "strb {pattern:w}, [{destination}], #1",
            "subs {count}, {count}, #1",
            "b.ne 3b",
            "4:",
            destination = inout(reg) destination => _,
            count = inout(reg) count => _,
            pattern = in(reg) pattern,
            options(nostack),
        );
    }
}

/// Read the 32-bit device register at `address` with a plain `ldr`, which KVM can emulate when it traps the access, as it cannot a load the compiler might form otherwise, such as with writeback or as a pair (Linux's `readl_relaxed`).
///
/// # Safety
/// `address` must be a mapped device register, four bytes aligned.
#[inline]
pub unsafe fn read32(address: usize) -> u32 {
    let value: u32;
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("ldr {value:w}, [{address}]", address = in(reg) address, value = out(reg) value, options(nostack, preserves_flags))
    };
    value
}

/// Write the 32-bit device register at `address` with a plain `str` (Linux's `writel_relaxed`).
///
/// # Safety
/// `address` must be a mapped device register, four bytes aligned.
#[inline]
pub unsafe fn write32(address: usize, value: u32) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("str {value:w}, [{address}]", address = in(reg) address, value = in(reg) value, options(nostack, preserves_flags))
    };
}

/// Read the 8-bit device register at `address` with a plain `ldrb`.
///
/// # Safety
/// `address` must be a mapped device register.
#[inline]
pub unsafe fn read8(address: usize) -> u8 {
    let value: u32;
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("ldrb {value:w}, [{address}]", address = in(reg) address, value = out(reg) value, options(nostack, preserves_flags))
    };
    value as u8
}

/// Write the 8-bit device register at `address` with a plain `strb`.
///
/// # Safety
/// `address` must be a mapped device register.
#[inline]
pub unsafe fn write8(address: usize, value: u8) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!("strb {value:w}, [{address}]", address = in(reg) address, value = in(reg) u32::from(value), options(nostack, preserves_flags))
    };
}

/// The memory-mapped PCI configuration spaces, from the device tree's host bridges (`pci-host-ecam-generic`), or booted through UEFI from the MCFG; none without one.
pub fn pci_segments() -> alloc::vec::Vec<crate::drivers::pci::PciSegment> {
    // Booted through UEFI, the MCFG's, whose functions' BARs the firmware assigned.
    if setup::booted_through_uefi() {
        return crate::acpi::pci_segments();
    }
    let Ok(tree) = setup::tree() else {
        return alloc::vec::Vec::new();
    };
    tree.pci_hosts()
        .iter()
        // A device tree's ECAM starts at the host's first bus; a segment's base is bus 0's, as MCFG gives it. Booted directly, no firmware assigned BARs, which the host's memory windows, where its PCI addresses are the CPU's, take.
        .map(|host| {
            let window = |wide: bool| {
                host.windows
                    .iter()
                    .find(|window| {
                        window.space
                            == if wide {
                                base_kernel_devicetree::Space::Memory64
                            } else {
                                base_kernel_devicetree::Space::Memory32
                            }
                            && window.cpu_address == window.pci_address
                    })
                    .map(|window| crate::drivers::pci::Window {
                        address: window.cpu_address,
                        size: window.size,
                        wide,
                    })
            };
            crate::drivers::pci::PciSegment {
                base: host.ecam.address - (u64::from(host.first_bus) << 20),
                segment: host.domain as u16,
                first_bus: host.first_bus,
                last_bus: host.last_bus,
                windows: [window(true), window(false)],
            }
        })
        .collect()
}

/// Whether an MSI message can reach the CPU of `hardware_id`: through an ITS, to a CPU the kernel runs on whose redistributor the ITS reaches (`gic::redistributor_of`). What it does not check, the function's device in the host's `msi-map` and a free LPI of the slot, `msi_message` fails on, its entry left masked.
pub fn check_msi_target(hardware_id: u32) -> Result<(), &'static str> {
    its::translater().ok_or("MSI-X on aarch64 needs a GICv3 ITS, which the machine has none of")?;
    let cpu = crate::cpu::all()
        .iter()
        .position(|cpu| cpu.hardware_id == hardware_id)
        .ok_or("no CPU has the hardware ID")?;
    gic::redistributor_of(cpu)
        .map(|_| ())
        .ok_or("the ITS does not reach the CPU's redistributor")
}

/// The MSI message that delivers `vector`, an LPI, to the CPU of `hardware_id`, from entry `entry` of the function `requester`: a write of the entry's number, its event, to the ITS's translation register, the ITS told first to map the event, of the device its host's `msi-map` names the function as, to the LPI, at that CPU.
pub fn msi_message(
    requester: crate::drivers::pci::Requester,
    entry: u16,
    hardware_id: u32,
    vector: u32,
) -> Result<(u64, u32), &'static str> {
    let translater = its::translater()
        .ok_or("MSI-X on aarch64 needs a GICv3 ITS, which the machine has none of")?;
    let cpu = crate::cpu::all()
        .iter()
        .position(|cpu| cpu.hardware_id == hardware_id)
        .ok_or("no CPU has the hardware ID")?;
    let (frame, processor) =
        gic::redistributor_of(cpu).ok_or("the CPU's redistributor is not set up")?;
    let device = setup::device_id(requester)
        .ok_or("the host's msi-map names no ITS device for the function")?;
    its::map(device, u32::from(entry), vector, cpu, frame, processor)?;
    Ok((translater, u32::from(entry)))
}

/// QEMU's `virt` machine has no device to report a status to: the console's line says it (`exit`).
pub fn report_exit(status: i32) {
    let _ = status;
}

/// Turn the machine off through PSCI's `SYSTEM_OFF`, which QEMU, Firecracker and Cloud Hypervisor stop on.
pub fn power_off() {
    psci::system_off();
}

/// Reset the machine through PSCI's `SYSTEM_RESET`.
pub fn reset() {
    psci::system_reset();
}
