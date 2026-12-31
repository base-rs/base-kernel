// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! The aarch64 steps of booting, which `kernel_main` takes in turn: the exception vectors; the device tree, for the memory map, the command line, PSCI, the timer, the wall clock, the GIC and the CPUs; and each CPU's GIC redistributor and interface.
//!
//! Booted through UEFI, by the loader (`crates/boot`), the kernel receives PVH's start information instead, which its magic number tells apart from a device tree's: the memory map and command line from it, and the rest from ACPI's tables (`acpi`), read once the identity map maps them as normal memory, as the GIC is set up (`start_interrupts`); the console, which the SPCR names, is set up then too, writing what was written before it. A machine whose SPCR names no UART the kernel drives, or that has none, as Arm's Base Boot Requirements do not allow, has no console, and says nothing, even of a fault. Without a device tree's PL031, the wall clock is the firmware's, as the loader read it, with the counter's value then.

use super::{exceptions, gic, psci, timer};
use crate::boot_info::{BootInfo, MemoryRegion};
use crate::{cpu, kprintln};
use alloc::vec::Vec;
use base_kernel_devicetree::{Conduit, DeviceTree, Gic, Region};
use core::sync::atomic::{AtomicU64, Ordering};

/// The device tree's physical address, as the boot code received it in `x0`: stored before `kernel_main`, so that the console can find its UART first.
#[unsafe(no_mangle)]
pub static BOOT_DEVICE_TREE: AtomicU64 = AtomicU64::new(0);

/// The memory map, as the device tree gives it: its RAM, less what must be left as it is; or as the UEFI loader gives it (`uefi_boot_info`).
const REGIONS: usize = 512;
static MEMORY_MAP: crate::BootCell<[MemoryRegion; REGIONS]> =
    crate::BootCell::new([MemoryRegion::new(0, 0, 0); REGIONS]);

/// ACPI's root pointer, booted through UEFI; 0 booted with a device tree.
static ACPI_ROOT: AtomicU64 = AtomicU64::new(0);

/// Whether the kernel was booted through UEFI, its machine described by ACPI's tables rather than a device tree.
pub fn booted_through_uefi() -> bool {
    ACPI_ROOT.load(Ordering::Relaxed) != 0
}

/// The device tree, as the boot code received it.
pub(super) fn tree() -> Result<DeviceTree<'static>, &'static str> {
    // SAFETY: The boot code stored the device tree's address, which the identity map maps as RAM, and nothing changes it.
    unsafe { DeviceTree::from_address(BOOT_DEVICE_TREE.load(Ordering::Relaxed) as usize) }
        .map_err(|_| "the boot code was given no device tree it can read")
}

#[cfg(feature = "heap-cache")]
/// The kernel's command line, the device tree's `bootargs`, if the boot code received a tree: borrowed from the tree's memory, which is reserved, and so never part of the heap; the parse of it, and its vectors, freed before this returns.
pub(crate) fn device_tree_command_line() -> Option<&'static [u8]> {
    let tree = tree().ok()?;
    Some(tree.bootargs().unwrap_or(&[]))
}

/// Make the boot CPU's own state usable before anything else runs: its exception vectors.
pub fn prepare() -> Result<(), &'static str> {
    exceptions::init();
    Ok(())
}

/// RAM, from `ram`, as regions of `MemoryRegion::RAM`, and of `MemoryRegion::RESERVED_RAM` where `reserved` overlaps it, into `map`; returns how many.
fn split(ram: &[Region], reserved: &[Region], map: &mut [MemoryRegion]) -> usize {
    let mut count = 0;
    let mut push = |address: u64, end: u64, kind: u32| {
        if end > address && count < map.len() {
            map[count] = MemoryRegion::new(address, end - address, kind);
            count += 1;
        }
    };
    for region in ram {
        let end = region.address.saturating_add(region.size);
        let mut overlapping: Vec<(u64, u64)> = reserved
            .iter()
            .map(|reserved| {
                (
                    reserved.address.max(region.address),
                    reserved.address.saturating_add(reserved.size).min(end),
                )
            })
            .filter(|(start, end)| start < end)
            .collect();
        overlapping.sort_unstable();
        let mut at = region.address;
        for (start, stop) in overlapping {
            push(at, start.max(at), MemoryRegion::RAM);
            push(start.max(at), stop, MemoryRegion::RESERVED_RAM);
            at = at.max(stop);
        }
        push(at, end, MemoryRegion::RAM);
    }
    count
}

/// What the device tree at `handoff` says of the machine: its memory map and command line, and where PSCI, the timer's interrupt, the PL031 and the GIC are, which the later steps use.
///
/// # Safety
/// `handoff` must be what the boot code received, the device tree's address.
pub unsafe fn boot_info(handoff: usize) -> Result<BootInfo, &'static str> {
    BOOT_DEVICE_TREE.store(handoff as u64, Ordering::Relaxed);
    // SAFETY: The boot code maps the handoff as normal memory.
    if unsafe { crate::boot_info::is_start_info(handoff) } {
        // SAFETY: Upheld by the caller.
        return unsafe { uefi_boot_info(handoff) };
    }
    crate::memory::claim_boot_arena();
    let tree = tree()?;
    let ram = tree.memory();
    if ram.is_empty() {
        return Err("the device tree describes no memory");
    }
    let mut reserved: Vec<Region> = tree.reservations().collect();
    reserved.extend(tree.reserved().iter().map(|reserved| reserved.region));
    reserved.push(Region {
        address: handoff as u64,
        size: u64::from(tree.total_size()),
    });
    // SAFETY: Only the boot CPU runs, and nothing has read the map yet.
    let map = unsafe { &mut *MEMORY_MAP.get() };
    let count = split(&ram, &reserved, map);

    if let Some(psci) = tree.psci() {
        psci::use_secure_monitor(psci.conduit == Conduit::Smc);
    }
    if let Some(interrupt) = tree.timer().and_then(|timer| timer.virtual_timer) {
        timer::INTERRUPT.store(interrupt.id(), Ordering::Relaxed);
    }
    // The profiler's, which a kernel built without it leaves alone, as it does a CPU's without the monitors.
    #[cfg(feature = "profiler")]
    if let Some(interrupt) = tree.performance_monitor()
        && crate::profile::has_monitors().is_ok()
    {
        gic::PERFORMANCE_MONITOR.store(interrupt.id(), Ordering::Relaxed);
    }
    if let Some(clock) = tree.rtc() {
        timer::REAL_TIME_CLOCK.store(clock.address, Ordering::Relaxed);
    }
    match tree.interrupt_controller() {
        Some(Gic::V3(gic)) => {
            let redistributors: Vec<(u64, u64)> = gic
                .redistributors
                .iter()
                .map(|region| (region.address, region.size))
                .collect();
            gic::locate(
                gic.distributor.address,
                &redistributors,
                gic.its
                    .first()
                    .map(|its| (its.region.address, its.region.size)),
            );
            // SAFETY: Only the boot CPU runs.
            let maps = unsafe { &mut *MSI_MAPS.get() };
            for host in tree.pci_hosts() {
                for map in host.msi_map {
                    if maps.1 < maps.0.len() {
                        maps.0[maps.1] = MsiMap {
                            segment: host.domain as u16,
                            requester: map.requester_id_base,
                            device: map.msi_base,
                            length: map.length,
                        };
                        maps.1 += 1;
                    }
                }
            }
        }
        Some(Gic::V2(_)) => return Err("the machine's GIC is a GICv2; the kernel drives GICv3"),
        None => return Err("the device tree names no interrupt controller"),
    }
    Ok(BootInfo {
        memory_map: &map[..count],
        command_line: tree.bootargs().unwrap_or(&[]),
        rsdp: 0,
    })
}

/// What the UEFI loader's start information at `handoff` says: the command line, ACPI's root pointer, kept for `read_acpi`, the firmware's clock, and the memory map, its RAM as RAM, and as normal memory never allocated, `RESERVED_RAM`, ACPI's tables, the RAM the firmware keeps and the start information itself; the rest, devices', is device memory.
///
/// # Safety
/// `handoff` must be the start information the loader wrote.
unsafe fn uefi_boot_info(handoff: usize) -> Result<BootInfo, &'static str> {
    // SAFETY: Upheld by the caller.
    let (info, span) = unsafe {
        (
            crate::boot_info::read(handoff)?,
            crate::boot_info::start_info_span(handoff),
        )
    };
    if info.rsdp == 0 {
        return Err("booted through UEFI, but the loader found no ACPI tables");
    }
    // SAFETY: As above.
    if let Some(clock) = unsafe { crate::boot_info::wall_clock(handoff) } {
        timer::set_firmware_clock(clock);
    }
    ACPI_ROOT.store(info.rsdp, Ordering::Relaxed);
    // SAFETY: Only the boot CPU runs, and nothing has read the map yet.
    let map = unsafe { &mut *MEMORY_MAP.get() };
    let mut count = 0;
    let regions = info
        .memory_map
        .iter()
        .filter_map(|region| match region.kind {
            MemoryRegion::RAM => Some(*region),
            // ACPI's reclaimable tables and its non-volatile storage, E820's kinds 3 and 4, and the RAM the firmware keeps, as the loader names it, runtime services' and reserved write-back memory.
            3 | 4 | MemoryRegion::RESERVED_RAM => Some(MemoryRegion::new(
                region.address,
                region.size,
                MemoryRegion::RESERVED_RAM,
            )),
            _ => None,
        })
        .chain(core::iter::once(MemoryRegion::new(
            handoff as u64 & !0xFFF,
            (span + (handoff as u64 & 0xFFF)).next_multiple_of(4096),
            MemoryRegion::RESERVED_RAM,
        )));
    for region in regions {
        if count == map.len() {
            return Err("the UEFI loader's memory map has too many regions");
        }
        map[count] = region;
        count += 1;
    }
    Ok(BootInfo {
        memory_map: &map[..count],
        command_line: info.command_line,
        rsdp: info.rsdp,
    })
}

/// What ACPI's tables say of the machine, booted through UEFI: the console, from the SPCR, set up first, so that what was written before it is seen; PSCI's conduit, from the FADT; the virtual timer's interrupt, from the GTDT; the GIC, from the MADT; and how PCI functions' requester IDs are the ITS's device IDs, from the IORT.
fn read_acpi() -> Result<(), &'static str> {
    // SAFETY: The root pointer the loader found, in memory the identity map maps as normal memory, as `uefi_boot_info` made it.
    unsafe { crate::acpi::init(ACPI_ROOT.load(Ordering::Relaxed))? };
    if let Some((uart, base, interrupt)) = crate::acpi::console() {
        crate::memory::map_device(base, 4096)?;
        // SAFETY: The SPCR names the UART's registers there, just mapped as device memory; on the boot CPU alone. Its interrupt is taken as level-triggered, as QEMU's and SBSA's UARTs are: the SPCR names no trigger, which the DSDT's `_CRS` for the UART gives, which the kernel does not read, so that a UART signalling by edges, as Firecracker's 16550 does, would need it.
        unsafe { super::serial::set_up(uart, base as usize, interrupt.map(|id| (id, true))) };
    }
    kprintln!(
        "base-kernel: booted through UEFI; ACPI's tables: {}",
        crate::acpi::signatures()
    );
    match timer::firmware_clock() {
        Some(seconds) => {
            kprintln!("base-kernel: the firmware's clock said {seconds} s since the Unix epoch")
        }
        None => kprintln!(
            "base-kernel: the loader passed no clock of the firmware's, so there is no wall clock"
        ),
    }
    match crate::acpi::psci_uses_hvc() {
        Some(hvc) => psci::use_secure_monitor(!hvc),
        None => kprintln!(
            "base-kernel: the FADT says the firmware has no PSCI, which starts CPUs and powers the machine off"
        ),
    }
    if let Some(interrupt) = crate::acpi::virtual_timer() {
        timer::INTERRUPT.store(interrupt, Ordering::Relaxed);
    }
    #[cfg(feature = "profiler")]
    if let Some(interrupt) = crate::acpi::performance_monitor()
        && crate::profile::has_monitors().is_ok()
    {
        gic::PERFORMANCE_MONITOR.store(interrupt, Ordering::Relaxed);
    }
    let gic = crate::acpi::gic()?;
    // Version 0 leaves it to the GIC's own registers to say.
    if !matches!(gic.version, 0 | 3 | 4) {
        return Err("the machine's GIC is not a GICv3 or GICv4; the kernel drives GICv3");
    }
    // The MADT gives the ITS's address alone, its size the architecture's.
    gic::locate(
        gic.distributor,
        &gic.redistributors,
        gic.its.map(|its| (its, 0)),
    );
    // SAFETY: Only the boot CPU runs.
    let maps = unsafe { &mut *MSI_MAPS.get() };
    for map in crate::acpi::msi_maps() {
        if maps.1 < maps.0.len() {
            maps.0[maps.1] = MsiMap {
                segment: map.segment,
                requester: map.requester,
                device: map.device,
                length: map.length,
            };
            maps.1 += 1;
        }
    }
    Ok(())
}

/// Set up the GIC: what ACPI's tables say of the machine first, booted through UEFI (`read_acpi`); then the GIC's registers mapped, its distributor and ITS, and the boot CPU's redistributor and interface.
pub fn start_interrupts() -> Result<(), &'static str> {
    if booted_through_uefi() {
        read_acpi()?;
    }
    gic::map_registers()?;
    gic::init_distributor()?;
    gic::init_cpu(0)
}

/// A PCI host's `msi-map` entry: in segment `segment`, requester IDs from `requester`, `length` of them, are ITS devices from `device`.
#[derive(Clone, Copy)]
struct MsiMap {
    segment: u16,
    requester: u32,
    device: u32,
    length: u32,
}

/// The PCI hosts' `msi-map` entries, up to 16, and how many.
static MSI_MAPS: crate::BootCell<([MsiMap; 16], usize)> = crate::BootCell::new((
    [MsiMap {
        segment: 0,
        requester: 0,
        device: 0,
        length: 0,
    }; 16],
    0,
));

/// The ITS device ID of the PCI function `requester`, as its host's `msi-map` maps its requester ID; its requester ID itself, without one, as Linux takes it.
pub fn device_id(requester: crate::drivers::pci::Requester) -> Option<u32> {
    // SAFETY: Written on the boot CPU before other CPUs start, and only read after.
    let (maps, count) = unsafe { &*MSI_MAPS.get() };
    let maps = &maps[..*count];
    let id = u32::from(requester.id);
    if !maps.iter().any(|map| map.segment == requester.segment) {
        return Some(id);
    }
    maps.iter()
        .filter(|map| map.segment == requester.segment)
        .find(|map| (map.requester..map.requester.saturating_add(map.length)).contains(&id))
        .map(|map| map.device + (id - map.requester))
}

/// The CPUs' hardware IDs, their MPIDRs' affinity fields, as the device tree, or booted through UEFI the MADT, lists them, the boot CPU first; said, so that a serial log says how many there were.
pub fn cpus(info: &BootInfo) -> Result<Vec<u32>, &'static str> {
    let _ = info;
    let mpidrs: Vec<u64> = if booted_through_uefi() {
        crate::acpi::cpus()?
    } else {
        tree()?.cpus().iter().map(|cpu| cpu.id).collect()
    };
    let mut hardware_ids: Vec<u32> = mpidrs.into_iter().map(super::affinity).collect();
    let boot = super::hardware_id();
    match hardware_ids.iter().position(|&id| id == boot) {
        Some(position) => hardware_ids[..=position].rotate_right(1),
        None => return Err("the firmware's list of CPUs does not include the boot CPU"),
    }
    kprintln!(
        "base-kernel: {} CPUs, MPIDR affinities {:x?}",
        hardware_ids.len(),
        hardware_ids
    );
    Ok(hardware_ids)
}

/// The platform's devices the kernel keeps for itself, on the boot CPU, which takes their interrupts: the serial console's input, for Ctrl-C; the power button is still to come on aarch64.
pub fn start_platform() {
    if let Err(message) = crate::console::enable_input() {
        kprintln!("base-kernel: console input: {message}; Ctrl-C does nothing");
    }
}

/// Make an application processor's own state usable, as `prepare` and `start_interrupts` make the boot CPU's, and enter its data, entry `index`.
pub fn prepare_application_processor(index: usize) -> Result<(), &'static str> {
    exceptions::load();
    // SAFETY: `index` is this CPU's entry; `TPIDR_EL1` is always usable.
    unsafe { cpu::enter(&cpu::all()[index]) };
    gic::init_cpu(index)
}
