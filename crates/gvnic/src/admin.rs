// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! The admin queue, which configures the device (Linux's `gve_adminq.c`): a page of 64 commands of 64 bytes, each a big-endian opcode, a status the device writes, and up to 56 bytes of what the command takes. The driver writes a command at its count of those it made, rings the admin queue's doorbell with that count, and polls the device's count of those it finished, one command at a time.

use crate::barrier;
use crate::memory::Memory;
use crate::{ADMIN_QUEUE_DOORBELL, ADMIN_QUEUE_EVENTS, Error, Hardware, PAGE, POLLS};

pub(crate) const DESCRIBE_DEVICE: u32 = 0x1;
pub(crate) const CONFIGURE_DEVICE_RESOURCES: u32 = 0x2;
pub(crate) const REGISTER_PAGE_LIST: u32 = 0x3;
pub(crate) const CREATE_TRANSMIT_QUEUE: u32 = 0x5;
pub(crate) const CREATE_RECEIVE_QUEUE: u32 = 0x6;
pub(crate) const CONFIGURE_RSS: u32 = 0xA;
pub(crate) const VERIFY_DRIVER_COMPATIBILITY: u32 = 0xF;

/// The status of a command the device finished well.
pub(crate) const PASSED: u32 = 0x1;

/// The commands the queue holds, and the size of each.
const COMMANDS: u32 = 64;
const COMMAND: usize = 64;

/// The version of the device descriptor asked for.
const DESCRIPTOR_VERSION: u32 = 1;

/// The queue formats the driver uses: GQI with queue page lists, and DQO with raw addressing.
pub(crate) const GQI_QPL: u8 = 2;
pub(crate) const DQO_RDA: u8 = 3;

/// The receive buffers' size: room for a frame of 1514 bytes and GQI's 2 bytes before it, half a page.
pub(crate) const RECEIVE_BUFFER: u16 = 2048;

/// A command's name, for messages.
pub(crate) fn name(command: u32) -> &'static str {
    match command {
        DESCRIBE_DEVICE => "DESCRIBE_DEVICE",
        CONFIGURE_DEVICE_RESOURCES => "CONFIGURE_DEVICE_RESOURCES",
        REGISTER_PAGE_LIST => "REGISTER_PAGE_LIST",
        CREATE_TRANSMIT_QUEUE => "CREATE_TX_QUEUE",
        CREATE_RECEIVE_QUEUE => "CREATE_RX_QUEUE",
        CONFIGURE_RSS => "CONFIGURE_RSS",
        VERIFY_DRIVER_COMPATIBILITY => "VERIFY_DRIVER_COMPATIBILITY",
        _ => "an admin command",
    }
}

/// What a command takes, written big-endian at offsets into it.
struct Payload([u8; COMMAND - 8]);

impl Payload {
    fn new() -> Self {
        Self([0; COMMAND - 8])
    }

    fn put<const N: usize>(mut self, offset: usize, bytes: [u8; N]) -> Self {
        self.0[offset..offset + N].copy_from_slice(&bytes);
        self
    }

    fn u8(self, offset: usize, value: u8) -> Self {
        self.put(offset, [value])
    }

    fn u16(self, offset: usize, value: u16) -> Self {
        self.put(offset, value.to_be_bytes())
    }

    fn u32(self, offset: usize, value: u32) -> Self {
        self.put(offset, value.to_be_bytes())
    }

    fn u64(self, offset: usize, value: u64) -> Self {
        self.put(offset, value.to_be_bytes())
    }
}

/// A transmit queue to create: its number, its resources' and ring's addresses, its ring's size, its queue page list, and its notification block.
pub(crate) struct TransmitQueue {
    pub index: u32,
    pub resources: u64,
    pub ring: u64,
    pub size: u16,
    pub list: u32,
    pub block: u32,
    /// DQO's completion queue, and its size: none for GQI.
    pub completions: u64,
    pub completions_size: u16,
}

/// A receive queue to create: as a transmit queue, with its descriptor ring and its data ring.
pub(crate) struct ReceiveQueue {
    pub index: u32,
    pub resources: u64,
    pub descriptors: u64,
    pub data: u64,
    pub size: u16,
    pub list: u32,
    pub block: u32,
    /// DQO's buffer queue's size, its descriptors being its completion queue and its data its buffer queue; 0 for GQI, whose queue the device numbers by its index too.
    pub buffers: u16,
}

pub(crate) struct AdminQueue {
    memory: Memory,
    /// The commands made, which the doorbell is rung with.
    made: u32,
}

impl AdminQueue {
    pub fn new(memory: Memory) -> Self {
        Self { memory, made: 0 }
    }

    /// Run the command `opcode`, which takes `payload`, waiting for the device to finish it.
    fn run<H: Hardware>(
        &mut self,
        hardware: &H,
        opcode: u32,
        payload: Payload,
    ) -> Result<(), Error> {
        let slot = self
            .memory
            .part((self.made % COMMANDS) as usize * COMMAND, COMMAND);
        slot.write32(0, opcode);
        slot.write32(4, 0);
        slot.copy_from(8, &payload.0);
        self.made = self.made.wrapping_add(1);
        // The command, and what it points at, before the device is told of it.
        barrier::order_writes();
        hardware.write32(ADMIN_QUEUE_DOORBELL, self.made.to_be());
        let mut polls = 0;
        while u32::from_be(hardware.read32(ADMIN_QUEUE_EVENTS)) != self.made {
            if polls == POLLS {
                return Err(Error::Timeout(opcode));
            }
            polls += 1;
            hardware.pause();
        }
        // What the device wrote, after it said it finished.
        barrier::order_reads();
        match slot.read32(4) {
            PASSED => Ok(()),
            status => Err(Error::Failed {
                command: opcode,
                status,
            }),
        }
    }

    /// Tell the device what the driver is and can do (Linux's `struct gve_driver_info`, 304 bytes), written into `memory`, a page: Linux's operating system type, there being none other but DPDK's, since it follows Linux's driver; base-kernel's name and version, in place of the kernel's; and its capabilities: GQI's queues with queue page lists, DQO's with raw addressing, and DQO's misses as packet completions with a bit of their tag.
    pub fn verify_driver<H: Hardware>(
        &mut self,
        hardware: &H,
        memory: &Memory,
    ) -> Result<(), Error> {
        const LINUX: u8 = 1;
        const CAPABILITIES: u64 = (1 << 0) | (1 << 3) | (1 << 4);
        const LENGTH: u64 = 304;
        memory.write8(0, LINUX);
        memory.write64(16, CAPABILITIES);
        memory.copy_from(48, b"base-kernel");
        memory.copy_from(176, env!("CARGO_PKG_VERSION").as_bytes());
        let payload = Payload::new().u64(0, LENGTH).u64(8, memory.address());
        self.run(hardware, VERIFY_DRIVER_COMPATIBILITY, payload)
    }

    /// Have the device write its descriptor into `memory`, a page.
    pub fn describe_device<H: Hardware>(
        &mut self,
        hardware: &H,
        memory: &Memory,
    ) -> Result<(), Error> {
        let payload = Payload::new()
            .u64(0, memory.address())
            .u32(8, DESCRIPTOR_VERSION)
            .u32(12, PAGE as u32);
        self.run(hardware, DESCRIBE_DEVICE, payload)
    }

    /// Give the device its `count` counters, and the interrupt doorbells of its `blocks` notification blocks, for queues of `format`.
    pub fn configure_resources<H: Hardware>(
        &mut self,
        hardware: &H,
        counters: &Memory,
        count: u16,
        doorbells: &Memory,
        blocks: u16,
        format: u8,
    ) -> Result<(), Error> {
        let payload = Payload::new()
            .u64(0, counters.address())
            .u64(8, doorbells.address())
            .u32(16, u32::from(count))
            .u32(20, u32::from(blocks))
            .u32(24, crate::queue::INTERRUPT_STRIDE as u32)
            // The notification blocks raise MSI-X entries from 0, the device's management entry after them.
            .u32(28, 0)
            .u8(32, format);
        self.run(hardware, CONFIGURE_DEVICE_RESOURCES, payload)
    }

    /// Register queue page list `list`: the pages of `pages`, whose addresses `addresses` has room to list.
    pub fn register_pages<H: Hardware>(
        &mut self,
        hardware: &H,
        list: u32,
        pages: &Memory,
        addresses: &Memory,
    ) -> Result<(), Error> {
        let count = pages.size() / PAGE;
        for page in 0..count {
            addresses.write64(page * 8, pages.address() + (page * PAGE) as u64);
        }
        let payload = Payload::new()
            .u32(0, list)
            .u32(4, count as u32)
            .u64(8, addresses.address())
            .u64(16, PAGE as u64);
        self.run(hardware, REGISTER_PAGE_LIST, payload)
    }

    pub fn create_transmit_queue<H: Hardware>(
        &mut self,
        hardware: &H,
        queue: &TransmitQueue,
    ) -> Result<(), Error> {
        let payload = Payload::new()
            .u32(0, queue.index)
            .u64(8, queue.resources)
            .u64(16, queue.ring)
            .u32(24, queue.list)
            .u32(28, queue.block)
            .u64(32, queue.completions)
            .u16(40, queue.size)
            .u16(42, queue.completions_size);
        self.run(hardware, CREATE_TRANSMIT_QUEUE, payload)
    }

    pub fn create_receive_queue<H: Hardware>(
        &mut self,
        hardware: &H,
        queue: &ReceiveQueue,
    ) -> Result<(), Error> {
        let payload = Payload::new()
            .u32(0, queue.index)
            .u32(4, if queue.buffers == 0 { queue.index } else { 0 })
            .u32(12, queue.block)
            .u64(16, queue.resources)
            .u64(24, queue.descriptors)
            .u64(32, queue.data)
            .u32(40, queue.list)
            .u16(44, queue.size)
            .u16(46, RECEIVE_BUFFER)
            .u16(48, queue.buffers);
        self.run(hardware, CREATE_RECEIVE_QUEUE, payload)
    }

    /// Configure receive-side scaling: choose the receive queue of each TCP and UDP packet by a Toeplitz hash of its addresses and ports. `table` holds `entries` queue indices of 32 bits each.
    pub fn configure_rss<H: Hardware>(
        &mut self,
        hardware: &H,
        key: &Memory,
        key_length: u16,
        table: &Memory,
        entries: u16,
    ) -> Result<(), Error> {
        // As in Linux's `enum gve_rss_hash_type`, and `ETH_RSS_HASH_TOP`.
        const TCP_IPV4: u16 = 1 << 1;
        const TCP_IPV6: u16 = 1 << 4;
        const UDP_IPV4: u16 = 1 << 6;
        const UDP_IPV6: u16 = 1 << 7;
        const TOEPLITZ: u8 = 1;
        let payload = Payload::new()
            .u16(0, TCP_IPV4 | TCP_IPV6 | UDP_IPV4 | UDP_IPV6)
            .u8(2, TOEPLITZ)
            .u16(4, key_length)
            .u16(6, entries)
            .u64(8, key.address())
            .u64(16, table.address());
        self.run(hardware, CONFIGURE_RSS, payload)
    }
}
