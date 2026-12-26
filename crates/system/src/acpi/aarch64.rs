// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The ACPI tables only aarch64 reads, as UEFI firmware describes an Arm server (Arm's Base Boot Requirements): the MADT's GIC distributor, redistributors, ITS and CPU interfaces (ACPI 6.5, section 5.2.12.14 to 5.2.12.18), the GTDT's virtual timer (5.2.25), the SPCR's console (Microsoft's Serial Port Console Redirection Table), the IORT's mapping of PCI requester IDs to ITS device IDs (Arm DEN 0049), and the FADT's PSCI conduit (5.2.9, its Arm boot architecture flags).

use super::{Header, entries, find};
use crate::arch::serial::Uart;
use alloc::vec::Vec;
use core::ptr::read_unaligned;

/// The MADT's entries: a CPU's GIC interface, the distributor, a redistributor range, and an ITS.
const GICC: u8 = 0x0B;
const GICD: u8 = 0x0C;
const GICR: u8 = 0x0E;
const ITS: u8 = 0x0F;
/// A CPU's interface's flags: the CPU is enabled, or may be brought online.
const GICC_ENABLED: u32 = 1;
const GICC_ONLINE_CAPABLE: u32 = 1 << 3;
/// A GICv3 redistributor's frames, its RD_base and SGI_base, when a CPU's interface names its own.
const REDISTRIBUTOR_FRAMES: u64 = 2 << 16;

/// A value of type `T` at `offset` in the table or entry at `at`.
///
/// # Safety
/// `at + offset` lies within a table ACPI describes, which the identity map maps as normal memory.
unsafe fn field<T: Copy>(at: u64, offset: u64) -> T {
    // SAFETY: Upheld by the caller.
    unsafe { read_unaligned((at + offset) as *const T) }
}

/// A table's length, from its header.
fn length(table: u64) -> u64 {
    // SAFETY: `table` came from `find`.
    u64::from(unsafe { read_unaligned(table as *const Header) }.length)
}

/// The GIC, as the MADT describes it: its version, the distributor's registers, the redistributors', as ranges, and the first ITS's.
pub struct Gic {
    pub version: u8,
    pub distributor: u64,
    pub redistributors: Vec<(u64, u64)>,
    pub its: Option<u64>,
}

/// The GIC the MADT describes: its redistributors as the MADT's ranges, or, where it lists none, as each CPU's interface names its own, adjacent frames joined into ranges.
pub fn gic() -> Result<Gic, &'static str> {
    let madt = find(b"APIC").ok_or("ACPI has no MADT")?;
    let mut gic = Gic {
        version: 0,
        distributor: 0,
        redistributors: Vec::new(),
        its: None,
    };
    let mut frames = Vec::new();
    // The MADT's header is followed by the local interrupt controller's address and flags, which a GIC does not use.
    for (kind, entry) in entries(madt, 8) {
        // SAFETY: Each entry lies within the MADT, at least as long as its kind's fields.
        unsafe {
            match kind {
                GICD => {
                    gic.distributor = field(entry, 8);
                    gic.version = field(entry, 20);
                }
                GICR => gic
                    .redistributors
                    .push((field::<u64>(entry, 4), u64::from(field::<u32>(entry, 12)))),
                ITS if gic.its.is_none() => gic.its = Some(field(entry, 8)),
                GICC if field::<u32>(entry, 12) & (GICC_ENABLED | GICC_ONLINE_CAPABLE) != 0 => {
                    match field::<u64>(entry, 60) {
                        0 => {}
                        frame => frames.push(frame),
                    }
                }
                _ => {}
            }
        }
    }
    if gic.distributor == 0 {
        return Err("the MADT names no GIC distributor");
    }
    if gic.redistributors.is_empty() {
        frames.sort_unstable();
        for frame in frames {
            match gic.redistributors.last_mut() {
                Some((start, size)) if *start + *size == frame => *size += REDISTRIBUTOR_FRAMES,
                _ => gic.redistributors.push((frame, REDISTRIBUTOR_FRAMES)),
            }
        }
    }
    if gic.redistributors.is_empty() {
        return Err("the MADT names no GIC redistributors");
    }
    Ok(gic)
}

/// The MPIDR of each CPU the MADT lists as enabled, in its order.
pub fn cpus() -> Result<Vec<u64>, &'static str> {
    let madt = find(b"APIC").ok_or("ACPI has no MADT")?;
    let cpus: Vec<u64> = entries(madt, 8)
        // SAFETY: Each entry lies within the MADT.
        .filter(|&(kind, entry)| {
            kind == GICC && unsafe { field::<u32>(entry, 12) } & GICC_ENABLED != 0
        })
        // SAFETY: As above.
        .map(|(_, entry)| unsafe { field::<u64>(entry, 68) })
        .collect();
    if cpus.is_empty() {
        return Err("the MADT lists no enabled CPUs");
    }
    Ok(cpus)
}

/// The virtual timer's interrupt, a PPI's ID, as the GTDT gives it.
pub fn virtual_timer() -> Option<u32> {
    let gtdt = find(b"GTDT")?;
    // SAFETY: Within the GTDT, whose fixed fields reach past its virtual timer's.
    (length(gtdt) >= 72).then(|| unsafe { field::<u32>(gtdt, 64) })
}

/// The performance monitors' overflow interrupt, a PPI's ID, as the first enabled CPU's GIC interface gives it (its Performance Interrupt GSIV, after its flags and parking protocol's version); none if it gives none, as firmware does for a CPU without them.
pub fn performance_monitor() -> Option<u32> {
    let madt = find(b"APIC")?;
    entries(madt, 8)
        // SAFETY: Each entry lies within the MADT, its length in its second byte, which says a CPU interface's is long enough for its flags and interrupt.
        .find(|&(kind, entry)| {
            kind == GICC
                && unsafe { field::<u8>(entry, 1) } >= 24
                && unsafe { field::<u32>(entry, 12) } & GICC_ENABLED != 0
        })
        // SAFETY: As above.
        .map(|(_, entry)| unsafe { field::<u32>(entry, 20) })
        .filter(|&interrupt| interrupt != 0)
}

/// The console UART the SPCR names, its registers' address, and its interrupt, the GSIV, where the SPCR gives one for a GIC; if it names a UART in memory of a kind the kernel drives.
pub fn console() -> Option<(Uart, u64, Option<u32>)> {
    let spcr = find(b"SPCR")?;
    if length(spcr) < 52 {
        return None;
    }
    // SAFETY: Within the SPCR: its interface type, then its base address, a generic address structure: its space, register width, offset, access size and address.
    let (interface, space, width, access, address) = unsafe {
        (
            field::<u8>(spcr, 36),
            field::<u8>(spcr, 40),
            field::<u8>(spcr, 41),
            field::<u8>(spcr, 43),
            field::<u64>(spcr, 44),
        )
    };
    // System memory, alone of the address spaces.
    if space != 0 || address == 0 {
        return None;
    }
    // The interface types of Microsoft's Debug Port Table 2: the full 16550, the 16450 subset and the 16550 the generic address describes; the PL011; and SBSA's generic UART, as its 32-bit-access version 2.x and as is.
    let uart = match interface {
        0x00 | 0x01 | 0x12 => {
            let words = width == 32 || access == 3;
            Uart::Ns16550 {
                shift: if words { 2 } else { 0 },
                words,
            }
        }
        0x03 => Uart::Pl011 { configurable: true },
        0x0D | 0x0E => Uart::Pl011 {
            configurable: false,
        },
        _ => return None,
    };
    // SAFETY: Within the SPCR, as its length says: its interrupt types, of which bit 3 is the GIC's (`ARMH GIC`), and the GSIV, the GIC's INTID.
    let interrupt = (length(spcr) >= 58)
        .then(|| unsafe { (field::<u8>(spcr, 52), field::<u32>(spcr, 54)) })
        .filter(|&(types, _)| types & (1 << 3) != 0)
        .map(|(_, interrupt)| interrupt);
    Some((uart, address, interrupt))
}

/// The IORT's nodes: an ITS group, and a PCI root complex.
const ITS_GROUP: u8 = 0;
const ROOT_COMPLEX: u8 = 2;
/// An ID mapping's flags: it maps a single ID, the node's own, rather than a range.
const SINGLE_MAPPING: u32 = 1;

/// A range of a PCI segment's requester IDs, from `requester`, `length` of them, that are ITS device IDs from `device`, as the IORT maps them.
#[derive(Clone, Copy, Debug)]
pub struct MsiMap {
    pub segment: u16,
    pub requester: u32,
    pub device: u32,
    pub length: u32,
}

/// The IORT's mappings of each PCI root complex's requester IDs straight to an ITS group's device IDs; mappings through an SMMU, which the kernel does not drive, are left out.
pub fn msi_maps() -> Vec<MsiMap> {
    let Some(iort) = find(b"IORT") else {
        return Vec::new();
    };
    let end = iort + length(iort);
    if length(iort) < 48 {
        return Vec::new();
    }
    // SAFETY: Within the IORT: how many nodes it has, and where the first is.
    let (count, first) = unsafe { (field::<u32>(iort, 36), field::<u32>(iort, 40)) };
    let mut maps = Vec::new();
    let mut node = iort + u64::from(first);
    for _ in 0..count {
        if node + 16 > end {
            break;
        }
        // SAFETY: A node's header, within the IORT: its type, length, mappings' count and their offset.
        let (kind, size, mappings, array) = unsafe {
            (
                field::<u8>(node, 0),
                u64::from(field::<u16>(node, 1)),
                field::<u32>(node, 8),
                u64::from(field::<u32>(node, 12)),
            )
        };
        if size < 16 || node + size > end {
            break;
        }
        if kind == ROOT_COMPLEX && size >= 32 {
            // SAFETY: Within the node: its PCI segment.
            let segment = unsafe { field::<u32>(node, 28) } as u16;
            for index in 0..u64::from(mappings) {
                let mapping = node + array + index * 20;
                if mapping + 20 > node + size {
                    break;
                }
                // SAFETY: Within the node: the mapping's input base, IDs less one, output base, output node's offset, and flags.
                let (input, ids, output, reference, flags) = unsafe {
                    (
                        field::<u32>(mapping, 0),
                        field::<u32>(mapping, 4),
                        field::<u32>(mapping, 8),
                        u64::from(field::<u32>(mapping, 12)),
                        field::<u32>(mapping, 16),
                    )
                };
                // SAFETY: The output node's type, if it lies within the IORT.
                let to_its = iort + reference < end
                    && unsafe { field::<u8>(iort + reference, 0) } == ITS_GROUP;
                if to_its && flags & SINGLE_MAPPING == 0 {
                    maps.push(MsiMap {
                        segment,
                        requester: input,
                        device: output,
                        length: ids.saturating_add(1),
                    });
                }
            }
        }
        node += size;
    }
    maps
}

/// Whether PSCI is called through HVC rather than SMC, as the FADT's Arm boot architecture flags say; `None` if it says the firmware has no PSCI.
pub fn psci_uses_hvc() -> Option<bool> {
    const PSCI_COMPLIANT: u16 = 1;
    const PSCI_USE_HVC: u16 = 1 << 1;
    let fadt = find(b"FACP")?;
    if length(fadt) < 131 {
        return None;
    }
    // SAFETY: Within the FADT: its Arm boot architecture flags.
    let flags = unsafe { field::<u16>(fadt, 129) };
    (flags & PSCI_COMPLIANT != 0).then_some(flags & PSCI_USE_HVC != 0)
}
