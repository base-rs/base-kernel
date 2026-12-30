// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! IPv4 on the interface: ARP, with the neighbor table it fills; DHCP; and IPv4's packets, answering pings and handing TCP and UDP on. Built with the `ipv4` feature.

use super::{FrameSink, Held, Stack, parse_udp, release};
use crate::ethernet::{self, MacAddress};
use crate::ipv4::{self, Address, Cidr};
use crate::{Interface, arp, dhcp, icmp};
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::task::Waker;

pub(super) fn address(ip: Ipv4Addr) -> Address {
    Address(ip.octets())
}

pub(super) fn ip(address: Address) -> Ipv4Addr {
    Ipv4Addr::from(address.0)
}

/// The addresses, transport protocol and segment of the IPv4 packet `packet`, for steering; `None` if it is not one.
pub(super) fn transport(packet: &[u8]) -> Option<(IpAddr, IpAddr, u8, &[u8])> {
    let header = ipv4::Header::parse(packet)?;
    Some((
        ip(header.source).into(),
        ip(header.destination).into(),
        header.protocol,
        &packet[header.header_length..header.total_length],
    ))
}

impl Stack {
    /// Configure the interface by DHCP from `now`: it has no address until a server grants one, and its address and router follow the lease from then on. `seed`, a random number, makes the client's transactions unpredictable. Other stacks for the same interface, as shards, take the changes through `take_lease_change` and `configure`.
    pub fn start_dhcp(&mut self, seed: u64, now: u64) {
        let interface = self
            .interface
            .as_mut()
            .expect("DHCP configures an interface");
        interface.address = Cidr::UNSPECIFIED;
        interface.gateway = None;
        self.dhcp = Some(dhcp::Client::new(interface.mac, seed, now));
    }

    /// The change DHCP last made to the interface, since the last call: a lease to use, or `None` when it lost one.
    pub fn take_lease_change(&mut self) -> Option<Option<dhcp::Lease>> {
        self.lease_change.take()
    }

    /// Use a lease's address and router for the interface, or, without one, no address.
    pub fn configure(&mut self, lease: Option<&dhcp::Lease>) {
        let interface = self
            .interface
            .as_mut()
            .expect("leases configure an interface");
        (interface.address, interface.gateway, interface.mtu) = match lease {
            Some(lease) => (
                lease.address,
                lease.router,
                lease.mtu.map_or(crate::MTU, usize::from),
            ),
            None => (Cidr::UNSPECIFIED, None, crate::MTU),
        };
    }

    /// The largest IPv4 packet the interface sends.
    pub(super) fn ipv4_mtu(&self) -> usize {
        self.interface.map_or(crate::MTU, |interface| interface.mtu)
    }

    fn take_dhcp_event(&mut self, event: Option<dhcp::Event>) {
        let lease = match event {
            Some(dhcp::Event::Configured(lease)) => Some(lease),
            Some(dhcp::Event::Lost) => None,
            None => return,
        };
        self.configure(lease.as_ref());
        self.lease_change = Some(lease);
    }

    /// Send what the DHCP client has to send at `now`.
    fn transmit_dhcp(&mut self, now: u64, sink: &mut impl FrameSink) {
        let Some(client) = &mut self.dhcp else {
            return;
        };
        let Some(transmission) = client.transmission(now) else {
            return;
        };
        let source = SocketAddr::new(ip(transmission.source).into(), dhcp::CLIENT_PORT);
        let destination = SocketAddr::new(ip(transmission.destination).into(), dhcp::SERVER_PORT);
        // A message lost for want of a buffer or a route is sent again on the client's schedule.
        let _ = self.send_datagram(
            source,
            destination,
            &[&transmission.payload],
            false,
            now,
            sink,
        );
    }

    /// Broadcast an ARP request for `target`.
    pub(super) fn request(interface: &Interface, target: Address, sink: &mut impl FrameSink) {
        sink.send(|frame| {
            ethernet::Header {
                destination: MacAddress::BROADCAST,
                source: interface.mac,
                kind: ethernet::TYPE_ARP,
            }
            .write(frame);
            arp::Packet::request(interface.mac, interface.address.address, target)
                .write(&mut frame[ethernet::HEADER_LENGTH..]);
            Some(ethernet::HEADER_LENGTH + arp::LENGTH)
        });
    }

    /// Handle an ARP packet, answering requests for this host's address if `answer`.
    pub(super) fn receive_arp(
        &mut self,
        interface: &Interface,
        packet: &[u8],
        now: u64,
        sink: &mut impl FrameSink,
        answer: bool,
    ) {
        let Some(packet) = arp::Packet::parse(packet) else {
            return;
        };
        // An interface without an address yet answers for none.
        let for_us =
            packet.target_address == interface.address.address && interface.is_configured();
        // RFC 826's merge rule: refresh a neighbor already in the table, including one being resolved, and add one only from ARP addressed to this host, a request or an unsolicited reply. Either way, the sender must be a possible neighbor.
        let known = self.neighbors.contains(packet.sender_address);
        // A group or all-zero link address, or this host's own, cannot be a neighbor's.
        let plausible_mac = packet.sender_mac.is_unicast() && packet.sender_mac != interface.mac;
        if (known || for_us) && plausible_mac && interface.could_be_neighbor(packet.sender_address)
        {
            let (held, evicted) =
                self.neighbors
                    .learn(packet.sender_address, packet.sender_mac, now);
            self.dropped += evicted as u64;
            self.dropped += release(
                held,
                interface,
                packet.sender_mac,
                ethernet::TYPE_IPV4,
                sink,
            );
        }
        if answer && for_us && plausible_mac && packet.is_request() {
            sink.send(|frame| {
                ethernet::Header {
                    destination: packet.sender_mac,
                    source: interface.mac,
                    kind: ethernet::TYPE_ARP,
                }
                .write(frame);
                packet
                    .reply(interface.mac, interface.address.address)
                    .write(&mut frame[ethernet::HEADER_LENGTH..]);
                Some(ethernet::HEADER_LENGTH + arp::LENGTH)
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn receive_ipv4(
        &mut self,
        interface: &Interface,
        source_mac: MacAddress,
        packet: &[u8],
        verified: bool,
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        let Some(header) = ipv4::Header::parse(packet) else {
            return;
        };
        let broadcast = interface.is_broadcast(header.destination);
        // DHCP's replies, which an interface without an address takes whatever they are addressed to, having been sent to its link address or broadcast.
        if self.dhcp.is_some()
            && header.protocol == ipv4::PROTOCOL_UDP
            && (header.destination == interface.address.address
                || broadcast
                || !interface.is_configured())
        {
            let payload = &packet[header.header_length..header.total_length];
            if let Some((udp, data)) = parse_udp(
                ip(header.source).into(),
                ip(header.destination).into(),
                payload,
                verified,
            ) && udp.destination_port == dhcp::CLIENT_PORT
            {
                let event = self
                    .dhcp
                    .as_mut()
                    .and_then(|client| client.receive(data, now));
                self.take_dhcp_event(event);
                self.transmit_dhcp(now, sink);
                return;
            }
        }
        if header.destination != interface.address.address && !broadcast {
            return;
        }
        // An impossible source: a loopback, multicast or broadcast address, or this host's own.
        if !header.source.is_routable()
            || header.source == interface.address.address
            || interface.is_broadcast(header.source)
        {
            self.dropped += 1;
            return;
        }
        let payload = &packet[header.header_length..header.total_length];
        match header.protocol {
            ipv4::PROTOCOL_ICMP if !broadcast => {
                // A peer's refusal of a datagram this host sent it, which only a socket connected to the peer hears of; and only from the peer itself, whose port it is, though Linux takes one from any router on the way.
                if let Some((local, peer)) = icmp::port_unreachable(payload) {
                    if *local.ip() == ip(header.destination) && *peer.ip() == ip(header.source) {
                        wakers.extend(self.sockets.refuse(local.into(), peer.into()));
                    }
                    return;
                }
                sink.send(|frame| {
                    let start = ethernet::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH;
                    let length = icmp::echo_reply(payload, &mut frame[start..])?;
                    ipv4::Header::write(
                        &mut frame[ethernet::HEADER_LENGTH..],
                        ipv4::PROTOCOL_ICMP,
                        interface.address.address,
                        header.source,
                        length,
                    );
                    ethernet::Header {
                        destination: source_mac,
                        source: interface.mac,
                        kind: ethernet::TYPE_IPV4,
                    }
                    .write(frame);
                    Some(start + length)
                });
            }
            ipv4::PROTOCOL_UDP => {
                let (source, destination) =
                    (ip(header.source).into(), ip(header.destination).into());
                self.receive_transport(
                    header.protocol,
                    source,
                    destination,
                    payload,
                    verified,
                    now,
                    sink,
                    wakers,
                );
            }
            ipv4::PROTOCOL_TCP if !broadcast => {
                let (source, destination) =
                    (ip(header.source).into(), ip(header.destination).into());
                self.receive_transport(
                    header.protocol,
                    source,
                    destination,
                    payload,
                    verified,
                    now,
                    sink,
                    wakers,
                );
            }
            _ => {}
        }
    }

    /// Do IPv4's timed work due at `now`: DHCP's retransmissions and lease, and ask again for neighbors that have not answered, and forget those that never did or have not been heard from.
    pub(super) fn poll_ipv4(&mut self, now: u64, sink: &mut impl FrameSink) {
        let event = self.dhcp.as_mut().and_then(|client| client.poll(now));
        self.take_dhcp_event(event);
        self.transmit_dhcp(now, sink);
        let Some(interface) = self.interface else {
            return;
        };
        let expiry = self.neighbors.expire(now);
        self.dropped += expiry.dropped as u64;
        for target in expiry.retry {
            Self::request(&interface, target, sink);
        }
    }

    /// When `poll_ipv4` next has work.
    pub(super) fn ipv4_deadline(&self) -> Option<u64> {
        crate::earlier(
            self.neighbors.next_deadline(),
            self.dhcp
                .as_ref()
                .map(dhcp::Client::next_deadline)
                .filter(|&deadline| deadline < u64::MAX),
        )
    }

    /// The IPv4 neighbor table, to inspect.
    pub fn neighbors(&self) -> &crate::neighbors::Neighbors<Held> {
        &self.neighbors
    }

    /// The address this host sends to `remote` from, over the interface, if a route reaches it: the interface's address, through its network or gateway; before it has an address, the unspecified one, to broadcast from, as DHCP's clients must.
    pub(super) fn route_source4(&self, interface: &Interface, remote: Ipv4Addr) -> Option<IpAddr> {
        let remote = address(remote);
        (interface.is_broadcast(remote)
            || interface.address.contains(remote)
            || interface.gateway.is_some())
        .then(|| ip(interface.address.address).into())
    }
}
