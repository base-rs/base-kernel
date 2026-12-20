// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The virtio PCI transport, and MSI-X: a modern device's (virtio 1.x), whose common configuration, notification and device-specific registers its vendor capabilities locate; or else a legacy device's (virtio 1.x, section 4.1.4.8), whose registers lie at fixed offsets in its first BAR, in I/O space, as GCP's virtio-net is. A transitional device offers both, and is driven through its modern interface.
//!
//! A legacy device offers only 32 feature bits, so never `VERSION_1`, and has no `FEATURES_OK` step; fixes each queue's size itself; takes each queue as one region, at a page number, laid out as `Queue` lays out every queue; and is notified by writing the queue's index to an I/O port.

use crate::arch::{inb, inl, inw, outb, outl, outw};
use crate::drivers::pci::{self, Function};
use crate::drivers::virtio::queue::Notify;
use crate::memory;
use core::ptr::{read_volatile, write_volatile};

const COMMON: u8 = 1;
const NOTIFY: u8 = 2;
const DEVICE: u8 = 4;

// Offsets in the common configuration structure.
const DEVICE_FEATURE_SELECT: u64 = 0x00;
const DEVICE_FEATURE: u64 = 0x04;
const DRIVER_FEATURE_SELECT: u64 = 0x08;
const DRIVER_FEATURE: u64 = 0x0C;
const CONFIG_MSIX_VECTOR: u64 = 0x10;
const DEVICE_STATUS: u64 = 0x14;
const QUEUE_SELECT: u64 = 0x16;
const QUEUE_SIZE: u64 = 0x18;
const QUEUE_MSIX_VECTOR: u64 = 0x1A;
const QUEUE_ENABLE: u64 = 0x1C;
const QUEUE_NOTIFY_OFF: u64 = 0x1E;
const QUEUE_DESC: u64 = 0x20;
const QUEUE_DRIVER: u64 = 0x28;
const QUEUE_DEVICE: u64 = 0x30;

// Offsets of a legacy device's registers in its I/O BAR; its device-specific configuration follows the MSI-X vectors, MSI-X being enabled.
const LEGACY_DEVICE_FEATURES: u16 = 0;
const LEGACY_DRIVER_FEATURES: u16 = 4;
const LEGACY_QUEUE_PAGE: u16 = 8;
const LEGACY_QUEUE_SIZE: u16 = 12;
const LEGACY_QUEUE_SELECT: u16 = 14;
const LEGACY_QUEUE_NOTIFY: u16 = 16;
const LEGACY_DEVICE_STATUS: u16 = 18;
const LEGACY_CONFIG_VECTOR: u16 = 20;
const LEGACY_QUEUE_VECTOR: u16 = 22;
const LEGACY_DEVICE_CONFIG: u16 = 24;
/// The page size a legacy device's queue addresses count in.
const LEGACY_PAGE_SHIFT: u32 = 12;

pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FEATURES_OK: u8 = 8;
pub const STATUS_FAILED: u8 = 0x80;

/// The MSI-X table entry meaning "no vector".
pub const NO_VECTOR: u16 = 0xFFFF;

pub const FEATURE_VERSION_1: u64 = 1 << 32;

/// A device's registers: a modern device's, mapped from its capabilities, or a legacy device's, at an I/O port.
enum Registers {
    Modern {
        common: u64,
        notify: u64,
        notify_multiplier: u32,
        device: u64,
    },
    Legacy {
        base: u16,
    },
}

/// A device's registers and its MSI-X table.
pub struct Transport {
    pub function: Function,
    registers: Registers,
    msix_table: u64,
    msix_entries: u16,
}

/// Read a register.
///
/// # Safety
/// `address` must be a mapped device register of type `T`.
unsafe fn read<T>(address: u64) -> T {
    // SAFETY: Upheld by the caller.
    unsafe { read_volatile(address as *const T) }
}

/// # Safety
/// As for `read`.
unsafe fn write<T>(address: u64, value: T) {
    // SAFETY: Upheld by the caller.
    unsafe { write_volatile(address as *mut T, value) }
}

/// Write a 64-bit field as two 32-bit halves, low then high, as virtio 1.x has drivers do (section 4.1.3.1): Firecracker refuses 8-byte accesses.
///
/// # Safety
/// As for `write`.
unsafe fn write64(address: u64, value: u64) {
    // SAFETY: Upheld by the caller.
    unsafe {
        write(address, value as u32);
        write(address + 4, (value >> 32) as u32);
    }
}

/// A modern device's registers, located from its vendor capabilities and mapped; `None` if one is missing.
fn modern(function: &Function) -> Option<Registers> {
    let mut common = None;
    let mut notify = None;
    let mut device = None;
    for capability in function.capabilities(pci::CAPABILITY_VENDOR) {
        let kind = function.read8(capability + 3);
        let bar = function.read8(capability + 4);
        let offset = u64::from(function.read32(capability + 8));
        let length = u64::from(function.read32(capability + 12));
        let Some(base) = function.bar(bar) else {
            continue;
        };
        memory::map_device(base + offset, length).ok()?;
        let address = base + offset;
        match kind {
            COMMON if common.is_none() => common = Some(address),
            NOTIFY if notify.is_none() => {
                notify = Some((address, function.read32(capability + 16)))
            }
            DEVICE if device.is_none() => device = Some(address),
            _ => {}
        }
    }
    let (notify, notify_multiplier) = notify?;
    Some(Registers::Modern {
        common: common?,
        notify,
        notify_multiplier,
        device: device?,
    })
}

impl Transport {
    /// Locate a virtio device's registers, modern or else legacy, and its MSI-X table, and map them.
    pub fn new(function: Function) -> Result<Self, &'static str> {
        // The modern interface, if the device has it and the image does (`virtio-modern`), or else the legacy one (`virtio-legacy`).
        let registers = if cfg!(feature = "virtio-modern")
            && let Some(registers) = modern(&function)
        {
            registers
        } else if cfg!(feature = "virtio-legacy")
            && let Some(base) = function.io_bar(0)
        {
            Registers::Legacy { base }
        } else if !cfg!(feature = "virtio-legacy") && function.io_bar(0).is_some() {
            return Err("the device is legacy, and this image was built without `virtio-legacy`");
        } else if !cfg!(feature = "virtio-modern")
            && function
                .capabilities(pci::CAPABILITY_VENDOR)
                .next()
                .is_some()
        {
            return Err("the device is modern, and this image was built without `virtio-modern`");
        } else {
            return Err("the device has neither a modern virtio interface nor a legacy one");
        };
        let msix = function
            .capabilities(pci::CAPABILITY_MSIX)
            .next()
            .ok_or("the device lacks MSI-X")?;
        let control = function.read16(msix + 2);
        let table = function.read32(msix + 4);
        let entries = (control & 0x7FF) + 1;
        let table = function
            .bar((table & 7) as u8)
            .ok_or("the device's MSI-X table is in no memory BAR")?
            + u64::from(table & !7);
        memory::map_device(table, u64::from(entries) * 16)
            .map_err(|_| "the device's MSI-X table cannot be mapped")?;
        // Enable MSI-X, with every entry masked until it is routed; a legacy device's configuration then moves past its MSI-X vectors.
        function.write16(msix + 2, control | (1 << 15));
        let transport = Self {
            function,
            registers,
            msix_table: table,
            msix_entries: entries,
        };
        for entry in 0..entries {
            transport.mask(entry);
        }
        function.enable();
        Ok(transport)
    }

    /// Whether the device is driven through its legacy interface.
    pub fn is_legacy(&self) -> bool {
        matches!(self.registers, Registers::Legacy { .. })
    }

    pub fn status(&self) -> u8 {
        match self.registers {
            // SAFETY: The common configuration was mapped in `new`.
            Registers::Modern { common, .. } => unsafe { read(common + DEVICE_STATUS) },
            Registers::Legacy { base } => inb(base + LEGACY_DEVICE_STATUS),
        }
    }

    pub fn set_status(&self, status: u8) {
        match self.registers {
            // SAFETY: As above.
            Registers::Modern { common, .. } => unsafe { write(common + DEVICE_STATUS, status) },
            Registers::Legacy { base } => outb(base + LEGACY_DEVICE_STATUS, status),
        }
    }

    /// Reset the device and wait for the reset to complete.
    pub fn reset(&self) {
        self.set_status(0);
        while self.status() != 0 {
            core::hint::spin_loop();
        }
    }

    pub fn device_features(&self) -> u64 {
        match self.registers {
            // SAFETY: As above.
            Registers::Modern { common, .. } => unsafe {
                write(common + DEVICE_FEATURE_SELECT, 0u32);
                let low: u32 = read(common + DEVICE_FEATURE);
                write(common + DEVICE_FEATURE_SELECT, 1u32);
                let high: u32 = read(common + DEVICE_FEATURE);
                u64::from(low) | (u64::from(high) << 32)
            },
            Registers::Legacy { base } => u64::from(inl(base + LEGACY_DEVICE_FEATURES)),
        }
    }

    pub fn set_driver_features(&self, features: u64) {
        match self.registers {
            // SAFETY: As above.
            Registers::Modern { common, .. } => unsafe {
                write(common + DRIVER_FEATURE_SELECT, 0u32);
                write(common + DRIVER_FEATURE, features as u32);
                write(common + DRIVER_FEATURE_SELECT, 1u32);
                write(common + DRIVER_FEATURE, (features >> 32) as u32);
            },
            Registers::Legacy { base } => outl(base + LEGACY_DRIVER_FEATURES, features as u32),
        }
    }

    /// Negotiate `wanted` features: returns those the device also offers, without any feature in `dependencies` whose required features it does not offer all of (checked against those offered, so not through chains of dependencies), or `None` if the device rejects them. A modern device must offer `VERSION_1`; a legacy one never does.
    pub fn negotiate(&self, wanted: u64, dependencies: &[(u64, u64)]) -> Option<u64> {
        self.reset();
        // A bit at a time, in the specification's order (virtio 1.0, section 3.1.1), as Firecracker insists.
        self.set_status(STATUS_ACKNOWLEDGE);
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        let offered = self.device_features() & wanted;
        let features = dependencies
            .iter()
            .filter(|&&(_, required)| offered & required != required)
            .fold(offered, |features, &(feature, _)| features & !feature);
        match self.registers {
            Registers::Modern { common, .. } => {
                if features & FEATURE_VERSION_1 == 0 {
                    self.set_status(STATUS_FAILED);
                    return None;
                }
                self.set_driver_features(features);
                self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
                if self.status() & STATUS_FEATURES_OK == 0 {
                    self.set_status(STATUS_FAILED);
                    return None;
                }
                // SAFETY: As above. Configuration changes are not handled, so they raise no interrupt.
                unsafe { write(common + CONFIG_MSIX_VECTOR, NO_VECTOR) };
            }
            Registers::Legacy { base } => {
                self.set_driver_features(features);
                outw(base + LEGACY_CONFIG_VECTOR, NO_VECTOR);
            }
        }
        Some(features)
    }

    /// The largest size the device allows for queue `index`, or for a legacy device the size it has; zero if the queue does not exist.
    pub fn queue_maximum(&self, index: u16) -> u16 {
        match self.registers {
            // SAFETY: As above.
            Registers::Modern { common, .. } => unsafe {
                write(common + QUEUE_SELECT, index);
                read(common + QUEUE_SIZE)
            },
            Registers::Legacy { base } => {
                outw(base + LEGACY_QUEUE_SELECT, index);
                inw(base + LEGACY_QUEUE_SIZE)
            }
        }
    }

    /// Configure and enable queue `index`, of `size` entries (for a legacy device, its own size), with the given ring addresses (for a legacy device, laid out as `Queue` lays them out, from a page below 16 TiB), raising MSI-X entry `vector` (or `NO_VECTOR`). Returns how to notify the device of the queue, or `None` if the device could not assign the vector, or a legacy device cannot reach the queue, leaving the queue disabled.
    pub fn enable_queue(
        &self,
        index: u16,
        size: u16,
        (descriptors, driver, device): (u64, u64, u64),
        vector: u16,
    ) -> Option<Notify> {
        match self.registers {
            Registers::Modern {
                common,
                notify,
                notify_multiplier,
                ..
            } => {
                // SAFETY: As above.
                unsafe {
                    write(common + QUEUE_SELECT, index);
                    write(common + QUEUE_SIZE, size);
                    write64(common + QUEUE_DESC, descriptors);
                    write64(common + QUEUE_DRIVER, driver);
                    write64(common + QUEUE_DEVICE, device);
                    write(common + QUEUE_MSIX_VECTOR, vector);
                    // The device reads back `NO_VECTOR` for a vector it could not assign (virtio 1.x, section 4.1.4.3).
                    let assigned: u16 = read(common + QUEUE_MSIX_VECTOR);
                    if assigned != vector {
                        return None;
                    }
                    let notify_offset: u16 = read(common + QUEUE_NOTIFY_OFF);
                    write(common + QUEUE_ENABLE, 1u16);
                    Some(Notify::Memory(
                        notify + u64::from(notify_offset) * u64::from(notify_multiplier),
                    ))
                }
            }
            Registers::Legacy { base } => {
                outw(base + LEGACY_QUEUE_SELECT, index);
                outw(base + LEGACY_QUEUE_VECTOR, vector);
                if inw(base + LEGACY_QUEUE_VECTOR) != vector {
                    return None;
                }
                // Writing the queue's page enables it; its page number must fit in 32 bits, and not be zero, which resets the device instead.
                let page = u32::try_from(descriptors >> LEGACY_PAGE_SHIFT)
                    .ok()
                    .filter(|&page| page != 0)?;
                outl(base + LEGACY_QUEUE_PAGE, page);
                Some(Notify::Port {
                    port: base + LEGACY_QUEUE_NOTIFY,
                    queue: index,
                })
            }
        }
    }

    pub fn driver_ok(&self) {
        self.set_status(self.status() | STATUS_DRIVER_OK);
    }

    /// The device-specific configuration's byte at `offset`.
    pub fn device_config8(&self, offset: u16) -> u8 {
        match self.registers {
            // SAFETY: The device configuration was mapped in `new`.
            Registers::Modern { device, .. } => unsafe { read(device + u64::from(offset)) },
            Registers::Legacy { base } => inb(base + LEGACY_DEVICE_CONFIG + offset),
        }
    }

    /// The device-specific configuration's 16-bit field at `offset`.
    pub fn device_config16(&self, offset: u16) -> u16 {
        match self.registers {
            // SAFETY: As above.
            Registers::Modern { device, .. } => unsafe { read(device + u64::from(offset)) },
            Registers::Legacy { base } => inw(base + LEGACY_DEVICE_CONFIG + offset),
        }
    }

    /// How many MSI-X entries the device has.
    pub fn msix_entries(&self) -> u16 {
        self.msix_entries
    }

    fn mask(&self, entry: u16) {
        // SAFETY: The MSI-X table was mapped in `new`; the vector control word is at offset 12.
        unsafe { write(self.msix_table + u64::from(entry) * 16 + 12, 1u32) };
    }

    /// Deliver MSI-X entry `entry` as `vector` to the CPU with this APIC ID, and unmask it.
    pub fn route(&self, entry: u16, apic_id: u32, vector: u8) -> Result<(), &'static str> {
        if entry >= self.msix_entries {
            return Err("no such MSI-X entry");
        }
        if apic_id > 0xFF {
            return Err("MSI-X cannot address APIC IDs above 255 without interrupt remapping");
        }
        let address = self.msix_table + u64::from(entry) * 16;
        // SAFETY: As for `mask`: message address, upper address, data, then vector control.
        unsafe {
            write(address, 0xFEE0_0000u32 | (apic_id << 12));
            write(address + 4, 0u32);
            write(address + 8, u32::from(vector));
            write(address + 12, 0u32);
        }
        Ok(())
    }
}
