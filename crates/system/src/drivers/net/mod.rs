// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Network device drivers, and the queue pairs the network's shards use, whichever driver's they are.
//!
//! Each driver is a Cargo feature: `virtio-net`, which its transports, `virtio-modern` and `virtio-legacy`, bring; and `gvnic`, Google Compute Engine's NIC; each brings `network-driver` too, which says the image has one. A queue pair and its transmitter are enums of the drivers the image has, dispatched statically, so that an image with one driver has nothing to choose between, and one with none, which has loopback alone, has none to choose from. A device whose driver the image was built without is named at boot, with the feature that would drive it.

#[cfg(feature = "gvnic")]
pub mod gvnic;
#[cfg(feature = "virtio-net")]
pub mod virtio;

use crate::drivers::pci::Function;
use crate::kprintln;
use alloc::string::String;
use alloc::vec::Vec;

/// In PCI's configuration space: the class, and that of network controllers.
const PCI_CLASS: u16 = 0x0B;
const PCI_CLASS_NETWORK: u8 = 0x02;

/// virtio's vendor ID; a modern virtio-net device's ID; and that of a transitional device, which offers the legacy interface beside the modern one, or of a legacy device alone, as GCP's virtio-net is, which say what they are in their subsystem ID.
const VIRTIO_VENDOR: u16 = 0x1AF4;
const VIRTIO_NET: u16 = 0x1041;
const VIRTIO_TRANSITIONAL: u16 = 0x1000;
const VIRTIO_SUBSYSTEM: u16 = 0x2E;
const VIRTIO_SUBSYSTEM_NETWORK: u16 = 1;

/// Whether `function` is a virtio-net device: modern, or transitional or legacy, whose modern interface the driver uses if it has one, and its legacy one otherwise.
pub fn is_virtio_net(function: &Function) -> bool {
    function.vendor == VIRTIO_VENDOR
        && (function.device_id == VIRTIO_NET
            || function.device_id == VIRTIO_TRANSITIONAL
                && function.read16(VIRTIO_SUBSYSTEM) == VIRTIO_SUBSYSTEM_NETWORK)
}

/// A device's MAC address and its queue pairs, one for each shard of the network.
type Started = ([u8; 6], Vec<QueuePair>);

/// Set up the device at a function with up to so many queue pairs, or say why not.
type Start = fn(Function, usize) -> Result<Started, String>;

/// A network device base-kernel has a driver for.
struct Driver {
    /// What the device is called.
    name: &'static str,
    /// The feature that builds its driver; and the driver, if this image has it.
    feature: &'static str,
    start: Option<Start>,
    /// Whether a PCI function is such a device.
    matches: fn(&Function) -> bool,
}

#[cfg(feature = "virtio-net")]
fn start_virtio(function: Function, pairs: usize) -> Result<Started, String> {
    let device = virtio::VirtioNet::new(function, pairs)?;
    let mac = device.mac();
    Ok((
        mac,
        device
            .into_pairs()
            .into_iter()
            .map(QueuePair::Virtio)
            .collect(),
    ))
}

#[cfg(feature = "virtio-net")]
const VIRTIO: Option<Start> = Some(start_virtio);
#[cfg(not(feature = "virtio-net"))]
const VIRTIO: Option<Start> = None;

/// gVNIC's identity, which its driver's crate has whether the image has the driver or not.
const GVNIC_VENDOR: u16 = 0x1AE0;
const GVNIC_DEVICE: u16 = 0x0042;

/// Whether `function` is a gVNIC device, Google Compute Engine's virtual NIC.
pub fn is_gvnic(function: &Function) -> bool {
    function.vendor == GVNIC_VENDOR && function.device_id == GVNIC_DEVICE
}

#[cfg(feature = "gvnic")]
fn start_gvnic(function: Function, pairs: usize) -> Result<Started, String> {
    let device = gvnic::start(function, pairs)?;
    Ok((
        device.mac,
        device.pairs.into_iter().map(QueuePair::Gvnic).collect(),
    ))
}

#[cfg(feature = "gvnic")]
const GVNIC: Option<Start> = Some(start_gvnic);
#[cfg(not(feature = "gvnic"))]
const GVNIC: Option<Start> = None;

const DRIVERS: &[Driver] = &[
    Driver {
        name: "virtio-net",
        feature: "virtio-net",
        start: VIRTIO,
        matches: is_virtio_net,
    },
    Driver {
        name: "gVNIC",
        feature: "gvnic",
        start: GVNIC,
        matches: is_gvnic,
    },
];

/// Whether the network device can be reset and set up again (`restart`): gVNIC's can.
pub fn resettable() -> bool {
    #[cfg(feature = "gvnic")]
    return gvnic::resettable();
    #[cfg(not(feature = "gvnic"))]
    false
}

/// Space the network device's interrupts, of its receive and transmit queues, at least `receive` and `transmit` microseconds apart, for the device `probe` sets up after, where its driver can: gVNIC's.
pub fn set_interrupt_intervals(receive: u32, transmit: u32) {
    #[cfg(feature = "gvnic")]
    gvnic::set_interrupt_intervals(receive, transmit);
    #[cfg(not(feature = "gvnic"))]
    let _ = (receive, transmit);
}

/// Give the network device the key that maps connections to shards, so that it delivers each connection's packets to the right queue pair. Only gVNIC's driver supports this. With other devices, shards hand packets to each other.
pub fn set_flow_key(key: &base_kernel_net::tcp::FlowKey) {
    #[cfg(feature = "gvnic")]
    gvnic::set_flow_key(key);
    #[cfg(not(feature = "gvnic"))]
    let _ = key;
}

/// Whether the network device asks to be reset: gVNIC's may, through its management interrupt.
pub fn reset_requested() -> bool {
    #[cfg(feature = "gvnic")]
    return gvnic::reset_requested();
    #[cfg(not(feature = "gvnic"))]
    false
}

/// Reset the network device and set it up again, as `gvnic::restart` does: its new queue pairs, for the shards in turn. The old pairs are not to be used after. Only a gVNIC device is reset so.
pub fn restart(old: Vec<QueuePair>) -> Result<Vec<QueuePair>, alloc::string::String> {
    #[cfg(feature = "gvnic")]
    return gvnic::restart(old).map(|pairs| pairs.into_iter().map(QueuePair::Gvnic).collect());
    #[cfg(not(feature = "gvnic"))]
    {
        drop(old);
        Err(alloc::string::String::from(
            "no device the kernel can reset",
        ))
    }
}

/// The first network device, in PCI's order, that a driver the image has sets up, with up to `pairs` queue pairs: its MAC address and its queue pairs. Each before it is named: one its driver could not set up, saying why; one whose driver the image was built without, with the feature that builds it; and any other network controller, such as ENA, as one no driver takes, so that a cloud's serial log says why the network is missing.
pub fn probe(functions: &[Function], pairs: usize) -> Option<Started> {
    for function in functions {
        let at = (
            function.vendor,
            function.device_id,
            function.bus,
            function.device,
            function.function,
        );
        match DRIVERS.iter().find(|driver| (driver.matches)(function)) {
            Some(Driver {
                name,
                start: Some(start),
                ..
            }) => match start(*function, pairs) {
                Ok(started) => return Some(started),
                Err(message) => kprintln!("base-kernel: {name}: {message}"),
            },
            Some(Driver { name, feature, .. }) => kprintln!(
                "base-kernel: network: a {name} device, {:04x}:{:04x} at {:02x}:{:02x}.{}, which this image was built without: its driver is the feature `{feature}`",
                at.0,
                at.1,
                at.2,
                at.3,
                at.4
            ),
            None if function.read8(PCI_CLASS) == PCI_CLASS_NETWORK => kprintln!(
                "base-kernel: network: no driver for the network controller {:04x}:{:04x} at {:02x}:{:02x}.{}",
                at.0,
                at.1,
                at.2,
                at.3,
                at.4
            ),
            None => {}
        }
    }
    None
}

/// One receive and transmit queue pair of a network device, for one shard of the network, whichever driver's it is.
#[allow(
    clippy::large_enum_variant,
    reason = "one pair a shard, whose sizes differ by a few hundred bytes, which boxing would trade for a pointer to follow each frame"
)]
pub enum QueuePair {
    #[cfg(feature = "virtio-net")]
    Virtio(virtio::QueuePair),
    #[cfg(feature = "gvnic")]
    Gvnic(gvnic::QueuePair),
}

/// Posts frames to a queue pair's transmit queue; the device is notified at `QueuePair::flush`.
pub enum Transmitter<'a> {
    #[cfg(feature = "virtio-net")]
    Virtio(virtio::Transmitter<'a>),
    #[cfg(feature = "gvnic")]
    Gvnic(gvnic::Transmitter<'a>),
    /// Only so that an image with no driver uses the lifetime; never made, since no queue pair exists to make it, nor anything outside this module.
    #[doc(hidden)]
    #[cfg(not(feature = "network-driver"))]
    Never(NoDriver<'a>),
}

/// What an image with no driver's `Transmitter` holds, which only this module could make.
#[doc(hidden)]
#[cfg(not(feature = "network-driver"))]
pub struct NoDriver<'a>(core::marker::PhantomData<&'a ()>);

/// `$body` for the driver's own value, `$value` being `QueuePair` or `Transmitter`; with `$wrap`, the same driver's `Transmitter` variant, to make one of its own.
macro_rules! each {
    ($value:expr, $driver:ident => $body:expr) => {
        each!($value, $driver, _wrap => $body)
    };
    ($value:expr, $driver:ident, $wrap:ident => $body:expr) => {
        match $value {
            #[cfg(feature = "virtio-net")]
            Self::Virtio($driver) => {
                // A function, which any transmitter's lifetime fits.
                fn $wrap(transmitter: virtio::Transmitter<'_>) -> Transmitter<'_> {
                    Transmitter::Virtio(transmitter)
                }
                $body
            }
            #[cfg(feature = "gvnic")]
            Self::Gvnic($driver) => {
                fn $wrap(transmitter: gvnic::Transmitter<'_>) -> Transmitter<'_> {
                    Transmitter::Gvnic(transmitter)
                }
                $body
            }
            #[cfg(not(feature = "network-driver"))]
            _ => unreachable!(),
        }
    };
}

/// What a queue pair has done since it started, as its driver counts it: frames written and sent, and of them bursts of TCP segments for the device to cut; attempts refused for want of room, which a sender retrying counts again; frames the device completed, whose buffers came back, so that sent less completed is what is in flight or missed; and frames received, and completions or descriptors dropped, of which a frame spanning several counts each.
#[derive(Clone, Copy, Debug, Default)]
pub struct Statistics {
    pub sent: u64,
    pub bursts: u64,
    pub refused: u64,
    pub completed: u64,
    pub received: u64,
    pub dropped: u64,
}

// Without a driver, the operations have nothing to give their arguments to: no queue pair exists to call them.
#[cfg_attr(not(feature = "network-driver"), allow(unused_variables, unused_mut))]
impl QueuePair {
    /// What the pair has done, if its driver counts it.
    pub fn statistics(&self) -> Option<Statistics> {
        each!(self, pair => pair.statistics())
    }

    /// Route the pair's interrupts to `vector` on the CPU with this APIC ID.
    pub fn route_interrupts(&self, hardware_id: u32, vector: u32) -> Result<(), &'static str> {
        each!(self, pair => pair.route_interrupts(hardware_id, vector))
    }

    /// Hand up to `limit` received frames to `handle`, with whether their TCP or UDP checksums need no verifying, and a transmitter for any answers; and return the receive buffers to the device. Returns how many frames were received.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, Transmitter<'_>),
    ) -> usize {
        each!(self, pair, wrap => pair.receive(limit, |frame, verified, transmitter| {
            handle(frame, verified, wrap(transmitter))
        }))
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        each!(self, pair, wrap => wrap(pair.transmitter()))
    }

    /// The most payload a TCP segment over IPv6 if `ipv6`, or else IPv4, may carry for the device to cut into segments (see `Transmitter::send_segmented`), if it cuts them.
    pub fn segmentation(&self, ipv6: bool) -> Option<usize> {
        each!(self, pair => pair.segmentation(ipv6))
    }

    /// The segment sizes, at least and at most, the device cuts bursts into, if it limits them.
    pub fn segmentation_sizes(&self) -> Option<(usize, usize)> {
        each!(self, pair => pair.segmentation_sizes())
    }

    /// Notify the device of frames posted since the last flush.
    pub fn flush(&mut self) {
        each!(self, pair => pair.flush())
    }

    /// Return transmitted buffers to the free list. Returns how many.
    pub fn reclaim(&mut self) -> usize {
        each!(self, pair => pair.reclaim())
    }

    /// Ask for an interrupt when frames arrive. Returns `false`, leaving interrupts off, if frames arrived already, so the caller must not wait.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        each!(self, pair => pair.enable_receive_interrupts())
    }

    pub fn disable_receive_interrupts(&mut self) {
        each!(self, pair => pair.disable_receive_interrupts())
    }

    /// Ask for an interrupt when transmitted frames complete, for senders waiting for room. Returns `false`, leaving interrupts off, if some have completed already, so the caller may reclaim them at once.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        each!(self, pair => pair.enable_transmit_interrupts())
    }

    pub fn disable_transmit_interrupts(&mut self) {
        each!(self, pair => pair.disable_transmit_interrupts())
    }
}

#[cfg_attr(not(feature = "network-driver"), allow(unused_variables, unused_mut))]
impl Transmitter<'_> {
    /// Whether the device completes checksums (see `send_checksummed`).
    pub fn completes_checksums(&self) -> bool {
        each!(self, transmitter => transmitter.completes_checksums())
    }

    /// Transmit a frame as `send` does, asking the device to complete the checksum of the segment `start` bytes in, at `offset` bytes into it, where `write` left the sum of its pseudo-header. Only for a device that `completes_checksums`.
    pub fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        each!(self, transmitter => transmitter.send_checksummed(start, offset, write))
    }

    /// Transmit a TCP segment of up to `QueuePair::segmentation`'s bytes of payload, which the device cuts as `segmentation` says, completing each piece's checksum. Returns `false` if the device has no room for it. Only for a device that segments the segment's family.
    pub fn send_segmented(
        &mut self,
        segmentation: base_kernel_net::Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        each!(self, transmitter => transmitter.send_segmented(segmentation, write))
    }

    /// Transmit the frame that `write` writes into the buffer it is given (up to 1514 bytes), returning its length; `write` returning `None` sends nothing. Returns `false` if no transmit buffer is free.
    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        each!(self, transmitter => transmitter.send(write))
    }

    /// Transmit a TCP frame whose payload's fragments the device reads where they are, as `FrameSink::send_gathered` asks: `None` if this device does not, or not this frame, for the caller to copy it. Only for a device that `completes_checksums`. Only gVNIC's do; without it, every frame is copied.
    #[cfg_attr(not(feature = "gvnic"), allow(unused_variables))]
    pub fn send_gathered(
        &mut self,
        segmentation: Option<base_kernel_net::Segmentation>,
        headers: usize,
        write: impl Fn(&mut [u8]),
        payload: &[base_kernel_net::tcp::send_queue::Fragment<'_>],
    ) -> Option<bool> {
        match self {
            #[cfg(feature = "gvnic")]
            Self::Gvnic(transmitter) => {
                transmitter.send_gathered(segmentation, headers, write, payload)
            }
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}
