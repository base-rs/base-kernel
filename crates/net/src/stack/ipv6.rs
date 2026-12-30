// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! IPv6 on the interface: neighbor discovery (RFC 4861), autoconfiguration (`slaac`), and answering pings.
//!
//! The interface hears the all-nodes group, and the solicited-node groups of its addresses, tentative ones included. Neighbors are learned from solicitations for this host's addresses, from advertisements for neighbors already being asked for, and from routers' advertisements; as for ARP, only at a unicast link address not this host's. Packets from an impossible source, a multicast, loopback or IPv4-mapped address or this host's own, are dropped.

use super::{FrameSink, Stack, parse_udp, release};
use crate::ethernet::{self, MacAddress};
use crate::icmpv6::{self, Message};
use crate::ipv6::{self, Header};
use crate::{FRAME_LIMIT, Interface, dhcpv6, slaac};
use alloc::vec::Vec;
use core::net::{Ipv6Addr, SocketAddr};
use core::task::Waker;

/// Where an ICMPv6 message starts in a frame.
const MESSAGE_START: usize = ethernet::HEADER_LENGTH + ipv6::HEADER_LENGTH;

/// Whether `packet`, an IPv6 one, holds a neighbor discovery message every shard should learn from: a router or neighbor advertisement, or a neighbor solicitation.
pub(super) fn is_discovery(packet: &[u8]) -> bool {
    Header::parse(packet).is_some_and(|header| {
        header.next == ipv6::NEXT_ICMP
            && header.payload(packet).first().is_some_and(|kind| {
                (icmpv6::ROUTER_ADVERTISEMENT..=icmpv6::NEIGHBOR_ADVERTISEMENT).contains(kind)
            })
    })
}

/// Send an ICMPv6 message, which `write` writes into the buffer it is given, from `source` to `destination` at link address `mac`, with `hop_limit`.
fn send_icmp(
    interface: &Interface,
    mac: MacAddress,
    source: Ipv6Addr,
    destination: Ipv6Addr,
    hop_limit: u8,
    sink: &mut impl FrameSink,
    write: impl FnOnce(&mut [u8]) -> Option<usize>,
) -> bool {
    sink.send(|frame| {
        let length = write(&mut frame[MESSAGE_START..FRAME_LIMIT])?;
        ethernet::Header {
            destination: mac,
            source: interface.mac,
            kind: ethernet::TYPE_IPV6,
        }
        .write(frame);
        Header {
            payload_length: length,
            next: ipv6::NEXT_ICMP,
            hop_limit,
            source,
            destination,
        }
        .write(&mut frame[ethernet::HEADER_LENGTH..]);
        Some(MESSAGE_START + length)
    })
}

/// Send a neighbor solicitation for `target` to its solicited-node group: from `source`, naming this host's link address, or a duplicate address probe from the unspecified address.
pub(super) fn solicit(
    interface: &Interface,
    source: Ipv6Addr,
    target: Ipv6Addr,
    sink: &mut impl FrameSink,
) {
    let group = ipv6::solicited_node(target);
    let link = (!source.is_unspecified()).then_some(interface.mac);
    send_icmp(
        interface,
        ipv6::multicast_mac(group),
        source,
        group,
        icmpv6::DISCOVERY_HOP_LIMIT,
        sink,
        |message| {
            Some(icmpv6::neighbor_solicitation(
                message, source, group, target, link,
            ))
        },
    );
}

impl Stack {
    /// Autoconfigure IPv6 on the interface from `now` (see `slaac`), its first messages delayed at random by `seed`. Other stacks for the same interface, as shards, take the changes through `take_ipv6_change` and `configure_ipv6`.
    pub fn start_slaac(&mut self, seed: u64, now: u64) {
        let interface = self
            .interface
            .expect("autoconfiguration needs an interface");
        self.slaac = Some(slaac::Client::new(interface.mac, seed, now));
        self.dhcpv6_seed = seed.rotate_left(23) ^ 0xD6C6_0000;
    }

    /// Configure IPv6 on the interface by hand from `now`, with `address` in `prefix`, through `router` if given (see `slaac::Client::fixed`), probing for its addresses first, delayed at random by `seed`. Other stacks for the same interface take the changes as from `start_slaac`.
    pub fn start_fixed_ipv6(
        &mut self,
        address: Ipv6Addr,
        prefix: crate::ipv6::Prefix,
        router: Option<Ipv6Addr>,
        seed: u64,
        now: u64,
    ) {
        let interface = self.interface.expect("configuration needs an interface");
        self.slaac = Some(slaac::Client::fixed(
            interface.mac,
            seed,
            now,
            address,
            prefix,
            router,
        ));
        self.take_slaac_change();
    }

    /// The change autoconfiguration last made to the interface's IPv6 configuration, since the last call.
    pub fn take_ipv6_change(&mut self) -> Option<slaac::Configuration> {
        self.ipv6_change.take()
    }

    /// Whether the interface's configuration changed since the changes were last taken (`take_ipv6_change`, and `take_lease_change`): rarely, so that a caller need take them only then.
    pub fn has_configuration_change(&self) -> bool {
        #[cfg(feature = "ipv4")]
        if self.lease_change.is_some() {
            return true;
        }
        self.ipv6_change.is_some()
    }

    /// Use `configuration` for the interface's IPv6.
    pub fn configure_ipv6(&mut self, configuration: slaac::Configuration) {
        self.ipv6 = configuration;
    }

    /// The interface's IPv6 configuration.
    pub fn ipv6(&self) -> &slaac::Configuration {
        &self.ipv6
    }

    /// The IPv6 neighbor table, to inspect.
    pub fn ipv6_neighbors(&self) -> &crate::neighbors::Neighbors<super::Held, Ipv6Addr> {
        &self.neighbors6
    }

    /// Start DHCPv6 at `now` once routers have said addresses, or only other configuration, come from it, for an interface they configure, whose link-local address, which it sends from, is this host's; or, where it asks only for other configuration, start it again to ask for an address once they say addresses come from it.
    fn start_dhcpv6(&mut self, now: u64) {
        let wanted = self.ipv6.managed || self.ipv6.other;
        let started = self
            .dhcpv6
            .as_ref()
            .is_some_and(|client| client.asks_for_addresses() || !self.ipv6.managed);
        if wanted
            && !started
            && let Some(interface) = self.interface
            && self
                .slaac
                .as_ref()
                .is_some_and(slaac::Client::autoconfigures)
            && self.link_local().is_some()
        {
            self.dhcpv6 = Some(dhcpv6::Client::new(
                interface.mac,
                self.ipv6.managed,
                // A client replacing another does not repeat its transactions.
                self.dhcpv6_seed ^ now,
                now,
            ));
        }
    }

    /// The interface's link-local address, once it is this host's.
    fn link_local(&self) -> Option<Ipv6Addr> {
        self.ipv6
            .addresses
            .iter()
            .find(|assigned| assigned.address.is_unicast_link_local())
            .map(|assigned| assigned.address)
    }

    /// Hand what DHCPv6 changed to autoconfiguration, and on.
    fn take_dhcpv6_event(&mut self, event: Option<dhcpv6::Event>, now: u64) {
        let Some(event) = event else {
            return;
        };
        let lease = match &event {
            dhcpv6::Event::Configured(lease) => Some(lease),
            dhcpv6::Event::Lost => None,
        };
        self.slaac
            .as_mut()
            .expect("DHCPv6 runs beside autoconfiguration")
            .lease(lease, now);
        self.take_slaac_change();
    }

    /// `target`, if tentative, was found to be another host's: give it up, declining it if DHCPv6 leased it. Returns whether it was tentative.
    fn give_up(&mut self, target: Ipv6Addr, now: u64, sink: &mut impl FrameSink) -> bool {
        if !self
            .slaac
            .as_mut()
            .is_some_and(|client| client.conflict(target))
        {
            return false;
        }
        let leased = self
            .dhcpv6
            .as_ref()
            .and_then(dhcpv6::Client::lease)
            .and_then(|lease| lease.address)
            .is_some_and(|leased| leased.address == target);
        if leased {
            let event = self.dhcpv6.as_mut().and_then(|client| client.conflict(now));
            self.take_dhcpv6_event(event, now);
            self.transmit_dhcpv6(now, sink);
        }
        self.take_slaac_change();
        true
    }

    /// Send what DHCPv6 has to send at `now`, from the link-local address.
    fn transmit_dhcpv6(&mut self, now: u64, sink: &mut impl FrameSink) {
        let Some(message) = self
            .dhcpv6
            .as_mut()
            .and_then(|client| client.transmission(now))
        else {
            return;
        };
        // From the link-local address, which stays this host's once it is; were it lost, the message would be too, and sent again on the client's schedule, as one lost for want of a buffer is.
        let _ = self.link_local().map(|source| {
            self.send_datagram(
                SocketAddr::new(source.into(), dhcpv6::CLIENT_PORT),
                SocketAddr::new(dhcpv6::SERVERS.into(), dhcpv6::SERVER_PORT),
                &[&message],
                false,
                now,
                sink,
            )
        });
    }

    /// Use the configuration autoconfiguration has changed, if it has, and keep it for `take_ipv6_change`.
    fn take_slaac_change(&mut self) {
        if let Some(configuration) = self.slaac.as_mut().and_then(slaac::Client::take_change) {
            self.ipv6 = configuration.clone();
            self.ipv6_change = Some(configuration);
        }
    }

    /// Whether the interface hears the multicast `group`: all nodes, or the solicited-node group of one of its addresses, tentative or not.
    fn hears(&self, group: Ipv6Addr) -> bool {
        group == ipv6::ALL_NODES
            || self
                .ipv6
                .addresses
                .iter()
                .map(|assigned| assigned.address)
                .chain(self.slaac.iter().flat_map(slaac::Client::tentative))
                .any(|address| ipv6::solicited_node(address) == group)
    }

    /// Learn that `address` is at `mac`, at `now`, if `mac` could be a neighbor's, and send what waited for it.
    fn learn_neighbor(
        &mut self,
        interface: &Interface,
        address: Ipv6Addr,
        mac: MacAddress,
        now: u64,
        sink: &mut impl FrameSink,
    ) {
        if !mac.is_unicast() || mac == interface.mac {
            return;
        }
        let (held, evicted) = self.neighbors6.learn(address, mac, now);
        self.dropped += evicted as u64;
        self.dropped += release(held, interface, mac, ethernet::TYPE_IPV6, sink);
    }

    /// Handle an IPv6 packet from link address `source_mac`, answering solicitations and pings, and taking TCP and UDP, if `answer`; trusting a TCP or UDP checksum if `verified`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn receive_ipv6(
        &mut self,
        interface: &Interface,
        source_mac: MacAddress,
        packet: &[u8],
        answer: bool,
        verified: bool,
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        let Some(header) = Header::parse(packet) else {
            return;
        };
        let unicast = self.ipv6.has(header.destination);
        if !unicast && !(header.destination.is_multicast() && self.hears(header.destination)) {
            return;
        }
        // IPv4-mapped addresses name IPv4 peers to sockets, and never appear on the wire (RFC 4942, section 2.2): one as a source would let a peer pose as an IPv4 host, to which replies would go over IPv4.
        if header.source.is_multicast()
            || header.source.is_loopback()
            || header.source.to_ipv4_mapped().is_some()
            || self.ipv6.has(header.source)
        {
            self.dropped += 1;
            return;
        }
        // DHCPv6's replies, to the link-local address it sends from.
        if self.dhcpv6.is_some()
            && unicast
            && header.next == ipv6::NEXT_UDP
            && header.destination.is_unicast_link_local()
            && let Some((udp, data)) = parse_udp(header.source.into(), header.destination.into(), header.payload(packet), verified)
            && udp.destination_port == dhcpv6::CLIENT_PORT
            && udp.source_port == dhcpv6::SERVER_PORT
            // IPv6 does not let UDP go without a checksum (RFC 8200, section 8.1).
            && header.payload(packet)[6..8] != [0, 0]
        {
            let event = self
                .dhcpv6
                .as_mut()
                .and_then(|client| client.receive(data, now));
            self.take_dhcpv6_event(event, now);
            self.transmit_dhcpv6(now, sink);
            return;
        }
        if header.next != ipv6::NEXT_ICMP {
            // TCP and UDP to this host's addresses, from one that could answer.
            if answer && unicast && !header.source.is_unspecified() {
                self.receive_transport(
                    header.next,
                    header.source.into(),
                    header.destination.into(),
                    header.payload(packet),
                    verified,
                    now,
                    sink,
                    wakers,
                );
            }
            return;
        }
        let Some(message) = icmpv6::parse(&header, header.payload(packet)) else {
            return;
        };
        match message {
            // A request from the unspecified address has nowhere to be answered.
            Message::EchoRequest(request)
                if answer && unicast && !header.source.is_unspecified() =>
            {
                send_icmp(
                    interface,
                    source_mac,
                    header.destination,
                    header.source,
                    self.ipv6.hop_limit,
                    sink,
                    |reply| icmpv6::echo_reply(request, reply, header.destination, header.source),
                );
            }
            Message::EchoRequest(_) => {}
            // A peer's refusal of a datagram this host sent it, which only a socket connected to the peer hears of; and only from the peer itself, whose port it is, though Linux takes one from any router on the way.
            Message::PortUnreachable { local, peer } => {
                if *local.ip() == header.destination && *peer.ip() == header.source {
                    wakers.extend(self.sockets.refuse(local.into(), peer.into()));
                }
            }
            Message::NeighborSolicitation {
                target,
                source_link,
            } => {
                if self
                    .slaac
                    .as_ref()
                    .is_some_and(|client| client.is_tentative(target))
                {
                    // Another host probing for the address this one is: neither may have it. A solicitation from an address is someone resolving it, which a tentative address does not answer; and one from this host's link address is its own probe, which the link looped back.
                    if header.source.is_unspecified() && source_mac != interface.mac {
                        self.give_up(target, now, sink);
                    }
                    return;
                }
                if !self.ipv6.has(target) {
                    return;
                }
                if let Some(mac) = source_link
                    && !header.source.is_unspecified()
                {
                    self.learn_neighbor(interface, header.source, mac, now, sink);
                }
                if !answer {
                    return;
                }
                // A probe is answered to every node, since its sender has no address yet; otherwise, to the sender.
                let (destination, mac, solicited) = if header.source.is_unspecified() {
                    (ipv6::ALL_NODES, ipv6::multicast_mac(ipv6::ALL_NODES), false)
                } else {
                    (header.source, source_link.unwrap_or(source_mac), true)
                };
                send_icmp(
                    interface,
                    mac,
                    target,
                    destination,
                    icmpv6::DISCOVERY_HOP_LIMIT,
                    sink,
                    |message| {
                        Some(icmpv6::neighbor_advertisement(
                            message,
                            target,
                            destination,
                            target,
                            solicited,
                            interface.mac,
                        ))
                    },
                );
            }
            Message::NeighborAdvertisement {
                target,
                overriding,
                target_link,
                ..
            } => {
                if self.give_up(target, now, sink) {
                    return;
                }
                // Only neighbors already asked for, or known, are learned from advertisements, so that unsolicited ones cannot fill the table; and a link address already known is replaced only by an advertisement that overrides it, unlike a proxy's (RFC 4861, section 7.2.5).
                if let Some(mac) = target_link
                    && !self.ipv6.has(target)
                    && self.neighbors6.contains(target)
                    && (overriding
                        || self
                            .neighbors6
                            .lookup(target)
                            .is_none_or(|known| known == mac))
                {
                    self.learn_neighbor(interface, target, mac, now, sink);
                }
            }
            Message::RouterAdvertisement(advertisement) => {
                if let Some(mac) = advertisement.source_link {
                    self.learn_neighbor(interface, header.source, mac, now, sink);
                }
                if let Some(client) = &mut self.slaac {
                    client.advertise(header.source, &advertisement, now);
                    self.take_slaac_change();
                    self.start_dhcpv6(now);
                    self.transmit_dhcpv6(now, sink);
                }
            }
        }
    }

    /// Do IPv6's timed work due at `now`: autoconfiguration's, and ask again for neighbors not heard from.
    pub(super) fn poll_ipv6(&mut self, interface: &Interface, now: u64, sink: &mut impl FrameSink) {
        if let Some(client) = &mut self.slaac {
            let mut transmissions = Vec::new();
            client.poll(now, &mut transmissions);
            for transmission in transmissions {
                match transmission {
                    slaac::Transmission::Probe(target) => {
                        solicit(interface, Ipv6Addr::UNSPECIFIED, target, sink)
                    }
                    slaac::Transmission::RouterSolicitation(source) => {
                        let source = source.unwrap_or(Ipv6Addr::UNSPECIFIED);
                        let link = (!source.is_unspecified()).then_some(interface.mac);
                        send_icmp(
                            interface,
                            ipv6::multicast_mac(ipv6::ALL_ROUTERS),
                            source,
                            ipv6::ALL_ROUTERS,
                            icmpv6::DISCOVERY_HOP_LIMIT,
                            sink,
                            |message| {
                                Some(icmpv6::router_solicitation(
                                    message,
                                    source,
                                    ipv6::ALL_ROUTERS,
                                    link,
                                ))
                            },
                        );
                    }
                }
            }
            self.take_slaac_change();
        }
        // Routers may have asked for DHCPv6 while the link-local address was tentative.
        self.start_dhcpv6(now);
        let event = self.dhcpv6.as_mut().and_then(|client| client.poll(now));
        self.take_dhcpv6_event(event, now);
        self.transmit_dhcpv6(now, sink);
        let expiry = self.neighbors6.expire(now);
        self.dropped += expiry.dropped as u64;
        for target in expiry.retry {
            if let Some(source) = self.ipv6.source(target) {
                solicit(interface, source, target, sink);
            }
        }
    }
}
