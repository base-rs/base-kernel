// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! A model of the device, for tests, there being no emulator of gVNIC: its registers, its admin queue's commands, its doorbells, and its queues' rings, as Linux's driver expects of the device, at bus addresses of its own, which it reaches the driver's memory through, so that an address the driver gives the device that is not one is caught.
//!
//! Tests set what it says of itself and how it fails: commands that fail or never finish, ones that take pauses to, memory that runs out, a reset that never completes.

use crate::{
    ADMIN_QUEUE_BASE_HIGH, ADMIN_QUEUE_BASE_LOW, ADMIN_QUEUE_DOORBELL, ADMIN_QUEUE_EVENTS,
    ADMIN_QUEUE_LENGTH, ADMIN_QUEUE_PAGE, DEVICE_IS_RESET, DEVICE_LINK_UP, DEVICE_STATUS,
    DRIVER_RESET, DRIVER_RUN, DRIVER_STATUS, DRIVER_VERSION, Hardware, MAX_RECEIVE_QUEUES,
    MAX_TRANSMIT_QUEUES, Memory, PAGE, admin,
};
use std::alloc::Layout;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::vec::Vec;

/// The doorbells the model gives: transmit queues' from this, receive queues' from the next, and notification blocks' interrupts from the last.
pub const TRANSMIT_DOORBELLS: u32 = 0x100;
pub const RECEIVE_DOORBELLS: u32 = 0x200;
pub const INTERRUPT_DOORBELLS: u32 = 0x300;

/// A transmit queue the driver created.
#[derive(Debug, Clone, Default)]
pub struct TransmitQueue {
    pub index: u32,
    pub ring: u64,
    pub size: u16,
    pub list: u32,
    pub block: u32,
    /// Descriptors sent so far: for DQO, the ring's next to read.
    pub sent: u32,
    /// DQO's completion queue, its size, and its entries written.
    pub completions: u64,
    pub completions_size: u16,
    pub completed: u32,
}

/// A receive queue the driver created.
#[derive(Debug, Clone, Default)]
pub struct ReceiveQueue {
    pub index: u32,
    pub descriptors: u64,
    pub data: u64,
    pub size: u16,
    pub list: u32,
    pub block: u32,
    pub buffer: u16,
    /// Pages the driver handed over, and frames delivered into them, counting on: for DQO, the buffer queue's tail as last rung, and its next to take.
    pub filled: u32,
    pub delivered: u32,
    /// DQO's buffer queue's size, and its completion queue's entries written.
    pub buffers: u16,
    pub completed: u32,
}

/// A frame the driver sent: its queue, its bytes, and its descriptor's flags and offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub queue: u32,
    pub frame: Vec<u8>,
    pub flags: u8,
    pub checksum: u8,
    pub segment: u8,
    /// For a DQO burst to cut: its payload's length, its segments' size, the headers each repeats, and its data descriptors.
    pub segmentation: Option<(u32, u16, u8, usize)>,
}

/// The device's state, and what the driver did to it.
#[derive(Default)]
pub struct State {
    // What the device says of itself.
    pub transmit_queues: u32,
    pub receive_queues: u32,
    pub link: bool,
    /// What `DESCRIBE_DEVICE` writes.
    pub descriptor: Vec<u8>,
    /// The counter the device gives transmit queue `index`, as `index` plus this.
    pub counter_offset: u32,

    // How it fails.
    /// Commands, by opcode, failed with a status.
    pub failures: BTreeMap<u32, u32>,
    /// A command, by opcode, never finished.
    pub hangs: Option<u32>,
    /// Pauses each command takes.
    pub slowness: u32,
    /// Allocations that succeed before memory runs out.
    pub allocations: Option<usize>,
    /// Whether a reset never completes.
    pub stuck: bool,
    /// Whether sent frames are finished.
    pub holding: bool,
    /// The bus address memory is given from.
    pub next_address: u64,
    /// The doorbells BAR 2 has; and a doorbell the device names as one beyond them instead.
    pub doorbell_count: u32,
    pub wild_doorbell: Option<u32>,

    // What the driver did.
    pub version: Vec<u8>,
    pub admin_page: u32,
    pub admin_base: u64,
    pub admin_length: u16,
    pub driver_status: u32,
    pub reset: bool,
    /// Whether the device asks to be reset, until it is.
    pub reset_requested: bool,
    pub made: u32,
    pub finished: u32,
    /// Pauses until the next command finishes.
    pub waiting: u32,
    pub pauses: u64,
    pub commands: Vec<u32>,
    /// `CONFIGURE_DEVICE_RESOURCES`'s counters, interrupt doorbells, their counts, stride, first MSI-X entry and queue format.
    pub resources: Option<(u64, u64, u32, u32, u32, u32, u8)>,
    pub lists: BTreeMap<u32, Vec<u64>>,
    /// `REGISTER_PAGE_LIST`'s page sizes.
    pub page_sizes: Vec<u64>,
    pub transmit: Vec<TransmitQueue>,
    pub receive: Vec<ReceiveQueue>,
    /// What `CONFIGURE_RSS` set: the packet types, the hash function, the key and the indirection table.
    pub rss: Option<(u16, u8, Vec<u8>, Vec<u32>)>,
    /// Each doorbell's last value, as a number.
    pub doorbells: BTreeMap<u32, u32>,
    /// Interrupt doorbells' writes, in order.
    pub interrupts: Vec<(u32, u32)>,
    /// What a DQO receive completion says of its checksums, in its byte 8, and of IPv6 extension headers, in its byte 1.
    pub receive_status: u8,
    pub receive_extensions: bool,
    /// What the driver said of itself, and what it noted.
    pub driver_info: Vec<u8>,
    pub notes: Vec<std::string::String>,
    pub sent: Vec<Sent>,
    /// Memory given: its bus address, where it is, its size.
    regions: Vec<(u64, *mut u8, usize)>,
}

impl Drop for State {
    fn drop(&mut self) {
        for &(_, pointer, size) in &self.regions {
            // SAFETY: Allocated in `allocate` with this layout.
            unsafe { std::alloc::dealloc(pointer, Layout::from_size_align(size, PAGE).unwrap()) };
        }
    }
}

impl State {
    /// Where the driver's memory at bus address `address` is, `length` bytes of it, which must be within what was given.
    fn at(&self, address: u64, length: usize) -> *mut u8 {
        let &(base, pointer, _) = self
            .regions
            .iter()
            .find(|&&(base, _, size)| {
                address >= base && address + length as u64 <= base + size as u64
            })
            .expect("the device was given an address that is not memory it reaches");
        // SAFETY: Within the region, as found.
        unsafe { pointer.add((address - base) as usize) }
    }

    pub fn read(&self, address: u64, length: usize) -> Vec<u8> {
        // SAFETY: Within the region, as `at` checks.
        unsafe { std::slice::from_raw_parts(self.at(address, length), length).to_vec() }
    }

    pub fn write(&self, address: u64, bytes: &[u8]) {
        // SAFETY: Within the region, as `at` checks.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.at(address, bytes.len()),
                bytes.len(),
            )
        }
    }

    fn be16(&self, address: u64) -> u16 {
        u16::from_be_bytes(self.read(address, 2).try_into().unwrap())
    }

    fn be32(&self, address: u64) -> u32 {
        u32::from_be_bytes(self.read(address, 4).try_into().unwrap())
    }

    fn be64(&self, address: u64) -> u64 {
        u64::from_be_bytes(self.read(address, 8).try_into().unwrap())
    }

    /// The admin queue's address, as the driver gave it.
    fn admin(&self) -> u64 {
        if self.admin_base != 0 {
            self.admin_base
        } else {
            u64::from(self.admin_page) * PAGE as u64
        }
    }

    /// Reset: forget the admin queue, its commands' count, and the queues, as the device does, and answer any request for a reset.
    fn forget(&mut self) {
        self.reset = true;
        self.reset_requested = false;
        self.admin_base = 0;
        self.made = 0;
        self.finished = 0;
        self.transmit.clear();
        self.receive.clear();
        self.rss = None;
    }

    /// Finish the commands the driver made, until one hangs or must wait.
    fn run_commands(&mut self) {
        while self.finished != self.made {
            if self.waiting > 0 {
                return;
            }
            let slot = self.admin() + u64::from(self.finished % 64) * 64;
            let opcode = self.be32(slot);
            if self.hangs == Some(opcode) {
                return;
            }
            self.commands.push(opcode);
            let payload = slot + 8;
            let status = match self.failures.get(&opcode) {
                Some(&status) => status,
                None => {
                    self.execute(opcode, payload);
                    admin::PASSED
                }
            };
            self.write(slot + 4, &status.to_be_bytes());
            self.finished = self.finished.wrapping_add(1);
            self.waiting = self.slowness;
        }
    }

    /// Do what command `opcode`, its payload at `payload`, asks.
    fn execute(&mut self, opcode: u32, payload: u64) {
        match opcode {
            admin::DESCRIBE_DEVICE => {
                let address = self.be64(payload);
                assert_eq!(self.be32(payload + 8), 1, "the descriptor's version");
                assert_eq!(
                    self.be32(payload + 12),
                    PAGE as u32,
                    "the descriptor's room"
                );
                let descriptor = self.descriptor.clone();
                self.write(address, &descriptor);
            }
            admin::CONFIGURE_DEVICE_RESOURCES => {
                let doorbells = self.be64(payload + 8);
                let blocks = self.be32(payload + 20);
                let stride = self.be32(payload + 24);
                self.resources = Some((
                    self.be64(payload),
                    doorbells,
                    self.be32(payload + 16),
                    blocks,
                    stride,
                    self.be32(payload + 28),
                    self.read(payload + 32, 1)[0],
                ));
                for block in 0..blocks {
                    let index = self.name(INTERRUPT_DOORBELLS + block);
                    self.write(doorbells + u64::from(block * stride), &index.to_be_bytes());
                }
            }
            admin::VERIFY_DRIVER_COMPATIBILITY => {
                assert_eq!(self.be64(payload), 304, "the driver information's length");
                self.driver_info = self.read(self.be64(payload + 8), 304);
            }
            admin::REGISTER_PAGE_LIST => {
                let list = self.be32(payload);
                let count = self.be32(payload + 4);
                let addresses = self.be64(payload + 8);
                let pages = (0..u64::from(count))
                    .map(|page| self.be64(addresses + page * 8))
                    .collect();
                // Each page must be memory the device reaches.
                for &page in &pages {
                    self.at(page, PAGE);
                }
                self.page_sizes.push(self.be64(payload + 16));
                self.lists.insert(list, pages);
            }
            admin::CREATE_TRANSMIT_QUEUE => {
                let index = self.be32(payload);
                let resources = self.be64(payload + 8);
                let queue = TransmitQueue {
                    index,
                    ring: self.be64(payload + 16),
                    list: self.be32(payload + 24),
                    block: self.be32(payload + 28),
                    size: self.be16(payload + 40),
                    sent: 0,
                    completions: self.be64(payload + 32),
                    completions_size: self.be16(payload + 42),
                    completed: 0,
                };
                self.at(queue.ring, usize::from(queue.size) * 16);
                if self.dqo() {
                    assert_eq!(queue.list, 0xFFFF_FFFF, "no page list");
                    self.at(queue.completions, usize::from(queue.completions_size) * 8);
                }
                self.write(
                    resources,
                    &self.name(TRANSMIT_DOORBELLS + index).to_be_bytes(),
                );
                self.write(resources + 4, &(index + self.counter_offset).to_be_bytes());
                self.transmit.push(queue);
            }
            admin::CREATE_RECEIVE_QUEUE => {
                let index = self.be32(payload);
                let numbered = if self.dqo() { 0 } else { index };
                assert_eq!(
                    self.be32(payload + 4),
                    numbered,
                    "the receive queue's index"
                );
                let resources = self.be64(payload + 16);
                let queue = ReceiveQueue {
                    index,
                    block: self.be32(payload + 12),
                    descriptors: self.be64(payload + 24),
                    data: self.be64(payload + 32),
                    list: self.be32(payload + 40),
                    size: self.be16(payload + 44),
                    buffer: self.be16(payload + 46),
                    filled: 0,
                    delivered: 0,
                    buffers: self.be16(payload + 48),
                    completed: 0,
                };
                if self.dqo() {
                    // Its completion queue, and its buffer queue.
                    self.at(queue.descriptors, usize::from(queue.size) * 32);
                    self.at(queue.data, usize::from(queue.buffers) * 32);
                } else {
                    self.at(queue.descriptors, usize::from(queue.size) * 64);
                    self.at(queue.data, usize::from(queue.size) * 8);
                }
                self.write(
                    resources,
                    &self.name(RECEIVE_DOORBELLS + index).to_be_bytes(),
                );
                self.receive.push(queue);
            }
            admin::CONFIGURE_RSS => {
                let key = self.read(self.be64(payload + 8), usize::from(self.be16(payload + 4)));
                let table = self.be64(payload + 16);
                let entries: Vec<u32> = (0..u64::from(self.be16(payload + 6)))
                    .map(|entry| self.be32(table + entry * 4))
                    .collect();
                // Every entry must be a receive queue that the driver created.
                assert!(
                    entries
                        .iter()
                        .all(|&entry| self.receive.iter().any(|queue| queue.index == entry))
                );
                self.rss = Some((
                    self.be16(payload),
                    self.read(payload + 2, 1)[0],
                    key,
                    entries,
                ));
            }
            _ => unreachable!("an admin command the model lacks: {opcode:#x}"),
        }
    }

    /// Doorbell `index`, as the device names it: beyond the BAR, if it is the wild one.
    fn name(&self, index: u32) -> u32 {
        if self.wild_doorbell == Some(index) {
            self.doorbell_count
        } else {
            index
        }
    }

    /// Whether the driver configured the device for DQO's queues.
    fn dqo(&self) -> bool {
        self.resources
            .is_some_and(|resources| resources.6 == crate::admin::DQO_RDA)
    }

    /// Write `entry`, of its completion queue's size, at `address` and `index` of the queue's `size`, with its generation bit, 1 on the first pass round, at `bit` of its 16 bits at `offset`.
    fn complete(
        &self,
        address: u64,
        index: u32,
        size: u16,
        mut entry: Vec<u8>,
        offset: usize,
        bit: u16,
    ) {
        let generation = u16::from((index / u32::from(size)).is_multiple_of(2));
        let word = u16::from_le_bytes([entry[offset], entry[offset + 1]]) | generation << bit;
        entry[offset..offset + 2].copy_from_slice(&word.to_le_bytes());
        let slot = u64::from(index % u32::from(size)) * entry.len() as u64;
        self.write(address + slot, &entry);
    }

    /// Write transmit queue `queue`'s next completion: of `kind`, with `value`, its tag or the ring's head.
    pub fn complete_transmit(&mut self, queue: usize, kind: u16, value: u16) {
        let transmit = &self.transmit[queue];
        let mut entry = std::vec![0u8; 8];
        entry[0..2].copy_from_slice(&(kind << 11).to_le_bytes());
        entry[2..4].copy_from_slice(&value.to_le_bytes());
        self.complete(
            transmit.completions,
            transmit.completed,
            transmit.completions_size,
            entry,
            0,
            15,
        );
        self.transmit[queue].completed += 1;
    }

    /// Send what DQO transmit queue `queue`'s ring holds, up to its tail `tail`: each frame a general context descriptor and a packet descriptor, completed unless holding, and a descriptor completion for one that asks.
    fn send_dqo(&mut self, queue: usize, tail: u32) {
        while self.transmit[queue].sent != tail {
            let transmit = self.transmit[queue].clone();
            let size = u32::from(transmit.size);
            let at = |index: u32| transmit.ring + u64::from(index) * 16;
            let mut index = transmit.sent;
            // A burst's TSO context descriptor first, if it is one: its payload's length, segment size and headers.
            let mut context = self.read(at(index), 16);
            let segmentation = (context[8] & 0x1F == 0x05).then(|| {
                assert_eq!(context[8] & (1 << 5), 1 << 5, "TSO asked for");
                let total = u32::from_le_bytes(context[0..4].try_into().unwrap()) & 0xFF_FFFF;
                let mss = u16::from_le_bytes([context[4], context[5]]) & 0x3FFF;
                (total, mss, context[6])
            });
            if segmentation.is_some() {
                index = (index + 1) % size;
                context = self.read(at(index), 16);
            }
            assert_eq!(
                context[8] & 0x1F,
                0x04,
                "a general context descriptor before each frame"
            );
            // The data, to the frame's end, each descriptor with the frame's tag; where each is in the frame.
            let (mut frame, mut descriptors, mut tag) = (Vec::new(), 0, None);
            let mut spans = Vec::new();
            let flags = loop {
                index = (index + 1) % size;
                let descriptor = self.read(at(index), 16);
                let flags = descriptor[8];
                assert_eq!(flags & 0x1F, 0x0C, "a packet descriptor");
                let address = u64::from_le_bytes(descriptor[0..8].try_into().unwrap());
                let this = u16::from_le_bytes([descriptor[12], descriptor[13]]);
                assert_eq!(*tag.get_or_insert(this), this, "one tag for the frame");
                let length = u16::from_le_bytes([descriptor[14], descriptor[15]]) & 0x3FFF;
                spans.push((frame.len(), frame.len() + usize::from(length)));
                frame.extend(self.read(address, usize::from(length)));
                descriptors += 1;
                if flags & (1 << 5) != 0 {
                    break flags;
                }
                assert_eq!(
                    flags & (1 << 7),
                    0,
                    "a descriptor completion asked on the last alone"
                );
            };
            // The device's limits on descriptors (Linux's `GVE_TX_MAX_DATA_DESCS` and `gve_can_send_tso`): a frame's, and a burst's segments' payloads' each.
            match segmentation {
                None => assert!(descriptors <= 10, "a frame of {descriptors} descriptors"),
                Some((total, mss, headers)) => {
                    let (headers, mss) = (usize::from(headers), usize::from(mss));
                    for start in (headers..headers + total as usize).step_by(mss) {
                        let end = (start + mss).min(headers + total as usize);
                        let spanned = spans
                            .iter()
                            .filter(|&&(from, to)| from < end && start < to)
                            .count();
                        assert!(spanned <= 9, "a segment spanning {spanned} descriptors");
                    }
                }
            }
            let tag = tag.unwrap();
            self.sent.push(Sent {
                queue: transmit.index,
                frame,
                flags,
                checksum: 0,
                segment: 0,
                segmentation: segmentation
                    .map(|(total, mss, headers)| (total, mss, headers, descriptors)),
            });
            let next = (index + 1) % size;
            self.transmit[queue].sent = next;
            if !self.holding {
                self.complete_transmit(queue, 2, tag);
            }
            if flags & (1 << 7) != 0 {
                self.complete_transmit(queue, 4, next as u16);
            }
        }
    }

    /// Deliver `frame` to DQO receive queue `queue`'s next posted buffer, the frame's end if `end`, in error if `error`, its completion saying its length is `claimed` if given; `false` if the driver has posted none the device sees.
    pub fn deliver_dqo(
        &mut self,
        queue: usize,
        frame: &[u8],
        end: bool,
        error: bool,
        claimed: Option<u16>,
    ) -> bool {
        let receive = self.receive[queue].clone();
        if receive.delivered == receive.filled {
            return false;
        }
        let descriptor = self.read(receive.data + u64::from(receive.delivered) * 32, 32);
        let buffer = u16::from_le_bytes([descriptor[0], descriptor[1]]);
        let address = u64::from_le_bytes(descriptor[8..16].try_into().unwrap());
        self.write(address, frame);
        self.receive[queue].delivered = (receive.delivered + 1) % u32::from(receive.buffers);
        let length = claimed.unwrap_or(frame.len() as u16);
        self.complete_receive(queue, buffer, length, end, error);
        true
    }

    /// Write DQO receive queue `queue`'s next completion, naming `buffer`, which may be none it posted.
    pub fn complete_receive(
        &mut self,
        queue: usize,
        buffer: u16,
        length: u16,
        end: bool,
        error: bool,
    ) {
        let receive = &self.receive[queue];
        let mut entry = std::vec![0u8; 32];
        entry[0] = 1;
        entry[1] = u8::from(error) << 2 | u8::from(self.receive_extensions) << 1;
        entry[4..6].copy_from_slice(&length.to_le_bytes());
        entry[8] = u8::from(end) << 1 | self.receive_status;
        entry[12..14].copy_from_slice(&buffer.to_le_bytes());
        self.complete(
            receive.descriptors,
            receive.completed,
            receive.size,
            entry,
            4,
            14,
        );
        self.receive[queue].completed += 1;
    }

    /// The bus address of the byte at `offset` into queue page list `list`.
    fn page_list(&self, list: u32, offset: u64) -> u64 {
        self.lists[&list][(offset / PAGE as u64) as usize] + offset % PAGE as u64
    }

    /// Send the frames transmit queue `queue`'s descriptors hold, up to `posted`, and count them finished, unless holding.
    fn send(&mut self, queue: usize, posted: u32) {
        while self.transmit[queue].sent != posted {
            let transmit = &self.transmit[queue];
            let descriptor =
                transmit.ring + u64::from(transmit.sent % u32::from(transmit.size)) * 16;
            let bytes = self.read(descriptor, 16);
            let length = u16::from_be_bytes([bytes[4], bytes[5]]);
            let first = u16::from_be_bytes([bytes[6], bytes[7]]);
            let offset = u64::from_be_bytes(bytes[8..16].try_into().unwrap());
            let mut frame = self.read(self.page_list(transmit.list, offset), usize::from(first));
            // A burst, for the device to cut: its headers in this descriptor, and its payload in the next, with its segments' size (Linux's `GVE_TXD_TSO` and `GVE_TXD_SEG`).
            let segmentation = if bytes[0] & 0xF0 == 0x10 {
                assert_eq!(bytes[3], 2, "a burst in two descriptors");
                let next =
                    transmit.ring + u64::from((transmit.sent + 1) % u32::from(transmit.size)) * 16;
                let more = self.read(next, 16);
                assert_eq!(more[0] & 0xF0, 0x20, "the burst's payload's descriptor");
                assert_eq!(
                    more[1], 7,
                    "the IP header, after Ethernet's, in 2-byte units"
                );
                let ipv6 = u16::from_be_bytes([frame[12], frame[13]]) == 0x86DD;
                assert_eq!(more[0] & 0x02 != 0, ipv6, "the flag for a burst over IPv6");
                let size = u16::from_be_bytes([more[4], more[5]]);
                let payload = u16::from_be_bytes([more[6], more[7]]);
                let at = u64::from_be_bytes(more[8..16].try_into().unwrap());
                frame.extend(self.read(self.page_list(transmit.list, at), usize::from(payload)));
                assert_eq!(usize::from(length), frame.len(), "the burst's length");
                Some((u32::from(payload), size, first as u8, 1))
            } else {
                assert_eq!(bytes[3], 1, "a frame in one descriptor");
                assert_eq!(first, length, "the segment is the frame");
                None
            };
            self.sent.push(Sent {
                queue: transmit.index,
                frame,
                flags: bytes[0],
                checksum: bytes[1],
                segment: bytes[2],
                segmentation,
            });
            self.transmit[queue].sent += u32::from(bytes[3]);
        }
        if !self.holding {
            self.finish(queue);
        }
    }

    /// Count transmit queue `queue`'s sent frames finished, in its counter.
    pub fn finish(&mut self, queue: usize) {
        let sent = self.transmit[queue].sent;
        self.finish_to(queue, sent);
    }

    /// Count transmit queue `queue`'s first `descriptors` finished, in its counter.
    pub fn finish_to(&mut self, queue: usize, descriptors: u32) {
        let (counters, ..) = self.resources.expect("resources");
        let counter = counters + u64::from((self.transmit[queue].index + self.counter_offset) * 4);
        self.write(counter, &descriptors.to_be_bytes());
    }

    /// Deliver `frame` to receive queue `queue`, with `flags` in its descriptor, as the device would; `false` if the driver has handed over no page for it.
    pub fn deliver(&mut self, queue: usize, frame: &[u8], flags: u16) -> bool {
        let receive = &self.receive[queue];
        if receive.delivered == receive.filled {
            return false;
        }
        let slot = u64::from(receive.delivered % u32::from(receive.size));
        let offset = self.be64(receive.data + slot * 8);
        let page = self.page_list(receive.list, offset);
        self.write(page + 2, frame);
        let descriptor = receive.descriptors + slot * 64;
        let sequence = (receive.delivered % 7 + 1) as u16;
        self.write(descriptor + 60, &((frame.len() + 2) as u16).to_be_bytes());
        self.write(descriptor + 62, &(flags | sequence).to_be_bytes());
        self.receive[queue].delivered += 1;
        true
    }
}

/// The model, as the driver's `Hardware`.
#[derive(Clone, Default)]
pub struct Model(pub Rc<RefCell<State>>);

impl Model {
    /// A device with `transmit_queues` and `receive_queues`, its link up, describing itself with `descriptor`.
    pub fn new(transmit_queues: u32, receive_queues: u32, descriptor: Vec<u8>) -> Self {
        let model = Self::default();
        {
            let mut state = model.0.borrow_mut();
            state.transmit_queues = transmit_queues;
            state.receive_queues = receive_queues;
            state.link = true;
            state.descriptor = descriptor;
            state.next_address = 0x1_0000_0000;
            state.doorbell_count = 0x400;
        }
        model
    }

    pub fn state(&self) -> std::cell::RefMut<'_, State> {
        self.0.borrow_mut()
    }
}

impl Hardware for Model {
    fn read32(&self, offset: usize) -> u32 {
        let state = self.0.borrow();
        let value = match offset {
            DEVICE_STATUS => {
                (if state.link { DEVICE_LINK_UP } else { 0 })
                    | if state.reset { DEVICE_IS_RESET } else { 0 }
                    | if state.reset_requested { 1 << 1 } else { 0 }
            }
            MAX_TRANSMIT_QUEUES => state.transmit_queues,
            MAX_RECEIVE_QUEUES => state.receive_queues,
            ADMIN_QUEUE_PAGE => state.admin_page,
            ADMIN_QUEUE_EVENTS => state.finished,
            _ => unreachable!("a register the model lacks: {offset:#x}"),
        };
        value.to_be()
    }

    fn write32(&self, offset: usize, value: u32) {
        let mut state = self.0.borrow_mut();
        let value = u32::from_be(value);
        match offset {
            ADMIN_QUEUE_PAGE if value == 0 => {
                if !state.stuck {
                    state.admin_page = 0;
                    state.forget();
                }
            }
            ADMIN_QUEUE_PAGE => state.admin_page = value,
            ADMIN_QUEUE_DOORBELL => {
                state.made = value;
                state.run_commands();
            }
            ADMIN_QUEUE_BASE_HIGH => {
                state.admin_base = state.admin_base & 0xFFFF_FFFF | u64::from(value) << 32;
            }
            ADMIN_QUEUE_BASE_LOW => {
                state.admin_base = state.admin_base & !0xFFFF_FFFF | u64::from(value);
            }
            DRIVER_STATUS => {
                state.driver_status = value;
                if value == DRIVER_RESET && !state.stuck {
                    state.forget();
                }
                assert!(
                    value == DRIVER_RUN || value == DRIVER_RESET,
                    "a driver status the model lacks"
                );
            }
            _ => unreachable!("a register the model lacks: {offset:#x}"),
        }
    }

    fn write16(&self, offset: usize, value: u16) {
        assert_eq!(
            offset, ADMIN_QUEUE_LENGTH,
            "a 16-bit register the model lacks"
        );
        self.0.borrow_mut().admin_length = u16::from_be(value);
    }

    fn write8(&self, offset: usize, value: u8) {
        assert_eq!(offset, DRIVER_VERSION, "an 8-bit register the model lacks");
        self.0.borrow_mut().version.push(value);
    }

    fn doorbells(&self) -> u32 {
        self.0.borrow().doorbell_count
    }

    fn ring(&self, index: u32, value: u32) {
        let mut state = self.0.borrow_mut();
        assert!(index < state.doorbell_count, "a doorbell beyond the BAR");
        // DQO's doorbells are little-endian, GQI's big-endian.
        let value = if state.dqo() {
            u32::from_le(value)
        } else {
            u32::from_be(value)
        };
        state.doorbells.insert(index, value);
        if index >= INTERRUPT_DOORBELLS {
            state.interrupts.push((index, value));
        } else if index >= RECEIVE_DOORBELLS {
            let queue = state
                .receive
                .iter()
                .position(|queue| RECEIVE_DOORBELLS + queue.index == index)
                .expect("a receive queue's doorbell");
            state.receive[queue].filled = value;
        } else if state.dqo() {
            let queue = state
                .transmit
                .iter()
                .position(|queue| TRANSMIT_DOORBELLS + queue.index == index)
                .expect("a transmit queue's doorbell");
            state.send_dqo(queue, value);
        } else {
            let queue = state
                .transmit
                .iter()
                .position(|queue| TRANSMIT_DOORBELLS + queue.index == index)
                .expect("a transmit queue's doorbell");
            state.send(queue, value);
        }
    }

    fn allocate(&self, size: usize) -> Option<Memory> {
        let mut state = self.0.borrow_mut();
        if let Some(allocations) = &mut state.allocations {
            if *allocations == 0 {
                return None;
            }
            *allocations -= 1;
        }
        assert!(
            size > 0 && size.is_multiple_of(PAGE),
            "memory in whole pages: {size}"
        );
        // SAFETY: A layout of whole pages.
        let pointer =
            unsafe { std::alloc::alloc_zeroed(Layout::from_size_align(size, PAGE).unwrap()) };
        let address = state.next_address;
        // A page apart, so that running off one region is caught.
        state.next_address += (size + PAGE) as u64;
        state.regions.push((address, pointer, size));
        // SAFETY: Allocated, and freed only when the model is.
        Some(unsafe { Memory::new(pointer, address, size) })
    }

    fn note(&self, note: core::fmt::Arguments<'_>) {
        self.0.borrow_mut().notes.push(std::format!("{note}"));
    }

    fn pause(&self) {
        let mut state = self.0.borrow_mut();
        state.pauses += 1;
        if state.waiting > 0 {
            state.waiting -= 1;
            state.run_commands();
        }
    }
}

/// A device descriptor: `registered_pages`, transmit and receive entries, default queues, MTU, counters, transmit pages, receive pages and MAC, then `options`, each an ID and its bytes.
pub struct Descriptor {
    pub registered_pages: u64,
    pub transmit_entries: u16,
    pub receive_entries: u16,
    pub default_queues: u16,
    pub mtu: u16,
    pub counters: u16,
    pub transmit_pages: u16,
    pub receive_pages: u16,
    pub mac: [u8; 6],
    pub options: Vec<(u16, Vec<u8>)>,
}

impl Default for Descriptor {
    /// Small rings, so that tests wrap them.
    fn default() -> Self {
        Self {
            registered_pages: 1000,
            transmit_entries: 16,
            receive_entries: 8,
            default_queues: 0,
            mtu: 1460,
            counters: 4,
            transmit_pages: 4,
            receive_pages: 0,
            mac: [0x42, 0x01, 0x0a, 0x80, 0x00, 0x02],
            options: Vec::new(),
        }
    }
}

impl Descriptor {
    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&self.registered_pages.to_be_bytes());
        bytes.extend_from_slice(&[0, 0]);
        for value in [
            self.transmit_entries,
            self.receive_entries,
            self.default_queues,
            self.mtu,
            self.counters,
            self.transmit_pages,
            self.receive_pages,
        ] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes.extend_from_slice(&self.mac);
        bytes.extend_from_slice(&(self.options.len() as u16).to_be_bytes());
        let total = 40
            + self
                .options
                .iter()
                .map(|(_, option)| 8 + option.len())
                .sum::<usize>();
        bytes.extend_from_slice(&(total as u16).to_be_bytes());
        bytes.extend_from_slice(&[0; 6]);
        for (id, option) in &self.options {
            bytes.extend_from_slice(&id.to_be_bytes());
            bytes.extend_from_slice(&(option.len() as u16).to_be_bytes());
            bytes.extend_from_slice(&[0; 4]);
            bytes.extend_from_slice(option);
        }
        bytes
    }
}
