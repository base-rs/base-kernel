// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! IPv6 on the interface: autoconfiguration, neighbor discovery, and pings.

use super::*;
use crate::icmpv6::{self, Message};
use crate::ipv6::{self, Prefix};
use crate::slaac::PROBE_WAIT;

const LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0x5054, 0xFF, 0xFE12, 0x3456);
const GLOBAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0x5054, 0xFF, 0xFE12, 0x3456);
const ROUTER_LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 1);
const PEER_LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 2);

/// A frame of an ICMPv6 `message`, whose checksum is filled in here, from `source` to `destination`.
fn icmp_frame(
    (source_mac, source): (MacAddress, Ipv6Addr),
    (destination_mac, destination): (MacAddress, Ipv6Addr),
    hop_limit: u8,
    mut message: Vec<u8>,
) -> Vec<u8> {
    message[2..4].copy_from_slice(&[0, 0]);
    let sum = ipv6::checksum(source, destination, ipv6::NEXT_ICMP, &message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    let mut frame = vec![0; ethernet::HEADER_LENGTH + ipv6::HEADER_LENGTH];
    ethernet::Header {
        destination: destination_mac,
        source: source_mac,
        kind: ethernet::TYPE_IPV6,
    }
    .write(&mut frame);
    ipv6::Header {
        payload_length: message.len(),
        next: ipv6::NEXT_ICMP,
        hop_limit,
        source,
        destination,
    }
    .write(&mut frame[ethernet::HEADER_LENGTH..]);
    frame.extend_from_slice(&message);
    frame
}

/// A sent frame's link destination, IPv6 header, and ICMPv6 message, parsed.
fn sent_icmp(frame: &[u8]) -> (MacAddress, ipv6::Header, Message<'_>) {
    let ethernet = ethernet::Header::parse(frame).expect("Ethernet");
    assert_eq!(ethernet.source, OURS);
    assert_eq!(ethernet.kind, ethernet::TYPE_IPV6);
    let packet = &frame[ethernet::HEADER_LENGTH..];
    let header = ipv6::Header::parse(packet).expect("IPv6");
    assert_eq!(header.next, ipv6::NEXT_ICMP);
    let payload = header.payload(packet);
    // Messages this host does not handle, such as router solicitations and echo replies, come back as their raw bytes.
    let message = icmpv6::parse(&header, payload).unwrap_or(Message::EchoRequest(payload));
    (ethernet.destination, header, message)
}

fn solicitation(source: Ipv6Addr, target: Ipv6Addr, link: Option<MacAddress>) -> Vec<u8> {
    let destination = ipv6::solicited_node(target);
    let mut message = vec![0; icmpv6::DISCOVERY_LIMIT];
    let length = icmpv6::neighbor_solicitation(&mut message, source, destination, target, link);
    message.truncate(length);
    icmp_frame(
        (PEER, source),
        (ipv6::multicast_mac(destination), destination),
        255,
        message,
    )
}

/// A neighbor solicitation from the peer for this host's link-local address, for other modules' tests.
pub(in crate::stack) fn solicitation_frame() -> Vec<u8> {
    solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(PEER))
}

fn advertisement(target: Ipv6Addr, link: MacAddress, destination: Ipv6Addr) -> Vec<u8> {
    let mut message = vec![0; icmpv6::DISCOVERY_LIMIT];
    let length =
        icmpv6::neighbor_advertisement(&mut message, target, destination, target, false, link);
    message.truncate(length);
    icmp_frame(
        (link, target),
        (ipv6::multicast_mac(destination), destination),
        255,
        message,
    )
}

/// A router advertisement from the router, of `prefix` for addresses and on the link, naming its link address.
fn router_advertisement(prefix: Prefix) -> Vec<u8> {
    router_advertisement_at(prefix, Some(ROUTER))
}

/// A router advertisement as `router_advertisement`, naming `link` as the router's link address, if any.
fn router_advertisement_at(prefix: Prefix, link: Option<MacAddress>) -> Vec<u8> {
    let mut message = vec![icmpv6::ROUTER_ADVERTISEMENT, 0, 0, 0, 64, 0, 0x07, 0x08];
    message.extend_from_slice(&[0; 8]);
    if let Some(link) = link {
        message.extend_from_slice(&[1, 1]);
        message.extend_from_slice(&link.0);
    }
    message.extend_from_slice(&[3, 4, prefix.length(), 0xC0]);
    message.extend_from_slice(&86_400_u32.to_be_bytes());
    message.extend_from_slice(&14_400_u32.to_be_bytes());
    message.extend_from_slice(&[0; 4]);
    message.extend_from_slice(&prefix.address().octets());
    icmp_frame(
        (ROUTER, ROUTER_LINK_LOCAL),
        (ipv6::multicast_mac(ipv6::ALL_NODES), ipv6::ALL_NODES),
        255,
        message,
    )
}

fn echo_request6(source: Ipv6Addr, destination: Ipv6Addr, mac: MacAddress) -> Vec<u8> {
    icmp_frame(
        (PEER, source),
        (mac, destination),
        64,
        vec![
            icmpv6::ECHO_REQUEST,
            0,
            0,
            0,
            0,
            7,
            0,
            1,
            b'p',
            b'i',
            b'n',
            b'g',
        ],
    )
}

/// Run `stack` until its next deadline, returning the frames it sent and the time.
fn advance(stack: &mut Stack) -> (Vec<Vec<u8>>, u64) {
    let now = stack.next_deadline().expect("work to do");
    let mut frames = Frames::default();
    stack.poll(now, &mut frames);
    (frames.sent, now)
}

/// A stack autoconfiguring IPv6, its link-local address taken, and the time.
fn configured() -> (Stack, u64) {
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    advance(&mut stack);
    let (_, now) = advance(&mut stack);
    assert!(stack.has_configuration_change());
    assert!(stack.take_ipv6_change().is_some());
    assert!(!stack.has_configuration_change());
    (stack, now)
}

#[test]
fn autoconfigures_its_addresses() {
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    assert_eq!(stack.take_ipv6_change(), None);
    // The link-local address is probed for, from the unspecified address, and routers asked for.
    let (sent, start) = advance(&mut stack);
    assert_eq!(sent.len(), 2);
    let (mac, header, message) = sent_icmp(&sent[0]);
    let group = ipv6::solicited_node(LINK_LOCAL);
    assert_eq!(
        (mac, header.destination),
        (ipv6::multicast_mac(group), group)
    );
    assert_eq!(
        (header.source, header.hop_limit),
        (Ipv6Addr::UNSPECIFIED, 255)
    );
    assert_eq!(
        message,
        Message::NeighborSolicitation {
            target: LINK_LOCAL,
            source_link: None
        }
    );
    let (mac, header, message) = sent_icmp(&sent[1]);
    assert_eq!(mac, ipv6::multicast_mac(ipv6::ALL_ROUTERS));
    assert_eq!(header.destination, ipv6::ALL_ROUTERS);
    let Message::EchoRequest(raw) = message else {
        panic!("{message:?}")
    };
    assert_eq!(raw[0], icmpv6::ROUTER_SOLICITATION);
    // Unanswered, it is taken.
    let (sent, now) = advance(&mut stack);
    assert_eq!((sent.len(), now), (0, start + PROBE_WAIT));
    let change = stack.take_ipv6_change().expect("link-local");
    assert!(change.has(LINK_LOCAL));
    assert_eq!(stack.ipv6(), &change);
    // A router advertises a prefix: the router is learned, and an address in it probed for and taken.
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let prefix = Prefix::new(GLOBAL, 64);
    stack.receive(&router_advertisement(prefix), now, &mut frames, &mut wakers);
    assert_eq!(
        stack.ipv6_neighbors().lookup(ROUTER_LINK_LOCAL),
        Some(ROUTER)
    );
    let change = stack.take_ipv6_change().expect("router");
    assert_eq!(change.routers, vec![ROUTER_LINK_LOCAL]);
    assert!(!change.has(GLOBAL), "tentative");
    let (sent, _) = advance(&mut stack);
    let (_, header, message) = sent_icmp(&sent[0]);
    assert_eq!(header.source, Ipv6Addr::UNSPECIFIED);
    assert_eq!(
        message,
        Message::NeighborSolicitation {
            target: GLOBAL,
            source_link: None
        }
    );
    advance(&mut stack);
    let change = stack.take_ipv6_change().expect("global");
    assert!(change.has(GLOBAL));
    assert_eq!(
        change.source(Ipv6Addr::new(0x2001, 0xDB8, 9, 0, 0, 0, 0, 1)),
        Some(GLOBAL)
    );
    // Another shard takes the configuration.
    let mut other = Stack::new(Some(interface(None)));
    other.configure_ipv6(change.clone());
    assert_eq!(other.ipv6(), &change);
}

#[test]
fn answers_solicitations_for_its_addresses() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    // Resolution: answered to the asker's link address, which is learned.
    let asking = solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(PEER));
    stack.receive(&asking, now, &mut frames, &mut wakers);
    assert_eq!(stack.ipv6_neighbors().lookup(PEER_LINK_LOCAL), Some(PEER));
    let (mac, header, message) = sent_icmp(&frames.sent[0]);
    assert_eq!(mac, PEER);
    assert_eq!(
        (header.source, header.destination),
        (LINK_LOCAL, PEER_LINK_LOCAL)
    );
    assert_eq!(header.hop_limit, 255);
    assert_eq!(
        message,
        Message::NeighborAdvertisement {
            target: LINK_LOCAL,
            solicited: true,
            overriding: true,
            target_link: Some(OURS)
        }
    );
    // Without a link address named, to the frame's source.
    frames.sent.clear();
    let unnamed = solicitation(PEER_LINK_LOCAL, LINK_LOCAL, None);
    stack.receive(&unnamed, now, &mut frames, &mut wakers);
    assert_eq!(sent_icmp(&frames.sent[0]).0, PEER);
    // A probe: answered to every node, unsolicited.
    frames.sent.clear();
    let probe = solicitation(Ipv6Addr::UNSPECIFIED, LINK_LOCAL, None);
    stack.receive(&probe, now, &mut frames, &mut wakers);
    let (mac, header, message) = sent_icmp(&frames.sent[0]);
    assert_eq!(
        (mac, header.destination),
        (ipv6::multicast_mac(ipv6::ALL_NODES), ipv6::ALL_NODES)
    );
    assert!(matches!(
        message,
        Message::NeighborAdvertisement {
            solicited: false,
            ..
        }
    ));
    // For an address not this host's, or to a group it does not hear: nothing.
    frames.sent.clear();
    let other = solicitation(PEER_LINK_LOCAL, ROUTER_LINK_LOCAL, Some(PEER));
    stack.receive(&other, now, &mut frames, &mut wakers);
    // The global address shares the link-local one's group, so is heard, but is not this host's yet.
    let sharing = solicitation(PEER_LINK_LOCAL, GLOBAL, Some(PEER));
    stack.receive(&sharing, now, &mut frames, &mut wakers);
    assert!(frames.sent.is_empty());
    // Learned in another shard, without an answer.
    let mut shard = Stack::new(Some(interface(None)));
    shard.configure_ipv6(stack.ipv6().clone());
    shard.learn(&asking, now, &mut frames);
    assert!(frames.sent.is_empty());
    assert_eq!(shard.ipv6_neighbors().lookup(PEER_LINK_LOCAL), Some(PEER));
    // A link address that cannot be a neighbor's is not learned.
    let mut shard = Stack::new(Some(interface(None)));
    shard.configure_ipv6(stack.ipv6().clone());
    shard.learn(
        &solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(OURS)),
        now,
        &mut frames,
    );
    shard.learn(
        &solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(MacAddress::BROADCAST)),
        now,
        &mut frames,
    );
    assert!(!shard.ipv6_neighbors().contains(PEER_LINK_LOCAL));
}

#[test]
fn gives_up_addresses_another_host_has() {
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    // Another host probing for the tentative link-local address: autoconfiguration stops.
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    let (_, now) = advance(&mut stack);
    // A solicitation from an address is not a probe, and is not answered while tentative.
    stack.receive(
        &solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(PEER)),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(frames.sent.is_empty());
    assert!(!stack.slaac.as_ref().unwrap().has_failed());
    stack.receive(
        &solicitation(Ipv6Addr::UNSPECIFIED, LINK_LOCAL, None),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(stack.slaac.as_ref().unwrap().has_failed());
    assert_eq!(stack.next_deadline(), None, "stopped");
    assert!(stack.ipv6().addresses.is_empty());
    // Another host advertising a tentative global address.
    let (mut stack, now) = configured();
    stack.receive(
        &router_advertisement(Prefix::new(GLOBAL, 64)),
        now,
        &mut frames,
        &mut wakers,
    );
    stack.receive(
        &advertisement(GLOBAL, PEER, ipv6::ALL_NODES),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(!stack.slaac.as_ref().unwrap().is_tentative(GLOBAL));
    let (sent, _) = advance(&mut stack);
    assert!(sent.is_empty(), "no probe");
    assert!(!stack.ipv6().has(GLOBAL));
    // An advertisement of an address the host has is ignored.
    stack.receive(
        &advertisement(LINK_LOCAL, PEER, ipv6::ALL_NODES),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(stack.ipv6().has(LINK_LOCAL));
    assert!(!stack.ipv6_neighbors().contains(LINK_LOCAL));
}

#[test]
fn answers_pings() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let request = echo_request6(PEER_LINK_LOCAL, LINK_LOCAL, OURS);
    stack.receive(&request, now, &mut frames, &mut wakers);
    let (mac, header, message) = sent_icmp(&frames.sent[0]);
    assert_eq!(mac, PEER);
    assert_eq!(
        (header.source, header.destination),
        (LINK_LOCAL, PEER_LINK_LOCAL)
    );
    assert_eq!(header.hop_limit, ipv6::HOP_LIMIT);
    let Message::EchoRequest(reply) = message else {
        panic!("{message:?}")
    };
    assert_eq!(reply[0], icmpv6::ECHO_REPLY);
    assert_eq!(&reply[4..], b"\0\x07\0\x01ping");
    // Not to every node, nor to an address not this host's, nor through the other shards.
    frames.sent.clear();
    let all = echo_request6(
        PEER_LINK_LOCAL,
        ipv6::ALL_NODES,
        ipv6::multicast_mac(ipv6::ALL_NODES),
    );
    stack.receive(&all, now, &mut frames, &mut wakers);
    stack.receive(
        &echo_request6(PEER_LINK_LOCAL, GLOBAL, OURS),
        now,
        &mut frames,
        &mut wakers,
    );
    stack.learn(&request, now, &mut frames);
    assert!(frames.sent.is_empty());
    // Not from an impossible source.
    let dropped = stack.dropped;
    for source in [ipv6::ALL_NODES, Ipv6Addr::LOCALHOST, LINK_LOCAL] {
        stack.receive(
            &echo_request6(source, LINK_LOCAL, OURS),
            now,
            &mut frames,
            &mut wakers,
        );
    }
    assert_eq!(stack.dropped, dropped + 3);
    assert!(frames.sent.is_empty());
    // Nor frames for another link address, nor other protocols, nor malformed packets.
    let mut elsewhere = request.clone();
    elsewhere[..6].copy_from_slice(&PEER.0);
    let mut udp = request.clone();
    udp[ethernet::HEADER_LENGTH + 6] = ipv6::NEXT_UDP;
    let mut corrupt = request.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    for frame in [elsewhere, udp, corrupt, request[..40].to_vec()] {
        stack.receive(&frame, now, &mut frames, &mut wakers);
    }
    assert!(frames.sent.is_empty());
    // Nor a request whose reply would not fit a frame.
    let mut large = vec![icmpv6::ECHO_REQUEST, 0, 0, 0, 0, 7, 0, 1];
    large.resize(MTU, 0);
    let large = icmp_frame((PEER, PEER_LINK_LOCAL), (OURS, LINK_LOCAL), 64, large);
    stack.receive(&large, now, &mut frames, &mut wakers);
    // Nor frames of other kinds.
    let mut unknown = request.clone();
    unknown[12..14].copy_from_slice(&0x88B5_u16.to_be_bytes());
    stack.receive(&unknown, now, &mut frames, &mut wakers);
    assert!(frames.sent.is_empty());
    // Without autoconfiguration or an address, the interface hears only every node.
    let mut bare = Stack::new(Some(interface(None)));
    bare.receive(
        &solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(PEER)),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(frames.sent.is_empty());
}

#[test]
fn learns_routers_from_their_advertisements() {
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    // Without the router's link address, it is not learned as a neighbor, though it routes.
    let (mut stack, now) = configured();
    let unnamed = router_advertisement_at(Prefix::new(GLOBAL, 64), None);
    stack.receive(&unnamed, now, &mut frames, &mut wakers);
    assert!(!stack.ipv6_neighbors().contains(ROUTER_LINK_LOCAL));
    assert_eq!(
        stack.take_ipv6_change().expect("router").routers,
        vec![ROUTER_LINK_LOCAL]
    );
    // A shard not autoconfiguring learns its link address, but leaves the configuration to the shard that is.
    let mut shard = Stack::new(Some(interface(None)));
    shard.configure_ipv6(stack.ipv6().clone());
    shard.receive(
        &router_advertisement(Prefix::new(GLOBAL, 64)),
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(
        shard.ipv6_neighbors().lookup(ROUTER_LINK_LOCAL),
        Some(ROUTER)
    );
    assert_eq!(shard.take_ipv6_change(), None);
    assert!(frames.sent.is_empty());
}

#[test]
fn steers_discovery_everywhere() {
    let (source, _) = configured();
    let mut stack = Stack::new(Some(interface(None)));
    stack.configure_ipv6(source.ipv6().clone());
    stack.set_shard(1, 4);
    for frame in [
        router_advertisement(Prefix::new(GLOBAL, 64)),
        solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(PEER)),
        advertisement(PEER_LINK_LOCAL, PEER, LINK_LOCAL),
    ] {
        assert_eq!(stack.steer(&frame), Steering::Everywhere);
    }
    let ping = echo_request6(PEER_LINK_LOCAL, LINK_LOCAL, OURS);
    assert_eq!(stack.steer(&ping), Steering::Here);
    assert_eq!(stack.steer(&ping[..30]), Steering::Here);
    // The shard autoconfiguring learns from routers' advertisements that others received.
    let (mut first, now) = configured();
    let mut frames = Frames::default();
    first.learn(
        &router_advertisement(Prefix::new(GLOBAL, 64)),
        now,
        &mut frames,
    );
    assert_eq!(
        first.take_ipv6_change().expect("router").routers,
        vec![ROUTER_LINK_LOCAL]
    );
}

#[test]
fn resolves_neighbors_and_asks_again() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    // A packet held for a neighbor is sent once it answers.
    let held = Held {
        packet: vec![0x60; 48],
        segmentation: None,
    };
    let resolution = stack.neighbors6.resolve(PEER_LINK_LOCAL, held, now);
    assert!(matches!(
        resolution,
        Resolution::Pending { request: true, .. }
    ));
    stack.receive(
        &advertisement(PEER_LINK_LOCAL, PEER, LINK_LOCAL),
        now,
        &mut frames,
        &mut wakers,
    );
    let ethernet = ethernet::Header::parse(&frames.sent[0]).unwrap();
    assert_eq!(
        (ethernet.destination, ethernet.kind),
        (PEER, ethernet::TYPE_IPV6)
    );
    assert_eq!(&frames.sent[0][ethernet::HEADER_LENGTH..], &[0x60; 48]);
    // Unsolicited advertisements of unknown neighbors are not learned.
    stack.receive(
        &advertisement(ROUTER_LINK_LOCAL, ROUTER, ipv6::ALL_NODES),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(!stack.ipv6_neighbors().contains(ROUTER_LINK_LOCAL));
    // A neighbor in use is asked again when it expires, from this host's address and naming its link address.
    let held = Held {
        packet: vec![],
        segmentation: None,
    };
    assert_eq!(
        stack.neighbors6.resolve(PEER_LINK_LOCAL, held, now),
        Resolution::Known(PEER)
    );
    let mut frames = Frames::default();
    stack.poll(now + crate::neighbors::LIFETIME, &mut frames);
    // After the router solicitation still going unanswered.
    let (mac, header, message) = sent_icmp(frames.sent.last().unwrap());
    let group = ipv6::solicited_node(PEER_LINK_LOCAL);
    assert_eq!(
        (mac, header.source, header.destination),
        (ipv6::multicast_mac(group), LINK_LOCAL, group)
    );
    assert_eq!(
        message,
        Message::NeighborSolicitation {
            target: PEER_LINK_LOCAL,
            source_link: Some(OURS)
        }
    );
    // A held packet the device has no room for is dropped.
    let held = Held {
        packet: vec![0x60; 48],
        segmentation: None,
    };
    stack.neighbors6.resolve(ROUTER_LINK_LOCAL, held, now);
    let dropped = stack.dropped;
    let mut full = Frames {
        full: true,
        ..Frames::default()
    };
    stack.receive(
        &advertisement(ROUTER_LINK_LOCAL, ROUTER, LINK_LOCAL),
        now,
        &mut full,
        &mut wakers,
    );
    assert_eq!(stack.dropped, dropped + 1);
    // Without an address to ask from, nothing is sent.
    let mut bare = Stack::new(Some(interface(None)));
    let held = Held {
        packet: vec![],
        segmentation: None,
    };
    bare.neighbors6.resolve(PEER_LINK_LOCAL, held, 0);
    let mut frames = Frames::default();
    bare.poll(crate::neighbors::RETRY_INTERVAL, &mut frames);
    assert!(frames.sent.is_empty());
}

#[test]
fn ignores_its_own_probes_looped_back() {
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_slaac(1, 0);
    let (sent, now) = advance(&mut stack);
    // A link that hands this host its own multicast probe back.
    let probe = &sent[0];
    assert!(matches!(
        sent_icmp(probe).2,
        Message::NeighborSolicitation { .. }
    ));
    stack.receive(probe, now, &mut frames, &mut wakers);
    stack.learn(probe, now, &mut frames);
    assert!(!stack.slaac.as_ref().unwrap().has_failed());
    assert!(frames.sent.is_empty());
    advance(&mut stack);
    assert!(stack.take_ipv6_change().expect("taken").has(LINK_LOCAL));
}

/// An advertisement as `advertisement` makes, to this host's link-local address, but not overriding, as a proxy's.
fn proxied(target: Ipv6Addr, link: MacAddress) -> Vec<u8> {
    let mut message = vec![0; icmpv6::DISCOVERY_LIMIT];
    icmpv6::neighbor_advertisement(&mut message, target, LINK_LOCAL, target, false, link);
    message[4] = 0;
    icmp_frame((link, target), (OURS, LINK_LOCAL), 255, message)
}

#[test]
fn keeps_known_link_addresses_against_advertisements_that_do_not_override() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let asking = solicitation(PEER_LINK_LOCAL, LINK_LOCAL, Some(PEER));
    stack.receive(&asking, now, &mut frames, &mut wakers);
    // A proxy's advertisement of another link address: the known one is kept.
    let other = MacAddress([2, 0, 0, 0, 0, 9]);
    stack.receive(
        &proxied(PEER_LINK_LOCAL, other),
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(stack.ipv6_neighbors().lookup(PEER_LINK_LOCAL), Some(PEER));
    // One overriding replaces it.
    let overriding = advertisement(PEER_LINK_LOCAL, other, LINK_LOCAL);
    stack.receive(&overriding, now, &mut frames, &mut wakers);
    assert_eq!(stack.ipv6_neighbors().lookup(PEER_LINK_LOCAL), Some(other));
    // A neighbor still being asked for takes its link address from either.
    let held = Held {
        packet: vec![],
        segmentation: None,
    };
    stack.neighbors6.resolve(ROUTER_LINK_LOCAL, held, now);
    stack.receive(
        &proxied(ROUTER_LINK_LOCAL, ROUTER),
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(
        stack.ipv6_neighbors().lookup(ROUTER_LINK_LOCAL),
        Some(ROUTER)
    );
}

#[test]
fn does_not_answer_pings_from_the_unspecified_address() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let request = echo_request6(Ipv6Addr::UNSPECIFIED, LINK_LOCAL, OURS);
    stack.receive(&request, now, &mut frames, &mut wakers);
    assert!(frames.sent.is_empty());
}

#[test]
fn takes_an_address_given_by_hand() {
    let fixed = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0, 0, 0, 5);
    let mut stack = Stack::new(Some(interface(None)));
    stack.start_fixed_ipv6(fixed, Prefix::new(fixed, 64), Some(ROUTER_LINK_LOCAL), 1, 0);
    // The router at once, for the other shards; the addresses once probed for.
    let change = stack.take_ipv6_change().expect("router");
    assert_eq!(change.routers, vec![ROUTER_LINK_LOCAL]);
    let (sent, _) = advance(&mut stack);
    let targets: Vec<_> = sent
        .iter()
        .map(|frame| match sent_icmp(frame).2 {
            Message::NeighborSolicitation { target, .. } => target,
            message => panic!("{message:?}"),
        })
        .collect();
    assert_eq!(targets, vec![LINK_LOCAL, fixed]);
    advance(&mut stack);
    assert!(stack.take_ipv6_change().expect("addresses").has(fixed));
    assert!(stack.ipv6().has(LINK_LOCAL));
    // Routers' advertisements are not heeded.
    let mut frames = Frames::default();
    stack.receive(
        &router_advertisement(Prefix::new(GLOBAL, 64)),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.take_ipv6_change(), None);
    assert!(!stack.ipv6().has(GLOBAL));
}

mod transport;
