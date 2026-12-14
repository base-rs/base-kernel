//! The ACPI tables the kernel reads: the MADT's list of CPUs.

use alloc::vec::Vec;
use core::ptr::read_unaligned;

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

/// The x2APIC IDs of the enabled CPUs, in the MADT's order.
///
/// # Safety
/// `rsdp` must be the address of the ACPI root pointer from the boot information, with the tables it reaches identity-mapped.
pub unsafe fn cpus(rsdp: u64) -> Result<Vec<u32>, &'static str> {
    // Without one from the boot information, search the BIOS area, where QEMU's firmware places it.
    let rsdp = if rsdp != 0 {
        rsdp
    } else {
        (0xE_0000..0x10_0000u64)
            .step_by(16)
            // SAFETY: The BIOS area is identity-mapped.
            .find(|&address| unsafe { read_unaligned(address as *const [u8; 8]) } == *b"RSD PTR ")
            .ok_or("no ACPI root pointer")?
    };
    // SAFETY: Upheld by the caller; the firmware's tables are read without assuming alignment.
    unsafe {
        let root = read_unaligned(rsdp as *const Rsdp);
        if root.signature != *b"RSD PTR " {
            return Err("the ACPI root pointer has the wrong signature");
        }
        let (table, entry_size) = if root.revision >= 2 && root.xsdt != 0 {
            (root.xsdt, 8)
        } else {
            (u64::from(root.rsdt), 4)
        };
        let header = read_unaligned(table as *const Header);
        let entries = (header.length as usize - size_of::<Header>()) / entry_size;
        let madt = (0..entries)
            .map(|index| {
                let entry = table + size_of::<Header>() as u64 + (index * entry_size) as u64;
                if entry_size == 8 {
                    read_unaligned(entry as *const u64)
                } else {
                    u64::from(read_unaligned(entry as *const u32))
                }
            })
            .find(|&address| read_unaligned(address as *const Header).signature == *b"APIC")
            .ok_or("ACPI has no MADT")?;

        let length = read_unaligned(madt as *const Header).length as u64;
        // The MADT's header is followed by the local APIC address and flags, then variable-length entries.
        let mut offset = size_of::<Header>() as u64 + 8;
        let mut cpus = Vec::new();
        while offset + 2 <= length {
            let entry = madt + offset;
            let kind = read_unaligned(entry as *const u8);
            let size = u64::from(read_unaligned((entry + 1) as *const u8));
            if size < 2 {
                break;
            }
            match kind {
                // Local APIC: processor ID, APIC ID, flags.
                0 if read_unaligned((entry + 4) as *const u32) & 1 != 0 => {
                    cpus.push(u32::from(read_unaligned((entry + 3) as *const u8)));
                }
                // Local x2APIC: reserved, x2APIC ID, flags, processor UID.
                9 if read_unaligned((entry + 8) as *const u32) & 1 != 0 => {
                    cpus.push(read_unaligned((entry + 4) as *const u32));
                }
                _ => {}
            }
            offset += size;
        }
        if cpus.is_empty() {
            return Err("the MADT lists no enabled CPUs");
        }
        Ok(cpus)
    }
}
