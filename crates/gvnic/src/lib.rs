// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! gVNIC, Google's virtual NIC, as Google Compute Engine's machines have it: configured through its admin queue (`admin`), and with GQI queues and queue page lists (GQI_QPL, `queue`), which its second-generation machines, such as E2 and N2, use. Not yet DQO's queues, which later machines, such as C3, use alone.
//!
//! Independent of the kernel, so that it builds and tests on the host, against a model of the device, there being no emulator of gVNIC: the kernel gives it the device's registers and doorbells, memory the device reaches, and a pause between polls (`Hardware`). Google publishes no specification of the device; this follows Linux's driver (`drivers/net/ethernet/google/gve`), its structures and its order of operations.
//!
//! The device chooses a receive queue for each packet by receive-side scaling (RSS). It has a hash key of its own, which the kernel can replace once the device is set up (`Admin::configure_rss`).
//!
//! The device has three memory BARs: its registers (BAR 0), big-endian; its MSI-X table (BAR 1); and its doorbells (BAR 2), 32 bits each, the queues' and the interrupts', which it says the indices of. Its admin queue's commands and GQI's descriptors are big-endian too.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod admin;
mod barrier;
mod description;
mod dqo;
mod memory;
mod pair;
mod queue;

#[cfg(test)]
mod model;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_dqo;
#[cfg(test)]
mod tests_rss;

pub use description::{Description, Format, RssSizes};
pub use dqo::Gathered;

/// Memory a frame's payload is read from where it is, which its transmitter keeps until the device completes the frame (`Transmitter::send_gathered`): any shared owner, which dropping releases.
pub type Hold = alloc::sync::Arc<dyn core::any::Any + Send + Sync>;
pub use dqo::{BURST, SEGMENT_SIZES};
pub use memory::Memory;
pub use pair::{QueuePair, Transmitter};
pub use queue::Doorbells;

/// What a queue pair has done since it started: frames written and sent, and of them bursts of TCP segments for the device to cut; attempts refused for want of room, which a sender retrying counts again; frames the device completed, whose buffers came back, so that sent less completed is what is in flight or missed; and frames received, and completions or descriptors dropped, of which a frame spanning several counts each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Statistics {
    pub sent: u64,
    /// Of those sent, bursts of TCP segments for the device to cut.
    pub bursts: u64,
    pub refused: u64,
    pub completed: u64,
    pub received: u64,
    pub dropped: u64,
}

use admin::AdminQueue;
use alloc::vec::Vec;

/// The PCI identity of a gVNIC device: Google's vendor ID, and gVNIC's.
pub const VENDOR: u16 = 0x1AE0;
pub const DEVICE: u16 = 0x0042;

/// BAR 0's registers (Linux's `struct gve_registers`), and BAR 2, the doorbells.
pub const REGISTERS_BAR: u8 = 0;
pub const DOORBELLS_BAR: u8 = 2;
const DEVICE_STATUS: usize = 0x00;
const DRIVER_STATUS: usize = 0x04;
const MAX_TRANSMIT_QUEUES: usize = 0x08;
const MAX_RECEIVE_QUEUES: usize = 0x0C;
/// The admin queue's page number, for a device of revision 0; writing 0 resets the device, which reads it back as 0 once it has.
const ADMIN_QUEUE_PAGE: usize = 0x10;
const ADMIN_QUEUE_DOORBELL: usize = 0x14;
const ADMIN_QUEUE_EVENTS: usize = 0x18;
/// A byte at a time, the driver's name and version.
const DRIVER_VERSION: usize = 0x1F;
/// The admin queue's address and length, for a device of revision 1 or later, which `DRIVER_STATUS` then starts and resets.
const ADMIN_QUEUE_BASE_HIGH: usize = 0x20;
const ADMIN_QUEUE_BASE_LOW: usize = 0x24;
const ADMIN_QUEUE_LENGTH: usize = 0x28;

/// In `DEVICE_STATUS`: the link is up; and, from a device of revision 1 or later, it has reset.
const DEVICE_RESET_REQUESTED: u32 = 1 << 1;
const DEVICE_LINK_UP: u32 = 1 << 2;
const DEVICE_IS_RESET: u32 = 1 << 4;
/// In `DRIVER_STATUS`: run the admin queue; reset.
const DRIVER_RUN: u32 = 1 << 0;
const DRIVER_RESET: u32 = 1 << 1;

/// The page size of the device's memory, as it reaches it.
const PAGE: usize = 4096;

/// How many pauses to wait for the device: an admin command, or a reset. About 2 s, at `Hardware::pause`'s 10 µs, as Linux's 100 polls 20 ms apart.
pub(crate) const POLLS: u32 = 200_000;

/// What the driver needs of the machine: the device's registers and doorbells, memory the device reaches, and a pause between polls.
///
/// Registers and doorbells are read and written as memory holds them: the driver gives and takes their bytes, big-endian, in a native integer, which an implementation reads and writes as is, volatile.
pub trait Hardware {
    /// BAR 0's 32-bit register at `offset`.
    fn read32(&self, offset: usize) -> u32;
    fn write32(&self, offset: usize, value: u32);
    fn write16(&self, offset: usize, value: u16);
    fn write8(&self, offset: usize, value: u8);
    /// How many doorbells BAR 2 has, 4 bytes each: the device's indices must be below it.
    fn doorbells(&self) -> u32;
    /// Write BAR 2's doorbell `index`, 4 × `index` bytes in, which is below `doorbells`.
    fn ring(&self, index: u32, value: u32);
    /// `size` bytes of zeroed memory, whole pages of 4096 bytes, aligned to one, that the device reaches, and nothing else shares; never freed, since the device may reach it until it resets. `None` if there is none.
    fn allocate(&self, size: usize) -> Option<Memory>;
    /// Wait about 10 µs, between polls of the device.
    fn pause(&self);
    /// Told what the device said of itself, as soon as it has, so that a setup failing after can still be read: by default, nothing.
    fn described(&self, description: &Description) {
        let _ = description;
    }
    /// Told something worth saying of the device: how it took the driver's capabilities, and faults, such as the first frame dropped for each reason, so that a first run on a machine's gVNIC can be read.
    fn note(&self, note: core::fmt::Arguments<'_>);
}

/// Why the device cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Memory for the device ran out.
    NoMemory,
    /// The device did not finish the admin command with this opcode in time.
    Timeout(u32),
    /// The device failed the admin command with this opcode, with this status.
    Failed { command: u32, status: u32 },
    /// The device is not one the driver can use, as it says why.
    Unusable(&'static str),
    /// The device named a doorbell at this index, beyond the BAR's doorbells, of which there are this many.
    Doorbell { index: u32, limit: u32 },
    /// The device did not say in time that it was reset, so it may still reach the memory it was given.
    NotReset,
    /// The device came back from a reset other than it was: of another format, MTU or MAC address, or with fewer queue pairs.
    Changed,
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Error::NoMemory => formatter.write_str("out of memory for the device"),
            Error::Timeout(command) => write!(
                formatter,
                "the device did not finish {} in time",
                admin::name(command)
            ),
            Error::Failed { command, status } => write!(
                formatter,
                "the device failed {}, with status {status:#x}",
                admin::name(command)
            ),
            Error::Unusable(reason) => formatter.write_str(reason),
            Error::Changed => formatter.write_str(
                "the device came back from its reset with another format, MTU, MAC address or number of queue pairs",
            ),
            Error::NotReset => formatter.write_str(
                "the device did not say in time that it was reset, so may still reach its memory",
            ),
            Error::Doorbell { index, limit } => write!(
                formatter,
                "the device named doorbell {index:#x}, beyond its BAR's {limit:#x}"
            ),
        }
    }
}

/// The device, set up: as it described itself, with its MAC address and MTU; its notification blocks; whether its link was up; and its queue pairs, one for each shard of the network.
pub struct Gvnic<H> {
    pub description: Description,
    pub blocks: u16,
    pub link: bool,
    pub pairs: Vec<QueuePair<H>>,
    pub admin: Admin<H>,
}

/// The device's admin queue, for configuring it after setup.
///
/// Resetting the device ends its use. Setting the device up again gives a new one.
pub struct Admin<H> {
    hardware: H,
    queue: AdminQueue,
    rss: Option<RssSizes>,
    pairs: usize,
}

impl<H: Hardware> Admin<H> {
    /// Set the hash key for receive-side scaling, and assign `buckets` to the queue pairs in turn.
    ///
    /// From then on, the device hashes each TCP or UDP packet's source address, destination address, source port and destination port with the Toeplitz hash. The hash's low bits choose the bucket, and so the queue pair. `buckets` must be a power of two.
    ///
    /// # Errors
    ///
    /// Fails if the device does not support this, needs a key of another length, has a table that is not a multiple of `buckets`, or refuses the command. The device then keeps its current configuration.
    pub fn configure_rss(&mut self, key: &[u8], buckets: usize) -> Result<(), Error> {
        let sizes = self.rss.ok_or(Error::Unusable(
            "the device does not let the driver configure RSS",
        ))?;
        let table_length = usize::from(sizes.table);
        if key.len() != usize::from(sizes.key)
            || table_length == 0
            || !table_length.is_multiple_of(buckets)
        {
            return Err(Error::Unusable(
                "the device's RSS key or table has an unsupported size",
            ));
        }
        let key_memory = allocate(&self.hardware, key.len())?;
        key_memory.copy_from(0, key);
        let table = allocate(&self.hardware, table_length * 4)?;
        for entry in 0..table_length {
            table.write32(entry * 4, (entry % buckets % self.pairs) as u32);
        }
        self.queue
            .configure_rss(&self.hardware, &key_memory, sizes.key, &table, sizes.table)
    }
}

/// The least time between a DQO queue pair's interrupts, of each queue, in microseconds, in the device's units of 2 µs, the odd one less: frames, or completions, that come within it of the last interrupt wait for the next, so that a busy queue's owner is woken for more of them at once. GQI's queues take none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Intervals {
    pub receive: u32,
    pub transmit: u32,
}

impl Intervals {
    /// The most the device's field holds: 12 bits of 2 µs.
    pub const MAXIMUM: u32 = 0xFFF * 2;
}

impl Default for Intervals {
    /// As Linux's driver sets them (`GVE_RX_IRQ_RATELIMIT_US_DQO` and `GVE_TX_IRQ_RATELIMIT_US_DQO`). Rate limits, not delays, as far as measured: a lone connection's round trip on GCE's C4 was unchanged by either.
    fn default() -> Self {
        Self {
            receive: 20,
            transmit: 50,
        }
    }
}

/// The device at `hardware`, of PCI revision `revision`, with an MSI-X table of `entries`: set up with up to `pairs` queue pairs, as far as it has them, their interrupts as far apart as `Intervals::default`. A device that fails once its admin queue runs is reset, so that it reaches no memory after.
pub fn start<H: Hardware + Clone>(
    hardware: H,
    revision: u8,
    entries: u16,
    pairs: usize,
) -> Result<Gvnic<H>, Error> {
    start_with(hardware, revision, entries, pairs, Intervals::default())
}

/// The device, set up as `start` sets it up, its DQO queues' interrupts at least `intervals` apart, each at most `Intervals::MAXIMUM`.
pub fn start_with<H: Hardware + Clone>(
    hardware: H,
    revision: u8,
    entries: u16,
    pairs: usize,
    intervals: Intervals,
) -> Result<Gvnic<H>, Error> {
    // Notification blocks, which each raise their own MSI-X entry: an even number of them, half for transmit queues, half for receive ones, the device's management entry after them (Linux's `gve_alloc_notify_blocks`).
    let blocks = entries.saturating_sub(1) & !1;
    if blocks == 0 {
        return Err(Error::Unusable(
            "the device has too few MSI-X entries for a queue pair",
        ));
    }
    let transmit_queues = u32::from_be(hardware.read32(MAX_TRANSMIT_QUEUES));
    let receive_queues = u32::from_be(hardware.read32(MAX_RECEIVE_QUEUES));
    for byte in concat!("GVE-base-kernel-", env!("CARGO_PKG_VERSION"), "\n").bytes() {
        hardware.write8(DRIVER_VERSION, byte);
    }
    let memory = allocate(&hardware, PAGE)?;
    // The queue zeroed before the device is told of it.
    barrier::order_writes();
    if revision == 0 {
        // A page number of 32 bits: the queue must be below 16 TiB.
        let page = u32::try_from(memory.address() / PAGE as u64)
            .map_err(|_| Error::Unusable("the admin queue is out of the device's reach"))?;
        hardware.write32(ADMIN_QUEUE_PAGE, page.to_be());
    } else {
        hardware.write16(ADMIN_QUEUE_LENGTH, (PAGE as u16).to_be());
        hardware.write32(
            ADMIN_QUEUE_BASE_HIGH,
            ((memory.address() >> 32) as u32).to_be(),
        );
        hardware.write32(ADMIN_QUEUE_BASE_LOW, (memory.address() as u32).to_be());
        hardware.write32(DRIVER_STATUS, DRIVER_RUN.to_be());
    }
    let admin = AdminQueue::new(memory);
    let limits = Limits {
        transmit_queues,
        receive_queues,
        blocks,
        pairs,
        intervals,
    };
    configure(&hardware, admin, limits).inspect_err(|_| {
        reset(&hardware, revision);
    })
}

/// What bounds the queue pairs: the device's queues of each kind, its notification blocks, and how many the kernel asks for.
#[derive(Clone, Copy)]
struct Limits {
    transmit_queues: u32,
    receive_queues: u32,
    blocks: u16,
    pairs: usize,
    intervals: Intervals,
}

/// Describe the device, give it its resources, and create its queue pairs.
fn configure<H: Hardware + Clone>(
    hardware: &H,
    mut admin: AdminQueue,
    limits: Limits,
) -> Result<Gvnic<H>, Error> {
    let description = describe(hardware, &mut admin)?;
    let blocks = limits.blocks;
    let gqi = description.format == Format::Gqi;
    // For GQI, each pair's transmit queue's pages, and its receive queue's, one for each of its descriptors, within the most the device registers; DQO registers none.
    let pages = u64::from(description.transmit_pages) + u64::from(description.receive_entries);
    let registered = if gqi {
        description.registered_pages / pages
    } else {
        u64::MAX
    };
    let pairs = [
        limits.pairs.max(1) as u64,
        u64::from(limits.transmit_queues),
        u64::from(limits.receive_queues),
        u64::from(blocks / 2),
        match description.default_queues {
            0 => u64::MAX,
            queues => u64::from(queues),
        },
        registered,
    ]
    .into_iter()
    .fold(u64::MAX, u64::min) as u32;
    if pairs == 0 {
        return Err(Error::Unusable(
            "the device has room for no queue pair: no queues, or too few pages",
        ));
    }
    // The device's counters, which GQI's transmit queues count completions in, a page at least, and each notification block's interrupt doorbell, which it writes the index of into a cache line of its own (Linux's `struct gve_irq_db`).
    let counters = allocate(hardware, (usize::from(description.counters) * 4).max(4))?;
    let doorbells = allocate(hardware, usize::from(blocks) * queue::INTERRUPT_STRIDE)?;
    admin.configure_resources(
        hardware,
        &counters,
        description.counters,
        &doorbells,
        blocks,
        if gqi { admin::GQI_QPL } else { admin::DQO_RDA },
    )?;
    let link = u32::from_be(hardware.read32(DEVICE_STATUS)) & DEVICE_LINK_UP != 0;
    let placement = |index| queue::Placement {
        index,
        transmit_list: index,
        // After every transmit queue's, as many as the blocks allow, as Linux numbers them.
        receive_list: limits.transmit_queues.min(u32::from(blocks / 2)) + index,
        transmit_block: index,
        receive_block: u32::from(blocks / 2) + index,
    };
    let mut pairs = if gqi {
        let pairs = (0..pairs)
            .map(|index| {
                queue::QueuePair::allocate(
                    hardware.clone(),
                    &description,
                    placement(index),
                    &doorbells,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        // As Linux does: every transmit queue's page list, then every receive queue's; then the transmit queues, then the receive queues. One list of the pages' addresses, with room for either queue's, serves for each, the device reading it only while it registers it.
        let most =
            usize::from(description.transmit_pages).max(usize::from(description.receive_entries));
        let addresses = allocate(hardware, most * 8)?;
        for receive in [false, true] {
            for pair in &pairs {
                pair.register(&mut admin, &addresses, receive)?;
            }
        }
        pairs.into_iter().map(QueuePair::Gqi).collect::<Vec<_>>()
    } else {
        (0..pairs)
            .map(|index| {
                dqo::QueuePair::allocate(
                    hardware.clone(),
                    &description,
                    placement(index),
                    &doorbells,
                    limits.intervals,
                )
                .map(QueuePair::Dqo)
            })
            .collect::<Result<Vec<_>, _>>()?
    };
    for pair in &mut pairs {
        pair.create_transmit(&mut admin, &counters, description.counters)?;
    }
    for pair in &mut pairs {
        pair.create_receive(&mut admin)?;
    }
    Ok(Gvnic {
        admin: Admin {
            hardware: hardware.clone(),
            queue: admin,
            rss: description.rss,
            pairs: pairs.len(),
        },
        description,
        blocks,
        link,
        pairs,
    })
}

/// Ask the device to describe itself, and check that the driver can use it.
fn describe<H: Hardware>(hardware: &H, admin: &mut AdminQueue) -> Result<Description, Error> {
    // Tell it first what the driver can do, as Linux does; a device that refuses or lacks it is used still, as E2's served without it.
    let information = allocate(hardware, PAGE)?;
    match admin.verify_driver(hardware, &information) {
        Ok(()) => hardware.note(format_args!("the device took the driver's capabilities")),
        Err(Error::Failed { status, .. }) => hardware.note(format_args!(
            "the device refused the driver's capabilities, with status {status:#x}"
        )),
        Err(error) => return Err(error),
    }
    let memory = allocate(hardware, PAGE)?;
    admin.describe_device(hardware, &memory)?;
    let description = description::parse(&memory.read(0, PAGE))?;
    hardware.described(&description);
    Ok(description)
}

/// The device at `hardware`'s status register, which says, when it raises its management interrupt, whether it asks to be reset (`reset_requested`), its link is up, or it asks for statistics (Linux's `gve_handle_status`).
pub fn status<H: Hardware>(hardware: &H) -> u32 {
    u32::from_be(hardware.read32(DEVICE_STATUS))
}

/// Whether the device's `status` asks for it to be reset.
pub fn reset_requested(status: u32) -> bool {
    status & DEVICE_RESET_REQUESTED != 0
}

/// Reset the device at `hardware`, so that it reaches none of the memory it was given, and set it up again, as `start` does, with new queues: as Linux's `gve_reset` does when the device asks. The old queue pairs are not to be used after; their memory, unless this fails with `Error::NotReset`, the device reaches no more, whether or not it then sets up.
///
/// The device must be as it was, as the network was set up for it: of the format, MTU and MAC address in `previous`, with `pairs` queue pairs, their interrupts `intervals` apart as before; one that comes back otherwise is reset again, and refused (`Error::Changed`).
pub fn restart<H: Hardware + Clone>(
    hardware: H,
    revision: u8,
    entries: u16,
    pairs: usize,
    intervals: Intervals,
    previous: &Description,
) -> Result<Gvnic<H>, Error> {
    if !reset(&hardware, revision) {
        return Err(Error::NotReset);
    }
    let started = start_with(hardware.clone(), revision, entries, pairs, intervals)?;
    let now = &started.description;
    if (now.format, now.mtu, now.mac) != (previous.format, previous.mtu, previous.mac)
        || started.pairs.len() != pairs
    {
        drop(started);
        reset(&hardware, revision);
        return Err(Error::Changed);
    }
    Ok(started)
}

/// At least `size` bytes of the device's memory, in whole pages.
pub(crate) fn allocate<H: Hardware>(hardware: &H, size: usize) -> Result<Memory, Error> {
    hardware
        .allocate(size.next_multiple_of(PAGE))
        .ok_or(Error::NoMemory)
}

/// Reset the device, so that it reaches no memory after, waiting for it to say it has; returns whether it did in time.
fn reset<H: Hardware>(hardware: &H, revision: u8) -> bool {
    let done = if revision == 0 {
        hardware.write32(ADMIN_QUEUE_PAGE, 0);
        |hardware: &H| hardware.read32(ADMIN_QUEUE_PAGE) == 0
    } else {
        hardware.write32(DRIVER_STATUS, DRIVER_RESET.to_be());
        |hardware: &H| u32::from_be(hardware.read32(DEVICE_STATUS)) & DEVICE_IS_RESET != 0
    };
    for _ in 0..POLLS {
        if done(hardware) {
            // Before the memory that the device reached is used for anything else, on this CPU or another, as Linux's `readl` orders it.
            barrier::order_reads();
            return true;
        }
        hardware.pause();
    }
    false
}
