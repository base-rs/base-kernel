// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Sending IP packets over the interface, for either family: choosing the next hop, finding its link address, or holding the packet until the neighbor answers, and writing the Ethernet and IP headers around the segment the caller writes.

use super::{FrameSink, Held, Segmentation};
use crate::ethernet::{self, MacAddress};
use crate::ipv4;
#[cfg(feature = "ipv4")]
use crate::ipv4::Address;
use crate::neighbors::{Neighbors, Resolution};
use crate::tcp::send_queue::Fragment;
use crate::{Interface, ipv6, slaac};
use alloc::vec;
use core::net::{IpAddr, Ipv6Addr};

/// What became of a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Handed to the device.
    Sent,
    /// Held until its next hop's link address is known: sent then, or dropped if the neighbor never answers.
    Held,
    /// Not sent: the device's transmit queue had no room.
    Full,
    /// Not sent: no route reaches the destination.
    Unreachable,
}

/// The length of the IP header of a packet from `address`'s family.
pub(super) fn header_length(address: IpAddr) -> usize {
    match address {
        IpAddr::V4(_) => ipv4::MINIMUM_HEADER_LENGTH,
        IpAddr::V6(_) => ipv6::HEADER_LENGTH,
    }
}

/// A transport segment to send: its protocol, length, where its checksum goes, and how the device is to cut it if it is a TCP burst of segments of the given size.
pub(super) struct Segment {
    pub protocol: u8,
    pub length: usize,
    pub checksum_offset: usize,
    pub burst: Option<usize>,
    /// The TCP header's length, which every segment cut from a burst repeats.
    pub header: usize,
}

/// The interface, its neighbors and its device, borrowed from a stack to send through.
pub(super) struct Link<'a, S: FrameSink> {
    pub interface: &'a Interface,
    pub ipv6: &'a slaac::Configuration,
    #[cfg(feature = "ipv4")]
    pub neighbors: &'a mut Neighbors<Held>,
    pub neighbors6: &'a mut Neighbors<Held, Ipv6Addr>,
    pub dropped: &'a mut u64,
    pub sink: &'a mut S,
    pub now: u64,
}

/// The next hop towards a destination, of either family, and its link address if known without asking: a broadcast's or multicast group's.
enum Hop {
    #[cfg(feature = "ipv4")]
    V4(Address, Option<MacAddress>),
    V6(Ipv6Addr, Option<MacAddress>),
}

impl<S: FrameSink> Link<'_, S> {
    /// The next hop to `destination`: on the interface's network, or through a router; with `dont_route`, only on the link.
    fn hop(&self, destination: IpAddr, dont_route: bool) -> Option<Hop> {
        match destination {
            // Without IPv4, the stack routes none of its addresses.
            #[cfg(not(feature = "ipv4"))]
            IpAddr::V4(_) => None,
            #[cfg(feature = "ipv4")]
            IpAddr::V4(destination) => {
                let destination = Address(destination.octets());
                let interface = self.interface;
                if interface.is_broadcast(destination) {
                    Some(Hop::V4(destination, Some(MacAddress::BROADCAST)))
                } else if interface.address.contains(destination) {
                    Some(Hop::V4(destination, None))
                } else if dont_route {
                    None
                } else {
                    interface.gateway.map(|gateway| Hop::V4(gateway, None))
                }
            }
            IpAddr::V6(destination) if destination.is_multicast() => {
                Some(Hop::V6(destination, Some(ipv6::multicast_mac(destination))))
            }
            IpAddr::V6(destination) => {
                let hop = if dont_route {
                    self.ipv6.is_on_link(destination).then_some(destination)
                } else {
                    self.ipv6.next_hop(destination)
                };
                hop.map(|hop| Hop::V6(hop, None))
            }
        }
    }

    /// Send a packet carrying `segment` from `source` to `destination`, both of one family, which `write` writes into the buffer it is given, whole if `partial` is `false`, or else with its checksum's pseudo-header sum for the device to complete.
    pub fn send(
        &mut self,
        source: IpAddr,
        destination: IpAddr,
        segment: &Segment,
        dont_route: bool,
        write: impl Fn(&mut [u8], bool),
        payload: &[Fragment<'_>],
    ) -> Outcome {
        let Some(hop) = self.hop(destination, dont_route) else {
            return Outcome::Unreachable;
        };
        let header = header_length(destination);
        let length = header + segment.length;
        let start = ethernet::HEADER_LENGTH + header;
        let hop_limit = self.ipv6.hop_limit;
        let write_ip = |packet: &mut [u8]| match (source, destination) {
            (IpAddr::V4(source), IpAddr::V4(destination)) => ipv4::Header::write(
                packet,
                segment.protocol,
                ipv4::Address(source.octets()),
                ipv4::Address(destination.octets()),
                segment.length,
            ),
            (IpAddr::V6(source), IpAddr::V6(destination)) => ipv6::Header {
                payload_length: segment.length,
                next: segment.protocol,
                hop_limit,
                source,
                destination,
            }
            .write(packet),
            _ => unreachable!("a packet from {source} to {destination} mixes families"),
        };
        let write_packet = |packet: &mut [u8], partial: bool| {
            write_ip(packet);
            write(&mut packet[header..length], partial);
            // The payload, after the segment's header, which `write` alone wrote.
            let mut at = header + segment.header;
            for fragment in payload {
                packet[at..at + fragment.len()].copy_from_slice(fragment);
                at += fragment.len();
            }
        };
        let segmentation = segment.burst.map(|size| Segmentation {
            start,
            offset: segment.checksum_offset,
            headers: start + segment.header,
            size,
            ipv6: destination.is_ipv6(),
        });
        let (kind, known) = match hop {
            #[cfg(feature = "ipv4")]
            Hop::V4(_, mac) => (ethernet::TYPE_IPV4, mac),
            Hop::V6(_, mac) => (ethernet::TYPE_IPV6, mac),
        };
        let mac = known.or_else(|| match hop {
            #[cfg(feature = "ipv4")]
            Hop::V4(next, _) => self.neighbors.lookup(next),
            Hop::V6(next, _) => self.neighbors6.lookup(next),
        });
        if let Some(mac) = mac {
            let interface = self.interface;
            let ethernet = ethernet::Header {
                destination: mac,
                source: interface.mac,
                kind,
            };
            // A payload of fragments, for the device to transmit from where they are, after the headers alone.
            if !payload.is_empty() {
                let headers = ethernet::HEADER_LENGTH + header + segment.header;
                let write = |frame: &mut [u8]| {
                    ethernet.write(frame);
                    let packet = &mut frame[ethernet::HEADER_LENGTH..];
                    write_ip(packet);
                    write(&mut packet[header..header + segment.header], true);
                };
                let sent = self.sink.send_gathered(
                    start,
                    segment.checksum_offset,
                    segmentation,
                    headers,
                    write,
                    payload,
                );
                return if sent { Outcome::Sent } else { Outcome::Full };
            }
            // A segment alone, which no burst is, as a burst carries a payload.
            debug_assert!(segmentation.is_none(), "a burst without its payload");
            let frame = |frame: &mut [u8]| {
                ethernet.write(frame);
                write_packet(&mut frame[ethernet::HEADER_LENGTH..], true);
                Some(ethernet::HEADER_LENGTH + length)
            };
            let sent = self
                .sink
                .send_checksummed(start, segment.checksum_offset, frame);
            return if sent { Outcome::Sent } else { Outcome::Full };
        }
        // Held whole, to send as it is when the neighbor answers: a burst with its checksum partial, for the device to cut and complete; any other with its checksum. Up to `PENDING_LIMIT` packets per neighbor: held packets have no byte budget yet.
        let mut packet = vec![0; length];
        write_packet(&mut packet, segmentation.is_some());
        let held = Held {
            packet,
            segmentation,
        };
        let resolution = match hop {
            #[cfg(feature = "ipv4")]
            Hop::V4(next, _) => self.neighbors.resolve(next, held, self.now),
            Hop::V6(next, _) => self.neighbors6.resolve(next, held, self.now),
        };
        let Resolution::Pending { request, dropped } = resolution else {
            unreachable!("the neighbor's lookup above found no link address")
        };
        *self.dropped += dropped as u64;
        if request {
            match hop {
                #[cfg(feature = "ipv4")]
                Hop::V4(next, _) => super::Stack::request(self.interface, next, self.sink),
                Hop::V6(next, _) => {
                    let source = match source {
                        IpAddr::V6(source) => source,
                        IpAddr::V4(_) => unreachable!("an IPv6 hop for an IPv4 source"),
                    };
                    super::ipv6::solicit(self.interface, source, next, self.sink);
                }
            }
        }
        Outcome::Held
    }
}
