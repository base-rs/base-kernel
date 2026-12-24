// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The ACPI tables the kernel reads: here, what either architecture does, the root pointer, the tables it lists, the entries of a table like the MADT, and the MCFG's PCI configuration space; on x86_64 the MADT's APICs and the FADT's power management (`x86_64`); on aarch64 the MADT's GIC and CPUs, the GTDT's timer, the SPCR's console, the IORT's MSI device IDs and the FADT's PSCI conduit (`aarch64`).

use crate::drivers::pci::PciSegment;
use alloc::vec::Vec;
use core::ptr::read_unaligned;
use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_arch = "aarch64")]
mod aarch64;
#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "aarch64")]
pub use aarch64::*;
#[cfg(target_arch = "x86_64")]
pub use x86_64::*;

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

/// Find the ACPI root pointer: `rsdp` from the boot information, or on x86_64 the BIOS area, where QEMU's firmware places it.
///
/// # Safety
/// The tables must be identity-mapped, and `rsdp`, if nonzero, the root pointer's address.
pub unsafe fn init(rsdp: u64) -> Result<(), &'static str> {
    let rsdp = if rsdp != 0 {
        rsdp
    } else if cfg!(target_arch = "aarch64") {
        return Err("no ACPI root pointer");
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

/// The addresses of the tables the root table lists: the XSDT's, or else the RSDT's.
fn tables() -> impl Iterator<Item = u64> {
    let rsdp = ROOT.load(Ordering::Relaxed);
    // SAFETY: `init` checked the root pointer; the firmware's tables are identity-mapped and read without assuming alignment.
    let (table, entry_size, entries) = unsafe {
        let root = (rsdp != 0).then(|| read_unaligned(rsdp as *const Rsdp));
        match root {
            Some(root) => {
                let (table, entry_size) = if root.revision >= 2 && root.xsdt != 0 {
                    (root.xsdt, 8)
                } else {
                    (u64::from(root.rsdt), 4)
                };
                let header = read_unaligned(table as *const Header);
                let entries =
                    (header.length as usize).saturating_sub(size_of::<Header>()) / entry_size;
                (table, entry_size, entries)
            }
            None => (0, 4, 0),
        }
    };
    (0..entries).map(move |index| {
        let entry = table + size_of::<Header>() as u64 + (index * entry_size) as u64;
        // SAFETY: Within the root table.
        unsafe {
            if entry_size == 8 {
                read_unaligned(entry as *const u64)
            } else {
                u64::from(read_unaligned(entry as *const u32))
            }
        }
    })
}

/// A table's signature.
fn signature(table: u64) -> [u8; 4] {
    // SAFETY: `table` came from `tables`, or the FADT.
    unsafe { read_unaligned(table as *const Header) }.signature
}

/// The address of the table with this signature, if ACPI has one.
fn find(signature: &[u8; 4]) -> Option<u64> {
    tables().find(|&address| self::signature(address) == *signature)
}

/// The signatures of every table the root lists, for a message.
pub fn signatures() -> alloc::string::String {
    tables()
        .map(|table| {
            signature(table)
                .map(char::from)
                .iter()
                .collect::<alloc::string::String>()
        })
        .collect::<alloc::vec::Vec<_>>()
        .join(" ")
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
                windows: [None; 2],
            }
        })
        .collect()
}
