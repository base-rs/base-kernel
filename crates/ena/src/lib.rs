// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! ENA, the Elastic Network Adapter of Amazon EC2's Nitro instances: configured through its admin queue (`admin`), with a queue pair for each CPU as far as the device allows (`queue`), whose transmit queues are in the device's own memory, low-latency queues (LLQ), where it offers them, as newer generations require, or else in host memory.
//!
//! Independent of the kernel, so that it builds and tests on the host, against a model of the device, there being no emulator of ENA: the kernel gives it the device's registers (BAR 0), its memory (BAR 2), memory the device reaches, and a pause between polls (`Hardware`). It follows Linux's driver (`drivers/net/ethernet/amazon/ena`) and Amazon's (`amzn-drivers`), their structures and their order of operations, and the experience of iPXE's, which drives the same hardware with as little.
//!
//! Its registers and every structure it shares with the device are little-endian.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod admin;
mod memory;
mod queue;

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;

pub use memory::Memory;
pub use queue::{Placement, QueuePair, Transmitter};

use admin::AdminQueue;
use alloc::vec::Vec;

/// Amazon's vendor ID, and ENA's device IDs: the physical function and the virtual one, each with and without low-latency queues, which the device's features say rather than its ID; and a reserved one, which Linux takes too.
pub const VENDOR: u16 = 0x1D0F;
pub const DEVICES: [u16; 5] = [0x0EC2, 0x1EC2, 0xEC20, 0xEC21, 0x0051];

/// BAR 0's registers, and BAR 2, the device's memory, for low-latency queues.
pub const REGISTERS_BAR: u8 = 0;
pub const MEMORY_BAR: u8 = 2;
const VERSION: usize = 0x00;
const CONTROLLER_VERSION: usize = 0x04;
const CAPABILITIES: usize = 0x08;
const ADMIN_BASE: usize = 0x10;
const ADMIN_CAPABILITIES: usize = 0x18;
const ADMIN_COMPLETION_BASE: usize = 0x20;
const ADMIN_COMPLETION_CAPABILITIES: usize = 0x28;
const ADMIN_DOORBELL: usize = 0x2C;
const EVENTS_CAPABILITIES: usize = 0x34;
const EVENTS_BASE: usize = 0x38;
const EVENTS_HEAD: usize = 0x40;
const INTERRUPT_MASK: usize = 0x4C;
const DEVICE_CONTROL: usize = 0x54;
const DEVICE_STATUS: usize = 0x58;
const REGISTER_READ: usize = 0x5C;
const REGISTER_RESPONSE: usize = 0x60;

/// In `DEVICE_STATUS`: the device is ready; it is resetting.
const STATUS_READY: u32 = 1 << 0;
const STATUS_RESETTING: u32 = 1 << 3;
/// In `DEVICE_CONTROL`: reset, for the normal reason, 0.
const CONTROL_RESET: u32 = 1 << 0;

/// The admin queue's entries, its completion queue's, and the event queue's, 64 bytes each.
pub(crate) const ADMIN_ENTRIES: u32 = 32;
const EVENT_ENTRIES: u32 = 16;
pub(crate) const ENTRY: usize = 64;

/// The page size of the device's memory, as it reaches it.
pub(crate) const PAGE: usize = 4096;

/// What `Hardware::pause` waits: 10 µs, in nanoseconds, for turning the device's timeouts into pauses.
const PAUSE: u64 = 10_000;

/// How long to wait for a register read through memory: 200 ms, as Linux does, in pauses.
const REGISTER_POLLS: u32 = (200_000_000 / PAUSE) as u32;

/// What the driver needs of the machine: the device's registers (BAR 0) and memory (BAR 2), memory the device reaches, and a pause between polls.
///
/// Registers are read and written as memory holds them: the driver gives and takes their bytes, little-endian, in a native integer, which an implementation reads and writes as is, volatile.
pub trait Hardware {
    /// BAR 0's 32-bit register at `offset`.
    fn read32(&self, offset: usize) -> u32;
    fn write32(&self, offset: usize, value: u32);
    /// How many bytes BAR 0 has: the registers the device names must be within it.
    fn registers(&self) -> usize;
    /// How many bytes BAR 2, the device's memory, has: none if it has none.
    fn device_memory(&self) -> usize;
    /// Write `entry` into the device's memory at `offset`, within it, in order, 8 bytes at a time, completely before what is written after.
    fn push(&self, offset: usize, entry: &[u8; 128]);
    /// `size` bytes of zeroed memory, whole pages of 4096 bytes, aligned to one, that the device reaches, and nothing else shares; never freed, since the device may reach it until it resets. `None` if there is none.
    fn allocate(&self, size: usize) -> Option<Memory>;
    /// Wait about 10 µs, between polls of the device.
    fn pause(&self);
    /// Told what the device said of itself, as soon as it has, so that a setup failing after can still be read: by default, nothing.
    fn described(&self, description: &Description) {
        let _ = description;
    }
}

/// Why the device cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Memory for the device ran out.
    NoMemory,
    /// The device did not answer a read of the register at this offset, through memory, in time.
    Register(usize),
    /// The device did not reset in time.
    Reset,
    /// The device did not finish the admin command with this opcode in time.
    Timeout(u8),
    /// The device failed the admin command with this opcode, with this status.
    Failed { command: u8, status: u8 },
    /// The device named an offset into a BAR, beyond it, of this size.
    Offset { offset: usize, limit: usize },
    /// The device is not one the driver can use, as it says why.
    Unusable(&'static str),
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Error::NoMemory => formatter.write_str("out of memory for the device"),
            Error::Register(offset) => write!(
                formatter,
                "the device did not answer a read of its register {offset:#x} in time"
            ),
            Error::Reset => formatter.write_str("the device did not reset in time"),
            Error::Timeout(command) => write!(
                formatter,
                "the device did not finish {} in time",
                admin::name(command)
            ),
            Error::Failed { command, status } => write!(
                formatter,
                "the device failed {}, with status {status}",
                admin::name(command)
            ),
            Error::Offset { offset, limit } => write!(
                formatter,
                "the device named offset {offset:#x}, beyond its BAR's {limit:#x} bytes"
            ),
            Error::Unusable(reason) => formatter.write_str(reason),
        }
    }
}

/// The device, as it described itself, and as the driver set it up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Description {
    /// Its version, and its controller's.
    pub version: u32,
    pub controller: u32,
    pub mac: [u8; 6],
    pub max_mtu: u32,
    /// The features it has, a bit for each by its ID.
    pub features: u32,
    /// Its transmit and receive queues, each a submission queue and its completion queue, as many as it has of the scarcer; and their most entries.
    pub transmit_queues: u32,
    pub receive_queues: u32,
    pub transmit_depth: u32,
    pub receive_depth: u32,
    /// Its low-latency queues, and their most entries, none if it has none it can use; and the most bytes a burst may write into its memory between doorbells, or 0 for no limit.
    pub low_latency_queues: u32,
    pub low_latency_depth: u32,
    pub low_latency_burst: u16,
}

/// The device, set up: as it described itself, whether its transmit queues are low-latency, their depths, and its queue pairs, one for each shard of the network.
pub struct Ena<H> {
    pub description: Description,
    pub low_latency: bool,
    pub transmit_depth: u16,
    pub receive_depth: u16,
    pub pairs: Vec<QueuePair<H>>,
}

/// The features `DEVICE_ATTRIBUTES` names, by their IDs.
const FEATURE_LOW_LATENCY: u32 = 4;
const FEATURE_MAX_QUEUES_EXTENDED: u32 = 7;
const FEATURE_MTU: u32 = 14;
const FEATURE_EVENTS: u32 = 26;

/// The most entries the driver gives each queue: enough to keep the link busy over long paths, and few enough for every CPU's.
const DEPTH: u32 = 256;

/// The MTU the stack sends within.
const MTU: u32 = 1500;

/// The registers, read directly, or, from a device whose PCI revision says so, through memory: the driver writes which register it would read, and the device writes its value into memory the driver gave it.
struct Registers {
    readless: Option<(Memory, u16)>,
}

impl Registers {
    fn read<H: Hardware>(&mut self, hardware: &H, offset: usize) -> Result<u32, Error> {
        let Some((memory, sequence)) = &mut self.readless else {
            return Ok(u32::from_le(hardware.read32(offset)));
        };
        *sequence = sequence.wrapping_add(1);
        // A response that cannot be this one's, until the device writes it.
        memory.write16(0, sequence.wrapping_add(0xDEAD));
        hardware.write32(
            REGISTER_READ,
            ((offset as u32) << 16 | u32::from(*sequence)).to_le(),
        );
        for _ in 0..REGISTER_POLLS {
            if memory.read16(0) == *sequence && usize::from(memory.read16(2)) == offset {
                return Ok(memory.read32(4));
            }
            hardware.pause();
        }
        Err(Error::Register(offset))
    }

    /// Tell the device where to write what it reads; a reset forgets it.
    fn give<H: Hardware>(&self, hardware: &H) {
        if let Some((memory, _)) = &self.readless {
            write_address(hardware, REGISTER_RESPONSE, memory.address());
        }
    }
}

/// Write `address` into the pair of registers at `offset`, its low half then its high.
fn write_address<H: Hardware>(hardware: &H, offset: usize, address: u64) {
    hardware.write32(offset, (address as u32).to_le());
    hardware.write32(offset + 4, ((address >> 32) as u32).to_le());
}

/// At least `size` bytes of the device's memory, in whole pages.
pub(crate) fn allocate<H: Hardware>(hardware: &H, size: usize) -> Result<Memory, Error> {
    hardware
        .allocate(size.next_multiple_of(PAGE))
        .ok_or(Error::NoMemory)
}

/// The device at `hardware`, of PCI revision `revision`, with an MSI-X table of `entries`: set up with up to `pairs` queue pairs, as far as it has them, each raising its own MSI-X entry, after the first, the device's own, for its admin queue and events, which the driver polls. A device that fails once it has been reset is reset again, so that it reaches no memory after.
pub fn start<H: Hardware + Clone>(
    hardware: H,
    revision: u8,
    entries: u16,
    pairs: usize,
) -> Result<Ena<H>, Error> {
    if entries < 2 {
        return Err(Error::Unusable(
            "the device has too few MSI-X entries for a queue pair",
        ));
    }
    // A revision whose lowest bit is clear has its registers read through memory (Linux's `ENA_MMIO_DISABLE_REG_READ`).
    let mut registers = Registers {
        readless: if revision & 1 == 0 {
            Some((allocate(&hardware, PAGE)?, 0))
        } else {
            None
        },
    };
    registers.give(&hardware);
    let status = registers.read(&hardware, DEVICE_STATUS)?;
    let capabilities = registers.read(&hardware, CAPABILITIES)?;
    if status & STATUS_READY == 0 {
        return Err(Error::Unusable("the device is not ready"));
    }
    // In 100 ms; and so in pauses.
    let reset_timeout = u64::from((capabilities >> 1) & 0x1F) * 100_000_000 / PAUSE;
    if reset_timeout == 0 {
        return Err(Error::Unusable("the device gives no time to reset in"));
    }
    reset(&hardware, &mut registers, reset_timeout)?;
    configure(&hardware, &mut registers, capabilities, entries, pairs).inspect_err(|_| {
        let _ = reset(&hardware, &mut registers, reset_timeout);
    })
}

/// Reset the device, waiting `polls` pauses for it to start, and as many to finish.
fn reset<H: Hardware>(hardware: &H, registers: &mut Registers, polls: u64) -> Result<(), Error> {
    hardware.write32(DEVICE_CONTROL, CONTROL_RESET.to_le());
    registers.give(hardware);
    for resetting in [true, false] {
        let mut waited = 0;
        while (registers.read(hardware, DEVICE_STATUS)? & STATUS_RESETTING != 0) != resetting {
            if waited == polls {
                return Err(Error::Reset);
            }
            waited += 1;
            hardware.pause();
        }
        if resetting {
            hardware.write32(DEVICE_CONTROL, 0);
        }
    }
    Ok(())
}

/// Describe the device, give it its admin queues, and create its queue pairs.
fn configure<H: Hardware + Clone>(
    hardware: &H,
    registers: &mut Registers,
    capabilities: u32,
    entries: u16,
    pairs: usize,
) -> Result<Ena<H>, Error> {
    let mut description = Description {
        version: registers.read(hardware, VERSION)?,
        controller: registers.read(hardware, CONTROLLER_VERSION)?,
        ..Description::default()
    };
    // Its major, minor and subminor version at least 0.0.1.
    if description.controller & 0x00FF_FFFF == 0 {
        return Err(Error::Unusable("the device's controller has no version"));
    }
    let width = (capabilities >> 8) & 0xFF;
    if !(32..=48).contains(&width) {
        return Err(Error::Unusable(
            "the device reaches memory with addresses of a width out of range",
        ));
    }
    // In 100 ms, or 3 s by default; and so in pauses.
    let timeout = match (capabilities >> 16) & 0xF {
        0 => 30,
        tenths => u64::from(tenths),
    } * 100_000_000
        / PAUSE;
    let mut admin = AdminQueue::new(
        hardware,
        allocate(hardware, ADMIN_ENTRIES as usize * ENTRY)?,
        allocate(hardware, ADMIN_ENTRIES as usize * ENTRY)?,
        timeout,
    );
    write_address(hardware, ADMIN_BASE, admin.submissions());
    hardware.write32(
        ADMIN_CAPABILITIES,
        (ADMIN_ENTRIES | (ENTRY as u32) << 16).to_le(),
    );
    write_address(hardware, ADMIN_COMPLETION_BASE, admin.completions());
    hardware.write32(
        ADMIN_COMPLETION_CAPABILITIES,
        (ADMIN_ENTRIES | (ENTRY as u32) << 16).to_le(),
    );
    // An event queue, which some firmware needs to exist, with every event disabled below: the driver keeps no watchdog of the device's.
    let events = allocate(hardware, EVENT_ENTRIES as usize * ENTRY)?;
    write_address(hardware, EVENTS_BASE, events.address());
    hardware.write32(
        EVENTS_CAPABILITIES,
        (EVENT_ENTRIES | (ENTRY as u32) << 16).to_le(),
    );
    // The admin queue polled: its interrupt, and the events', masked.
    hardware.write32(INTERRUPT_MASK, 1u32.to_le());
    admin.set_host_info(allocate(hardware, PAGE)?)?;
    admin.describe(&mut description)?;
    let features = description.features;
    let has = |feature: u32| features & (1 << feature) != 0;
    admin.describe_queues(&mut description, has(FEATURE_MAX_QUEUES_EXTENDED))?;
    if has(FEATURE_EVENTS) {
        admin.disable_events()?;
    }
    hardware.write32(EVENTS_HEAD, EVENT_ENTRIES.to_le());
    let low_latency = has(FEATURE_LOW_LATENCY)
        && hardware.device_memory() > 0
        && admin.configure_low_latency(&mut description)?;
    hardware.described(&description);
    if has(FEATURE_MTU) {
        admin.set_mtu(MTU.min(description.max_mtu))?;
    }
    // As many pairs as asked for, the device's queues of each kind allow, and its MSI-X entries after its own.
    let pairs = [
        pairs.max(1) as u32,
        description.transmit_queues,
        description.receive_queues,
        u32::from(entries) - 1,
    ]
    .into_iter()
    .fold(u32::MAX, u32::min);
    if pairs == 0 {
        return Err(Error::Unusable("the device has no queues for a queue pair"));
    }
    // A power of two within the device's depths, and its low-latency queues' if they hold the transmit queues.
    let depth = |most: u32| match DEPTH.min(most) {
        0 | 1 => 0,
        depth => 1 << depth.ilog2(),
    };
    let transmit_depth = depth(if low_latency {
        description
            .transmit_depth
            .min(description.low_latency_depth)
    } else {
        description.transmit_depth
    });
    let receive_depth = depth(description.receive_depth);
    if transmit_depth == 0 || receive_depth == 0 {
        return Err(Error::Unusable("the device's queues are too shallow"));
    }
    let mut pairs = (0..pairs)
        .map(|index| {
            QueuePair::allocate(
                hardware.clone(),
                index as u16,
                transmit_depth as u16,
                receive_depth as u16,
                low_latency,
                description.low_latency_burst,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    // As Linux does: every transmit queue, its completion queue first, then every receive queue.
    for pair in &mut pairs {
        pair.create_transmit(&mut admin)?;
    }
    for pair in &mut pairs {
        pair.create_receive(&mut admin)?;
    }
    Ok(Ena {
        description,
        low_latency,
        transmit_depth: transmit_depth as u16,
        receive_depth: receive_depth as u16,
        pairs,
    })
}

/// Check that `length` bytes at `offset`, which the device named, are within a BAR of `limit` bytes.
pub(crate) fn within(offset: usize, length: usize, limit: usize) -> Result<usize, Error> {
    if offset.checked_add(length).is_some_and(|end| end <= limit) {
        Ok(offset)
    } else {
        Err(Error::Offset { offset, limit })
    }
}
