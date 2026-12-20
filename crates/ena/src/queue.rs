// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The I/O queues (Linux's `ena_eth_com.c`): each queue pair a transmit submission queue and its completion queue, and a receive submission queue and its, the two completion queues raising the pair's MSI-X entry. Every descriptor carries the phase of its queue's pass round it, from 1, which flips each time the queue wraps, the device's completions theirs, which the driver expects in turn; each submission queue's doorbell is rung with its count of descriptors written, which the device takes them up to.
//!
//! A transmitted frame is copied into a buffer of 2048 bytes, which its request ID names, and which its completion returns. On a low-latency queue, each frame is an entry of 128 bytes written into the device's memory: a meta descriptor, which newer generations need before every frame though it says nothing, a descriptor of the frame's bytes past the first 96, and those 96, inline; in host memory, a descriptor of 16 bytes of the whole frame. A received frame is read in place from its buffer, which its completion names by its request ID, the device completing them in any order, and the buffer posted again; every buffer is posted, since newer generations spread frames over the ring by a hash of their headers, and drop those for a part of it left empty. A frame spanning buffers, which none within the MTU does, is dropped.
//!
//! A completion queue's interrupt masks itself when it fires; the driver unmasks it, through the register the device named, when it would wait for it.

use crate::admin::{AdminQueue, RECEIVE, TRANSMIT};
use crate::memory::Memory;
use crate::{Error, Hardware, allocate, within};
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

/// A buffer's size, for a frame of the MTU.
pub const BUFFER: usize = 2048;
/// A submission descriptor's size, a transmit completion's, a receive completion's, and a low-latency entry's, with its inline bytes.
const DESCRIPTOR: usize = 16;
const TRANSMIT_COMPLETION: usize = 8;
const RECEIVE_COMPLETION: usize = 16;
const ENTRY: usize = 128;
const INLINE: usize = ENTRY - 2 * DESCRIPTOR;

/// In a transmit descriptor's first word: a meta descriptor, its phase, the frame's first and last, and a completion asked for; in a meta descriptor's, its extended fields valid, their type, and to be stored.
const META: u32 = 1 << 23;
const PHASE: u32 = 24;
const FIRST: u32 = 1 << 26;
const LAST: u32 = 1 << 27;
const COMPLETE: u32 = 1 << 28;
const META_VALID: u32 = 1 << 14;
const META_EXTENDED: u32 = 1 << 20;
const META_STORE: u32 = 1 << 21;
/// In a receive descriptor's control byte: the buffer is a frame's first and last, and a completion is asked for.
const RECEIVE_CONTROL: u8 = (1 << 2) | (1 << 3) | (1 << 4);
/// In a receive completion's status: its phase, and the buffer the frame's first and last.
const RECEIVE_PHASE: u32 = 24;
const RECEIVE_FIRST: u32 = 1 << 26;
const RECEIVE_LAST: u32 = 1 << 27;
/// Written to a completion queue's interrupt register: unmask it, without moderation.
const UNMASK: u32 = 1 << 30;

/// A submission queue's descriptors written and its phase, and a completion queue's taken and the phase expected.
struct Ring {
    depth: u16,
    count: u16,
    phase: u32,
}

impl Ring {
    fn new(depth: u16) -> Self {
        Self {
            depth,
            count: 0,
            phase: 1,
        }
    }

    /// The slot of the next, among `depth`.
    fn slot(&self) -> usize {
        usize::from(self.count & (self.depth - 1))
    }

    /// On to the next, the phase flipping as the ring wraps.
    fn advance(&mut self) {
        self.count = self.count.wrapping_add(1);
        if self.count & (self.depth - 1) == 0 {
            self.phase ^= 1;
        }
    }
}

/// A transmit queue in the device's memory: its entries' offset in BAR 2, and how many entries a burst may have between doorbells, if it limits them, and has had.
struct LowLatency {
    offset: usize,
    burst: u16,
    since: u16,
}

struct Transmit {
    submissions: Memory,
    completions: Memory,
    buffers: Memory,
    sent: Ring,
    taken: Ring,
    /// Request IDs free, and whether each is in flight.
    free: Vec<u16>,
    busy: Vec<bool>,
    /// The doorbell's offset in BAR 0, and the completion queue's interrupt register's.
    doorbell: usize,
    unmask: usize,
    low_latency: Option<LowLatency>,
    /// Frames written since the doorbell was last rung.
    pending: bool,
}

struct Receive {
    submissions: Memory,
    completions: Memory,
    buffers: Memory,
    posted: Ring,
    taken: Ring,
    doorbell: usize,
    unmask: usize,
    /// Whether the frame being received spans buffers, and so is dropped to its last.
    dropping: bool,
}

/// Where a queue pair's queues are, as the device named them: to say at boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    pub transmit_doorbell: usize,
    pub receive_doorbell: usize,
    pub transmit_unmask: usize,
    pub receive_unmask: usize,
    /// The transmit queue's entries' offset in the device's memory, if it is there.
    pub low_latency: Option<usize>,
}

/// One transmit and receive queue pair, for one shard of the network.
pub struct QueuePair<H> {
    hardware: H,
    index: u16,
    transmit: Transmit,
    receive: Receive,
}

/// Writes frames to a transmit queue; the device is told of them at `QueuePair::flush`.
pub struct Transmitter<'a, H> {
    hardware: &'a H,
    transmit: &'a mut Transmit,
}

impl<H: Hardware> QueuePair<H> {
    /// Allocate pair `index`'s memory, for queues of `transmit_depth` and `receive_depth` entries, its transmit queue in the device's memory if `low_latency`, with bursts of at most `burst` bytes between doorbells, if limited.
    pub(crate) fn allocate(
        hardware: H,
        index: u16,
        transmit_depth: u16,
        receive_depth: u16,
        low_latency: bool,
        burst: u16,
    ) -> Result<Self, Error> {
        let transmit = usize::from(transmit_depth);
        let receive = usize::from(receive_depth);
        let transmit = Transmit {
            submissions: allocate(&hardware, transmit * DESCRIPTOR)?,
            completions: allocate(&hardware, transmit * TRANSMIT_COMPLETION)?,
            buffers: allocate(&hardware, transmit * BUFFER)?,
            sent: Ring::new(transmit_depth),
            taken: Ring::new(transmit_depth),
            free: (0..transmit_depth).rev().collect(),
            busy: alloc::vec![false; transmit],
            doorbell: 0,
            unmask: 0,
            low_latency: low_latency.then_some(LowLatency {
                offset: 0,
                burst: burst / ENTRY as u16,
                since: 0,
            }),
            pending: false,
        };
        let receive = Receive {
            submissions: allocate(&hardware, receive * DESCRIPTOR)?,
            completions: allocate(&hardware, receive * RECEIVE_COMPLETION)?,
            buffers: allocate(&hardware, receive * BUFFER)?,
            posted: Ring::new(receive_depth),
            taken: Ring::new(receive_depth),
            doorbell: 0,
            unmask: 0,
            dropping: false,
        };
        Ok(Self {
            hardware,
            index,
            transmit,
            receive,
        })
    }

    /// The MSI-X entry the pair raises: its number's after the device's own.
    pub fn entry(&self) -> u16 {
        self.index + 1
    }

    /// A register the device named in BAR 0, checked to be within it.
    fn register(&self, offset: u32) -> Result<usize, Error> {
        within(offset as usize, 4, self.hardware.registers())
    }

    /// Create the transmit queue, its completion queue first.
    pub(crate) fn create_transmit(&mut self, admin: &mut AdminQueue<'_, H>) -> Result<(), Error> {
        let transmit = &self.transmit;
        let completions = admin.create_completion_queue(
            (TRANSMIT_COMPLETION / 4) as u8,
            transmit.taken.depth,
            u32::from(self.entry()),
            transmit.completions.address(),
        )?;
        let submissions = admin.create_submission_queue(
            TRANSMIT,
            completions.index,
            transmit.sent.depth,
            transmit
                .low_latency
                .is_none()
                .then(|| transmit.submissions.address()),
        )?;
        let unmask = self.register(completions.register)?;
        let doorbell = self.register(submissions.register)?;
        let depth = usize::from(self.transmit.sent.depth);
        let memory = self.hardware.device_memory();
        let transmit = &mut self.transmit;
        transmit.unmask = unmask;
        transmit.doorbell = doorbell;
        if let Some(low_latency) = &mut transmit.low_latency {
            low_latency.offset = within(submissions.device_memory as usize, depth * ENTRY, memory)?;
        }
        Ok(())
    }

    /// Create the receive queue, its completion queue first, and post every buffer.
    pub(crate) fn create_receive(&mut self, admin: &mut AdminQueue<'_, H>) -> Result<(), Error> {
        let receive = &self.receive;
        let completions = admin.create_completion_queue(
            (RECEIVE_COMPLETION / 4) as u8,
            receive.taken.depth,
            u32::from(self.entry()),
            receive.completions.address(),
        )?;
        let submissions = admin.create_submission_queue(
            RECEIVE,
            completions.index,
            receive.posted.depth,
            Some(receive.submissions.address()),
        )?;
        self.receive.unmask = self.register(completions.register)?;
        self.receive.doorbell = self.register(submissions.register)?;
        for buffer in 0..self.receive.posted.depth {
            self.receive.post(buffer);
        }
        self.ring_receive();
        Ok(())
    }

    /// Where the pair's queues are.
    pub fn placement(&self) -> Placement {
        Placement {
            transmit_doorbell: self.transmit.doorbell,
            receive_doorbell: self.receive.doorbell,
            transmit_unmask: self.transmit.unmask,
            receive_unmask: self.receive.unmask,
            low_latency: self.transmit.low_latency.as_ref().map(|queue| queue.offset),
        }
    }

    fn ring_receive(&self) {
        // The descriptors before the device is told of them.
        fence(Ordering::Release);
        self.hardware.write32(
            self.receive.doorbell,
            u32::from(self.receive.posted.count).to_le(),
        );
    }

    /// Whether the receive completion queue has an entry for the driver.
    fn received(&self) -> bool {
        let receive = &self.receive;
        let slot = receive.taken.slot() * RECEIVE_COMPLETION;
        (receive.completions.read32(slot) >> RECEIVE_PHASE) & 1 == receive.taken.phase
    }

    /// Whether the transmit completion queue has an entry for the driver.
    fn completed(&self) -> bool {
        let transmit = &self.transmit;
        let slot = transmit.taken.slot() * TRANSMIT_COMPLETION;
        u32::from(transmit.completions.read8(slot + 3) & 1) == transmit.taken.phase
    }

    /// Hand up to `limit` received frames to `handle`, with a transmitter for any answers, and post their buffers again. A frame spanning buffers, or naming a buffer the queue lacks, is dropped. Returns how many completions were taken.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], Transmitter<'_, H>),
    ) -> usize {
        let mut taken = 0;
        while taken < limit && self.received() {
            // What the device wrote, after the completion that says it has.
            fence(Ordering::Acquire);
            let receive = &mut self.receive;
            let slot = receive.taken.slot() * RECEIVE_COMPLETION;
            let status = receive.completions.read32(slot);
            let length = usize::from(receive.completions.read16(slot + 4));
            let buffer = receive.completions.read16(slot + 6);
            let offset = usize::from(receive.completions.read8(slot + 14));
            receive.taken.advance();
            taken += 1;
            if buffer >= receive.posted.depth {
                continue;
            }
            let whole = !receive.dropping
                && status & RECEIVE_FIRST != 0
                && status & RECEIVE_LAST != 0
                && offset + length <= BUFFER;
            receive.dropping = status & RECEIVE_LAST == 0;
            if whole {
                let buffers = receive.buffers;
                // SAFETY: The device does not write the buffer until the driver posts it again, below.
                let frame = unsafe { buffers.slice(usize::from(buffer) * BUFFER + offset, length) };
                handle(
                    frame,
                    Transmitter {
                        hardware: &self.hardware,
                        transmit: &mut self.transmit,
                    },
                );
            }
            self.receive.post(buffer);
        }
        if taken > 0 {
            self.ring_receive();
        }
        taken
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_, H> {
        Transmitter {
            hardware: &self.hardware,
            transmit: &mut self.transmit,
        }
    }

    /// Tell the device of frames written since the last flush.
    pub fn flush(&mut self) {
        self.transmit.ring(&self.hardware);
    }

    /// Return transmitted frames' buffers. Returns how many.
    pub fn reclaim(&mut self) -> usize {
        let mut count = 0;
        while self.completed() {
            fence(Ordering::Acquire);
            let transmit = &mut self.transmit;
            let slot = transmit.taken.slot() * TRANSMIT_COMPLETION;
            let buffer = transmit.completions.read16(slot);
            transmit.taken.advance();
            // One the device names twice, or that the queue lacks, is not freed again.
            if let Some(busy) = transmit.busy.get_mut(usize::from(buffer))
                && core::mem::take(busy)
            {
                transmit.free.push(buffer);
                count += 1;
            }
        }
        count
    }

    /// Unmask the completion queue's interrupt at `register`; and return `false` if `ready` says what it would announce is already here, so that the caller must not wait.
    fn unmask(&self, register: usize, ready: impl Fn(&Self) -> bool) -> bool {
        self.hardware.write32(register, UNMASK.to_le());
        // Whatever arrived before the interrupt was unmasked, after it was.
        fence(Ordering::SeqCst);
        !ready(self)
    }

    /// Ask for an interrupt when frames arrive. Returns `false` if frames arrived already, so the caller must not wait; an interrupt may come anyway, and wakes it for nothing.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        self.unmask(self.receive.unmask, Self::received)
    }

    /// Nothing to do: the interrupt masked itself when it fired, or is unmasked to no harm.
    pub fn disable_receive_interrupts(&mut self) {}

    /// Ask for an interrupt when transmitted frames complete, for senders waiting for room. Returns `false` if some have already.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        self.unmask(self.transmit.unmask, Self::completed)
    }

    pub fn disable_transmit_interrupts(&mut self) {}
}

impl Receive {
    /// Post buffer `buffer` at the queue's next descriptor.
    fn post(&mut self, buffer: u16) {
        let slot = self.posted.slot() * DESCRIPTOR;
        let address = self.buffers.address() + u64::from(buffer) * BUFFER as u64;
        let descriptor = self.submissions.part(slot, DESCRIPTOR);
        descriptor.write16(0, BUFFER as u16);
        descriptor.write8(2, 0);
        descriptor.write8(3, RECEIVE_CONTROL | self.posted.phase as u8);
        descriptor.write16(4, buffer);
        descriptor.write16(6, 0);
        descriptor.write32(8, address as u32);
        descriptor.write32(12, u32::from((address >> 32) as u16));
        self.posted.advance();
    }
}

impl Transmit {
    /// Ring the doorbell, if frames were written since it was last.
    fn ring<H: Hardware>(&mut self, hardware: &H) {
        if core::mem::take(&mut self.pending) {
            // The frames and their descriptors before the device is told of them.
            fence(Ordering::Release);
            hardware.write32(self.doorbell, u32::from(self.sent.count).to_le());
            if let Some(low_latency) = &mut self.low_latency {
                low_latency.since = 0;
            }
        }
    }
}

/// A descriptor's four words, little-endian, into 16 bytes.
fn descriptor(words: [u32; 4]) -> [u8; DESCRIPTOR] {
    let mut bytes = [0; DESCRIPTOR];
    for (chunk, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

impl<H: Hardware> Transmitter<'_, H> {
    /// Whether the device completes checksums: the driver asks it to complete none.
    pub fn completes_checksums(&self) -> bool {
        false
    }

    /// Transmit the frame that `write` writes into the buffer it is given, of `BUFFER` bytes, returning its length; `write` returning `None` sends nothing. Returns `false` if the queue has no room.
    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        let transmit = &mut *self.transmit;
        // A descriptor's room kept free, as Linux keeps it.
        let in_flight = transmit.sent.count.wrapping_sub(transmit.taken.count);
        if in_flight >= transmit.sent.depth - 1 {
            return false;
        }
        let Some(&buffer) = transmit.free.last() else {
            return false;
        };
        let offset = usize::from(buffer) * BUFFER;
        // SAFETY: A buffer no frame in flight has, which the device does not read until it is written.
        let bytes = unsafe { transmit.buffers.slice_mut(offset, BUFFER) };
        let Some(length) = write(bytes) else {
            return true;
        };
        let length = length.min(BUFFER);
        transmit.free.pop();
        transmit.busy[usize::from(buffer)] = true;
        let address = transmit.buffers.address() + offset as u64;
        let phase = transmit.sent.phase << PHASE;
        // The request ID, split: its high 6 bits in the first word, its low 10 in the second.
        let high = u32::from(buffer >> 10) << 16;
        let low = u32::from(buffer & 0x3FF) << 22;
        let slot = transmit.sent.slot();
        match &mut transmit.low_latency {
            Some(low_latency) => {
                let inline = length.min(INLINE);
                let rest = length - inline;
                let (address, rest_address) = if rest > 0 {
                    let address = address + inline as u64;
                    (address as u32, u32::from((address >> 32) as u16))
                } else {
                    (0, 0)
                };
                let mut entry = [0; ENTRY];
                entry[..DESCRIPTOR].copy_from_slice(&descriptor([
                    META | META_VALID | META_EXTENDED | META_STORE | phase | FIRST,
                    0,
                    0,
                    0,
                ]));
                entry[DESCRIPTOR..2 * DESCRIPTOR].copy_from_slice(&descriptor([
                    rest as u32 | high | phase | LAST | COMPLETE,
                    low,
                    address,
                    rest_address | (inline as u32) << 24,
                ]));
                entry[2 * DESCRIPTOR..2 * DESCRIPTOR + inline].copy_from_slice(&bytes[..inline]);
                self.hardware
                    .push(low_latency.offset + slot * ENTRY, &entry);
                low_latency.since += 1;
            }
            None => {
                transmit.submissions.copy_from(
                    slot * DESCRIPTOR,
                    &descriptor([
                        length as u32 | high | phase | FIRST | LAST | COMPLETE,
                        low,
                        address as u32,
                        u32::from((address >> 32) as u16),
                    ]),
                );
            }
        }
        transmit.sent.advance();
        transmit.pending = true;
        // A burst of as many entries as the device takes is told of now.
        if transmit
            .low_latency
            .as_ref()
            .is_some_and(|queue| queue.burst > 0 && queue.since >= queue.burst)
        {
            transmit.ring(self.hardware);
        }
        true
    }
}
