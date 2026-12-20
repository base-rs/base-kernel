// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The ACPI tables the kernel reads: the MADT's CPUs, I/O APICs and interrupt source overrides, the MCFG's PCI configuration space, and the FADT's power management registers, with the soft-off sleep type from the DSDT.

use crate::arch::ioapic::Trigger;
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

/// The I/O APICs in the MADT: each one's register address and first global system interrupt.
pub fn io_apics() -> Vec<(u64, u32)> {
    let Some(madt) = find(b"APIC") else {
        return Vec::new();
    };
    entries(madt, 8)
        .filter(|&(kind, _)| kind == 1)
        // SAFETY: Each entry lies within the MADT. I/O APIC: ID, reserved, address, base.
        .map(|(_, entry)| unsafe {
            (
                u64::from(read_unaligned((entry + 4) as *const u32)),
                read_unaligned((entry + 8) as *const u32),
            )
        })
        .collect()
}

/// The global system interrupt that ISA IRQ `irq` is, and how it is triggered, if an interrupt source override in the MADT says; what it leaves to the bus's convention is `conforming`'s.
pub fn isa_override(irq: u8, conforming: Trigger) -> Option<(u32, Trigger)> {
    let madt = find(b"APIC")?;
    entries(madt, 8)
        // SAFETY: Each entry lies within the MADT. Interrupt source override: bus (0 for ISA), source, GSI, flags.
        .find(|&(kind, entry)| unsafe {
            kind == 2
                && read_unaligned((entry + 2) as *const u8) == 0
                && read_unaligned((entry + 3) as *const u8) == irq
        })
        .map(|(_, entry)| {
            // SAFETY: As above.
            let (gsi, flags) = unsafe {
                (
                    read_unaligned((entry + 4) as *const u32),
                    read_unaligned((entry + 8) as *const u16),
                )
            };
            // Polarity in bits 0 and 1, and trigger mode in bits 2 and 3: 1 high or edge, 3 low or level, 0 the bus's convention.
            let trigger = Trigger {
                active_low: match flags & 3 {
                    1 => false,
                    3 => true,
                    _ => conforming.active_low,
                },
                level: match flags >> 2 & 3 {
                    1 => false,
                    3 => true,
                    _ => conforming.level,
                },
            };
            (gsi, trigger)
        })
}

/// The FADT's power management registers, as I/O ports.
#[derive(Clone, Copy, Debug)]
pub struct Fadt {
    /// The interrupt the SCI is wired to: an ISA IRQ below 16, and otherwise a global system interrupt.
    pub sci: u16,
    /// Where to write `acpi_enable` to move from legacy to ACPI mode, if the firmware has a legacy mode.
    pub smi_command: u16,
    pub acpi_enable: u8,
    /// The PM1 event blocks (status, then enable registers, each half of `pm1_event_length`), and control blocks; zero for an absent `b` block.
    pub pm1a_event: u16,
    pub pm1b_event: u16,
    pub pm1a_control: u16,
    pub pm1b_control: u16,
    pub pm1_event_length: u8,
    /// The general-purpose event blocks (status, then enable registers, each half of its length), and their lengths; zero for an absent block.
    pub gpe0: u16,
    pub gpe0_length: u8,
    pub gpe1: u16,
    pub gpe1_length: u8,
    /// Whether the power button is the fixed-feature one, rather than a device that AML methods drive.
    pub fixed_power_button: bool,
    /// For hardware-reduced ACPI, which has no PM1 blocks, the sleep control register, which soft-off writes instead.
    pub sleep_control: Option<Register>,
    /// The DSDT's address.
    pub dsdt: u64,
}

/// A register a generic address names: in I/O space, or in memory, which the identity map covers below 4 GiB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Register {
    Port(u16),
    Memory(u64),
}

impl Register {
    /// Write a byte to it.
    pub fn write(self, value: u8) {
        match self {
            Register::Port(port) => crate::arch::outb(port, value),
            // SAFETY: A register ACPI names, below 4 GiB, which the identity map covers.
            Register::Memory(address) => unsafe {
                core::ptr::write_volatile(address as *mut u8, value)
            },
        }
    }
}

/// The FADT, if ACPI has one with fixed-hardware power management in I/O space, or hardware-reduced ACPI with a sleep control register; `None` otherwise.
pub fn fadt() -> Option<Fadt> {
    let table = find(b"FACP")?;
    // SAFETY: Fields within the FADT's length, which is checked for the extended ones.
    unsafe {
        let length = read_unaligned(table as *const Header).length as u64;
        let byte = |offset: u64| read_unaligned((table + offset) as *const u8);
        let word = |offset: u64| read_unaligned((table + offset) as *const u16);
        let double = |offset: u64| read_unaligned((table + offset) as *const u32);
        let quad = |offset: u64| {
            if offset + 8 <= length {
                read_unaligned((table + offset) as *const u64)
            } else {
                0
            }
        };
        let flags = double(112);
        const FLAG_POWER_BUTTON: u32 = 1 << 4;
        const FLAG_HARDWARE_REDUCED: u32 = 1 << 20;
        let hardware_reduced = length >= 116 && flags & FLAG_HARDWARE_REDUCED != 0;
        // The sleep control register's generic address (ACPI 5.0): its address space, then its address; I/O (1) or memory (0) below 4 GiB.
        let sleep_control = (hardware_reduced && length >= 256)
            .then(|| (byte(244), quad(248)))
            .and_then(|(space, address)| match (space, address) {
                (_, 0) => None,
                (1, port) if port <= 0xFFFF => Some(Register::Port(port as u16)),
                (0, address) if address < 1 << 32 => Some(Register::Memory(address)),
                _ => None,
            });
        // The extended block's address if it is in I/O space (address space 1) and nonzero, which supersedes the 32-bit one.
        let block = |legacy: u64, extended: u64| -> u16 {
            match quad(extended + 4) {
                port if port != 0 && extended + 12 <= length && byte(extended) == 1 => port as u16,
                _ => double(legacy) as u16,
            }
        };
        let fadt = Fadt {
            sci: word(46),
            smi_command: double(48) as u16,
            acpi_enable: byte(52),
            pm1a_event: block(56, 148),
            pm1b_event: block(60, 160),
            pm1a_control: block(64, 172),
            pm1b_control: block(68, 184),
            pm1_event_length: byte(88),
            gpe0: double(80) as u16,
            gpe0_length: byte(92),
            gpe1: double(84) as u16,
            gpe1_length: byte(93),
            fixed_power_button: flags & FLAG_POWER_BUTTON == 0 && !hardware_reduced,
            sleep_control,
            dsdt: match quad(140) {
                0 => u64::from(double(40)),
                address => address,
            },
        };
        if hardware_reduced {
            return sleep_control.is_some().then_some(fadt);
        }
        (fadt.pm1a_event != 0 && fadt.pm1a_control != 0).then_some(fadt)
    }
}

/// The soft-off sleep types for PM1a and PM1b control, from the `\_S5` package in the DSDT at `dsdt`, or else in an SSDT, if one defines it in the usual form, as QEMU's DSDT does: found by scanning the AML, without interpreting it, for a name `_S5_` defined as a package whose first two elements are integer constants, of which the low bytes are taken. A definition computed by a method is not found.
pub fn soft_off(dsdt: u64) -> Option<(u8, u8)> {
    core::iter::once(dsdt)
        .chain(tables().filter(|&table| signature(table) == *b"SSDT"))
        .find_map(sleep_package)
}

/// The `\_S5` package's sleep types in the AML of the table at `table`, if it defines one.
fn sleep_package(table: u64) -> Option<(u8, u8)> {
    let dsdt = table;
    // SAFETY: The DSDT, identity-mapped, within its own length.
    let aml = unsafe {
        let length = read_unaligned(dsdt as *const Header).length as usize;
        core::slice::from_raw_parts(
            (dsdt as usize + size_of::<Header>()) as *const u8,
            length.checked_sub(size_of::<Header>())?,
        )
    };
    aml.windows(4)
        .enumerate()
        .filter(|&(_, name)| name == b"_S5_")
        .find_map(|(at, _)| sleep_types(aml, at))
}

/// The first two integers of the package that the name at `at` defines, if a name operator (with or without the root prefix) precedes it and a package follows.
fn sleep_types(aml: &[u8], at: usize) -> Option<(u8, u8)> {
    const NAME: u8 = 0x08;
    const ROOT: u8 = b'\\';
    const PACKAGE: u8 = 0x12;
    match &aml[..at] {
        [.., NAME] | [.., NAME, ROOT] => {}
        _ => return None,
    }
    let rest = aml.get(at + 4..)?;
    let (&PACKAGE, rest) = rest.split_first()? else {
        return None;
    };
    // The package length takes as many bytes after the first as its top two bits say; then the number of elements.
    let (&lead, rest) = rest.split_first()?;
    let mut rest = rest.get(usize::from(lead >> 6) + 1..)?;
    let mut integer = || -> Option<u8> {
        let (&op, tail) = rest.split_first()?;
        let (value, tail) = match op {
            // Zero and One.
            0x00 | 0x01 => (op, tail),
            // Byte, word and double word constants, little-endian.
            0x0A => (*tail.first()?, tail.get(1..)?),
            0x0B => (*tail.first()?, tail.get(2..)?),
            0x0C => (*tail.first()?, tail.get(4..)?),
            _ => return None,
        };
        rest = tail;
        Some(value)
    };
    Some((integer()?, integer()?))
}
