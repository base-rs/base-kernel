// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The ACPI tables the kernel reads: the MADT's list of CPUs, and the MCFG's PCI configuration space.

use alloc::vec::Vec;
use core::ptr::read_unaligned;
use core::sync::atomic::{AtomicU64, Ordering};

#[repr(C, packed)]
struct Rsdp {
    signature: [u8; 8],
    checksum: u8,
    oem: [u8; 6],
    revision: u8,
    rsdt: u32,
    // Revision 2 and later.
    length: u32,
    xsdt: u64,
}

#[repr(C, packed)]
struct Header {
    signature: [u8; 4],
    length: u32,
    revision: u8,
    checksum: u8,
    oem: [u8; 6],
    oem_table: [u8; 8],
    oem_revision: u32,
    creator: u32,
    creator_revision: u32,
}

/// The root pointer's address, found by `init`.
static ROOT: AtomicU64 = AtomicU64::new(0);

/// Find the ACPI root pointer: `rsdp` from the boot information, or the BIOS area, where QEMU's firmware places it.
///
/// # Safety
/// The tables must be identity-mapped, and `rsdp`, if nonzero, the root pointer's address.
pub unsafe fn init(rsdp: u64) -> Result<(), &'static str> {
    let rsdp = if rsdp != 0 {
        rsdp
    } else {
        (0xE_0000..0x10_0000u64)
            .step_by(16)
            // SAFETY: The BIOS area is identity-mapped.
            .find(|&address| unsafe { read_unaligned(address as *const [u8; 8]) } == *b"RSD PTR ")
            .ok_or("no ACPI root pointer")?
    };
    // SAFETY: Upheld by the caller.
    if unsafe { read_unaligned(rsdp as *const Rsdp) }.signature != *b"RSD PTR " {
        return Err("the ACPI root pointer has the wrong signature");
    }
    ROOT.store(rsdp, Ordering::Relaxed);
    Ok(())
}

/// The address of the table with this signature, if ACPI has one.
fn find(signature: &[u8; 4]) -> Option<u64> {
    let rsdp = ROOT.load(Ordering::Relaxed);
    if rsdp == 0 {
        return None;
    }
    // SAFETY: `init` checked the root pointer; the firmware's tables are identity-mapped and read without assuming alignment.
    unsafe {
        let root = read_unaligned(rsdp as *const Rsdp);
        let (table, entry_size) = if root.revision >= 2 && root.xsdt != 0 {
            (root.xsdt, 8)
        } else {
            (u64::from(root.rsdt), 4)
        };
        let header = read_unaligned(table as *const Header);
        let entries = (header.length as usize).saturating_sub(size_of::<Header>()) / entry_size;
        (0..entries)
            .map(|index| {
                let entry = table + size_of::<Header>() as u64 + (index * entry_size) as u64;
                if entry_size == 8 {
                    read_unaligned(entry as *const u64)
                } else {
                    u64::from(read_unaligned(entry as *const u32))
                }
            })
            .find(|&address| read_unaligned(address as *const Header).signature == *signature)
    }
}

/// The variable-length entries after a table's header and `skip` fixed bytes: each entry's type, and the entry's address.
fn entries(table: u64, skip: u64) -> impl Iterator<Item = (u8, u64)> {
    // SAFETY: `table` came from `find`.
    let length = u64::from(unsafe { read_unaligned(table as *const Header) }.length);
    let mut offset = size_of::<Header>() as u64 + skip;
    core::iter::from_fn(move || {
        if offset + 2 > length {
            return None;
        }
        let entry = table + offset;
        // SAFETY: Within the table.
        let (kind, size) = unsafe {
            (
                read_unaligned(entry as *const u8),
                read_unaligned((entry + 1) as *const u8),
            )
        };
        if size < 2 {
            return None;
        }
        offset += u64::from(size);
        Some((kind, entry))
    })
}

/// The x2APIC IDs of the enabled CPUs, in the MADT's order.
pub fn cpus() -> Result<Vec<u32>, &'static str> {
    let madt = find(b"APIC").ok_or("ACPI has no MADT")?;
    // The MADT's header is followed by the local APIC address and flags.
    let cpus: Vec<u32> = entries(madt, 8)
        // SAFETY: Each entry lies within the MADT.
        .filter_map(|(kind, entry)| unsafe {
            match kind {
                // Local APIC: processor ID, APIC ID, flags.
                0 if read_unaligned((entry + 4) as *const u32) & 1 != 0 => {
                    Some(u32::from(read_unaligned((entry + 3) as *const u8)))
                }
                // Local x2APIC: reserved, x2APIC ID, flags, processor UID.
                9 if read_unaligned((entry + 8) as *const u32) & 1 != 0 => {
                    Some(read_unaligned((entry + 4) as *const u32))
                }
                _ => None,
            }
        })
        .collect();
    if cpus.is_empty() {
        return Err("the MADT lists no enabled CPUs");
    }
    Ok(cpus)
}

/// A range of PCI buses whose configuration space is memory-mapped (ECAM).
#[derive(Clone, Copy, Debug)]
pub struct PciSegment {
    pub base: u64,
    pub segment: u16,
    pub first_bus: u8,
    pub last_bus: u8,
}

/// The memory-mapped PCI configuration spaces from the MCFG; empty without one.
pub fn pci_segments() -> Vec<PciSegment> {
    let Some(mcfg) = find(b"MCFG") else {
        return Vec::new();
    };
    // SAFETY: `mcfg` came from `find`.
    let length = u64::from(unsafe { read_unaligned(mcfg as *const Header) }.length);
    // The header is followed by 8 reserved bytes, then 16-byte entries.
    let start = mcfg + size_of::<Header>() as u64 + 8;
    (start..mcfg + length)
        .step_by(16)
        .take_while(|entry| entry + 16 <= mcfg + length)
        // SAFETY: Each entry lies within the MCFG.
        .map(|entry| unsafe {
            PciSegment {
                base: read_unaligned(entry as *const u64),
                segment: read_unaligned((entry + 8) as *const u16),
                first_bus: read_unaligned((entry + 10) as *const u8),
                last_bus: read_unaligned((entry + 11) as *const u8),
            }
        })
        .collect()
}
