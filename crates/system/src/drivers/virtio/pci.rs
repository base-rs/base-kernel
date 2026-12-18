// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The virtio 1.x PCI transport (modern devices only): the common configuration, notification and device-specific registers that the vendor capabilities locate, and MSI-X.

use crate::drivers::pci::{self, Function};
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

pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FEATURES_OK: u8 = 8;
pub const STATUS_FAILED: u8 = 0x80;

/// The MSI-X table entry meaning "no vector".
pub const NO_VECTOR: u16 = 0xFFFF;

pub const FEATURE_VERSION_1: u64 = 1 << 32;

/// A device's registers, located from its PCI capabilities.
pub struct Transport {
    pub function: Function,
    common: u64,
    notify: u64,
    notify_multiplier: u32,
    device: u64,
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

impl Transport {
    /// Locate a modern virtio device's registers and map them. Returns `None` if a required capability is missing.
    pub fn new(function: Function) -> Option<Self> {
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
        let msix = function.capabilities(pci::CAPABILITY_MSIX).next()?;
        let control = function.read16(msix + 2);
        let table = function.read32(msix + 4);
        let entries = (control & 0x7FF) + 1;
        let table = function.bar((table & 7) as u8)? + u64::from(table & !7);
        memory::map_device(table, u64::from(entries) * 16).ok()?;
        // Enable MSI-X, with every entry masked until it is routed.
        function.write16(msix + 2, control | (1 << 15));
        let (notify, notify_multiplier) = notify?;
        let transport = Self {
            function,
            common: common?,
            notify,
            notify_multiplier,
            device: device?,
            msix_table: table,
            msix_entries: entries,
        };
        for entry in 0..entries {
            transport.mask(entry);
        }
        function.enable();
        Some(transport)
    }

    pub fn status(&self) -> u8 {
        // SAFETY: The common configuration was mapped in `new`.
        unsafe { read(self.common + DEVICE_STATUS) }
    }

    pub fn set_status(&self, status: u8) {
        // SAFETY: As above.
        unsafe { write(self.common + DEVICE_STATUS, status) }
    }

    /// Reset the device and wait for the reset to complete.
    pub fn reset(&self) {
        self.set_status(0);
        while self.status() != 0 {
            core::hint::spin_loop();
        }
    }

    pub fn device_features(&self) -> u64 {
        // SAFETY: As above.
        unsafe {
            write(self.common + DEVICE_FEATURE_SELECT, 0u32);
            let low: u32 = read(self.common + DEVICE_FEATURE);
            write(self.common + DEVICE_FEATURE_SELECT, 1u32);
            let high: u32 = read(self.common + DEVICE_FEATURE);
            u64::from(low) | (u64::from(high) << 32)
        }
    }

    pub fn set_driver_features(&self, features: u64) {
        // SAFETY: As above.
        unsafe {
            write(self.common + DRIVER_FEATURE_SELECT, 0u32);
            write(self.common + DRIVER_FEATURE, features as u32);
            write(self.common + DRIVER_FEATURE_SELECT, 1u32);
            write(self.common + DRIVER_FEATURE, (features >> 32) as u32);
        }
    }

    /// Negotiate `wanted` features: returns those the device also offers, without any feature in `dependencies` whose required features it does not offer all of (checked against those offered, so not through chains of dependencies), or `None` if the device rejects them.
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
        unsafe { write(self.common + CONFIG_MSIX_VECTOR, NO_VECTOR) };
        Some(features)
    }

    /// The largest size the device allows for queue `index`; zero if the queue does not exist.
    pub fn queue_maximum(&self, index: u16) -> u16 {
        // SAFETY: As above.
        unsafe {
            write(self.common + QUEUE_SELECT, index);
            read(self.common + QUEUE_SIZE)
        }
    }

    /// Configure and enable queue `index` with the given ring addresses, raising MSI-X entry `vector` (or `NO_VECTOR`). Returns the queue's notification register, or `None` if the device could not assign the vector, leaving the queue disabled.
    pub fn enable_queue(
        &self,
        index: u16,
        size: u16,
        descriptors: u64,
        driver: u64,
        device: u64,
        vector: u16,
    ) -> Option<u64> {
        // SAFETY: As above.
        unsafe {
            write(self.common + QUEUE_SELECT, index);
            write(self.common + QUEUE_SIZE, size);
            write64(self.common + QUEUE_DESC, descriptors);
            write64(self.common + QUEUE_DRIVER, driver);
            write64(self.common + QUEUE_DEVICE, device);
            write(self.common + QUEUE_MSIX_VECTOR, vector);
            // The device reads back `NO_VECTOR` for a vector it could not assign (virtio 1.x, section 4.1.4.3).
            let assigned: u16 = read(self.common + QUEUE_MSIX_VECTOR);
            if assigned != vector {
                return None;
            }
            let notify_offset: u16 = read(self.common + QUEUE_NOTIFY_OFF);
            write(self.common + QUEUE_ENABLE, 1u16);
            Some(self.notify + u64::from(notify_offset) * u64::from(self.notify_multiplier))
        }
    }

    pub fn driver_ok(&self) {
        self.set_status(self.status() | STATUS_DRIVER_OK);
    }

    /// The device-specific configuration's address.
    pub fn device_config(&self) -> u64 {
        self.device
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
