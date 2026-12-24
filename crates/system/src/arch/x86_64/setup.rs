// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The x86_64 steps of booting, which `kernel_main` takes in turn: the CPU's own state, PVH's start information, the APIC, the CPUs the ACPI tables list, and the ACPI power button and the serial console's input.

use super::{apic, exceptions, gdt};
use crate::boot_info::{self, BootInfo};
use crate::{acpi, console, cpu, kprintln, power};
use alloc::vec::Vec;

/// Make the boot CPU's own state usable before anything else runs: FSGSBASE, for the CPU's data and thread-locals, and the exception handlers.
pub fn prepare() -> Result<(), &'static str> {
    super::enable_fsgsbase()?;
    exceptions::init();
    Ok(())
}

/// What the boot loader said of the machine, from `handoff`, the PVH start information's physical address.
///
/// # Safety
/// `handoff` must be what the boot code received.
pub unsafe fn boot_info(handoff: usize) -> Result<BootInfo, &'static str> {
    // SAFETY: Upheld by the caller.
    unsafe { boot_info::read(handoff) }
}

/// Set up the boot CPU's interrupts: its descriptor table and the stacks it takes them on, and its local APIC, the legacy PIC silenced.
pub fn start_interrupts() -> Result<(), &'static str> {
    gdt::init()?;
    apic::disable_legacy_pic();
    apic::init()
}

/// The CPUs' x2APIC IDs, as the ACPI tables list them: the boot CPU first, then every core's first thread before any second, so that threads placed on CPUs in turn, as shards' owners are, take a core each before any shares one, however the MADT lists them; said, with which are a core's hyperthreads, so that a serial log says how its work was placed.
pub fn cpus(info: &BootInfo) -> Result<Vec<u32>, &'static str> {
    // SAFETY: The ACPI tables are below 4 GiB, which is identity-mapped.
    unsafe { acpi::init(info.rsdp) }?;
    let mut hardware_ids = acpi::cpus()?;
    let boot_apic_id = apic::id();
    let Some(boot_position) = hardware_ids.iter().position(|&id| id == boot_apic_id) else {
        return Err("the MADT does not list the boot CPU");
    };
    hardware_ids.swap(0, boot_position);
    let thread_bits = super::thread_bits();
    if let Some(bits) = thread_bits.filter(|&bits| bits > 0) {
        let boot = hardware_ids[0];
        hardware_ids.sort_by_key(|&id| (id & ((1 << bits) - 1), id >> bits));
        let at = hardware_ids
            .iter()
            .position(|&id| id == boot)
            .expect("the boot CPU is listed");
        hardware_ids[..=at].rotate_right(1);
    }
    let cores = match thread_bits {
        Some(bits) => alloc::format!(
            "; {} a core, cores {:?}",
            match 1u32 << bits {
                1 => alloc::string::String::from("1 thread"),
                threads => alloc::format!("{threads} threads"),
            },
            hardware_ids.iter().map(|id| id >> bits).collect::<Vec<_>>()
        ),
        None => alloc::string::String::new(),
    };
    kprintln!(
        "base-kernel: {} CPUs, x2APIC IDs {hardware_ids:?}{cores}",
        hardware_ids.len()
    );
    Ok(hardware_ids)
}

/// The platform's devices the kernel keeps for itself, on the boot CPU, which takes their interrupts: the ACPI power button, and the serial console's input, for Ctrl-C.
pub fn start_platform() {
    power::init();
    if let Err(message) = console::enable_input() {
        kprintln!("base-kernel: console input: {message}; Ctrl-C does nothing");
    }
}

/// Make an application processor's own state usable, as `prepare` and `start_interrupts` make the boot CPU's, and enter its data, entry `index`.
pub fn prepare_application_processor(index: usize) -> Result<(), &'static str> {
    super::enable_fsgsbase()?;
    // SAFETY: `index` is this CPU's entry, and FSGSBASE is enabled.
    unsafe { cpu::enter(&cpu::all()[index]) };
    exceptions::load();
    gdt::init()?;
    apic::init()
}
