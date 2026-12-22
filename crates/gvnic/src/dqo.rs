// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! DQO's queues with raw addressing (DQO_RDA), which machines from C3 on use alone (Linux's `gve_tx_dqo.c` and `gve_rx_dqo.c`): each queue a ring of descriptors the driver writes and a completion queue the device does, little-endian, the driver's buffers named by their addresses, in memory of its own, and not registered with the device.
//!
//! A transmitted frame is copied into one of a pool of buffers of 2048 bytes, its completion tag the buffer's number, and posted as a general context descriptor, which Linux writes before every frame, and a packet descriptor; the doorbell is rung with the ring's tail. The device completes each frame by its tag, and, for a descriptor that asks it to, which the driver does at most every 32 descriptors, says how far it has read the ring, which frees it to there. A frame the device misses completes, and keeps its buffer until the device completes its re-injection. The pool is small enough that the completion queue, of the ring's size, never overruns, as Linux reckons it.
//!
//! A received frame's checksums need no verifying if the device processed its headers and found no error in them, as Linux takes it; DQO's completion says so. Linux also asks the packet's type, from a map the driver does not fetch, to be TCP, UDP, ICMP or SCTP: the stack trusts the flag only for TCP and UDP, and drops IP fragments, so needs no more.
//!
//! The receive queue is a buffer queue, which the driver posts buffers to by their numbers, and a completion queue, which the device answers with each frame's buffer, in any order. The driver rings the buffer queue's doorbell each time its tail reaches a multiple of 32, as Linux does, below which the device may starve.
//!
//! A completion queue's entry is the driver's when its generation bit differs from the driver's, which flips each time the queue wraps, from 0. Each queue raises its notification block's MSI-X entry, which masks itself when it fires; the driver enables it through its interrupt doorbell. The device writes a queue's completions back only while its interrupt is enabled, after the first, as GCE's C3 machines showed: so, as Linux does after each poll, the driver enables the receive queue's whenever it has taken all there was, and the transmit queue's whenever frames are in flight, not only when it would wait.

use crate::admin::{AdminQueue, ReceiveQueue, TransmitQueue};
use crate::description::Description;
use crate::memory::Memory;
use crate::queue::{Doorbells, Placement, doorbell};
use crate::{Error, Hardware, allocate};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

pub use crate::Hold;

/// The receive buffers given back by their leases, a bit each, which the driver takes back before it posts buffers again; and whether any is.
struct Returned {
    bits: Vec<AtomicU64>,
    any: AtomicBool,
}

impl Returned {
    fn give_back(&self, id: usize) {
        self.bits[id / 64].fetch_or(1 << (id % 64), Ordering::Release);
        self.any.store(true, Ordering::Release);
    }
}

/// A receive buffer lent, holding a frame the device wrote, until dropped, when the driver may post it again (`Lending::take`).
pub struct Lease {
    returned: Arc<Returned>,
    id: u16,
    bytes: *const u8,
    length: usize,
}

// SAFETY: The buffer is only read, and the device does not write it until the lease gives it back; `Returned` is shared by atomics.
unsafe impl Send for Lease {}

impl Lease {
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: The frame the device wrote, which no one writes until the lease is dropped.
        unsafe { core::slice::from_raw_parts(self.bytes, self.length) }
    }

    /// The lease as its parts, the frame's bytes, and what `release` gives it back by, which must be called once, as dropping the lease would.
    pub fn into_raw(self) -> (*const u8, usize, *const (), usize) {
        let this = core::mem::ManuallyDrop::new(self);
        // SAFETY: Read once, from a lease that is not dropped.
        let returned = unsafe { core::ptr::read(&this.returned) };
        (
            this.bytes,
            this.length,
            Arc::into_raw(returned).cast(),
            usize::from(this.id),
        )
    }
}

/// Give back a lease's buffer from the parts `Lease::into_raw` gave.
///
/// # Safety
///
/// Once, with what `Lease::into_raw` gave.
pub unsafe fn release(context: *const (), id: usize) {
    // SAFETY: The `Arc` that `into_raw` gave up, taken back once.
    let returned = unsafe { Arc::from_raw(context.cast::<Returned>()) };
    returned.give_back(id);
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.returned.give_back(usize::from(self.id));
    }
}

/// What a received frame's handler may take its buffer by, once, to keep its bytes where they are, if the driver has buffers to spare (`take`).
pub struct Lending<'a> {
    returned: Option<&'a Arc<Returned>>,
    id: u16,
    frame: &'a [u8],
    taken: bool,
}

impl Lending<'_> {
    /// Lending nothing, for a frame in a buffer the driver keeps.
    pub fn none() -> Lending<'static> {
        Lending {
            returned: None,
            id: 0,
            frame: &[],
            taken: false,
        }
    }

    /// The frame's buffer, lent, if it may be and has not been.
    pub fn take(&mut self) -> Option<Lease> {
        let returned = self.returned.filter(|_| !self.taken)?;
        self.taken = true;
        Some(Lease {
            returned: returned.clone(),
            id: self.id,
            bytes: self.frame.as_ptr(),
            length: self.frame.len(),
        })
    }
}

/// What became of a frame offered to `post_gathered`: posted; refused for want of room, to offer again; or not one the device takes so, to send by copying instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gathered {
    Sent,
    Full,
    Unfit,
}

/// The most data descriptors a frame has, its headers' included, and a burst's segments each span, besides their headers (Linux's `GVE_TX_MAX_DATA_DESCS`, and `gve_can_send_tso`).
const FRAME_DESCRIPTORS: usize = 10;
const SEGMENT_DESCRIPTORS: usize = FRAME_DESCRIPTORS - 1;

/// How many data descriptors `payload`, the lengths of a frame's pieces after its headers, takes, each piece in descriptors of `DATA_LIMIT` bytes at most: if the device takes the frame so, as a frame, besides its headers' descriptor, or, cut into segments of `size` bytes, as a burst, whose every segment spans at most `SEGMENT_DESCRIPTORS` of them.
pub(crate) fn fits(payload: impl IntoIterator<Item = usize>, size: Option<usize>) -> Option<usize> {
    let (mut count, mut at) = (0, 0);
    // For a burst: the segment the last descriptor ended in, and how many descriptors it spans so far. Descriptors follow each other, so a segment's are counted together.
    let (mut segment, mut spanned) = (0, 0);
    for length in payload {
        let mut left = length;
        while left > 0 {
            let piece = left.min(DATA_LIMIT);
            if let Some(size) = size {
                let (first, last) = (at / size, (at + piece - 1) / size);
                let ending = if first == segment { spanned } else { 0 } + 1;
                if ending > SEGMENT_DESCRIPTORS {
                    return None;
                }
                // Segments it covers whole span it alone; the one it ends in, it first.
                (segment, spanned) = if last == first {
                    (first, ending)
                } else {
                    (last, 1)
                };
            }
            (count, at, left) = (count + 1, at + piece, left - piece);
        }
    }
    (size.is_some() || count < FRAME_DESCRIPTORS).then_some(count)
}

/// The page list a queue with raw addressing names: none.
pub(crate) const RAW_ADDRESSING: u32 = 0xFFFF_FFFF;

/// A transmit descriptor's size, a transmit completion's, a receive buffer descriptor's, and a receive completion's.
const DESCRIPTOR: usize = 16;
const TRANSMIT_COMPLETION: usize = 8;
const BUFFER_DESCRIPTOR: usize = 32;
const RECEIVE_COMPLETION: usize = 32;

/// In a transmit descriptor's byte 8: its type, a packet's or a general context's; the packet's end; its checksum to complete; and a descriptor completion asked for.
const PACKET: u8 = 0x0C;
const CONTEXT: u8 = 0x04;
const END_OF_PACKET: u8 = 1 << 5;
const CHECKSUM: u8 = 1 << 6;
const REPORT: u8 = 1 << 7;
/// The fewest descriptors between those asking for a descriptor completion; and those kept free between the ring's tail and its head.
const REPORT_INTERVAL: u32 = 32;
const GAP: u32 = 4;

/// A transmit completion's types: a frame missed, completed, re-injected; and a descriptor's. A frame's completion with this bit in its tag is a miss.
const MISS: u16 = 1;
const PACKET_COMPLETION: u16 = 2;
const REINJECTION: u16 = 3;
const DESCRIPTOR_COMPLETION: u16 = 4;
const MISS_TAG: u16 = 1 << 15;

/// A buffer's size, transmitted or received.
pub const BUFFER: usize = 2048;

/// In a TSO context descriptor's byte 8: its type, and its bit asking for segmentation.
const SEGMENTATION: u8 = 0x05;
const SEGMENTING: u8 = 1 << 5;
/// The most bytes one data descriptor gives (Linux's `GVE_TX_MAX_BUF_SIZE_DQO`).
const DATA_LIMIT: usize = 16 * 1024 - 1;
/// A large buffer's size, which a burst of segments is written into, and the most of them a transmit queue has.
pub(crate) const LARGE: usize = 64 * 1024;
const LARGE_BUFFERS: u16 = 32;
/// The most payload a burst carries: what a large buffer holds beyond the most headers the device takes (Linux's `GVE_TX_MAX_HDR_SIZE_DQO`, 255).
pub const BURST: usize = LARGE - 256;
/// The segment sizes the device cuts bursts into, at least and at most (Linux's `GVE_TX_MIN_TSO_MSS_DQO` and `GVE_TX_MAX_TSO_MSS_DQO`).
pub const SEGMENT_SIZES: (usize, usize) = (88, 9728);
/// A burst's descriptors at most: a TSO context descriptor, a general one, and its data's, a large buffer's at most.
const BURST_DESCRIPTORS: u32 = 2 + LARGE.div_ceil(DATA_LIMIT) as u32;
/// The buffer queue's doorbell is rung as its tail reaches a multiple of this.
const BATCH: u32 = 32;

/// Written to an interrupt doorbell: enable it, its interval unchanged; and, at first, enabled, its interval none.
const ENABLE: u32 = 1 << 0;
const NO_UPDATE: u32 = 3 << 3;

/// A transmit buffer: free, in flight, or missed by the device, which is to re-inject it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    Free,
    Sent,
    Missed,
}

/// A completion queue's next entry, and the generation bit an entry the driver has yet to take has.
struct Completions {
    memory: Memory,
    size: u32,
    head: u32,
    generation: u16,
}

impl Completions {
    fn new(memory: Memory, size: u32) -> Self {
        Self {
            memory,
            size,
            head: 0,
            generation: 0,
        }
    }

    /// Whether the entry at the head, of `entry` bytes, with its generation bit at `bit` of its 16 bits at `offset`, is the driver's.
    fn ready(&self, entry: usize, offset: usize, bit: u16) -> bool {
        let word = self.memory.read16_le(self.head as usize * entry + offset);
        (word >> bit) & 1 != self.generation
    }

    fn advance(&mut self) {
        self.head = (self.head + 1) & (self.size - 1);
        if self.head == 0 {
            self.generation ^= 1;
        }
    }
}

struct Transmit {
    ring: Memory,
    size: u32,
    /// The next descriptor, the device's read so far, and the last that asked for a descriptor completion.
    tail: u32,
    head: u32,
    reported: u32,
    completions: Completions,
    buffers: Memory,
    free: Vec<u16>,
    /// Each buffer's tag's state: the small buffers', and then the large ones', from `small` on.
    tags: Vec<Tag>,
    /// What each small buffer's frame keeps until the device completes it: the memory its payload is read from where it is, if it was posted by `post_gathered`.
    held: Vec<Vec<Hold>>,
    /// The large buffers, of which a queue of 64 entries, the fewest DQO's have, has 7, and the tags of those free.
    large: Memory,
    large_free: Vec<u16>,
    small: u16,
    doorbell: u32,
    pending: bool,
    resources: Memory,
    /// The kinds of completion seen, a bit each, to say the first of each.
    seen: u8,
    /// Whether the pool or the ring has run out of room, and whether that has been said.
    ran_out: bool,
    said_ran_out: bool,
    /// Frames the device missed, and re-injected, to say the first, the tenth, the hundredth and so on.
    misses: u64,
    reinjections: u64,
    /// Frames sent, bursts among them, refused, and completed.
    sent: u64,
    bursts: u64,
    refused: u64,
    completed: u64,
}

struct Receive {
    queue: Memory,
    size: u32,
    /// The buffer queue's next descriptor, and the first the device has yet to complete.
    tail: u32,
    head: u32,
    completions: Completions,
    /// The receive buffers, twice as many as the queue posts, so that frames' handlers may keep some (`Lending`).
    buffers: Memory,
    /// Buffers neither posted nor lent, and whether each is posted; and those lent and given back.
    free: Vec<u16>,
    posted: Vec<bool>,
    returned: Arc<Returned>,
    doorbell: u32,
    /// Whether the frame being received spans buffers, and so is dropped to its last.
    dropping: bool,
    resources: Memory,
    /// Whether a completion has been seen, to say the first; and the reasons frames were dropped for, a bit each, to say the first of each.
    seen: bool,
    dropped: u8,
    /// Frames received, and dropped.
    frames: u64,
    discarded: u64,
}

/// One transmit and receive queue pair, for one shard of the network.
pub struct QueuePair<H> {
    hardware: H,
    placement: Placement,
    transmit: Transmit,
    receive: Receive,
    interrupts: [u32; 2],
    /// Whether each interrupt, the transmit queue's and the receive queue's, is enabled, as far as the driver knows: until it takes a completion, which may have fired it.
    armed: [bool; 2],
}

/// Writes frames to a transmit queue; the device is told of them at `QueuePair::flush`.
pub struct Transmitter<'a> {
    transmit: &'a mut Transmit,
}

impl<H: Hardware> QueuePair<H> {
    /// Allocate the pair's memory, for the device as `description` describes it, at `placement`; its interrupt doorbells are among `doorbells`.
    pub(crate) fn allocate(
        hardware: H,
        description: &Description,
        placement: Placement,
        doorbells: &Memory,
    ) -> Result<Self, Error> {
        let allocate = |size| allocate(&hardware, size);
        let transmit = u32::from(description.transmit_entries);
        let receive = u32::from(description.receive_entries);
        // Frames in flight, each at most two completions, a miss and its re-injection, beside a descriptor completion every 32 descriptors, within the completion queue of the ring's size: a quarter of them, up to `LARGE_BUFFERS`, bursts in large buffers, and the rest frames in small ones.
        let tags = ((transmit - transmit / REPORT_INTERVAL) / 2).max(1) as u16;
        let large = (tags / 4).min(LARGE_BUFFERS);
        let pool = tags - large;
        let transmit = Transmit {
            ring: allocate(transmit as usize * DESCRIPTOR)?,
            size: transmit,
            tail: 0,
            head: 0,
            reported: 0,
            completions: Completions::new(
                allocate(transmit as usize * TRANSMIT_COMPLETION)?,
                transmit,
            ),
            buffers: allocate(usize::from(pool) * BUFFER)?,
            free: (0..pool).rev().collect(),
            tags: alloc::vec![Tag::Free; usize::from(tags)],
            held: (0..pool).map(|_| Vec::new()).collect(),
            large: allocate(usize::from(large) * LARGE)?,
            large_free: (pool..tags).rev().collect(),
            small: pool,
            doorbell: 0,
            pending: false,
            resources: allocate(crate::queue::RESOURCES)?,
            seen: 0,
            ran_out: false,
            said_ran_out: false,
            misses: 0,
            reinjections: 0,
            sent: 0,
            bursts: 0,
            refused: 0,
            completed: 0,
        };
        let receive = Receive {
            queue: allocate(receive as usize * BUFFER_DESCRIPTOR)?,
            size: receive,
            tail: 0,
            head: 0,
            completions: Completions::new(
                allocate(receive as usize * RECEIVE_COMPLETION)?,
                receive,
            ),
            buffers: allocate(2 * receive as usize * BUFFER)?,
            free: (0..2 * receive as u16).rev().collect(),
            posted: alloc::vec![false; 2 * receive as usize],
            returned: Arc::new(Returned {
                bits: (0..(2 * receive as usize).div_ceil(64))
                    .map(|_| AtomicU64::new(0))
                    .collect(),
                any: AtomicBool::new(false),
            }),
            doorbell: 0,
            dropping: false,
            resources: allocate(crate::queue::RESOURCES)?,
            seen: false,
            dropped: 0,
            frames: 0,
            discarded: 0,
        };
        let [transmit_interrupt, receive_interrupt] =
            [placement.transmit_block, placement.receive_block]
                .map(|block| doorbells.read32(block as usize * crate::queue::INTERRUPT_STRIDE));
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
            armed: [false; 2],
        })
    }

    /// Create the transmit queue, taking its doorbell from what the device says of it.
    pub(crate) fn create_transmit(&mut self, admin: &mut AdminQueue) -> Result<(), Error> {
        let transmit = &mut self.transmit;
        admin.create_transmit_queue(
            &self.hardware,
            &TransmitQueue {
                index: self.placement.index,
                resources: transmit.resources.address(),
                ring: transmit.ring.address(),
                size: transmit.size as u16,
                list: RAW_ADDRESSING,
                block: self.placement.transmit_block,
                completions: transmit.completions.memory.address(),
                completions_size: transmit.size as u16,
            },
        )?;
        transmit.doorbell = doorbell(&self.hardware, transmit.resources.read32(0))?;
        self.hardware.ring(self.interrupts[0], ENABLE.to_le());
        Ok(())
    }

    /// Create the receive queue, taking its doorbell from what the device says of it, and post its buffers.
    pub(crate) fn create_receive(&mut self, admin: &mut AdminQueue) -> Result<(), Error> {
        let receive = &mut self.receive;
        admin.create_receive_queue(
            &self.hardware,
            &ReceiveQueue {
                index: self.placement.index,
                resources: receive.resources.address(),
                descriptors: receive.completions.memory.address(),
                data: receive.queue.address(),
                size: receive.size as u16,
                list: RAW_ADDRESSING,
                block: self.placement.receive_block,
                buffers: receive.size as u16,
            },
        )?;
        receive.doorbell = doorbell(&self.hardware, receive.resources.read32(0))?;
        self.hardware.ring(self.interrupts[1], ENABLE.to_le());
        self.post();
        Ok(())
    }

    /// Post every free buffer the buffer queue has room for, ringing its doorbell as its tail reaches each multiple of 32.
    fn post(&mut self) {
        let receive = &mut self.receive;
        // The buffers lent and given back, free again.
        if receive.returned.any.swap(false, Ordering::Acquire) {
            for (word, bits) in receive.returned.bits.iter().enumerate() {
                let mut bits = bits.swap(0, Ordering::Acquire);
                while bits != 0 {
                    receive
                        .free
                        .push((word * 64) as u16 + bits.trailing_zeros() as u16);
                    bits &= bits - 1;
                }
            }
        }
        let mask = receive.size - 1;
        while receive.tail.wrapping_sub(receive.head) & mask < mask
            && let Some(buffer) = receive.free.pop()
        {
            let descriptor = receive
                .queue
                .part(receive.tail as usize * BUFFER_DESCRIPTOR, BUFFER_DESCRIPTOR);
            descriptor.write16_le(0, buffer);
            descriptor.write64_le(
                8,
                receive.buffers.address() + u64::from(buffer) * BUFFER as u64,
            );
            descriptor.write64_le(16, 0);
            receive.posted[usize::from(buffer)] = true;
            receive.tail = (receive.tail + 1) & mask;
            if receive.tail.is_multiple_of(BATCH) {
                // The descriptors before the device is told of them.
                fence(Ordering::Release);
                self.hardware.ring(receive.doorbell, receive.tail.to_le());
            }
        }
    }

    /// The MSI-X entries the pair raises: its transmit queue's notification block's, and its receive queue's.
    pub fn entries(&self) -> [u16; 2] {
        [self.placement.transmit_block, self.placement.receive_block].map(|block| block as u16)
    }

    /// The doorbells the pair rings; DQO's queues count in no counter.
    pub fn doorbells(&self) -> Doorbells {
        Doorbells {
            transmit: self.transmit.doorbell,
            counter: 0,
            receive: self.receive.doorbell,
            interrupts: self.interrupts,
        }
    }

    /// Whether the receive completion queue has an entry for the driver: its generation bit, bit 14 of its 16 bits at byte 4.
    fn received(&self) -> bool {
        self.receive.completions.ready(RECEIVE_COMPLETION, 4, 14)
    }

    /// Whether the transmit completion queue has one: bit 15 of its first 16 bits.
    fn completed(&self) -> bool {
        self.transmit.completions.ready(TRANSMIT_COMPLETION, 0, 15)
    }

    /// Hand up to `limit` received frames to `handle`, with whether their checksums need no verifying, and a transmitter for any answers, and post their buffers again. A frame with an error, spanning buffers, or naming a buffer not posted, is dropped. Returns how many completions were taken.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, Transmitter<'_>, &mut Lending<'_>),
    ) -> usize {
        let mut taken = 0;
        while taken < limit && self.received() {
            // What the device wrote, after the completion that says it has.
            fence(Ordering::Acquire);
            let receive = &mut self.receive;
            let entry = receive.completions.memory.part(
                receive.completions.head as usize * RECEIVE_COMPLETION,
                RECEIVE_COMPLETION,
            );
            let flags = entry.read8(1);
            let error = flags & (1 << 2) != 0;
            // The device processed its headers, and found no error in its IP header, its outer one's, or its TCP or UDP checksum; and it is not IPv6 with extension headers, whose checksums the device leaves.
            let status = entry.read8(8);
            let verified = status & (1 << 3) != 0 && status & 0x70 == 0 && flags & (1 << 1) == 0;
            let length = usize::from(entry.read16_le(4) & 0x3FFF);
            let end = entry.read8(8) & (1 << 1) != 0;
            let buffer = entry.read16_le(12);
            if !core::mem::replace(&mut receive.seen, true) {
                self.hardware.note(format_args!(
                    "queue pair {}'s first receive completion: length {length}, error {error}, end {end}, buffer {buffer}, status {status:#04x}, verified {verified}",
                    self.placement.index
                ));
            }
            receive.completions.advance();
            receive.head = (receive.head + 1) & (receive.size - 1);
            taken += 1;
            let posted = receive
                .posted
                .get_mut(usize::from(buffer))
                .filter(|posted| **posted);
            // Why the frame is dropped, if it is: its buffer not posted, an error, its spanning buffers, or its length.
            let reason = match (&posted, error, receive.dropping || !end, length > BUFFER) {
                (None, ..) => Some((0, "names a buffer not posted")),
                (_, true, ..) => Some((1, "says it has an error")),
                (_, _, true, _) => Some((2, "spans buffers")),
                (.., true) => Some((3, "is longer than its buffer")),
                _ => None,
            };
            if let Some((bit, why)) = reason
                && receive.dropped & (1 << bit) == 0
            {
                receive.dropped |= 1 << bit;
                self.hardware.note(format_args!(
                    "queue pair {}'s receive completion {why}, and is dropped, the first so: length {length}, flags {flags:#04x}, status {status:#04x}, end {end}, buffer {buffer}",
                    self.placement.index
                ));
            }
            let whole = reason.is_none();
            receive.frames += u64::from(whole);
            receive.discarded += u64::from(!whole);
            let Some(posted) = posted else {
                continue;
            };
            *posted = false;
            receive.dropping = !end;
            let mut lent = false;
            if whole {
                let buffers = receive.buffers;
                // SAFETY: The device does not write the buffer until the driver posts it again, below, or once its lease gives it back.
                let frame = unsafe { buffers.slice(usize::from(buffer) * BUFFER, length) };
                // Lent only while a quarter of the queue's buffers are free besides, so that the device is never short of them.
                let spare = receive.free.len() >= receive.size as usize / 4;
                let mut lending = Lending {
                    returned: spare.then_some(&receive.returned),
                    id: buffer,
                    frame,
                    taken: false,
                };
                handle(
                    frame,
                    verified,
                    Transmitter {
                        transmit: &mut self.transmit,
                    },
                    &mut lending,
                );
                lent = lending.taken;
            }
            if !lent {
                self.receive.free.push(buffer);
            }
        }
        if taken > 0 {
            self.post();
            self.armed[1] = false;
        }
        // All taken: enabled, for the device to write back the next.
        if taken < limit {
            self.arm(1);
        }
        taken
    }

    /// Enable interrupt `which`, 0 for the transmit queue's and 1 for the receive queue's, unless it is already.
    fn arm(&mut self, which: usize) {
        if !self.armed[which] {
            self.hardware
                .ring(self.interrupts[which], (ENABLE | NO_UPDATE).to_le());
            self.armed[which] = true;
        }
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

    /// Whether frames are in flight: buffers not yet completed, or descriptors the device has not said it read.
    fn in_flight(&self) -> bool {
        self.transmit.free.len() + self.transmit.large_free.len() < self.transmit.tags.len()
            || self.transmit.head != self.transmit.tail
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        Transmitter {
            transmit: &mut self.transmit,
        }
    }

    /// Tell the device of frames written since the last flush.
    pub fn flush(&mut self) {
        let transmit = &mut self.transmit;
        if core::mem::take(&mut transmit.pending) {
            // The frames and their descriptors before the device is told of them.
            fence(Ordering::Release);
            self.hardware.ring(transmit.doorbell, transmit.tail.to_le());
            self.arm(0);
        }
    }

    /// Take the transmit completions: return completed frames' buffers, holding missed ones until they are re-injected, and free the ring as far as the device has read it. Returns how many buffers were returned, and one more if the ring was freed, so that a sender waiting for either retries.
    pub fn reclaim(&mut self) -> usize {
        let mut count = 0;
        let mut taken = false;
        while self.completed() {
            taken = true;
            fence(Ordering::Acquire);
            let transmit = &mut self.transmit;
            let entry = transmit.completions.memory.part(
                transmit.completions.head as usize * TRANSMIT_COMPLETION,
                TRANSMIT_COMPLETION,
            );
            let kind = (entry.read16_le(0) >> 11) & 0x7;
            let value = entry.read16_le(2);
            transmit.completions.advance();
            if transmit.seen & (1 << kind) == 0 {
                transmit.seen |= 1 << kind;
                self.hardware.note(format_args!(
                    "queue pair {}'s first transmit completion of kind {kind}: {value:#x}",
                    self.placement.index
                ));
            }
            match kind {
                DESCRIPTOR_COMPLETION => {
                    let head = u32::from(value) & (transmit.size - 1);
                    count += usize::from(head != transmit.head);
                    transmit.head = head;
                }
                PACKET_COMPLETION if value & MISS_TAG != 0 => transmit.miss(value & !MISS_TAG),
                MISS => transmit.miss(value),
                PACKET_COMPLETION | REINJECTION => {
                    let completed = transmit.complete(value);
                    transmit.completed += u64::from(completed);
                    count += usize::from(completed);
                }
                _ => {}
            }
            // Missed frames, which the device's fast path did not send, and those it re-injected, which it did after all: the first, the tenth, the hundredth and so on.
            let counted = match kind {
                PACKET_COMPLETION if value & MISS_TAG != 0 => {
                    Some(("missed", &mut transmit.misses))
                }
                MISS => Some(("missed", &mut transmit.misses)),
                REINJECTION => Some(("re-injected", &mut transmit.reinjections)),
                _ => None,
            };
            if let Some((what, counter)) = counted {
                *counter += 1;
                let number = *counter;
                if number == 10u64.pow(number.ilog10()) {
                    self.hardware.note(format_args!(
                        "queue pair {}'s device has {what} {number} frame{}, the last with tag {:#x}",
                        self.placement.index,
                        if number == 1 { "" } else { "s" },
                        value & !MISS_TAG
                    ));
                }
            }
        }
        if taken {
            self.armed[0] = false;
        }
        if self.in_flight() {
            self.arm(0);
        }
        let transmit = &mut self.transmit;
        if transmit.ran_out && !core::mem::replace(&mut transmit.said_ran_out, true) {
            self.hardware.note(format_args!(
                "queue pair {}'s transmit queue ran out of room, of {} buffers",
                self.placement.index,
                transmit.tags.len()
            ));
        }
        count
    }

    /// Enable the notification block's interrupt at `which`, 0 for the transmit queue's and 1 for the receive queue's; and return `false` if `ready` says what it would announce is already here, so that the caller must not wait.
    fn enable(&mut self, which: usize, ready: impl Fn(&Self) -> bool) -> bool {
        self.hardware
            .ring(self.interrupts[which], (ENABLE | NO_UPDATE).to_le());
        self.armed[which] = true;
        // Whatever arrived before the interrupt was enabled, after it was.
        fence(Ordering::SeqCst);
        !ready(self)
    }

    /// Ask for an interrupt when frames arrive. Returns `false` if frames arrived already, so the caller must not wait; the interrupt may fire anyway, and wake it for nothing.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        self.enable(1, Self::received)
    }

    /// Nothing to do: the interrupt masked itself when it fired, or is enabled to no harm.
    pub fn disable_receive_interrupts(&mut self) {}

    /// Ask for an interrupt when transmitted frames complete, for senders waiting for room. Returns `false` if some have already.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        self.enable(0, Self::completed)
    }

    pub fn disable_transmit_interrupts(&mut self) {}
}

impl Transmit {
    /// The frame of buffer `tag` missed: its buffer kept until it is re-injected.
    fn miss(&mut self, tag: u16) {
        if let Some(state) = self.tags.get_mut(usize::from(tag))
            && *state == Tag::Sent
        {
            *state = Tag::Missed;
        }
    }

    /// The frame of buffer `tag` completed: its buffer returned, small or large, if it was in flight. Returns whether it was.
    fn complete(&mut self, tag: u16) -> bool {
        match self.tags.get_mut(usize::from(tag)) {
            Some(state) if *state != Tag::Free => {
                *state = Tag::Free;
                if tag < self.small {
                    self.free.push(tag);
                    // The memory its payload was read from, the device done with it.
                    self.held[usize::from(tag)].clear();
                } else {
                    self.large_free.push(tag);
                }
                true
            }
            _ => false,
        }
    }

    /// Ask for a descriptor completion on the descriptor at `last`, the last of a frame, if the last that asked is 32 or more before it.
    fn report(&mut self, last: u32) -> u8 {
        if last.wrapping_sub(self.reported) & (self.size - 1) >= REPORT_INTERVAL {
            self.reported = last;
            REPORT
        } else {
            0
        }
    }
}

impl Transmitter<'_> {
    /// Transmit the frame that `write` writes into the buffer it is given, of `BUFFER` bytes, returning its length, asking the device to complete its TCP or UDP checksum if `checksum`; `write` returning `None` sends nothing. Returns `false` if the queue has no room.
    pub(crate) fn post(
        &mut self,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
        checksum: bool,
    ) -> bool {
        let transmit = &mut *self.transmit;
        let mask = transmit.size - 1;
        // Room for the frame's two descriptors, and the gap.
        let room = mask - (transmit.tail.wrapping_sub(transmit.head) & mask);
        let Some(&tag) = transmit.free.last().filter(|_| room >= 2 + GAP) else {
            transmit.ran_out = true;
            transmit.refused += 1;
            return false;
        };
        let offset = usize::from(tag) * BUFFER;
        // SAFETY: A buffer no frame in flight has, which the device does not read until it is posted.
        let buffer = unsafe { transmit.buffers.slice_mut(offset, BUFFER) };
        let Some(length) = write(buffer) else {
            return true;
        };
        let length = length.min(BUFFER);
        transmit.free.pop();
        transmit.tags[usize::from(tag)] = Tag::Sent;
        // The general context descriptor, all zeros but its type, as Linux writes it before every frame.
        let context = transmit
            .ring
            .part(transmit.tail as usize * DESCRIPTOR, DESCRIPTOR);
        context.write64_le(0, 0);
        context.write64_le(8, u64::from(CONTEXT));
        transmit.tail = (transmit.tail + 1) & mask;
        let last = transmit.tail;
        let descriptor = transmit.ring.part(last as usize * DESCRIPTOR, DESCRIPTOR);
        descriptor.write64_le(0, transmit.buffers.address() + offset as u64);
        // A descriptor completion asked for at most every 32 descriptors.
        let report = transmit.report(last);
        let flags = PACKET | END_OF_PACKET | if checksum { CHECKSUM } else { 0 } | report;
        descriptor.write64_le(
            8,
            u64::from(flags) | u64::from(tag) << 32 | (length as u64 & 0x3FFF) << 48,
        );
        transmit.tail = (transmit.tail + 1) & mask;
        transmit.pending = true;
        transmit.sent += 1;
        true
    }

    /// Transmit a burst of TCP segments, which `write` writes into a large buffer, of `LARGE` bytes, returning its length: for the device to cut its payload into segments of `size` bytes, each after a copy of its first `headers` bytes, completing each one's checksum, where `write` left the sum of the burst's pseudo-header, for its whole length, `offset` bytes into its TCP segment, which starts `start` bytes in. `write` returning `None` sends nothing. Returns `false` if the queue has no room. Only for sizes within `SEGMENT_SIZES`.
    pub(crate) fn post_segmented(
        &mut self,
        headers: usize,
        size: usize,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        // The stack gives no others, but a context descriptor's fields would cut them short.
        debug_assert!(headers < LARGE - BURST, "{headers} bytes of headers");
        debug_assert!(
            (SEGMENT_SIZES.0..=SEGMENT_SIZES.1).contains(&size),
            "segments of {size} bytes"
        );
        let transmit = &mut *self.transmit;
        let mask = transmit.size - 1;
        let room = mask - (transmit.tail.wrapping_sub(transmit.head) & mask);
        let Some(&tag) = transmit
            .large_free
            .last()
            .filter(|_| room >= BURST_DESCRIPTORS + GAP)
        else {
            transmit.ran_out = true;
            transmit.refused += 1;
            return false;
        };
        let base = usize::from(tag - transmit.small) * LARGE;
        // SAFETY: A large buffer no burst in flight has, which the device does not read until it is posted.
        let buffer = unsafe { transmit.large.slice_mut(base, LARGE) };
        let Some(length) = write(buffer) else {
            return true;
        };
        let length = length.min(LARGE);
        // The device counts each segment's length into its pseudo-header's sum, where the stack counted the burst's: taken out, as Linux's driver does.
        let at = start + offset;
        if let Some(field) = buffer.get_mut(at..at + 2) {
            let sum = u16::from_be_bytes([field[0], field[1]]);
            field
                .copy_from_slice(&subtract(sum, length.saturating_sub(start) as u16).to_be_bytes());
        }
        let address = transmit.large.address() + base as u64;
        transmit.large_free.pop();
        transmit.tags[usize::from(tag)] = Tag::Sent;
        // The TSO context descriptor: the payload to cut, its segments' size, and the headers each repeats.
        let context = transmit
            .ring
            .part(transmit.tail as usize * DESCRIPTOR, DESCRIPTOR);
        let payload = length.saturating_sub(headers) as u64;
        context.write64_le(
            0,
            (payload & 0xFF_FFFF) | (size as u64 & 0x3FFF) << 32 | (headers as u64 & 0xFF) << 48,
        );
        context.write64_le(8, u64::from(SEGMENTATION | SEGMENTING));
        transmit.tail = (transmit.tail + 1) & mask;
        // The general context descriptor, as before every frame.
        let general = transmit
            .ring
            .part(transmit.tail as usize * DESCRIPTOR, DESCRIPTOR);
        general.write64_le(0, 0);
        general.write64_le(8, u64::from(CONTEXT));
        transmit.tail = (transmit.tail + 1) & mask;
        // The data, a descriptor for each `DATA_LIMIT` bytes, each with the burst's tag, the last its end.
        let mut written = 0;
        while written < length {
            let piece = (length - written).min(DATA_LIMIT);
            let last = transmit.tail;
            let descriptor = transmit.ring.part(last as usize * DESCRIPTOR, DESCRIPTOR);
            descriptor.write64_le(0, address + written as u64);
            written += piece;
            let end = if written == length {
                END_OF_PACKET | transmit.report(last)
            } else {
                0
            };
            descriptor.write64_le(
                8,
                u64::from(PACKET | CHECKSUM | end)
                    | u64::from(tag) << 32
                    | (piece as u64 & 0x3FFF) << 48,
            );
            transmit.tail = (transmit.tail + 1) & mask;
        }
        transmit.pending = true;
        transmit.sent += 1;
        transmit.bursts += 1;
        true
    }

    /// Transmit a frame of the headers `write` writes into a small buffer, of `BUFFER` bytes, returning their length, and `payload`, the device addresses and lengths of its pieces, which the device reads where they are, rather than from a copy: `holds`, the memory they are in, kept until the device completes the frame. With `segmentation`, `(headers, size, start, offset)`, a burst, which the device cuts as `post_segmented` says. Its checksums are the device's to complete. `Unfit` if the device does not take the frame so, its pieces spanning too many descriptors (`fits`); `Full` if the queue has no room.
    pub(crate) fn post_gathered(
        &mut self,
        write: impl FnOnce(&mut [u8]) -> usize,
        payload: &[(u64, usize)],
        holds: impl IntoIterator<Item = Hold>,
        segmentation: Option<(usize, usize, usize, usize)>,
    ) -> Gathered {
        let lengths = payload.iter().map(|&(_, length)| length);
        let Some(data) = fits(lengths.clone(), segmentation.map(|(_, size, _, _)| size)) else {
            return Gathered::Unfit;
        };
        let transmit = &mut *self.transmit;
        let mask = transmit.size - 1;
        let room = mask - (transmit.tail.wrapping_sub(transmit.head) & mask);
        // A TSO context descriptor, for a burst, the general one, the headers', and the data's.
        let descriptors = u32::from(segmentation.is_some()) + 2 + data as u32;
        let Some(&tag) = transmit.free.last().filter(|_| room >= descriptors + GAP) else {
            transmit.ran_out = true;
            transmit.refused += 1;
            return Gathered::Full;
        };
        let offset = usize::from(tag) * BUFFER;
        // SAFETY: A buffer no frame in flight has, which the device does not read until it is posted.
        let buffer = unsafe { transmit.buffers.slice_mut(offset, BUFFER) };
        let headers = write(buffer).min(BUFFER);
        let total: usize = headers + lengths.sum::<usize>();
        transmit.free.pop();
        transmit.tags[usize::from(tag)] = Tag::Sent;
        transmit.held[usize::from(tag)].extend(holds);
        if let Some((burst_headers, size, start, checksum)) = segmentation {
            debug_assert_eq!(headers, burst_headers, "the headers the burst repeats");
            // The device counts each segment's length into its pseudo-header's sum, where the stack counted the burst's, as for `post_segmented`: the field within the headers, which are within the buffer.
            let field = &mut buffer[start + checksum..start + checksum + 2];
            let sum = u16::from_be_bytes([field[0], field[1]]);
            field.copy_from_slice(&subtract(sum, total.saturating_sub(start) as u16).to_be_bytes());
            let context = transmit
                .ring
                .part(transmit.tail as usize * DESCRIPTOR, DESCRIPTOR);
            let cut = (total - headers) as u64;
            context.write64_le(
                0,
                (cut & 0xFF_FFFF) | (size as u64 & 0x3FFF) << 32 | (headers as u64 & 0xFF) << 48,
            );
            context.write64_le(8, u64::from(SEGMENTATION | SEGMENTING));
            transmit.tail = (transmit.tail + 1) & mask;
        }
        let general = transmit
            .ring
            .part(transmit.tail as usize * DESCRIPTOR, DESCRIPTOR);
        general.write64_le(0, 0);
        general.write64_le(8, u64::from(CONTEXT));
        transmit.tail = (transmit.tail + 1) & mask;
        // The headers, from the small buffer, then each piece where it is, in descriptors of `DATA_LIMIT` bytes at most, all with the frame's tag, the last its end.
        let address = transmit.buffers.address() + offset as u64;
        let pieces = core::iter::once((address, headers)).chain(payload.iter().flat_map(
            |&(address, length)| {
                (0..length.div_ceil(DATA_LIMIT)).map(move |index| {
                    let start = index * DATA_LIMIT;
                    (address + start as u64, (length - start).min(DATA_LIMIT))
                })
            },
        ));
        let count = 1 + data;
        for (index, (address, length)) in pieces.enumerate() {
            let last = transmit.tail;
            let descriptor = transmit.ring.part(last as usize * DESCRIPTOR, DESCRIPTOR);
            descriptor.write64_le(0, address);
            let end = if index + 1 == count {
                END_OF_PACKET | transmit.report(last)
            } else {
                0
            };
            descriptor.write64_le(
                8,
                u64::from(PACKET | CHECKSUM | end)
                    | u64::from(tag) << 32
                    | (length as u64 & 0x3FFF) << 48,
            );
            transmit.tail = (transmit.tail + 1) & mask;
        }
        transmit.pending = true;
        transmit.sent += 1;
        transmit.bursts += u64::from(segmentation.is_some());
        Gathered::Sent
    }
}

/// `sum` less `value`, in ones' complement.
fn subtract(sum: u16, value: u16) -> u16 {
    let total = u32::from(sum) + u32::from(!value);
    ((total & 0xFFFF) + (total >> 16)) as u16
}
