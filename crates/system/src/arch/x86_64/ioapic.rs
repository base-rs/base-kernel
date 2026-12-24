// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! I/O APICs, which deliver the interrupts of devices without MSI, such as the ACPI SCI and the serial port, as the MADT describes them: each I/O APIC serves the global system interrupts from its base, and interrupt source overrides say which an ISA IRQ is, and how it is triggered.

use crate::acpi;
use core::ptr::{read_volatile, write_volatile};

/// The register selector and window, at these offsets from an I/O APIC's address.
const SELECT: u64 = 0x00;
const WINDOW: u64 = 0x10;
const VERSION: u32 = 0x01;
const REDIRECTION: u32 = 0x10;

/// In a redirection entry: active low, level triggered, masked.
const ACTIVE_LOW: u32 = 1 << 13;
const LEVEL: u32 = 1 << 15;
const MASKED: u32 = 1 << 16;

fn read(address: u64, register: u32) -> u32 {
    // SAFETY: An I/O APIC's registers, from the MADT, in the identity-mapped space below 4 GiB.
    unsafe {
        write_volatile((address + SELECT) as *mut u32, register);
        read_volatile((address + WINDOW) as *const u32)
    }
}

fn write(address: u64, register: u32, value: u32) {
    // SAFETY: As for `read`.
    unsafe {
        write_volatile((address + SELECT) as *mut u32, register);
        write_volatile((address + WINDOW) as *mut u32, value);
    }
}

/// How an interrupt is signalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trigger {
    pub level: bool,
    pub active_low: bool,
}

/// Deliver `irq`, an ISA IRQ if below 16, and otherwise a global system interrupt, triggered as `default` unless an interrupt source override says otherwise, as `vector` to the CPU with x2APIC ID `apic_id`, which must be below 256 for an I/O APIC to address it.
pub fn route_isa(
    irq: u16,
    default: Trigger,
    vector: u32,
    apic_id: u32,
) -> Result<(), &'static str> {
    let (gsi, trigger) = u8::try_from(irq)
        .ok()
        .filter(|&irq| irq < 16)
        .and_then(|irq| acpi::isa_override(irq, default))
        .unwrap_or((u32::from(irq), default));
    route(gsi, trigger, vector, apic_id)
}

/// Deliver global system interrupt `gsi` as `vector`, fixed and in physical destination mode, to the CPU with x2APIC ID `apic_id`.
pub fn route(gsi: u32, trigger: Trigger, vector: u32, apic_id: u32) -> Result<(), &'static str> {
    let destination = u8::try_from(apic_id).map_err(|_| "an I/O APIC cannot address the CPU")?;
    let (address, base) = acpi::io_apics()
        .into_iter()
        .find(|&(address, base)| {
            let entries = (read(address, VERSION) >> 16 & 0xFF) + 1;
            (base..base + entries).contains(&gsi)
        })
        .ok_or("no I/O APIC serves the interrupt")?;
    let register = REDIRECTION + 2 * (gsi - base);
    let mut low = vector;
    if trigger.level {
        low |= LEVEL;
    }
    if trigger.active_low {
        low |= ACTIVE_LOW;
    }
    // Masked while it changes, so that no half-written entry delivers.
    write(address, register, MASKED);
    write(address, register + 1, u32::from(destination) << 24);
    write(address, register, low);
    Ok(())
}
