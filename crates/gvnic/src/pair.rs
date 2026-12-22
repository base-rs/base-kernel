// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A queue pair and its transmitter, of the queue format the device uses: GQI's (`queue`) or DQO's (`dqo`), dispatched to whichever it is.

use crate::admin::AdminQueue;
use crate::memory::Memory;
use crate::queue::Doorbells;
use crate::{Error, Hardware, dqo, queue};

/// One transmit and receive queue pair, for one shard of the network.
#[allow(
    clippy::large_enum_variant,
    reason = "one pair a shard, whose formats' sizes differ by a few hundred bytes, which boxing would trade for a pointer to follow each frame"
)]
pub enum QueuePair<H> {
    Gqi(queue::QueuePair<H>),
    Dqo(dqo::QueuePair<H>),
}

/// Writes frames to a queue pair's transmit queue; the device is told of them at `QueuePair::flush`.
pub enum Transmitter<'a> {
    Gqi(queue::Transmitter<'a>),
    Dqo(dqo::Transmitter<'a>),
}

/// `$body` for the format's own pair or transmitter.
macro_rules! each {
    ($value:expr, $inner:ident => $body:expr) => {
        match $value {
            Self::Gqi($inner) => $body,
            Self::Dqo($inner) => $body,
        }
    };
}

impl<H: Hardware> QueuePair<H> {
    /// Create the transmit queue; a GQI one's counter is one of the device's `count` in `counters`.
    pub(crate) fn create_transmit(
        &mut self,
        admin: &mut AdminQueue,
        counters: &Memory,
        count: u16,
    ) -> Result<(), Error> {
        match self {
            Self::Gqi(pair) => pair.create_transmit(admin, counters, count),
            Self::Dqo(pair) => pair.create_transmit(admin),
        }
    }

    pub(crate) fn create_receive(&mut self, admin: &mut AdminQueue) -> Result<(), Error> {
        each!(self, pair => pair.create_receive(admin))
    }

    /// The MSI-X entries the pair raises: its transmit queue's notification block's, and its receive queue's.
    pub fn entries(&self) -> [u16; 2] {
        each!(self, pair => pair.entries())
    }

    /// The doorbells the pair rings, and, for GQI, its transmit queue's counter.
    pub fn doorbells(&self) -> Doorbells {
        each!(self, pair => pair.doorbells())
    }

    /// Hand up to `limit` received frames to `handle`, with whether their checksums need no verifying, which GQI's device never says, and a transmitter for any answers. Returns how many descriptors or completions were taken.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, Transmitter<'_>, &mut crate::dqo::Lending<'_>),
    ) -> usize {
        match self {
            // GQI's buffers are its registered pages, which it lends none of.
            Self::Gqi(pair) => pair.receive(limit, |frame, transmitter| {
                handle(
                    frame,
                    false,
                    Transmitter::Gqi(transmitter),
                    &mut crate::dqo::Lending::none(),
                )
            }),
            Self::Dqo(pair) => pair.receive(limit, |frame, verified, transmitter, lending| {
                handle(frame, verified, Transmitter::Dqo(transmitter), lending)
            }),
        }
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        match self {
            Self::Gqi(pair) => Transmitter::Gqi(pair.transmitter()),
            Self::Dqo(pair) => Transmitter::Dqo(pair.transmitter()),
        }
    }

    /// Tell the device of frames posted since the last flush.
    pub fn flush(&mut self) {
        each!(self, pair => pair.flush())
    }

    /// Return transmitted frames' buffers. Returns how many.
    pub fn reclaim(&mut self) -> usize {
        each!(self, pair => pair.reclaim())
    }

    /// What the pair has done since it started.
    pub fn statistics(&self) -> crate::Statistics {
        each!(self, pair => pair.statistics())
    }

    /// Whether the pair cuts bursts of TCP segments (`Transmitter::send_segmented`): DQO's do; GQI's do if their pages hold enough of them.
    pub fn segments(&self) -> bool {
        match self {
            Self::Gqi(pair) => pair.segments(),
            Self::Dqo(_) => true,
        }
    }

    /// Ask for an interrupt when frames arrive. Returns `false` if frames arrived already, so the caller must not wait.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        each!(self, pair => pair.enable_receive_interrupts())
    }

    pub fn disable_receive_interrupts(&mut self) {
        each!(self, pair => pair.disable_receive_interrupts())
    }

    /// Ask for an interrupt when transmitted frames finish. Returns `false` if some have already.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        each!(self, pair => pair.enable_transmit_interrupts())
    }

    pub fn disable_transmit_interrupts(&mut self) {
        each!(self, pair => pair.disable_transmit_interrupts())
    }
}

impl Transmitter<'_> {
    /// Whether the device completes checksums: it does, in either format.
    pub fn completes_checksums(&self) -> bool {
        true
    }

    /// Transmit a frame as `send` does, asking the device to complete the checksum of the TCP or UDP segment `start` bytes in, at `offset` bytes into it, where `write` left the sum of its pseudo-header; DQO's device finds them itself.
    pub fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        match self {
            Self::Gqi(transmitter) => transmitter.send_checksummed(start, offset, write),
            Self::Dqo(transmitter) => transmitter.post(write, true),
        }
    }

    /// Transmit a burst of TCP segments, for the device to cut, as `dqo::Transmitter::post_segmented` and `queue::Transmitter::send_segmented` do; over IPv6 if `ipv6`. Only for a pair that `segments`.
    pub fn send_segmented(
        &mut self,
        headers: usize,
        size: usize,
        start: usize,
        offset: usize,
        ipv6: bool,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        match self {
            Self::Gqi(transmitter) => {
                transmitter.send_segmented(headers, size, start, offset, ipv6, write)
            }
            Self::Dqo(transmitter) => {
                transmitter.post_segmented(headers, size, start, offset, write)
            }
        }
    }

    /// Transmit a frame whose payload the device reads where it is, as `dqo::Transmitter::post_gathered` does: DQO's queues do; GQI's, whose device reads only from their registered pages, answer `Unfit`, for the frame to be copied.
    pub fn send_gathered(
        &mut self,
        write: impl FnOnce(&mut [u8]) -> usize,
        payload: &[(u64, usize)],
        holds: impl IntoIterator<Item = crate::Hold>,
        segmentation: Option<(usize, usize, usize, usize)>,
    ) -> crate::Gathered {
        match self {
            Self::Gqi(_) => crate::Gathered::Unfit,
            Self::Dqo(transmitter) => {
                transmitter.post_gathered(write, payload, holds, segmentation)
            }
        }
    }

    /// Transmit the frame that `write` writes into the buffer it is given, of 2048 bytes, returning its length; `write` returning `None` sends nothing. Returns `false` if the queue has no room.
    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        match self {
            Self::Gqi(transmitter) => transmitter.send(write),
            Self::Dqo(transmitter) => transmitter.post(write, false),
        }
    }
}
