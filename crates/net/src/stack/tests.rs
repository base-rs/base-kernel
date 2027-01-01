// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

// Most of these tests are of IPv4; without it, only the helpers that IPv6's tests share remain.
#![cfg_attr(
    not(feature = "ipv4"),
    allow(dead_code, unused_imports, reason = "IPv4's tests are left out")
)]

use super::*;
use crate::ipv4::{self, Address, Cidr};
use crate::neighbors::Resolution;
use crate::neighbors::{ATTEMPTS, LIFETIME, RETRY_INTERVAL};
use crate::udp_sockets::EPHEMERAL_PORTS;
#[cfg(feature = "ipv4")]
use crate::{arp, icmp};
use alloc::sync::Arc;
use alloc::task::Wake;
use alloc::vec;
use core::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "ipv4")]
mod batching;
#[cfg(feature = "ipv4")]
mod checksums;
#[cfg(feature = "ipv4")]
mod connected_udp;
#[cfg(feature = "ipv4")]
mod dhcp;
mod ipv6;
#[cfg(feature = "ipv4")]
mod segmentation;
#[cfg(feature = "ipv4")]
mod shards;
#[cfg(feature = "ipv4")]
mod tcp;

const OURS: MacAddress = MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
const PEER: MacAddress = MacAddress([0x02, 0, 0, 0, 0, 1]);
const ROUTER: MacAddress = MacAddress([0x02, 0, 0, 0, 0, 0xFE]);
const OUR_ADDRESS: Address = Address([10, 77, 0, 2]);
const PEER_ADDRESS: Address = Address([10, 77, 0, 1]);
const GATEWAY: Address = Address([10, 77, 0, 254]);

/// Frames sent, or refused when `full`.
#[derive(Default)]
struct Frames {
    sent: Vec<Vec<u8>>,
    full: bool,
}

impl FrameSink for Frames {
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        if self.full {
            return false;
        }
        let mut frame = vec![0; FRAME_LIMIT];
        if let Some(length) = write(&mut frame) {
            frame.truncate(length);
            self.sent.push(frame);
        }
        true
    }
}

struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn waker() -> (Arc<Counter>, Waker) {
    let counter = Arc::new(Counter(AtomicUsize::new(0)));
    (counter.clone(), Waker::from(counter))
}

fn interface(gateway: Option<Address>) -> Interface {
    Interface {
        mac: OURS,
        address: Cidr {
            address: OUR_ADDRESS,
            prefix: 24,
        },
        gateway,
        mtu: crate::MTU,
    }
}

fn routed_stack() -> Stack {
    Stack::new(Some(interface(Some(GATEWAY))))
}

fn ip(address: Address) -> Ipv4Addr {
    Ipv4Addr::from(address.0)
}

/// The peer's port in the segments of the tests here.
const PEER_PORT: u16 = 50_000;

/// A SYN from the peer to `port`.
fn syn(port: u16) -> crate::tcp::Header {
    crate::tcp::Header {
        source_port: PEER_PORT,
        destination_port: port,
        sequence: crate::tcp::Sequence(1_000),
        flags: crate::tcp::Flags::SYN,
        window: 65_535,
        ..crate::tcp::Header::default()
    }
}

/// `address`, as the TCP and UDP headers take it.
fn v4(address: Address) -> core::net::IpAddr {
    ip(address).into()
}

/// An IPv4 socket address.
fn v4_socket(ip: Ipv4Addr, port: u16) -> SocketAddr {
    SocketAddr::new(ip.into(), port)
}

fn socket_address(address: Address, port: u16) -> SocketAddr {
    v4_socket(ip(address), port)
}

/// Where a TCP or UDP segment starts in an IPv4 frame, and a UDP datagram's payload in an IPv4 packet.
const SEGMENT_START: usize = ethernet::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH;
const UDP_OFFSET: usize = ipv4::MINIMUM_HEADER_LENGTH;
const PAYLOAD_OFFSET: usize = UDP_OFFSET + udp::HEADER_LENGTH;

/// Write the IPv4 packet carrying a UDP datagram of `payload` into `packet`, returning its length. If `partial`, the checksum is left for a device to complete.
fn write_udp_packet(
    packet: &mut [u8],
    source: SocketAddr,
    destination: SocketAddr,
    payload: &[&[u8]],
    partial: bool,
) -> usize {
    let mut end = PAYLOAD_OFFSET;
    for piece in payload {
        packet[end..end + piece.len()].copy_from_slice(piece);
        end += piece.len();
    }
    let header = udp::Header {
        source_port: source.port(),
        destination_port: destination.port(),
    };
    let segment = &mut packet[UDP_OFFSET..end];
    if partial {
        header.write_partial(segment, source.ip(), destination.ip());
    } else {
        header.write(segment, source.ip(), destination.ip());
    }
    let address = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => Address(ip.octets()),
        IpAddr::V6(_) => unreachable!("an IPv4 packet"),
    };
    ipv4::Header::write(
        packet,
        ipv4::PROTOCOL_UDP,
        address(source.ip()),
        address(destination.ip()),
        end - UDP_OFFSET,
    );
    end
}

fn loopback(port: u16) -> SocketAddr {
    v4_socket(Ipv4Addr::LOCALHOST, port)
}

/// A bound socket, and its address.
fn bound(stack: &mut Stack, address: SocketAddr) -> (SocketId, SocketAddr) {
    let id = stack.open_udp();
    let local = stack.bind_udp(id, address).unwrap();
    (id, local)
}

#[cfg(feature = "ipv4")]
fn arp_frame(
    operation_request: bool,
    sender: (MacAddress, Address),
    target: Address,
    destination: MacAddress,
) -> Vec<u8> {
    let mut frame = vec![0; ethernet::HEADER_LENGTH + arp::LENGTH];
    ethernet::Header {
        destination,
        source: sender.0,
        kind: ethernet::TYPE_ARP,
    }
    .write(&mut frame);
    let request = arp::Packet::request(sender.0, sender.1, target);
    let packet = if operation_request {
        request
    } else {
        request.reply(sender.0, sender.1)
    };
    let packet = if operation_request {
        packet
    } else {
        arp::Packet {
            target_address: target,
            ..packet
        }
    };
    packet.write(&mut frame[ethernet::HEADER_LENGTH..]);
    frame
}

/// A UDP frame from the peer to `destination`.
fn udp_frame(destination: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ethernet::HEADER_LENGTH + PAYLOAD_OFFSET + payload.len()];
    ethernet::Header {
        destination: OURS,
        source: PEER,
        kind: ethernet::TYPE_IPV4,
    }
    .write(&mut frame);
    write_udp_packet(
        &mut frame[ethernet::HEADER_LENGTH..],
        socket_address(PEER_ADDRESS, 9),
        destination,
        &[payload],
        false,
    );
    frame
}

#[cfg(feature = "ipv4")]
fn echo_request(destination: Address) -> Vec<u8> {
    let mut frame = vec![0; 34 + 12];
    ethernet::Header {
        destination: OURS,
        source: PEER,
        kind: ethernet::TYPE_IPV4,
    }
    .write(&mut frame);
    let message = &mut frame[34..];
    message[0] = icmp::ECHO_REQUEST;
    message[8..].copy_from_slice(b"ping");
    let sum = crate::checksum::checksum(message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    ipv4::Header::write(
        &mut frame[14..],
        ipv4::PROTOCOL_ICMP,
        PEER_ADDRESS,
        destination,
        12,
    );
    frame
}

/// The destination MAC address, Ethernet type, and IPv4 header of a sent frame.
fn sent_ipv4(frame: &[u8]) -> (MacAddress, ipv4::Header) {
    let header = ethernet::Header::parse(frame).unwrap();
    assert_eq!((header.source, header.kind), (OURS, ethernet::TYPE_IPV4));
    (
        header.destination,
        ipv4::Header::parse(&frame[ethernet::HEADER_LENGTH..]).unwrap(),
    )
}

#[cfg(feature = "ipv4")]
fn sent_arp(frame: &[u8]) -> arp::Packet {
    let header = ethernet::Header::parse(frame).unwrap();
    assert_eq!((header.source, header.kind), (OURS, ethernet::TYPE_ARP));
    arp::Packet::parse(&frame[ethernet::HEADER_LENGTH..]).unwrap()
}

/// A key that gives connections to shards.
fn flow_key() -> crate::tcp::FlowKey {
    crate::tcp::FlowKey::new(core::array::from_fn(|index| {
        (index as u8).wrapping_mul(0x9D)
    }))
}

#[cfg(feature = "ipv4")]
#[test]
fn answers_arp_for_its_address_and_learns_the_requester() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    stack.receive(
        &arp_frame(
            true,
            (PEER, PEER_ADDRESS),
            OUR_ADDRESS,
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut wakers,
    );
    let reply = sent_arp(&frames.sent[0]);
    assert_eq!(
        ethernet::Header::parse(&frames.sent[0])
            .unwrap()
            .destination,
        PEER
    );
    assert!(!reply.is_request());
    assert_eq!(
        (reply.sender_mac, reply.sender_address),
        (OURS, OUR_ADDRESS)
    );
    assert_eq!(
        (reply.target_mac, reply.target_address),
        (PEER, PEER_ADDRESS)
    );
    assert_eq!(stack.neighbors.lookup(PEER_ADDRESS), Some(PEER));
    assert_eq!(stack.interface(), Some(&interface(Some(GATEWAY))));
}

#[cfg(feature = "ipv4")]
#[test]
fn ignores_what_is_not_for_it() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let other = Address([10, 77, 0, 3]);
    stack.receive(
        &arp_frame(true, (PEER, PEER_ADDRESS), other, MacAddress::BROADCAST),
        0,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(
        stack.neighbors.lookup(PEER_ADDRESS),
        None,
        "not learned from requests for others"
    );
    stack.receive(
        &arp_frame(
            true,
            (PEER, PEER_ADDRESS),
            OUR_ADDRESS,
            MacAddress([2, 0, 0, 0, 0, 9]),
        ),
        0,
        &mut frames,
        &mut wakers,
    );
    stack.receive(
        &arp_frame(true, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS)[..30],
        0,
        &mut frames,
        &mut wakers,
    );
    stack.receive(&[0; 10], 0, &mut frames, &mut wakers);
    let mut ipv6 = echo_request(OUR_ADDRESS);
    ipv6[12..14].copy_from_slice(&[0x86, 0xDD]);
    stack.receive(&ipv6, 0, &mut frames, &mut wakers);
    stack.receive(&echo_request(other), 0, &mut frames, &mut wakers);
    stack.receive(
        &echo_request(OUR_ADDRESS)[..20],
        0,
        &mut frames,
        &mut wakers,
    );
    stack.receive(
        &echo_request(Address::BROADCAST),
        0,
        &mut frames,
        &mut wakers,
    );
    let mut tcp = echo_request(OUR_ADDRESS);
    tcp[14 + 9] = ipv4::PROTOCOL_TCP;
    tcp[14 + 10..14 + 12].copy_from_slice(&[0, 0]);
    let sum = crate::checksum::checksum(&tcp[14..34]);
    tcp[14 + 10..14 + 12].copy_from_slice(&sum.to_be_bytes());
    stack.receive(&tcp, 0, &mut frames, &mut wakers);
    let mut corrupt_udp = udp_frame(socket_address(OUR_ADDRESS, 7), b"x");
    *corrupt_udp.last_mut().unwrap() ^= 1;
    stack.receive(&corrupt_udp, 0, &mut frames, &mut wakers);
    assert!(frames.sent.is_empty());
    assert!(wakers.is_empty());
    // Without an interface, nothing arrives.
    let mut loopback_only = Stack::new(None);
    loopback_only.receive(&echo_request(OUR_ADDRESS), 0, &mut frames, &mut wakers);
    loopback_only.poll(RETRY_INTERVAL, &mut frames);
    assert!(frames.sent.is_empty());
}

#[cfg(feature = "ipv4")]
#[test]
fn answers_ping() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    stack.receive(&echo_request(OUR_ADDRESS), 0, &mut frames, &mut Vec::new());
    let (destination, header) = sent_ipv4(&frames.sent[0]);
    assert_eq!(destination, PEER);
    assert_eq!(
        (header.source, header.destination, header.protocol),
        (OUR_ADDRESS, PEER_ADDRESS, ipv4::PROTOCOL_ICMP)
    );
    let message = &frames.sent[0][34..];
    assert_eq!(message[0], icmp::ECHO_REPLY);
    assert_eq!(&message[8..], b"ping");
    // A corrupt request is not answered.
    let mut corrupt = echo_request(OUR_ADDRESS);
    corrupt[40] ^= 1;
    stack.receive(&corrupt, 0, &mut frames, &mut Vec::new());
    assert_eq!(frames.sent.len(), 1);
}

#[cfg(feature = "ipv4")]
#[test]
fn delivers_over_loopback() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (sender, sender_address) = bound(&mut stack, loopback(0));
    let (receiver, receiver_address) = bound(&mut stack, loopback(0));
    let (counter, waker) = waker();
    assert_eq!(stack.poll_receive(receiver, &waker), Ok(None));
    let mut wakers = Vec::new();
    let sent = stack.send_udp(
        sender,
        Some(receiver_address),
        &[b"he", b"llo"],
        false,
        0,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(sent, Ok(5));
    assert!(frames.sent.is_empty(), "loopback needs no device");
    wakers.into_iter().for_each(Waker::wake);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    let datagram = stack.poll_receive(receiver, &waker).unwrap().unwrap();
    assert_eq!(datagram.source, sender_address);
    assert_eq!(datagram.payload, b"hello");
    assert_eq!(
        stack.take_received(receiver).unwrap().unwrap().payload,
        b"hello"
    );
    assert_eq!(stack.take_received(receiver), Ok(None));
    assert_eq!(stack.local_address(sender), Ok(Some(sender_address)));
}

#[cfg(feature = "ipv4")]
#[test]
fn chooses_source_addresses_for_wildcard_bindings() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let (sender, sender_address) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    let (receiver, receiver_address) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    for destination in [
        loopback(receiver_address.port()),
        socket_address(OUR_ADDRESS, receiver_address.port()),
    ] {
        stack
            .send_udp(
                sender,
                Some(destination),
                &[b"x"],
                false,
                0,
                &mut frames,
                &mut Vec::new(),
            )
            .unwrap();
        let datagram = stack.take_received(receiver).unwrap().unwrap();
        assert_eq!(
            datagram.source,
            SocketAddr::new(destination.ip(), sender_address.port()),
            "to {destination}"
        );
    }
    assert!(frames.sent.is_empty());
}

#[cfg(feature = "ipv4")]
#[test]
fn binds_unbound_senders_and_counts_undelivered_datagrams() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let sender = stack.open_udp();
    stack
        .send_udp(
            sender,
            Some(loopback(7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
        .unwrap();
    let local = stack.local_address(sender).unwrap().unwrap();
    assert!(local.ip().is_unspecified() && EPHEMERAL_PORTS.contains(&local.port()));
    assert_eq!(stack.dropped, 1, "nothing listens on port 7");
}

#[cfg(feature = "ipv4")]
#[test]
fn rejects_unreachable_and_oversized_datagrams() {
    let mut frames = Frames::default();
    let mut loopback_only = Stack::new(None);
    let sender = loopback_only.open_udp();
    let large = vec![0; DATAGRAM_LIMIT + 1];
    assert_eq!(
        loopback_only.send_udp(
            sender,
            Some(loopback(7)),
            &[&large],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::MessageTooLong)
    );
    assert_eq!(
        loopback_only.send_udp(
            sender,
            Some(socket_address(PEER_ADDRESS, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::Unreachable),
        "no interface"
    );
    let unbound = loopback_only.open_udp();
    assert_eq!(
        loopback_only.bind_udp(unbound, socket_address(OUR_ADDRESS, 7)),
        Err(Error::AddressNotAvailable)
    );

    let mut stack = Stack::new(Some(interface(None)));
    let (local, _) = bound(&mut stack, loopback(0));
    assert_eq!(
        stack.send_udp(
            local,
            Some(socket_address(PEER_ADDRESS, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::Unreachable),
        "from a loopback address"
    );
    let sender = stack.open_udp();
    let off_link = socket_address(Address([192, 0, 2, 1]), 7);
    assert_eq!(
        stack.send_udp(
            sender,
            Some(off_link),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::Unreachable),
        "no gateway"
    );
    let mtu = vec![0; MTU - PAYLOAD_OFFSET + 1];
    assert_eq!(
        stack.send_udp(
            sender,
            Some(socket_address(PEER_ADDRESS, 7)),
            &[&mtu],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::MessageTooLong)
    );
    let unrouted = stack.open_udp();
    assert_eq!(
        stack.send_udp(
            unrouted,
            Some(off_link),
            &[b"x"],
            true,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::Unreachable)
    );

    let mut routed = routed_stack();
    let sender = routed.open_udp();
    assert_eq!(
        routed.send_udp(
            sender,
            Some(off_link),
            &[b"x"],
            true,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::Unreachable),
        "dont_route ignores the gateway"
    );
    routed.close_udp(sender).unwrap();
    assert_eq!(
        routed.send_udp(
            sender,
            Some(loopback(7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::InvalidSocket)
    );
    assert!(frames.sent.is_empty());
}

#[cfg(feature = "ipv4")]
#[test]
fn resolves_neighbors_before_sending() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let (sender, _) = bound(&mut stack, socket_address(OUR_ADDRESS, 4000));
    let destination = socket_address(PEER_ADDRESS, 7);
    for payload in [&b"first"[..], b"second"] {
        assert_eq!(
            stack.send_udp(
                sender,
                Some(destination),
                &[payload],
                false,
                0,
                &mut frames,
                &mut Vec::new()
            ),
            Ok(payload.len())
        );
    }
    assert_eq!(frames.sent.len(), 1, "one request for both packets");
    let request = sent_arp(&frames.sent[0]);
    assert!(request.is_request());
    assert_eq!(
        (request.sender_address, request.target_address),
        (OUR_ADDRESS, PEER_ADDRESS)
    );
    assert_eq!(stack.next_deadline(), Some(RETRY_INTERVAL));
    // The reply releases the held packets, addressed to the peer.
    stack.receive(
        &arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), 3);
    for (frame, payload) in frames.sent[1..].iter().zip([&b"first"[..], b"second"]) {
        let (mac, header) = sent_ipv4(frame);
        assert_eq!(
            (mac, header.source, header.destination),
            (PEER, OUR_ADDRESS, PEER_ADDRESS)
        );
        let (udp, data) =
            udp::Header::parse(v4(header.source), v4(header.destination), &frame[34..]).unwrap();
        assert_eq!(
            (udp.source_port, udp.destination_port, data),
            (4000, 7, payload)
        );
    }
    // Now known, the neighbor is sent to directly.
    stack
        .send_udp(
            sender,
            Some(destination),
            &[b"third"],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
        .unwrap();
    assert_eq!(sent_ipv4(&frames.sent[3]).0, PEER);
    assert_eq!(
        stack.next_deadline(),
        Some(LIFETIME),
        "the learned neighbor expires unless refreshed"
    );
}

#[cfg(feature = "ipv4")]
#[test]
fn routes_through_the_gateway_and_broadcasts_directly() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let sender = stack.open_udp();
    stack
        .send_udp(
            sender,
            Some(socket_address(Address([192, 0, 2, 1]), 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
        .unwrap();
    assert_eq!(sent_arp(&frames.sent[0]).target_address, GATEWAY);
    // A reply from a neighbor being resolved is learned even though it is not addressed to this host's request.
    stack.receive(
        &arp_frame(false, (ROUTER, GATEWAY), OUR_ADDRESS, OURS),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    let (mac, header) = sent_ipv4(&frames.sent[1]);
    assert_eq!((mac, header.destination), (ROUTER, Address([192, 0, 2, 1])));
    for broadcast in [Address::BROADCAST, Address([10, 77, 0, 255])] {
        stack
            .send_udp(
                sender,
                Some(socket_address(broadcast, 7)),
                &[b"x"],
                false,
                0,
                &mut frames,
                &mut Vec::new(),
            )
            .unwrap();
        let (mac, header) = sent_ipv4(frames.sent.last().unwrap());
        assert_eq!(
            (mac, header.destination, header.source),
            (MacAddress::BROADCAST, broadcast, OUR_ADDRESS)
        );
    }
}

#[cfg(feature = "ipv4")]
#[test]
fn refreshes_known_neighbors_and_ignores_unknown_ones() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    // A gratuitous reply from a stranger, with nothing being resolved, is not learned.
    stack.receive(
        &arp_frame(
            false,
            (PEER, PEER_ADDRESS),
            PEER_ADDRESS,
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.neighbors.lookup(PEER_ADDRESS), None);
    stack.neighbors.learn(PEER_ADDRESS, PEER, 0);
    let moved = MacAddress([2, 0, 0, 0, 0, 2]);
    stack.receive(
        &arp_frame(
            false,
            (moved, PEER_ADDRESS),
            PEER_ADDRESS,
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(
        stack.neighbors.lookup(PEER_ADDRESS),
        Some(moved),
        "a known neighbor's new address is learned"
    );
    assert!(frames.sent.is_empty());
}

#[cfg(feature = "ipv4")]
#[test]
fn asks_again_on_its_timer() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let sender = stack.open_udp();
    stack
        .send_udp(
            sender,
            Some(socket_address(PEER_ADDRESS, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
        .unwrap();
    stack.poll(RETRY_INTERVAL - 1, &mut frames);
    assert_eq!(frames.sent.len(), 1);
    for attempt in 1..ATTEMPTS {
        stack.poll(u64::from(attempt) * RETRY_INTERVAL, &mut frames);
    }
    assert_eq!(frames.sent.len(), ATTEMPTS as usize);
    assert!(
        frames
            .sent
            .iter()
            .all(|frame| sent_arp(frame).target_address == PEER_ADDRESS)
    );
}

#[cfg(feature = "ipv4")]
#[test]
fn receives_datagrams_from_the_device() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let (receiver, _) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 7));
    let (_, waker) = waker();
    stack.poll_receive(receiver, &waker).unwrap();
    let mut wakers = Vec::new();
    stack.receive(
        &udp_frame(socket_address(OUR_ADDRESS, 7), b"to us"),
        0,
        &mut frames,
        &mut wakers,
    );
    stack.receive(
        &udp_frame(socket_address(Address([10, 77, 0, 255]), 7), b"to all"),
        0,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(wakers.len(), 1, "the reader was waiting for the first");
    for payload in [&b"to us"[..], b"to all"] {
        let datagram = stack.take_received(receiver).unwrap().unwrap();
        assert_eq!(
            (datagram.source, datagram.payload.as_slice()),
            (socket_address(PEER_ADDRESS, 9), payload)
        );
    }
    stack.receive(
        &udp_frame(socket_address(OUR_ADDRESS, 8), b"nobody"),
        0,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(stack.dropped, 1);
    assert!(frames.sent.is_empty());
}

#[cfg(feature = "ipv4")]
#[test]
fn reports_a_full_transmit_queue_without_dropping() {
    let mut stack = routed_stack();
    let mut frames = Frames {
        full: true,
        ..Frames::default()
    };
    stack.neighbors.learn(PEER_ADDRESS, PEER, 0);
    let sender = stack.open_udp();
    assert_eq!(
        stack.send_udp(
            sender,
            Some(socket_address(PEER_ADDRESS, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::QueueFull)
    );
    assert_eq!(stack.dropped, 0);
}

#[cfg(feature = "ipv4")]
#[test]
fn closing_wakes_readers() {
    let mut stack = Stack::new(None);
    let (id, _) = bound(&mut stack, loopback(0));
    let (_, waker) = waker();
    stack.poll_receive(id, &waker).unwrap();
    assert_eq!(stack.close_udp(id).unwrap().len(), 1);
    assert_eq!(stack.poll_receive(id, &waker), Err(Error::InvalidSocket));
}

#[cfg(feature = "ipv4")]
#[test]
fn reports_exhausted_ports_when_binding_a_sender() {
    let mut stack = Stack::new(None);
    for _ in EPHEMERAL_PORTS {
        bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    }
    let sender = stack.open_udp();
    let result = stack.send_udp(
        sender,
        Some(loopback(7)),
        &[b"x"],
        false,
        0,
        &mut Frames::default(),
        &mut Vec::new(),
    );
    assert_eq!(result, Err(Error::PortsExhausted));
    assert_eq!(
        stack.connect_udp(sender, loopback(7)),
        Err(Error::PortsExhausted)
    );
}

#[cfg(feature = "ipv4")]
#[test]
fn learns_only_from_requests_for_it_or_about_known_neighbors() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let sender = stack.open_udp();
    stack
        .send_udp(
            sender,
            Some(socket_address(PEER_ADDRESS, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
        .unwrap();
    // While resolving the peer, a request between two other hosts teaches nothing.
    let stranger = Address([10, 77, 0, 9]);
    stack.receive(
        &arp_frame(
            true,
            (ROUTER, stranger),
            Address([10, 77, 0, 8]),
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(!stack.neighbors.contains(stranger));
    // Requests for this host from impossible senders teach nothing either.
    for impossible in [
        Address([0, 0, 0, 0]),
        OUR_ADDRESS,
        Address([10, 77, 0, 255]),
        Address([192, 0, 2, 1]),
        Address([127, 0, 0, 1]),
    ] {
        stack.receive(
            &arp_frame(
                true,
                (ROUTER, impossible),
                OUR_ADDRESS,
                MacAddress::BROADCAST,
            ),
            0,
            &mut frames,
            &mut Vec::new(),
        );
        assert!(!stack.neighbors.contains(impossible), "{impossible}");
    }
    // The gateway may be off the network, as with /32 addresses.
    let mut host = Stack::new(Some(Interface {
        address: Cidr {
            address: OUR_ADDRESS,
            prefix: 32,
        },
        ..interface(Some(GATEWAY))
    }));
    host.receive(
        &arp_frame(true, (ROUTER, GATEWAY), OUR_ADDRESS, MacAddress::BROADCAST),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(host.neighbors.lookup(GATEWAY), Some(ROUTER));
}

#[cfg(feature = "ipv4")]
#[test]
fn forgets_neighbors_not_heard_from() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    stack.receive(
        &arp_frame(
            true,
            (PEER, PEER_ADDRESS),
            OUR_ADDRESS,
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.next_deadline(), Some(LIFETIME));
    stack.poll(LIFETIME, &mut frames);
    assert!(!stack.neighbors().contains(PEER_ADDRESS));
}

#[cfg(feature = "ipv4")]
#[test]
fn drops_packets_from_impossible_sources() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let (receiver, _) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 7));
    for source in [
        Address([127, 0, 0, 1]),
        OUR_ADDRESS,
        Address::BROADCAST,
        Address([10, 77, 0, 255]),
        Address([224, 0, 0, 1]),
        Address([0, 0, 0, 0]),
    ] {
        let mut frame = vec![0; ethernet::HEADER_LENGTH + PAYLOAD_OFFSET + 1];
        ethernet::Header {
            destination: OURS,
            source: PEER,
            kind: ethernet::TYPE_IPV4,
        }
        .write(&mut frame);
        write_udp_packet(
            &mut frame[ethernet::HEADER_LENGTH..],
            socket_address(source, 9),
            socket_address(OUR_ADDRESS, 7),
            &[b"x"],
            false,
        );
        stack.receive(&frame, 0, &mut frames, &mut Vec::new());
    }
    assert_eq!(stack.take_received(receiver), Ok(None));
    assert_eq!(stack.dropped, 6);
    assert!(frames.sent.is_empty());
}

#[cfg(feature = "ipv4")]
#[test]
fn has_no_broadcast_address_on_point_to_point_networks() {
    let mut frames = Frames::default();
    // A /32 address is not its own broadcast address: pings to it are answered.
    let mut host = Stack::new(Some(Interface {
        address: Cidr {
            address: OUR_ADDRESS,
            prefix: 32,
        },
        ..interface(Some(GATEWAY))
    }));
    host.receive(&echo_request(OUR_ADDRESS), 0, &mut frames, &mut Vec::new());
    assert_eq!(frames.sent.len(), 1);
    // On a /31 network the other address is the peer, resolved with ARP, not broadcast.
    let mut link = Stack::new(Some(Interface {
        address: Cidr {
            address: OUR_ADDRESS,
            prefix: 31,
        },
        ..interface(None)
    }));
    let sender = link.open_udp();
    link.send_udp(
        sender,
        Some(socket_address(Address([10, 77, 0, 3]), 7)),
        &[b"x"],
        false,
        0,
        &mut frames,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(
        sent_arp(&frames.sent[1]).target_address,
        Address([10, 77, 0, 3])
    );
}

#[cfg(feature = "ipv4")]
#[test]
fn treats_the_unspecified_destination_as_this_host_and_rejects_port_zero() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (receiver, receiver_address) = bound(&mut stack, loopback(0));
    let sender = stack.open_udp();
    let unspecified = v4_socket(Ipv4Addr::UNSPECIFIED, receiver_address.port());
    assert_eq!(
        stack.send_udp(
            sender,
            Some(unspecified),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Ok(1)
    );
    assert_eq!(
        stack.take_received(receiver).unwrap().unwrap().payload,
        b"x"
    );
    assert_eq!(
        stack.send_udp(
            sender,
            Some(loopback(0)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::InvalidDestination)
    );
}

#[cfg(feature = "ipv4")]
#[test]
fn counts_every_dropped_packet() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let sender = stack.open_udp();
    for _ in 0..=crate::neighbors::PENDING_LIMIT {
        stack
            .send_udp(
                sender,
                Some(socket_address(PEER_ADDRESS, 7)),
                &[b"x"],
                false,
                0,
                &mut frames,
                &mut Vec::new(),
            )
            .unwrap();
    }
    assert_eq!(stack.dropped, 1, "beyond the pending limit");
    // The reply arrives with no transmit buffer for the held packets.
    let mut full = Frames {
        full: true,
        ..Frames::default()
    };
    stack.receive(
        &arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        0,
        &mut full,
        &mut Vec::new(),
    );
    assert_eq!(stack.dropped, 1 + crate::neighbors::PENDING_LIMIT as u64);
    // Packets for a neighbor that never answers are dropped when it is given up.
    let absent = socket_address(Address([10, 77, 0, 99]), 7);
    stack
        .send_udp(
            sender,
            Some(absent),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut Vec::new(),
        )
        .unwrap();
    for attempt in 1..=ATTEMPTS {
        stack.poll(u64::from(attempt) * RETRY_INTERVAL, &mut frames);
    }
    assert_eq!(stack.dropped, 2 + crate::neighbors::PENDING_LIMIT as u64);
}

#[cfg(feature = "ipv4")]
#[test]
fn manages_waiting_readers() {
    let mut stack = Stack::new(None);
    stack.seed_ephemeral_ports(7);
    let (first, local) = bound(&mut stack, loopback(0));
    assert!(EPHEMERAL_PORTS.contains(&local.port()));
    let (_, waker) = waker();
    stack.poll_receive(first, &waker).unwrap();
    assert_eq!(stack.waiters(first), Ok(1));
    stack.forget_waiter(first, &waker);
    assert_eq!(stack.waiters(first), Ok(0));
    stack.poll_receive(first, &waker).unwrap();
    assert_eq!(stack.take_all_waiters().len(), 1);
}

#[cfg(feature = "ipv4")]
#[test]
fn learns_only_unicast_link_addresses_not_its_own() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    for mac in [
        MacAddress::BROADCAST,
        MacAddress([1, 0, 0x5E, 0, 0, 1]),
        MacAddress([0; 6]),
        OURS,
    ] {
        stack.receive(
            &arp_frame(
                true,
                (mac, PEER_ADDRESS),
                OUR_ADDRESS,
                MacAddress::BROADCAST,
            ),
            0,
            &mut frames,
            &mut Vec::new(),
        );
        assert!(!stack.neighbors().contains(PEER_ADDRESS), "{mac}");
    }
    assert!(frames.sent.is_empty(), "and nothing is answered");
    // An unsolicited reply addressed to this host teaches, as RFC 826 allows.
    stack.receive(
        &arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.neighbors().lookup(PEER_ADDRESS), Some(PEER));
}

#[cfg(feature = "ipv4")]
#[test]
fn ignores_a_family_turned_off() {
    // IPv4 off: the interface has no IPv4 address, as before DHCP's lease, but answers nothing, takes no broadcasts, and sends none.
    let mut stack = Stack::new(Some(Interface {
        address: Cidr::UNSPECIFIED,
        gateway: None,
        ..interface(None)
    }));
    stack.turn_off(true, false);
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let (receiver, _) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 7));
    let unspecified = Address([0; 4]);
    stack.receive(&echo_request(unspecified), 0, &mut frames, &mut wakers);
    stack.receive(
        &arp_frame(
            true,
            (PEER, PEER_ADDRESS),
            unspecified,
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
        &mut wakers,
    );
    stack.learn(
        &arp_frame(
            true,
            (PEER, PEER_ADDRESS),
            unspecified,
            MacAddress::BROADCAST,
        ),
        0,
        &mut frames,
    );
    stack.receive(
        &udp_frame(socket_address(Address::BROADCAST, 7), b"x"),
        0,
        &mut frames,
        &mut wakers,
    );
    assert!(frames.sent.is_empty());
    assert_eq!(stack.take_received(receiver), Ok(None));
    assert!(!stack.neighbors().contains(PEER_ADDRESS));
    assert_eq!(
        stack.send_udp(
            receiver,
            Some(socket_address(Address::BROADCAST, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut wakers
        ),
        Err(Error::Unreachable)
    );
    // Loopback keeps it.
    assert_eq!(
        stack.send_udp(
            receiver,
            Some(loopback(7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut wakers
        ),
        Ok(1)
    );
    assert!(stack.take_received(receiver).unwrap().is_some());
    // Its frames are not handed to other shards.
    stack.set_shard(1, 4);
    let arp = arp_frame(true, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS);
    assert_eq!(stack.steer(&arp), Steering::Here);
    // IPv6 off: neighbor discovery and pings go unanswered, and are not handed on.
    let mut stack = Stack::new(Some(interface(None)));
    stack.turn_off(false, true);
    stack.set_shard(1, 4);
    let solicitation = self::ipv6::solicitation_frame();
    assert_eq!(stack.steer(&solicitation), Steering::Here);
    stack.receive(&solicitation, 0, &mut frames, &mut wakers);
    stack.learn(&solicitation, 0, &mut frames);
    assert!(frames.sent.is_empty());
    let socket = stack.open_udp();
    let remote = SocketAddr::new(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1).into(), 7);
    assert_eq!(
        stack.send_udp(
            socket,
            Some(remote),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut wakers
        ),
        Err(Error::Unreachable)
    );
}
