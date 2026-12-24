// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! GQI's queues with queue page lists (Linux's `gve_tx.c` and `gve_rx.c`): each queue's buffers are pages registered with the device, which descriptors name by their offsets into them, and frames are copied into and out of them.
//!
//! A transmit queue's frames each take a descriptor of 16 bytes, or a burst of TCP segments, for the device to cut, two, and room in its pages, used as a ring of bytes, in order (Linux's `gve_tx_fifo`); the driver rings its doorbell with its count of descriptors posted, and the device counts those it finished in its counter. A receive queue has a page for each descriptor of 64 bytes, at the offset its data ring names; the device writes a frame 2 bytes into the page, and a descriptor whose 3-bit sequence number is the next expected, from 1 to 7 and round again, is the driver's; the driver rings its doorbell with its count of pages handed to the device.
//!
//! Each queue raises the MSI-X entry of its notification block, which its interrupt doorbell masks and unmasks.

use crate::admin::{AdminQueue, RECEIVE_BUFFER, ReceiveQueue, TransmitQueue};
use crate::barrier;
use crate::description::Description;
use crate::memory::Memory;
use crate::{Error, Hardware, PAGE};
use alloc::vec::Vec;

/// Each notification block's interrupt doorbell index, which the device writes, in a cache line of its own.
pub(crate) const INTERRUPT_STRIDE: usize = 64;

/// In an interrupt doorbell: acknowledge the interrupt, mask it, and ask for the next event (Linux's `GVE_IRQ_*`). Acknowledging and asking, without masking, unmasks it.
const INTERRUPT_ACKNOWLEDGE: u32 = 1 << 31;
const INTERRUPT_MASK: u32 = 1 << 30;
const INTERRUPT_EVENT: u32 = 1 << 29;

/// A transmit descriptor's size, a receive descriptor's, and a data ring slot's.
const TRANSMIT_DESCRIPTOR: usize = 16;
const RECEIVE_DESCRIPTOR: usize = 64;
const DATA_SLOT: usize = 8;
/// What the device writes of each queue it creates: its doorbell's index, and, for a transmit queue, its counter's.
pub(crate) const RESOURCES: usize = 64;

/// A transmit descriptor's type, a packet's first, in its high 4 bits; and its flag asking the device to complete the checksum of TCP or UDP.
const PACKET: u8 = 0x00;
const CHECKSUM: u8 = 0x01;
/// A transmit descriptor's types beside `PACKET`: a burst's first, for the device to cut into TCP segments, and one for more of a frame's bytes (Linux's `GVE_TXD_TSO` and `GVE_TXD_SEG`); and, in the latter's, the flag that says the burst is over IPv6 (`GVE_TXSF_IPV6`).
const SEGMENTED: u8 = 0x10;
const MORE: u8 = 0x20;
const IPV6: u8 = 0x02;
/// Where a frame's IP header starts, after its Ethernet header, which a burst's second descriptor gives in 2-byte units.
const NETWORK: usize = 14;
/// Each frame's room in the transmit queue's pages starts on a boundary of this many bytes.
const ALIGNMENT: usize = 64;
/// The room a burst is written into; and the least room in the transmit queue's pages with which a queue cuts bursts: four bursts', so that a burst seldom waits for the device to finish those before it.
const BURST_ROOM: usize = crate::dqo::LARGE;
const SEGMENTING_PAGES: usize = 4 * BURST_ROOM;

/// The buffer each transmitted frame has in the transmit queue's pages, and the shortest frame sent, padded with zeros to it.
pub const TRANSMIT_BUFFER: usize = 2048;
const MINIMUM_FRAME: usize = 60;

/// The bytes the device writes before a received frame.
const RECEIVE_PAD: usize = 2;
/// In a receive descriptor's last 16 bits: the frame had an error; more of it follows in the next descriptor; and its sequence number.
const RECEIVE_ERROR: u16 = 1 << 11;
const RECEIVE_CONTINUES: u16 = 1 << 13;
const RECEIVE_SEQUENCE: u16 = 0x7;

/// Where a queue pair goes: its number, its queues' page lists, and their notification blocks.
#[derive(Clone, Copy)]
pub(crate) struct Placement {
    pub index: u32,
    pub transmit_list: u32,
    pub receive_list: u32,
    pub transmit_block: u32,
    pub receive_block: u32,
}

struct Transmit {
    /// The descriptors, as many as the device said, a power of two.
    ring: Memory,
    size: u32,
    /// The queue's pages, as a ring of bytes, `room` of them: each frame takes what it was written into, from `head`, starting again at their beginning rather than wrap, and gives it back when the device has finished its descriptors; `free` of them are a frame's to take.
    buffers: Memory,
    room: usize,
    head: usize,
    free: usize,
    /// For each descriptor, what its frame gives back when the device finishes it, on a frame's last descriptor, and 0 on others.
    spans: Vec<u32>,
    /// Descriptors posted, and finished, counting on past the ring's size.
    posted: u32,
    done: u32,
    /// The device's count of finished descriptors, and its index among the counters.
    counter: Memory,
    counter_index: u32,
    doorbell: u32,
    /// Descriptors posted since the doorbell was last rung.
    pending: bool,
    resources: Memory,
    /// Frames sent, the bursts among them, refused, and completed.
    sent: u64,
    bursts: u64,
    refused: u64,
    completed: u64,
}

struct Receive {
    descriptors: Memory,
    data: Memory,
    /// A page for each descriptor.
    buffers: Memory,
    size: u32,
    /// Descriptors taken, counting on past the ring's size; and the sequence number of the next.
    taken: u32,
    sequence: u16,
    /// Pages handed to the device, counting on past the ring's size.
    filled: u32,
    doorbell: u32,
    /// Whether the frame being received spans descriptors, and so is dropped to its last.
    dropping: bool,
    /// The reasons frames were dropped for, a bit each, to say the first of each.
    dropped: u8,
    /// Frames received, and dropped.
    frames: u64,
    discarded: u64,
    resources: Memory,
}

/// The doorbells a queue pair rings, as the device named them, and its transmit queue's counter: to say at boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Doorbells {
    pub transmit: u32,
    pub counter: u32,
    pub receive: u32,
    /// The transmit queue's notification block's interrupt doorbell, and the receive queue's.
    pub interrupts: [u32; 2],
}

/// A doorbell the device named, checked to be within BAR 2.
pub(crate) fn doorbell<H: Hardware>(hardware: &H, index: u32) -> Result<u32, Error> {
    let limit = hardware.doorbells();
    if index < limit {
        Ok(index)
    } else {
        Err(Error::Doorbell { index, limit })
    }
}

/// One transmit and receive queue pair, for one shard of the network.
pub struct QueuePair<H> {
    hardware: H,
    placement: Placement,
    transmit: Transmit,
    receive: Receive,
    /// The interrupt doorbells of the transmit queue's notification block and the receive queue's.
    interrupts: [u32; 2],
}

/// Posts frames to a transmit queue; the device is told of them at `QueuePair::flush`.
pub struct Transmitter<'a> {
    transmit: &'a mut Transmit,
}

impl<H: Hardware> QueuePair<H> {
    /// Allocate the pair's memory, for the device as `description` describes it, at `placement`; its interrupt doorbells are among `doorbells`, and its transmit queue's counter among `counters`, which the device has been given.
    pub(crate) fn allocate(
        hardware: H,
        description: &Description,
        placement: Placement,
        doorbells: &Memory,
    ) -> Result<Self, Error> {
        let allocate = |size| crate::allocate(&hardware, size);
        let transmit_entries = u32::from(description.transmit_entries);
        let receive_entries = u32::from(description.receive_entries);
        let pages = usize::from(description.transmit_pages);
        let transmit = Transmit {
            ring: allocate(transmit_entries as usize * TRANSMIT_DESCRIPTOR)?,
            size: transmit_entries,
            buffers: allocate(pages * PAGE)?,
            room: pages * PAGE,
            head: 0,
            free: pages * PAGE,
            spans: alloc::vec![0; transmit_entries as usize],
            posted: 0,
            done: 0,
            // Its own, until the device names one of `counters` when it creates the queue.
            counter: allocate(4)?,
            counter_index: 0,
            doorbell: 0,
            pending: false,
            resources: allocate(RESOURCES)?,
            sent: 0,
            bursts: 0,
            refused: 0,
            completed: 0,
        };
        let receive = Receive {
            descriptors: allocate(receive_entries as usize * RECEIVE_DESCRIPTOR)?,
            data: allocate(receive_entries as usize * DATA_SLOT)?,
            buffers: allocate(receive_entries as usize * PAGE)?,
            size: receive_entries,
            taken: 0,
            sequence: 1,
            filled: 0,
            doorbell: 0,
            dropping: false,
            dropped: 0,
            resources: allocate(RESOURCES)?,
            frames: 0,
            discarded: 0,
        };
        // Each descriptor's page, by its offset into the queue's.
        for slot in 0..receive_entries as usize {
            receive.data.write64(slot * DATA_SLOT, (slot * PAGE) as u64);
        }
        let [transmit_interrupt, receive_interrupt] =
            [placement.transmit_block, placement.receive_block]
                .map(|block| doorbells.read32(block as usize * INTERRUPT_STRIDE));
        let interrupts = [
            doorbell(&hardware, transmit_interrupt)?,
            doorbell(&hardware, receive_interrupt)?,
        ];
        Ok(Self {
            hardware,
            placement,
            transmit,
            receive,
            interrupts,
        })
    }

    /// Register the receive queue's page list if `receive`, or else the transmit queue's, through `addresses`, room enough to list either's pages.
    pub(crate) fn register(
        &self,
        admin: &mut AdminQueue,
        addresses: &Memory,
        receive: bool,
    ) -> Result<(), Error> {
        let (list, pages) = if receive {
            (self.placement.receive_list, &self.receive.buffers)
        } else {
            (self.placement.transmit_list, &self.transmit.buffers)
        };
        admin.register_pages(&self.hardware, list, pages, addresses)
    }

    /// Create the transmit queue, taking its doorbell and counter, one of the device's `count` in `counters`, from what the device says of it.
    pub(crate) fn create_transmit(
        &mut self,
        admin: &mut AdminQueue,
        counters: &Memory,
        count: u16,
    ) -> Result<(), Error> {
        let transmit = &mut self.transmit;
        admin.create_transmit_queue(
            &self.hardware,
            &TransmitQueue {
                index: self.placement.index,
                resources: transmit.resources.address(),
                ring: transmit.ring.address(),
                size: transmit.size as u16,
                list: self.placement.transmit_list,
                block: self.placement.transmit_block,
                completions: 0,
                completions_size: 0,
            },
        )?;
        let counter = transmit.resources.read32(4);
        if counter >= u32::from(count) {
            return Err(Error::Unusable(
                "the device gave a transmit queue a counter it does not have",
            ));
        }
        transmit.counter = counters.part(counter as usize * 4, 4);
        transmit.counter_index = counter;
        transmit.doorbell = doorbell(&self.hardware, transmit.resources.read32(0))?;
        self.hardware
            .ring(self.interrupts[0], INTERRUPT_MASK.to_be());
        Ok(())
    }

    /// Create the receive queue, taking its doorbell from what the device says of it, and hand the device every page.
    pub(crate) fn create_receive(&mut self, admin: &mut AdminQueue) -> Result<(), Error> {
        let receive = &mut self.receive;
        admin.create_receive_queue(
            &self.hardware,
            &ReceiveQueue {
                index: self.placement.index,
                resources: receive.resources.address(),
                descriptors: receive.descriptors.address(),
                data: receive.data.address(),
                size: receive.size as u16,
                list: self.placement.receive_list,
                block: self.placement.receive_block,
                buffers: 0,
            },
        )?;
        receive.doorbell = doorbell(&self.hardware, receive.resources.read32(0))?;
        receive.filled = receive.size;
        self.hardware
            .ring(self.interrupts[1], INTERRUPT_MASK.to_be());
        // The ring and its pages before the device is told of them.
        barrier::order_writes();
        self.hardware.ring(receive.doorbell, receive.filled.to_be());
        Ok(())
    }

    /// The doorbells the pair rings, and its transmit queue's counter.
    pub fn doorbells(&self) -> Doorbells {
        Doorbells {
            transmit: self.transmit.doorbell,
            counter: self.transmit.counter_index,
            receive: self.receive.doorbell,
            interrupts: self.interrupts,
        }
    }

    /// The MSI-X entries the pair raises: its transmit queue's notification block's, and its receive queue's.
    pub fn entries(&self) -> [u16; 2] {
        [self.placement.transmit_block, self.placement.receive_block].map(|block| block as u16)
    }

    /// Whether the receive queue has a descriptor for the driver.
    fn received(&self) -> bool {
        let receive = &self.receive;
        let index = (receive.taken & (receive.size - 1)) as usize;
        receive.descriptors.read16(index * RECEIVE_DESCRIPTOR + 62) & RECEIVE_SEQUENCE
            == receive.sequence
    }

    /// Hand up to `limit` received frames to `handle`, with a transmitter for any answers, and return their pages to the device. A frame with an error, or one spanning descriptors, which a frame within the MTU does not, is dropped. Returns how many descriptors were taken.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], Transmitter<'_>),
    ) -> usize {
        let mut taken = 0;
        while taken < limit && self.received() {
            // What the device wrote, after the descriptor that says it has.
            barrier::order_reads();
            let receive = &mut self.receive;
            let index = (receive.taken & (receive.size - 1)) as usize;
            let descriptor = receive
                .descriptors
                .part(index * RECEIVE_DESCRIPTOR, RECEIVE_DESCRIPTOR);
            let flags = descriptor.read16(62);
            let length = usize::from(descriptor.read16(60));
            receive.taken = receive.taken.wrapping_add(1);
            receive.sequence = receive.sequence % 7 + 1;
            taken += 1;
            let continues = flags & RECEIVE_CONTINUES != 0;
            // Why the frame is dropped, if it is: an error, its spanning descriptors, or its length.
            let reason = if flags & RECEIVE_ERROR != 0 {
                Some((0, "says it has an error"))
            } else if receive.dropping || continues {
                Some((1, "spans descriptors"))
            } else if !(RECEIVE_PAD + 1..=usize::from(RECEIVE_BUFFER)).contains(&length) {
                Some((2, "has a length beyond its buffer"))
            } else {
                None
            };
            if let Some((bit, why)) = reason
                && receive.dropped & (1 << bit) == 0
            {
                receive.dropped |= 1 << bit;
                self.hardware.note(format_args!(
                    "queue pair {}'s receive descriptor {why}, and is dropped, the first so: length {length}, flags {flags:#06x}",
                    self.placement.index
                ));
            }
            let whole = reason.is_none();
            receive.frames += u64::from(whole);
            receive.discarded += u64::from(!whole);
            receive.dropping = continues;
            if whole {
                let buffers = receive.buffers;
                // SAFETY: The device does not write the page until the driver hands it back, below.
                let frame =
                    unsafe { buffers.slice(index * PAGE + RECEIVE_PAD, length - RECEIVE_PAD) };
                handle(
                    frame,
                    Transmitter {
                        transmit: &mut self.transmit,
                    },
                );
            }
        }
        if taken > 0 {
            let receive = &mut self.receive;
            receive.filled = receive.filled.wrapping_add(taken as u32);
            // The frames were read before the device may write their pages again.
            barrier::order_accesses();
            self.hardware.ring(receive.doorbell, receive.filled.to_be());
        }
        taken
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        Transmitter {
            transmit: &mut self.transmit,
        }
    }

    /// Tell the device of frames posted since the last flush.
    pub fn flush(&mut self) {
        let transmit = &mut self.transmit;
        if core::mem::take(&mut transmit.pending) {
            // The frames and their descriptors before the device is told of them.
            barrier::order_writes();
            self.hardware
                .ring(transmit.doorbell, transmit.posted.to_be());
        }
    }

    /// Take back the room of the frames whose descriptors the device has finished, as far as it says, which is never past those posted. Returns how many frames.
    pub fn reclaim(&mut self) -> usize {
        let transmit = &mut self.transmit;
        let finished = transmit.counter.read32(0);
        // The device's count read before the room it frees is written again.
        barrier::order_reads();
        let count = finished
            .wrapping_sub(transmit.done)
            .min(transmit.posted.wrapping_sub(transmit.done));
        let mut frames = 0;
        for _ in 0..count {
            let span = &mut transmit.spans[(transmit.done & (transmit.size - 1)) as usize];
            frames += usize::from(*span != 0);
            transmit.free += core::mem::take(span) as usize;
            transmit.done = transmit.done.wrapping_add(1);
        }
        // With nothing in flight, the next frame starts at the pages' beginning, rather than skip what is left before their end.
        if transmit.done == transmit.posted {
            transmit.head = 0;
        }
        transmit.completed += frames as u64;
        frames
    }

    /// Whether the queue cuts bursts of TCP segments: if its pages hold enough of them.
    pub fn segments(&self) -> bool {
        self.transmit.room >= SEGMENTING_PAGES
    }

    /// What the pair has done since it started.
    pub fn statistics(&self) -> crate::Statistics {
        crate::Statistics {
            sent: self.transmit.sent,
            bursts: self.transmit.bursts,
            refused: self.transmit.refused,
            completed: self.transmit.completed,
            received: self.receive.frames,
            dropped: self.receive.discarded,
        }
    }

    /// Unmask the notification block's interrupt at `which`, 0 for the transmit queue's and 1 for the receive queue's; and mask it again, returning `false`, if `ready` says what it would announce is already here.
    fn unmask(&mut self, which: usize, ready: impl Fn(&Self) -> bool) -> bool {
        self.hardware.ring(
            self.interrupts[which],
            (INTERRUPT_ACKNOWLEDGE | INTERRUPT_EVENT).to_be(),
        );
        // Whatever arrived before the interrupt was unmasked, after it was.
        barrier::order_with_device();
        if ready(self) {
            self.mask(which);
            return false;
        }
        true
    }

    fn mask(&mut self, which: usize) {
        self.hardware
            .ring(self.interrupts[which], INTERRUPT_MASK.to_be());
    }

    /// Ask for an interrupt when frames arrive. Returns `false`, leaving it masked, if frames arrived already, so the caller must not wait.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        self.unmask(1, Self::received)
    }

    pub fn disable_receive_interrupts(&mut self) {
        self.mask(1);
    }

    /// Ask for an interrupt when transmitted frames finish, for senders waiting for room. Returns `false`, leaving it masked, if some have finished already, so the caller may reclaim them at once.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        self.unmask(0, |pair| {
            pair.transmit.counter.read32(0) != pair.transmit.done
        })
    }

    pub fn disable_transmit_interrupts(&mut self) {
        self.mask(0);
    }
}

impl Transmitter<'_> {
    /// Transmit a frame as `send` does, asking the device to complete the checksum of the TCP or UDP segment `start` bytes in, at `offset` bytes into it, where `write` left the sum of its pseudo-header.
    pub fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.post(write, Some((start, offset)), None)
    }

    /// Transmit a burst of TCP segments, which `write` writes into room of `BURST_ROOM` bytes, returning its length: for the device to cut its payload into segments of `size` bytes, each after a copy of its first `headers` bytes, completing each one's checksum, where `write` left the sum of the burst's pseudo-header, for its whole length, `offset` bytes into its TCP segment, which starts `start` bytes in; over IPv6 if `ipv6`. As `dqo::Transmitter::post_segmented` does, but in two descriptors: the headers', and the payload's. Only for a queue that `segments`.
    pub fn send_segmented(
        &mut self,
        headers: usize,
        size: usize,
        start: usize,
        offset: usize,
        ipv6: bool,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.post(write, Some((start, offset)), Some((headers, size, ipv6)))
    }

    /// Transmit the frame that `write` writes into the buffer it is given, of `TRANSMIT_BUFFER` bytes, returning its length; `write` returning `None` sends nothing. Returns `false` if no buffer is free.
    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.post(write, None, None)
    }

    fn post(
        &mut self,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
        checksum: Option<(usize, usize)>,
        burst: Option<(usize, usize, bool)>,
    ) -> bool {
        let transmit = &mut *self.transmit;
        let (reserve, descriptors) = match burst {
            Some(_) => (BURST_ROOM, 2),
            None => (TRANSMIT_BUFFER, 1),
        };
        // The room from `head`, or, if too little is left before the pages' end, from their beginning, what is left before it taken too.
        let skip = if transmit.head + reserve > transmit.room {
            transmit.room - transmit.head
        } else {
            0
        };
        let posted = transmit.posted.wrapping_sub(transmit.done);
        if transmit.size - posted < descriptors || transmit.free < skip + reserve {
            transmit.refused += 1;
            return false;
        }
        let offset = (transmit.head + skip) % transmit.room;
        // SAFETY: Room no frame in flight has, which the device does not read until it is posted.
        let buffer = unsafe { transmit.buffers.slice_mut(offset, reserve) };
        let Some(written) = write(buffer) else {
            return true;
        };
        let length = match burst {
            Some((headers, ..)) => {
                debug_assert!(
                    headers < written && written <= usize::from(u16::MAX),
                    "a burst of {written} bytes, after {headers} of headers"
                );
                written.min(reserve)
            }
            // A short frame padded with zeros, which leave its checksums as they are.
            None => {
                let length = written.clamp(MINIMUM_FRAME, TRANSMIT_BUFFER);
                buffer[written.min(length)..length].fill(0);
                length
            }
        };
        let taken = skip + length.next_multiple_of(ALIGNMENT);
        transmit.head = (transmit.head + taken) % transmit.room;
        transmit.free -= taken;
        let mask = transmit.size - 1;
        // Given back when the device finishes the frame's last descriptor, so none of it is reused while the device may still read it.
        let last = transmit.posted.wrapping_add(descriptors - 1);
        transmit.spans[(last & mask) as usize] = taken as u32;
        let descriptor = transmit.ring.part(
            (transmit.posted & mask) as usize * TRANSMIT_DESCRIPTOR,
            TRANSMIT_DESCRIPTOR,
        );
        // Offsets in 2-byte units: the checksum's into its segment, and the segment's into the frame.
        let (flags, field, segment) = match (checksum, burst) {
            (Some((start, offset)), Some(_)) => {
                (SEGMENTED | CHECKSUM, (offset / 2) as u8, (start / 2) as u8)
            }
            (Some((start, offset)), None) => {
                (PACKET | CHECKSUM, (offset / 2) as u8, (start / 2) as u8)
            }
            (None, _) => (PACKET, 0, 0),
        };
        descriptor.write8(0, flags);
        descriptor.write8(1, field);
        descriptor.write8(2, segment);
        descriptor.write8(3, descriptors as u8);
        descriptor.write16(4, length as u16);
        match burst {
            // One descriptor for the frame, all of it.
            None => descriptor.write16(6, length as u16),
            Some((headers, size, ipv6)) => {
                // The pseudo-header's sum as the stack left it, over the burst's whole length, as Linux's stack gives it to GQI's device, which Linux's driver leaves as it is, unlike DQO's, from which it takes the length out.
                // The headers, in the first descriptor; the payload in the next, with how to cut it.
                descriptor.write16(6, headers as u16);
                let next = transmit.ring.part(
                    (transmit.posted.wrapping_add(1) & mask) as usize * TRANSMIT_DESCRIPTOR,
                    TRANSMIT_DESCRIPTOR,
                );
                next.write8(0, MORE | if ipv6 { IPV6 } else { 0 });
                next.write8(1, (NETWORK / 2) as u8);
                next.write16(2, 0);
                next.write16(4, size as u16);
                next.write16(6, length.saturating_sub(headers) as u16);
                next.write64(8, (offset + headers) as u64);
                transmit.bursts += 1;
            }
        }
        descriptor.write64(8, offset as u64);
        transmit.posted = transmit.posted.wrapping_add(descriptors);
        transmit.pending = true;
        transmit.sent += 1;
        true
    }
}
