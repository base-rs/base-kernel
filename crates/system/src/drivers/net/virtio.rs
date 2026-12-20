// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! virtio-net (virtio 1.x, section 5.1), with as many queue pairs as asked for and the device offers.
//!
//! The driver posts buffers and returns used ones; it has no protocol knowledge. With `VIRTIO_NET_F_MRG_RXBUF` and `VIRTIO_NET_F_GUEST_TSO4` or `VIRTIO_NET_F_GUEST_TSO6`, the device may deliver a TCP segment over IPv4 or IPv6 of up to about 64 KiB, which the host did not cut, across several receive buffers: the driver gathers them into one frame. With `VIRTIO_NET_F_HOST_TSO4` or `VIRTIO_NET_F_HOST_TSO6`, a transmitted TCP segment over that family may be up to about 64 KiB, which the device cuts into segments of the size its header gives: such frames are written into one of a few large buffers, which a transmit descriptor points at until the device returns it. Every frame is preceded by a 12-byte `virtio_net_hdr`, or, from a legacy device without `VIRTIO_NET_F_MRG_RXBUF`, a 10-byte one, without its count of buffers. A legacy device, as GCP's is, has the queue sizes it chooses. With `VIRTIO_NET_F_CSUM`, a transmitted frame's header can ask the device to complete its TCP or UDP checksum; with `VIRTIO_NET_F_GUEST_CSUM`, a received frame's header says whether the device verified its checksum, or that it has none yet, coming from the host, which then needs no verifying.
//!
//! With `VIRTIO_NET_F_MQ`, the device has up to `max_virtqueue_pairs` receive and transmit queue pairs, of which the driver enables some through the control queue; each pair is a `QueuePair`, for one shard of the network, raising its own MSI-X entry. Which pair the device delivers a frame to is its choice: a tap device sends a flow's frames to the queue that last transmitted on it, or else by a hash of the flow.

use crate::drivers::pci::Function;
use crate::drivers::virtio::pci::{FEATURE_VERSION_1, NO_VECTOR, Transport};
use crate::drivers::virtio::queue::Queue;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The device completes transmitted frames' checksums.
const FEATURE_CHECKSUM: u64 = 1 << 0;
/// The device cuts transmitted TCP segments over IPv4, or over IPv6, into segments of a given size (requires `FEATURE_CHECKSUM`).
const FEATURE_SEGMENTATION: u64 = 1 << 11;
const FEATURE_SEGMENTATION6: u64 = 1 << 12;
/// Received frames' headers say whether their checksums need verifying.
const FEATURE_GUEST_CHECKSUM: u64 = 1 << 1;
const FEATURE_MAC: u64 = 1 << 5;
/// The device may deliver TCP segments over IPv4, or over IPv6, that it did not cut into segments (requires `FEATURE_GUEST_CHECKSUM`; with `FEATURE_MERGEABLE`, across several buffers).
const FEATURE_GUEST_SEGMENTATION: u64 = 1 << 7;
const FEATURE_GUEST_SEGMENTATION6: u64 = 1 << 8;
/// The device may spread a received frame across several buffers, saying how many in the first buffer's header.
const FEATURE_MERGEABLE: u64 = 1 << 15;
const FEATURE_CONTROL_QUEUE: u64 = 1 << 17;
const FEATURE_MULTIQUEUE: u64 = 1 << 22;
/// A legacy device takes a frame's header and the frame in one descriptor, as the driver posts them; without it, it may expect the header alone in one (virtio 1.x, section 5.1.6.6). A modern device always does.
const FEATURE_ANY_LAYOUT: u64 = 1 << 27;
/// In the device configuration: the MAC address, then the status, then the most queue pairs.
const CONFIG_MAX_QUEUE_PAIRS: u16 = 8;
/// The control command that sets how many queue pairs the device uses (`VIRTIO_NET_CTRL_MQ`, `VIRTIO_NET_CTRL_MQ_VQ_PAIRS_SET`).
const CONTROL_MULTIQUEUE: u8 = 4;
const CONTROL_MULTIQUEUE_PAIRS_SET: u8 = 0;
const CONTROL_OK: u8 = 0;
/// The header's length: with `VERSION_1` or mergeable buffers; and from a legacy device without them.
const HEADER_LENGTH: usize = 12;
const LEGACY_HEADER_LENGTH: usize = 10;
/// In the header's flags: the checksum is to be completed from `csum_start`, at `csum_offset` (offsets 6 and 8).
const HEADER_NEEDS_CHECKSUM: u8 = 1;
/// In a received header's flags: the device verified the checksum.
const HEADER_DATA_VALID: u8 = 2;
/// In the header's `gso_type`: a TCP segment over IPv4, or IPv6, to cut at `gso_size` (offset 4) after `hdr_len` bytes of headers (offset 2).
const HEADER_SEGMENT_TCP4: u8 = 1;
const HEADER_SEGMENT_TCP6: u8 = 4;
/// The longest frame a receive gathers from several buffers: an IPv6 packet's 40-byte header and payload of up to 64 KiB, after the Ethernet header, longer than any IPv4 packet.
const GATHER_LIMIT: usize = 14 + 40 + 65_535;
/// The large transmit buffers for segmented frames, per queue pair, and their size: a frame of up to 64 KiB of headers and payload, after the header. The device returns each once it has taken the frame, not once the peer has it, so they bound bursts waiting to be sent, not data in flight (unless the host's vhost-net copies nothing, with its `experimental_zcopytx`, and returns them only once the host has sent the data); with all of them lent, connections wait for one as for a full queue.
const LARGE_BUFFERS: u16 = 16;
const LARGE_SIZE: usize = 66 * 1024;
/// The most payload a segmented frame carries, which `LARGE_SIZE` has room for after the virtio, Ethernet, IPv4 and longest TCP headers.
pub const SEGMENTATION_BURST: usize = 65_535 - 20 - 60;
/// Room for a 1514-byte frame and the header, without mergeable receive buffers.
const BUFFER_SIZE: u32 = 2048;
const QUEUE_SIZE: u16 = 256;

pub const VENDOR: u16 = 0x1AF4;
/// A modern device's ID; and that of a transitional device, which offers the legacy interface beside the modern one, or of a legacy device alone, as GCP's virtio-net is, which say what they are in their subsystem ID.
pub const DEVICE: u16 = 0x1041;
pub const TRANSITIONAL_DEVICE: u16 = 0x1000;
const SUBSYSTEM: u16 = 0x2E;
const SUBSYSTEM_NETWORK: u16 = 1;

/// Whether `function` is a virtio-net device: modern, or transitional or legacy, whose modern interface the driver uses if it has one, and its legacy one otherwise.
pub fn is_virtio_net(function: &Function) -> bool {
    function.vendor == VENDOR
        && (function.device_id == DEVICE
            || function.device_id == TRANSITIONAL_DEVICE
                && function.read16(SUBSYSTEM) == SUBSYSTEM_NETWORK)
}

/// The device: its MAC address and the queue pairs it was set up with.
pub struct VirtioNet {
    mac: [u8; 6],
    pairs: Vec<QueuePair>,
}

/// One receive and transmit queue pair, which raises its own MSI-X entry.
pub struct QueuePair {
    transport: Arc<Transport>,
    /// The MSI-X entry both queues raise: their interrupts wake the same owner.
    entry: u16,
    receive: Queue,
    transmit: Queue,
    /// Transmit buffers the device has returned, free for reuse.
    free: Vec<u16>,
    /// Transmit buffers posted since the last `flush`.
    pending: bool,
    /// Whether the device completes transmitted checksums, and says which received ones need no verifying.
    checksums: bool,
    verifies: bool,
    /// Large buffers for segmented frames, if the device segments; and for which families it does, IPv4 and IPv6.
    large: Option<Large>,
    segments: [bool; 2],
    /// Whether received frames may span several buffers; the frame being gathered from them, which may continue in the next `receive`; and the buffer to gather the next one in.
    mergeable: bool,
    gather: Option<Gather>,
    gathered: Vec<u8>,
    /// The `virtio_net_hdr`'s length.
    header: usize,
}

/// A received frame spread across several buffers, gathered so far.
struct Gather {
    frame: Vec<u8>,
    /// The buffers still to come.
    remaining: u16,
    /// Whether its checksums need no verifying, as its first buffer's header says.
    verified: bool,
    /// Whether it is within `GATHER_LIMIT` so far; one that is not is dropped, its buffers returned uncopied.
    fits: bool,
}

/// Large transmit buffers, and which transmit descriptor points at each one in use.
struct Large {
    buffers: Vec<u64>,
    free: Vec<u16>,
    /// By transmit descriptor: the large buffer it points at, if any.
    lent: Vec<Option<u16>>,
}

impl Large {
    fn new(descriptors: u16) -> Result<Self, &'static str> {
        let layout =
            core::alloc::Layout::from_size_align(LARGE_SIZE, 4096).expect("a valid layout");
        let buffers = (0..LARGE_BUFFERS)
            .map(|_| {
                let buffer = crate::memory::allocate(layout);
                (!buffer.is_null())
                    .then_some(buffer as u64)
                    .ok_or("out of memory for large transmit buffers")
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            buffers,
            free: (0..LARGE_BUFFERS).rev().collect(),
            lent: alloc::vec![None; usize::from(descriptors)],
        })
    }
}

/// Allocate queue `index` of at most `size` entries, or of a legacy device's own size, with buffers of `buffer_size` bytes, and enable it, raising MSI-X entry `entry`.
fn enable(
    transport: &Transport,
    index: u16,
    size: u16,
    buffer_size: u32,
    device_writes: bool,
    entry: u16,
) -> Result<Queue, &'static str> {
    let maximum = transport.queue_maximum(index);
    // A legacy device's size is its own, a power of two at most 32768 (virtio 1.x, section 2.7); a modern one's, chosen within its maximum, as a power of two, which the rings' indices wrap by.
    let size = if transport.is_legacy() {
        maximum
    } else {
        match size.min(maximum) {
            0 => 0,
            size => 1 << size.ilog2(),
        }
    };
    if size == 0 {
        return Err("the device lacks a queue");
    }
    if !size.is_power_of_two() || size > 0x8000 {
        return Err("the device has a queue of a size that is not a power of two up to 32768");
    }
    let mut queue =
        Queue::new(size, buffer_size, device_writes).ok_or("out of memory for a queue")?;
    queue.set_notify(
        transport
            .enable_queue(index, size, queue.addresses(), entry)
            .ok_or("the device could not assign a queue's interrupt, or reach its rings")?,
    );
    // Receive interrupts only when the waiting owner asks; senders reclaim transmit completions before they send.
    queue.set_interrupts(false);
    Ok(queue)
}

impl VirtioNet {
    /// Initialize the virtio-net device at `function`, with up to `pairs` queue pairs.
    pub fn new(function: Function, pairs: usize) -> Result<Self, &'static str> {
        let transport = Transport::new(function)?;
        let wanted = FEATURE_VERSION_1
            | FEATURE_ANY_LAYOUT
            | FEATURE_MAC
            | FEATURE_CHECKSUM
            | FEATURE_SEGMENTATION
            | FEATURE_SEGMENTATION6
            | FEATURE_GUEST_CHECKSUM
            | FEATURE_MERGEABLE
            | FEATURE_GUEST_SEGMENTATION
            | FEATURE_GUEST_SEGMENTATION6
            | if pairs > 1 {
                FEATURE_CONTROL_QUEUE | FEATURE_MULTIQUEUE
            } else {
                0
            };
        let features = transport
            .negotiate(
                wanted,
                &[
                    (FEATURE_SEGMENTATION, FEATURE_CHECKSUM),
                    (FEATURE_SEGMENTATION6, FEATURE_CHECKSUM),
                    // Without mergeable buffers, unsegmented frames would need receive buffers of 64 KiB each.
                    (
                        FEATURE_GUEST_SEGMENTATION,
                        FEATURE_GUEST_CHECKSUM | FEATURE_MERGEABLE,
                    ),
                    (
                        FEATURE_GUEST_SEGMENTATION6,
                        FEATURE_GUEST_CHECKSUM | FEATURE_MERGEABLE,
                    ),
                    (FEATURE_MULTIQUEUE, FEATURE_CONTROL_QUEUE),
                ],
            )
            .ok_or("feature negotiation failed")?;
        // A legacy device without `ANY_LAYOUT` takes each frame's header in a descriptor of its own: transmitted frames', and received ones' unless mergeable buffers put the header in a frame's first, as they do for every device.
        let split = transport.is_legacy() && features & FEATURE_ANY_LAYOUT == 0;
        if transport.is_legacy() {
            crate::kprintln!(
                "base-kernel: virtio-net: a legacy device{}",
                if split {
                    ", without ANY_LAYOUT: each frame's header goes in a descriptor of its own"
                } else {
                    ""
                }
            );
        }
        let mac = if features & FEATURE_MAC != 0 {
            // The MAC address is the device configuration's first field.
            core::array::from_fn(|index| transport.device_config8(index as u16))
        } else {
            // A locally administered address.
            [0x02, 0x00, 0x00, 0x00, 0x00, 0x01]
        };
        let multiqueue = features & FEATURE_MULTIQUEUE != 0;
        // The control queue follows every receive and transmit queue the device has.
        let (pairs, control) = if multiqueue {
            let most = transport.device_config16(CONFIG_MAX_QUEUE_PAIRS);
            // The specification allows 1 to 0x8000 pairs; the control queue's index must fit in 16 bits too.
            if !(1..0x8000).contains(&most) {
                return Err("the device reports an unusable number of queue pairs");
            }
            let pairs = pairs
                .min(usize::from(most))
                .min(usize::from(transport.msix_entries()))
                .max(1);
            (pairs as u16, Some(2 * most))
        } else {
            (1, None)
        };
        let header = if features & (FEATURE_VERSION_1 | FEATURE_MERGEABLE) != 0 {
            HEADER_LENGTH
        } else {
            LEGACY_HEADER_LENGTH
        };
        let mut queues = Vec::with_capacity(usize::from(pairs));
        for pair in 0..pairs {
            let mut receive = enable(&transport, 2 * pair, QUEUE_SIZE, BUFFER_SIZE, true, pair)?;
            let mut transmit = enable(
                &transport,
                2 * pair + 1,
                QUEUE_SIZE,
                BUFFER_SIZE,
                false,
                pair,
            )?;
            if split {
                // Two descriptors a buffer: a queue of one has room for none.
                if receive.size < 2 || transmit.size < 2 {
                    return Err(
                        "the device's queues are too small for a frame's header to have a descriptor of its own",
                    );
                }
                transmit.split_header(header as u32);
                if features & FEATURE_MERGEABLE == 0 {
                    receive.split_header(header as u32);
                }
            }
            queues.push((receive, transmit));
        }
        // Commands are written into three 16-byte buffers, their header, data and status, polled for and not interrupted for.
        let mut control = control
            .map(|index| enable(&transport, index, 4, 16, false, NO_VECTOR))
            .transpose()?;
        // A command takes three buffers: its header, data and status.
        if control
            .as_ref()
            .is_some_and(|control| control.buffered() < 3)
        {
            return Err("the device's control queue is too small for a command");
        }
        transport.driver_ok();
        if let Some(control) = &mut control
            && pairs > 1
        {
            let [low, high] = pairs.to_le_bytes();
            command(
                control,
                [CONTROL_MULTIQUEUE, CONTROL_MULTIQUEUE_PAIRS_SET],
                &[low, high],
            )?;
        }
        let transport = Arc::new(transport);
        let segments =
            [FEATURE_SEGMENTATION, FEATURE_SEGMENTATION6].map(|feature| features & feature != 0);
        let large = queues
            .iter()
            .map(|(_, transmit)| {
                segments
                    .contains(&true)
                    .then(|| Large::new(transmit.buffered()))
                    .transpose()
            })
            .collect::<Result<Vec<_>, _>>()?;
        let pairs = queues
            .into_iter()
            .zip(large)
            .zip(0..)
            .map(|(((mut receive, transmit), large), entry)| {
                for index in 0..receive.buffered() {
                    receive.post(index, 0);
                }
                receive.publish();
                let free = (0..transmit.buffered()).rev().collect();
                QueuePair {
                    transport: transport.clone(),
                    entry,
                    receive,
                    transmit,
                    free,
                    pending: false,
                    checksums: features & FEATURE_CHECKSUM != 0,
                    verifies: features & FEATURE_GUEST_CHECKSUM != 0,
                    large,
                    segments,
                    mergeable: features & FEATURE_MERGEABLE != 0,
                    gather: None,
                    gathered: if features & FEATURE_MERGEABLE != 0 {
                        Vec::with_capacity(GATHER_LIMIT)
                    } else {
                        Vec::new()
                    },
                    header,
                }
            })
            .collect();
        Ok(Self { mac, pairs })
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// The queue pairs, one for each shard of the network.
    pub fn into_pairs(self) -> Vec<QueuePair> {
        self.pairs
    }
}

/// How long to wait for the device to acknowledge a control command, in polls of the used ring.
const COMMAND_POLLS: u32 = 100_000_000;

/// Send a control command, its class and command, and its data, and wait for the device to acknowledge it.
fn command(control: &mut Queue, header: [u8; 2], data: &[u8]) -> Result<(), &'static str> {
    control.chain(&[(0, 2), (1, data.len() as u32)], 2);
    control.buffer(0)[..2].copy_from_slice(&header);
    control.buffer(1)[..data.len()].copy_from_slice(data);
    control.buffer(2)[0] = !CONTROL_OK;
    control.post(0, 2);
    control.publish();
    // The device answers control commands at once; it is set up during boot, before anything else would run.
    let mut polls = 0;
    while control.take_used().is_none() {
        polls += 1;
        if polls == COMMAND_POLLS {
            return Err("the device did not answer a control command");
        }
        core::hint::spin_loop();
    }
    if control.buffer(2)[0] == CONTROL_OK {
        Ok(())
    } else {
        Err("the device refused a control command")
    }
}

impl QueuePair {
    /// Route the pair's interrupt to `vector` on the CPU with this APIC ID.
    pub fn route_interrupts(&self, apic_id: u32, vector: u8) -> Result<(), &'static str> {
        self.transport.route(self.entry, apic_id, vector)
    }

    /// Hand up to `limit` received frames to `handle`, with whether their TCP or UDP checksums need no verifying, and a transmitter for any answers; and return the receive buffers to the device. Returns how many frames were received.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, &mut Transmitter<'_>),
    ) -> usize {
        let mut count = 0;
        let mut posted = false;
        while count < limit {
            let Some(used) = self.receive.take_used() else {
                break;
            };
            let length = (used.length as usize).min(BUFFER_SIZE as usize);
            let buffer = self.receive.buffer(used.index);
            let mut transmitter = Transmitter {
                queue: &mut self.transmit,
                free: &mut self.free,
                pending: &mut self.pending,
                checksums: self.checksums,
                large: self.large.as_mut(),
                header: self.header,
            };
            if let Some(gather) = &mut self.gather {
                // The next of a frame's buffers, which the device may publish separately from its first: gathered while the frame fits, and the frame handed up after its last.
                if gather.fits && gather.frame.len() + length <= GATHER_LIMIT {
                    gather.frame.extend_from_slice(&buffer[..length]);
                } else {
                    gather.fits = false;
                }
                gather.remaining -= 1;
                if gather.remaining == 0 {
                    if gather.fits {
                        handle(&gather.frame, gather.verified, &mut transmitter);
                    }
                    count += 1;
                }
            } else {
                // A received checksum is valid, or, from the host itself, left for a device to complete, which no device on the way will.
                let verified =
                    self.verifies && buffer[0] & (HEADER_NEEDS_CHECKSUM | HEADER_DATA_VALID) != 0;
                let frame = buffer.get(self.header..length).unwrap_or(&[]);
                let spread = if self.mergeable {
                    u16::from_le_bytes([buffer[10], buffer[11]])
                } else {
                    1
                };
                if spread <= 1 {
                    // The device-written buffer is not touched by the device again until it is posted below.
                    handle(frame, verified, &mut transmitter);
                    count += 1;
                } else {
                    let mut gathered = core::mem::take(&mut self.gathered);
                    gathered.clear();
                    gathered.extend_from_slice(frame);
                    self.gather = Some(Gather {
                        frame: gathered,
                        remaining: spread - 1,
                        verified,
                        fits: true,
                    });
                }
            }
            // A frame gathered whole leaves its buffer for the next.
            if let Some(gather) = self.gather.take_if(|gather| gather.remaining == 0) {
                self.gathered = gather.frame;
            }
            self.receive.post(used.index, 0);
            posted = true;
        }
        if posted {
            self.receive.publish();
        }
        count
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        Transmitter {
            queue: &mut self.transmit,
            free: &mut self.free,
            pending: &mut self.pending,
            checksums: self.checksums,
            large: self.large.as_mut(),
            header: self.header,
        }
    }

    /// Whether the device cuts large TCP segments over IPv6 if `ipv6`, or else IPv4 (see `Transmitter::send_segmented`).
    pub fn segments(&self, ipv6: bool) -> bool {
        self.segments[usize::from(ipv6)]
    }

    /// Notify the device of frames posted since the last flush.
    pub fn flush(&mut self) {
        if core::mem::take(&mut self.pending) {
            self.transmit.publish();
        }
    }

    /// Return transmitted buffers to the free list. Returns how many.
    pub fn reclaim(&mut self) -> usize {
        let mut count = 0;
        while let Some(used) = self.transmit.take_used() {
            if let Some(large) = &mut self.large
                && let Some(buffer) = large.lent[usize::from(used.index)].take()
            {
                large.free.push(buffer);
                self.transmit.restore(used.index);
            }
            self.free.push(used.index);
            count += 1;
        }
        count
    }

    /// Ask for an interrupt when frames arrive. Returns `false`, leaving interrupts off, if frames arrived already, so the caller must not wait.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        self.receive.set_interrupts(true);
        if self.receive.has_used() {
            self.receive.set_interrupts(false);
            return false;
        }
        true
    }

    pub fn disable_receive_interrupts(&mut self) {
        self.receive.set_interrupts(false);
    }

    /// Ask for an interrupt when transmitted frames complete, for senders waiting for room. Returns `false`, leaving interrupts off, if some have completed already, so the caller may reclaim them at once.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        self.transmit.set_interrupts(true);
        if self.transmit.has_used() {
            self.transmit.set_interrupts(false);
            return false;
        }
        true
    }

    pub fn disable_transmit_interrupts(&mut self) {
        self.transmit.set_interrupts(false);
    }
}

/// Posts frames to a transmit queue; the device is notified at `QueuePair::flush`.
pub struct Transmitter<'a> {
    queue: &'a mut Queue,
    free: &'a mut Vec<u16>,
    pending: &'a mut bool,
    checksums: bool,
    large: Option<&'a mut Large>,
    header: usize,
}

impl Transmitter<'_> {
    /// Whether the device completes checksums (see `send_checksummed`).
    pub fn completes_checksums(&self) -> bool {
        self.checksums
    }

    /// Transmit a frame as `send` does, asking the device to complete the checksum of the segment `start` bytes in, at `offset` bytes into it, where `write` left the sum of its pseudo-header. Only for a device that `completes_checksums`.
    pub fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        debug_assert!(self.checksums);
        self.post(write, |header| {
            header[0] = HEADER_NEEDS_CHECKSUM;
            header[6..8].copy_from_slice(&(start as u16).to_le_bytes());
            header[8..10].copy_from_slice(&(offset as u16).to_le_bytes());
        })
    }

    /// Transmit a TCP segment of up to `SEGMENTATION_BURST` bytes of payload, which the device cuts as `segmentation` says, completing each piece's checksum, into one of the large buffers. Returns `false` if no transmit descriptor or large buffer is free. Only for a device that `QueuePair::segments`.
    pub fn send_segmented(
        &mut self,
        segmentation: base_kernel_net::Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        let large = self.large.as_mut().expect("the device segments");
        let (Some(&index), Some(&buffer)) = (self.free.last(), large.free.last()) else {
            return false;
        };
        let address = large.buffers[usize::from(buffer)];
        // SAFETY: A large buffer not in use, which the device does not touch until it is posted.
        let bytes = unsafe { core::slice::from_raw_parts_mut(address as *mut u8, LARGE_SIZE) };
        let header = &mut bytes[..self.header];
        header.fill(0);
        header[0] = HEADER_NEEDS_CHECKSUM;
        header[1] = if segmentation.ipv6 {
            HEADER_SEGMENT_TCP6
        } else {
            HEADER_SEGMENT_TCP4
        };
        header[2..4].copy_from_slice(&(segmentation.headers as u16).to_le_bytes());
        header[4..6].copy_from_slice(&(segmentation.size as u16).to_le_bytes());
        header[6..8].copy_from_slice(&(segmentation.start as u16).to_le_bytes());
        header[8..10].copy_from_slice(&(segmentation.offset as u16).to_le_bytes());
        if let Some(length) = write(&mut bytes[self.header..]) {
            self.free.pop();
            large.free.pop();
            large.lent[usize::from(index)] = Some(buffer);
            self.queue
                .post_at(index, address, (self.header + length) as u32);
            *self.pending = true;
        }
        true
    }

    /// Transmit the frame that `write` writes into the buffer it is given (up to 1514 bytes), returning its length; `write` returning `None` sends nothing. Returns `false` if no transmit buffer is free.
    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.post(write, |_| {})
    }

    /// Post the frame `write` writes, after a header that `header` fills in from zeros.
    fn post(
        &mut self,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
        header: impl FnOnce(&mut [u8]),
    ) -> bool {
        let Some(index) = self.free.pop() else {
            return false;
        };
        let buffer = self.queue.buffer(index);
        buffer[..self.header].fill(0);
        header(&mut buffer[..self.header]);
        match write(&mut buffer[self.header..]) {
            Some(length) => {
                self.queue.post(index, (self.header + length) as u32);
                *self.pending = true;
            }
            None => self.free.push(index),
        }
        true
    }
}
