// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The admin queue, which configures the device (Linux's `ena_com.c`): 32 commands of 64 bytes, each a command ID, an opcode and flags with a phase bit, and what the command takes; and a completion queue of as many, each the command ID it answers, a status, flags with a phase bit, and what the device answers. The driver writes a command at its count of those it made, rings the doorbell with that count, and polls the completion queue for an entry whose phase is the one it expects, which flips each time the queue wraps, one command at a time.
//!
//! Its features are read and set with `GET_FEATURE` and `SET_FEATURE`, by their IDs, what each takes at byte 20 of the command, and what the device answers at byte 8 of its completion.

use crate::memory::Memory;
use crate::{ADMIN_DOORBELL, ADMIN_ENTRIES, Description, ENTRY, Error, Hardware};
use core::sync::atomic::{Ordering, fence};

pub(crate) const CREATE_SQ: u8 = 1;
pub(crate) const CREATE_CQ: u8 = 3;
pub(crate) const GET_FEATURE: u8 = 8;
pub(crate) const SET_FEATURE: u8 = 9;

/// The features the driver reads or sets, by their IDs.
pub(crate) const DEVICE_ATTRIBUTES: u8 = 1;
pub(crate) const MAX_QUEUES: u8 = 2;
pub(crate) const LOW_LATENCY: u8 = 4;
pub(crate) const MAX_QUEUES_EXTENDED: u8 = 7;
pub(crate) const MTU: u8 = 14;
pub(crate) const EVENTS: u8 = 26;
pub(crate) const HOST_INFO: u8 = 28;

/// A submission queue's direction, in its identity's top 3 bits; and where it is, in the device's memory or the host's.
pub(crate) const TRANSMIT: u8 = 1;
pub(crate) const RECEIVE: u8 = 2;
pub(crate) const HOST_MEMORY: u8 = 1;
pub(crate) const DEVICE_MEMORY: u8 = 3;

/// The version of the extended queue limits the driver reads.
const MAX_QUEUES_EXTENDED_VERSION: u8 = 1;

/// Low-latency queues' layout: headers inline in each entry; entries of 128 bytes; two descriptors before the header; and the accelerations the driver takes, its meta descriptors not cached and its bursts limited.
const INLINE_HEADERS: u16 = 1;
const ENTRIES_128: u16 = 1;
const TWO_DESCRIPTORS: u16 = 2;
const ACCELERATIONS: u16 = 0x3;

/// What the driver says of itself (Linux's `ena_admin_host_info`): the operating system's type, as iPXE says it, since none other is there for a driver neither Linux's nor DPDK's nor FreeBSD's, and the device's firmware has been fixed to take it; a driver version of 2, as iPXE gives, which the firmware, judging drivers by it, takes on every generation; and the specification it follows, 2.0.
const OPERATING_SYSTEM: u32 = 5;
const DRIVER_VERSION: u32 = 2;
const SPECIFICATION: u16 = 0x0200;

/// A command's name, for messages.
pub(crate) fn name(command: u8) -> &'static str {
    match command {
        CREATE_SQ => "CREATE_SQ",
        CREATE_CQ => "CREATE_CQ",
        GET_FEATURE => "GET_FEATURE",
        SET_FEATURE => "SET_FEATURE",
        _ => "an admin command",
    }
}

/// A command, written little-endian at offsets into it.
struct Command([u8; ENTRY]);

impl Command {
    fn new(opcode: u8) -> Self {
        let mut bytes = [0; ENTRY];
        bytes[2] = opcode;
        Self(bytes)
    }

    /// `GET_FEATURE` or `SET_FEATURE` of `feature`.
    fn feature(opcode: u8, feature: u8) -> Self {
        Self::new(opcode).u8(17, feature)
    }

    fn put<const N: usize>(mut self, offset: usize, bytes: [u8; N]) -> Self {
        self.0[offset..offset + N].copy_from_slice(&bytes);
        self
    }

    fn u8(self, offset: usize, value: u8) -> Self {
        self.put(offset, [value])
    }

    fn u16(self, offset: usize, value: u16) -> Self {
        self.put(offset, value.to_le_bytes())
    }

    fn u32(self, offset: usize, value: u32) -> Self {
        self.put(offset, value.to_le_bytes())
    }

    /// A 48-bit address, as the device takes them: its low 32 bits, then its next 16.
    fn address(self, offset: usize, address: u64) -> Self {
        self.u32(offset, address as u32)
            .u16(offset + 4, (address >> 32) as u16)
    }
}

/// What the device answered a command: its completion's bytes.
pub(crate) struct Answer([u8; ENTRY]);

impl Answer {
    fn u8(&self, offset: usize) -> u8 {
        self.0[offset]
    }

    fn u16(&self, offset: usize) -> u16 {
        u16::from_le_bytes([self.0[offset], self.0[offset + 1]])
    }

    fn u32(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.0[offset..offset + 4].try_into().expect("4 bytes"))
    }
}

/// A queue the device created: its number, and the offsets in BAR 0 of its doorbell, or its completion queue's interrupt unmask register, and, for a low-latency queue, its entries' offset in BAR 2.
pub(crate) struct Created {
    pub index: u16,
    pub register: u32,
    pub device_memory: u32,
}

pub(crate) struct AdminQueue<'a, H> {
    hardware: &'a H,
    submissions: Memory,
    completions: Memory,
    /// Commands made and completions taken, counting on; and the phase of each queue's entries now.
    made: u32,
    taken: u32,
    phase: u8,
    expected: u8,
    /// How many pauses to wait for a command.
    timeout: u64,
}

impl<'a, H: Hardware> AdminQueue<'a, H> {
    pub fn new(hardware: &'a H, submissions: Memory, completions: Memory, timeout: u64) -> Self {
        Self {
            hardware,
            submissions,
            completions,
            made: 0,
            taken: 0,
            phase: 1,
            expected: 1,
            timeout,
        }
    }

    pub fn submissions(&self) -> u64 {
        self.submissions.address()
    }

    pub fn completions(&self) -> u64 {
        self.completions.address()
    }

    /// Run `command`, waiting for the device to finish it, and return its answer.
    fn run(&mut self, command: Command) -> Result<Answer, Error> {
        let mut bytes = command.0;
        let opcode = bytes[2];
        let identifier = (self.made % ADMIN_ENTRIES) as u16;
        bytes[0..2].copy_from_slice(&identifier.to_le_bytes());
        bytes[3] |= self.phase;
        self.submissions
            .copy_from(identifier as usize * ENTRY, &bytes);
        self.made = self.made.wrapping_add(1);
        if self.made.is_multiple_of(ADMIN_ENTRIES) {
            self.phase ^= 1;
        }
        // The command, and what it points at, before the device is told of it.
        fence(Ordering::Release);
        self.hardware.write32(ADMIN_DOORBELL, self.made.to_le());
        let slot = (self.taken % ADMIN_ENTRIES) as usize * ENTRY;
        let mut polls = 0;
        while self.completions.read8(slot + 3) & 1 != self.expected {
            if polls == self.timeout {
                return Err(Error::Timeout(opcode));
            }
            polls += 1;
            self.hardware.pause();
        }
        // What the device wrote, after the phase that says it has.
        fence(Ordering::Acquire);
        let answer = Answer(
            self.completions
                .read(slot, ENTRY)
                .try_into()
                .expect("an entry"),
        );
        self.taken = self.taken.wrapping_add(1);
        if self.taken.is_multiple_of(ADMIN_ENTRIES) {
            self.expected ^= 1;
        }
        if answer.u16(0) & 0xFFF != identifier {
            return Err(Error::Unusable("the device answered another admin command"));
        }
        match answer.u8(2) {
            0 => Ok(answer),
            status => Err(Error::Failed {
                command: opcode,
                status,
            }),
        }
    }

    /// Tell the device what the driver is, in `page`; a device that refuses it, as Linux allows, is used still.
    pub fn set_host_info(&mut self, page: Memory) -> Result<(), Error> {
        page.write32(0, OPERATING_SYSTEM);
        page.copy_from(4, b"base-kernel");
        page.copy_from(136, env!("CARGO_PKG_VERSION").as_bytes());
        page.write32(172, DRIVER_VERSION);
        page.write16(184, SPECIFICATION);
        let command = Command::feature(SET_FEATURE, HOST_INFO).address(20, page.address());
        match self.run(command) {
            Ok(_) | Err(Error::Failed { .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Read the device's attributes into `description`: its versions, features, MAC address and largest MTU.
    pub fn describe(&mut self, description: &mut Description) -> Result<(), Error> {
        let answer = self.run(Command::feature(GET_FEATURE, DEVICE_ATTRIBUTES))?;
        description.features = answer.u32(8 + 8);
        description.mac = answer.0[8 + 24..8 + 30].try_into().expect("6 bytes");
        description.max_mtu = answer.u32(8 + 32);
        Ok(())
    }

    /// Read the device's queues, their numbers and depths, into `description`: by their extended feature, which counts each kind apart, if `extended`, as the device says it has it, or else by the elder.
    pub fn describe_queues(
        &mut self,
        description: &mut Description,
        extended: bool,
    ) -> Result<(), Error> {
        if extended {
            let command = Command::feature(GET_FEATURE, MAX_QUEUES_EXTENDED)
                .u8(18, MAX_QUEUES_EXTENDED_VERSION);
            let answer = self.run(command)?;
            if answer.u8(8) != MAX_QUEUES_EXTENDED_VERSION {
                return Err(Error::Unusable(
                    "the device describes its queues in a version the driver lacks",
                ));
            }
            let field = |index: usize| answer.u32(8 + 4 + 4 * index);
            description.transmit_queues = field(0).min(field(1));
            description.receive_queues = field(2).min(field(3));
            description.transmit_depth = field(4).min(field(5));
            description.receive_depth = field(6).min(field(7));
        } else {
            let answer = self.run(Command::feature(GET_FEATURE, MAX_QUEUES))?;
            let field = |index: usize| answer.u32(8 + 4 * index);
            // Submission and completion queues, and their depths, of either direction.
            description.transmit_queues = field(0).min(field(2));
            description.receive_queues = description.transmit_queues;
            description.transmit_depth = field(1).min(field(3));
            description.receive_depth = description.transmit_depth;
        }
        Ok(())
    }

    /// Disable every event: the driver handles none.
    pub fn disable_events(&mut self) -> Result<(), Error> {
        self.run(Command::feature(SET_FEATURE, EVENTS).u32(24, 0))
            .map(drop)
    }

    /// Configure the device's low-latency queues, as `description` gains them, if it has them as the driver uses them. Returns whether it does.
    pub fn configure_low_latency(&mut self, description: &mut Description) -> Result<bool, Error> {
        let answer = self.run(Command::feature(GET_FEATURE, LOW_LATENCY))?;
        let field = |offset: usize| answer.u16(8 + offset);
        let stride = field(20) & field(20).wrapping_neg();
        if answer.u32(8) == 0
            || field(8) & INLINE_HEADERS == 0
            || field(12) & ENTRIES_128 == 0
            || field(16) & TWO_DESCRIPTORS == 0
            || stride == 0
        {
            return Ok(false);
        }
        let command = Command::feature(SET_FEATURE, LOW_LATENCY)
            .u16(20 + 10, INLINE_HEADERS)
            .u16(20 + 14, ENTRIES_128)
            .u16(20 + 18, TWO_DESCRIPTORS)
            .u16(20 + 22, stride)
            .u16(20 + 28, field(28) & ACCELERATIONS);
        self.run(command)?;
        description.low_latency_queues = answer.u32(8);
        description.low_latency_depth = answer.u32(8 + 4);
        // The most bytes a burst may write into the device's memory, if it limits them.
        description.low_latency_burst = if field(28) & 0x2 != 0 { field(30) } else { 0 };
        Ok(true)
    }

    pub fn set_mtu(&mut self, mtu: u32) -> Result<(), Error> {
        self.run(Command::feature(SET_FEATURE, MTU).u32(20, mtu))
            .map(drop)
    }

    /// Create a completion queue of `depth` entries of `words` 4-byte words each, at `address`, raising MSI-X entry `vector`.
    pub fn create_completion_queue(
        &mut self,
        words: u8,
        depth: u16,
        vector: u32,
        address: u64,
    ) -> Result<Created, Error> {
        let command = Command::new(CREATE_CQ)
            // Interrupts, which the driver unmasks when it waits for them.
            .u8(4, 1 << 5)
            .u8(5, words)
            .u16(6, depth)
            .u32(8, vector)
            .address(12, address);
        let answer = self.run(command)?;
        Ok(Created {
            index: answer.u16(8),
            register: answer.u32(20),
            device_memory: 0,
        })
    }

    /// Create a submission queue of `depth` entries, `direction`'s, completing into completion queue `completions`: in the device's memory, if `address` is none, or else in the host's, at it.
    pub fn create_submission_queue(
        &mut self,
        direction: u8,
        completions: u16,
        depth: u16,
        address: Option<u64>,
    ) -> Result<Created, Error> {
        let command = Command::new(CREATE_SQ)
            .u8(4, direction << 5)
            .u8(
                6,
                if address.is_some() {
                    HOST_MEMORY
                } else {
                    DEVICE_MEMORY
                },
            )
            // Physically contiguous.
            .u8(7, 1)
            .u16(8, completions)
            .u16(10, depth)
            .address(12, address.unwrap_or(0));
        let answer = self.run(command)?;
        Ok(Created {
            index: answer.u16(8),
            register: answer.u32(12),
            device_memory: answer.u32(16),
        })
    }
}
