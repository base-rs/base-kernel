// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Network device drivers, and the queue pairs the network's shards use, whichever driver's they are.
//!
//! Each driver is a Cargo feature: `virtio-net`, which its transports, `virtio-modern` and `virtio-legacy`, bring. A queue pair and its transmitter are enums of the drivers the image has, dispatched statically, so that an image with one driver has nothing to choose between, and one with none, which has loopback alone, has none to choose from. A device whose driver the image was built without is named at boot, with the feature that would drive it.

// Without a driver, the operations have nothing to give their arguments to: no queue pair exists to call them.
#![cfg_attr(not(feature = "virtio-net"), allow(unused_variables, unused_mut))]

#[cfg(feature = "virtio-net")]
pub mod virtio;

use crate::drivers::pci::Function;
use crate::kprintln;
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

/// A network device base-kernel has a driver for.
struct Driver {
    /// What the device is called.
    name: &'static str,
    /// The feature that builds its driver, and whether this image has it.
    feature: &'static str,
    built: bool,
    /// Whether a PCI function is such a device.
    matches: fn(&Function) -> bool,
}

const DRIVERS: &[Driver] = &[Driver {
    name: "virtio-net",
    feature: "virtio-net",
    built: cfg!(feature = "virtio-net"),
    matches: is_virtio_net,
}];

/// The first network device the image has a driver for, set up with up to `pairs` queue pairs: its MAC address, and its queue pairs, one for each shard of the network. Every other network controller is named: one whose driver the image was built without, with the feature that builds it; one base-kernel has no driver for, such as ENA, as such, so that a cloud's serial log says why the network is missing.
pub fn probe(functions: &[Function], pairs: usize) -> Option<([u8; 6], Vec<QueuePair>)> {
    #[cfg(feature = "virtio-net")]
    if let Some(function) = functions.iter().find(|function| is_virtio_net(function)) {
        match virtio::VirtioNet::new(*function, pairs) {
            Ok(device) => {
                let mac = device.mac();
                let pairs = device.into_pairs().into_iter().map(QueuePair::Virtio);
                return Some((mac, pairs.collect()));
            }
            Err(message) => kprintln!("base-kernel: virtio-net: {message}"),
        }
    }
    for function in functions
        .iter()
        .filter(|function| function.read8(PCI_CLASS) == PCI_CLASS_NETWORK)
    {
        let at = (
            function.vendor,
            function.device_id,
            function.bus,
            function.device,
            function.function,
        );
        match DRIVERS.iter().find(|driver| (driver.matches)(function)) {
            // A device with a driver was taken, or said why not, above.
            Some(Driver { built: true, .. }) => {}
            Some(Driver { name, feature, .. }) => kprintln!(
                "base-kernel: network: a {name} device, {:04x}:{:04x} at {:02x}:{:02x}.{}, which this image was built without: its driver is the feature `{feature}`",
                at.0,
                at.1,
                at.2,
                at.3,
                at.4
            ),
            None => kprintln!(
                "base-kernel: network: no driver for the network controller {:04x}:{:04x} at {:02x}:{:02x}.{}",
                at.0,
                at.1,
                at.2,
                at.3,
                at.4
            ),
        }
    }
    None
}

/// One receive and transmit queue pair of a network device, for one shard of the network, whichever driver's it is.
pub enum QueuePair {
    #[cfg(feature = "virtio-net")]
    Virtio(virtio::QueuePair),
}

/// Posts frames to a queue pair's transmit queue; the device is notified at `QueuePair::flush`.
pub enum Transmitter<'a> {
    #[cfg(feature = "virtio-net")]
    Virtio(virtio::Transmitter<'a>),
    /// Only so that an image with no driver uses the lifetime; never made, since no queue pair exists to make it.
    #[doc(hidden)]
    #[cfg(not(feature = "virtio-net"))]
    Never(core::marker::PhantomData<&'a ()>),
}

/// `$body` for the driver's own value, `$value` being `QueuePair` or `Transmitter`.
macro_rules! each {
    ($value:expr, $driver:ident => $body:expr) => {
        match $value {
            #[cfg(feature = "virtio-net")]
            Self::Virtio($driver) => $body,
            #[allow(unreachable_patterns)]
            #[cfg(not(feature = "virtio-net"))]
            _ => unreachable!(),
        }
    };
}

impl QueuePair {
    /// Route the pair's interrupts to `vector` on the CPU with this APIC ID.
    pub fn route_interrupts(&self, apic_id: u32, vector: u8) -> Result<(), &'static str> {
        each!(self, pair => pair.route_interrupts(apic_id, vector))
    }

    /// Hand up to `limit` received frames to `handle`, with whether their TCP or UDP checksums need no verifying, and a transmitter for any answers; and return the receive buffers to the device. Returns how many frames were received.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, Transmitter<'_>),
    ) -> usize {
        each!(self, pair => pair.receive(limit, |frame, verified, transmitter| {
            handle(frame, verified, Transmitter::Virtio(transmitter))
        }))
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        each!(self, pair => Transmitter::Virtio(pair.transmitter()))
    }

    /// The most payload a TCP segment over IPv6 if `ipv6`, or else IPv4, may carry for the device to cut into segments (see `Transmitter::send_segmented`), if it cuts them.
    pub fn segmentation(&self, ipv6: bool) -> Option<usize> {
        each!(self, pair => pair.segments(ipv6).then_some(virtio::SEGMENTATION_BURST))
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
}
