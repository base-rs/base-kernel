// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The aarch64 steps of booting, which `kernel_main` takes in turn: the exception vectors; the device tree, for the memory map, the command line, PSCI, the timer, the wall clock, the GIC and the CPUs; and each CPU's GIC redistributor and interface.

use super::{exceptions, gic, psci, timer};
use crate::boot_info::{BootInfo, MemoryRegion};
use crate::{cpu, kprintln};
use alloc::vec::Vec;
use base_kernel_devicetree::{Conduit, DeviceTree, Gic, Region};
use core::sync::atomic::{AtomicU64, Ordering};

/// The device tree's physical address, as the boot code received it in `x0`: stored before `kernel_main`, so that the console can find its UART first.
#[unsafe(no_mangle)]
pub static BOOT_DEVICE_TREE: AtomicU64 = AtomicU64::new(0);

/// The memory map, as the device tree gives it: its RAM, less what must be left as it is.
const REGIONS: usize = 64;
static MEMORY_MAP: crate::BootCell<[MemoryRegion; REGIONS]> =
    crate::BootCell::new([MemoryRegion::new(0, 0, 0); REGIONS]);

/// The device tree, as the boot code received it.
pub(super) fn tree() -> Result<DeviceTree<'static>, &'static str> {
    // SAFETY: The boot code stored the device tree's address, which the identity map maps as RAM, and nothing changes it.
    unsafe { DeviceTree::from_address(BOOT_DEVICE_TREE.load(Ordering::Relaxed) as usize) }
        .map_err(|_| "the boot code was given no device tree it can read")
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
                gic.its.first().map(|its| its.region.address),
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

/// Set up the GIC: its registers mapped, its distributor and ITS, and the boot CPU's redistributor and interface.
pub fn start_interrupts() -> Result<(), &'static str> {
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

/// The CPUs' hardware IDs, their MPIDRs' affinity fields, as the device tree lists them, the boot CPU first; said, so that a serial log says how many there were.
pub fn cpus(info: &BootInfo) -> Result<Vec<u32>, &'static str> {
    let _ = info;
    let tree = tree()?;
    let mut hardware_ids: Vec<u32> = tree
        .cpus()
        .iter()
        .map(|cpu| super::affinity(cpu.id))
        .collect();
    let boot = super::hardware_id();
    match hardware_ids.iter().position(|&id| id == boot) {
        Some(position) => hardware_ids[..=position].rotate_right(1),
        None => return Err("the device tree does not list the boot CPU"),
    }
    kprintln!(
        "base-kernel: {} CPUs, MPIDR affinities {:x?}",
        hardware_ids.len(),
        hardware_ids
    );
    Ok(hardware_ids)
}

/// The platform's devices the kernel keeps for itself: none yet on aarch64, whose console's input and power button are still to come.
pub fn start_platform() {}

/// Make an application processor's own state usable, as `prepare` and `start_interrupts` make the boot CPU's, and enter its data, entry `index`.
pub fn prepare_application_processor(index: usize) -> Result<(), &'static str> {
    exceptions::load();
    // SAFETY: `index` is this CPU's entry; `TPIDR_EL1` is always usable.
    unsafe { cpu::enter(&cpu::all()[index]) };
    gic::init_cpu(index)
}
