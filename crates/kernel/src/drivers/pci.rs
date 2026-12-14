// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PCI enumeration through the memory-mapped configuration space (ECAM), from ACPI's MCFG.
//!
//! QEMU's firmware has already assigned every BAR, so the kernel reads addresses rather than allocating them. Enumeration walks bridges from bus 0 instead of probing every bus, since each configuration access is a VM exit.

use crate::acpi::{self, PciSegment};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

const COMMAND: u16 = 0x04;
const COMMAND_MEMORY: u16 = 1 << 1;
const COMMAND_BUS_MASTER: u16 = 1 << 2;
const COMMAND_INTX_DISABLE: u16 = 1 << 10;
const STATUS_CAPABILITIES: u16 = 1 << 4;
pub const CAPABILITY_MSIX: u8 = 0x11;
pub const CAPABILITY_VENDOR: u8 = 0x09;

/// One PCI function, addressed through its 4 KiB of configuration space.
#[derive(Clone, Copy, Debug)]
pub struct Function {
    config: u64,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub device_id: u16,
}

impl Function {
    pub fn read8(&self, offset: u16) -> u8 {
        // SAFETY: The configuration space is identity-mapped device memory; `offset` is within its 4 KiB.
        unsafe { read_volatile((self.config + u64::from(offset & 0xFFF)) as *const u8) }
    }

    pub fn read16(&self, offset: u16) -> u16 {
        // SAFETY: As for `read8`, aligned.
        unsafe { read_volatile((self.config + u64::from(offset & 0xFFE)) as *const u16) }
    }

    pub fn read32(&self, offset: u16) -> u32 {
        // SAFETY: As for `read8`, aligned.
        unsafe { read_volatile((self.config + u64::from(offset & 0xFFC)) as *const u32) }
    }

    pub fn write16(&self, offset: u16, value: u16) {
        // SAFETY: As for `read8`; callers write registers they own.
        unsafe { write_volatile((self.config + u64::from(offset & 0xFFE)) as *mut u16, value) }
    }

    /// The memory address that BAR `index` decodes, or `None` for an I/O or unassigned BAR.
    pub fn bar(&self, index: u8) -> Option<u64> {
        if index > 5 {
            return None;
        }
        let offset = 0x10 + 4 * u16::from(index);
        let low = self.read32(offset);
        if low & 1 != 0 {
            return None;
        }
        let address = if (low >> 1) & 0b11 == 0b10 {
            u64::from(low & !0xF) | (u64::from(self.read32(offset + 4)) << 32)
        } else {
            u64::from(low & !0xF)
        };
        (address != 0).then_some(address)
    }

    /// The offsets of the function's capabilities with this ID.
    pub fn capabilities(&self, id: u8) -> impl Iterator<Item = u16> + '_ {
        let mut next = if self.read16(0x06) & STATUS_CAPABILITIES != 0 {
            u16::from(self.read8(0x34) & 0xFC)
        } else {
            0
        };
        // A bound on the walk, against a looping list.
        let mut remaining = 48;
        core::iter::from_fn(move || {
            while next != 0 && remaining > 0 {
                remaining -= 1;
                let current = next;
                next = u16::from(self.read8(current + 1) & 0xFC);
                if self.read8(current) == id {
                    return Some(current);
                }
            }
            None
        })
    }

    /// Let the function decode its memory BARs and master the bus (DMA, and MSI-X messages), with legacy interrupts off.
    pub fn enable(&self) {
        let command = self.read16(COMMAND);
        self.write16(
            COMMAND,
            command | COMMAND_MEMORY | COMMAND_BUS_MASTER | COMMAND_INTX_DISABLE,
        );
    }
}

fn config_address(segment: &PciSegment, bus: u8, device: u8, function: u8) -> u64 {
    segment.base + (u64::from(bus) << 20) + (u64::from(device) << 15) + (u64::from(function) << 12)
}

fn scan_bus(segment: &PciSegment, bus: u8, functions: &mut Vec<Function>, depth: u32) {
    if bus < segment.first_bus || bus > segment.last_bus || depth > 8 {
        return;
    }
    for device in 0..32 {
        for function in 0..8 {
            let config = config_address(segment, bus, device, function);
            // SAFETY: The configuration space is below 4 GiB on QEMU, identity-mapped, and covers this bus.
            let id = unsafe { read_volatile(config as *const u32) };
            let vendor = id as u16;
            if vendor == 0xFFFF {
                if function == 0 {
                    break;
                }
                continue;
            }
            let found = Function {
                config,
                bus,
                device,
                function,
                vendor,
                device_id: (id >> 16) as u16,
            };
            functions.push(found);
            let header = found.read8(0x0E);
            // A PCI-to-PCI bridge: scan its secondary bus.
            if header & 0x7F == 1 {
                scan_bus(segment, found.read8(0x19), functions, depth + 1);
            }
            // Only multifunction devices have functions beyond 0.
            if function == 0 && header & 0x80 == 0 {
                break;
            }
        }
    }
}

/// Every PCI function, in bus order.
pub fn functions() -> Vec<Function> {
    let mut functions = Vec::new();
    for segment in acpi::pci_segments() {
        // On QEMU the configuration space lies below 4 GiB; elsewhere, map it before reading.
        let size = (u64::from(segment.last_bus) + 1) << 20;
        if crate::memory::map_device(segment.base, size).is_err() {
            continue;
        }
        scan_bus(&segment, segment.first_bus, &mut functions, 0);
    }
    functions
}
