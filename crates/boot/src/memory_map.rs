// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Memory, as PVH's start information describes it (E820's kinds), from UEFI's memory map once boot services have exited: what UEFI's boot services and the loader used is RAM again, ACPI's tables keep their kinds, runtime services' memory and the firmware's reservations that are write-back RAM are RAM the firmware keeps (`FIRMWARE`), which aarch64's kernel maps as normal memory, as Linux does, so that what it reads there is cached and read unaligned, and the rest, devices' and the loader's own reservations, is reserved.

/// A region, as the kernel's `boot_info::MemoryRegion` reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Region {
    pub address: u64,
    pub size: u64,
    pub kind: u32,
    pub reserved: u32,
}

pub const RAM: u32 = 1;
pub const RESERVED: u32 = 2;
pub const ACPI: u32 = 3;
pub const ACPI_NVS: u32 = 4;
/// RAM the firmware keeps, which the kernel never allocates: its `MemoryRegion::RESERVED_RAM`, a kind E820 has none of.
pub const FIRMWARE: u32 = 0x1000;

/// UEFI's memory types (UEFI 2.10, section 7.2.1) that become RAM: the loader's code and data, boot services' code and data, and conventional memory.
const UEFI_RAM: [u32; 5] = [1, 2, 3, 4, 7];
const UEFI_ACPI_RECLAIM: u32 = 9;
const UEFI_ACPI_NVS: u32 = 10;
/// UEFI's types of the firmware's own memory: reserved, and runtime services' code and data.
const UEFI_FIRMWARE: [u32; 3] = [0, 5, 6];
/// A region's attribute that it may be cached write-back (`EFI_MEMORY_WB`), as RAM may.
const WRITE_BACK: u64 = 1 << 3;
const PAGE_SIZE: u64 = 4096;

/// The kind of memory of UEFI's type `uefi`, of attributes `attribute`.
pub fn kind(uefi: u32, attribute: u64) -> u32 {
    match uefi {
        UEFI_ACPI_RECLAIM => ACPI,
        UEFI_ACPI_NVS => ACPI_NVS,
        uefi if UEFI_RAM.contains(&uefi) => RAM,
        uefi if UEFI_FIRMWARE.contains(&uefi) && attribute & WRITE_BACK != 0 => FIRMWARE,
        _ => RESERVED,
    }
}

/// Write UEFI's `entries`, each its start, its pages, its type and its attributes, into `regions`, in order of address, adjacent regions of a kind merged; returns how many were written. Without allocating, since boot services have exited. Regions are merged as they come, and once sorted, since merging may join three; those beyond `regions` are left out, the highest first.
pub fn convert(
    entries: impl Iterator<Item = (u64, u64, u32, u64)>,
    regions: &mut [Region],
) -> usize {
    let mut count = 0;
    for (address, pages, uefi, attribute) in entries {
        let region = Region {
            address,
            size: pages.saturating_mul(PAGE_SIZE),
            kind: kind(uefi, attribute),
            reserved: 0,
        };
        if region.size == 0 {
            continue;
        }
        // Into an adjacent region of its kind, if there is one, so that what merges takes no room.
        if let Some(adjacent) = regions[..count].iter_mut().find(|other| {
            other.kind == region.kind
                && (other.address + other.size == region.address
                    || region.address + region.size == other.address)
        }) {
            adjacent.address = adjacent.address.min(region.address);
            adjacent.size += region.size;
            continue;
        }
        if count < regions.len() {
            regions[count] = region;
            count += 1;
        } else if let Some(highest) = regions.iter_mut().max_by_key(|region| region.address)
            && highest.address > region.address
        {
            *highest = region;
        }
    }
    let regions = &mut regions[..count];
    regions.sort_unstable_by_key(|region| region.address);
    let mut merged: usize = 0;
    for index in 0..regions.len() {
        let region = regions[index];
        match merged.checked_sub(1).map(|last| &mut regions[last]) {
            Some(last)
                if last.kind == region.kind && last.address + last.size == region.address =>
            {
                last.size += region.size;
            }
            _ => {
                regions[merged] = region;
                merged += 1;
            }
        }
    }
    merged
}

#[cfg(test)]
mod tests;
