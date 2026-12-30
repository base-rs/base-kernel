// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! UDP and TCP over IPv6: routing to neighbors and through routers, loopback, dual-stack sockets, segmentation offload, and steering between shards.

#[cfg(feature = "ipv4")]
use super::super::tcp::tcp_frame;
use super::*;
use crate::tcp::{Flags, Header};

/// A host on the advertised prefix, and one beyond it, reached through the router.
const PEER_GLOBAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 1, 0, 0, 0, 0, 2);
const REMOTE: Ipv6Addr = Ipv6Addr::new(0x2001, 0xDB8, 2, 0, 0, 0, 0, 9);

fn at(ip: Ipv6Addr, port: u16) -> SocketAddr {
    SocketAddr::new(ip.into(), port)
}

/// A stack with its link-local address and an address in the advertised prefix, and the router, whose link address it knows; and the time.
fn routed() -> (Stack, u64) {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    let advertisement = router_advertisement(Prefix::new(GLOBAL, 64));
    stack.receive(&advertisement, now, &mut frames, &mut Vec::new());
    advance(&mut stack);
    let (_, now) = advance(&mut stack);
    assert!(stack.ipv6().has(GLOBAL));
    (stack, now)
}

/// Teach `stack` that the peer on the prefix is at `PEER`, by a solicitation from it.
fn meet_peer(stack: &mut Stack, now: u64) {
    let asking = solicitation(PEER_GLOBAL, GLOBAL, Some(PEER));
    stack.receive(&asking, now, &mut Frames::default(), &mut Vec::new());
    assert_eq!(stack.ipv6_neighbors().lookup(PEER_GLOBAL), Some(PEER));
}

/// A frame of an IPv6 packet carrying `segment`, of protocol `next`, from the peer at `source` to `destination`.
fn frame6(source: Ipv6Addr, destination: Ipv6Addr, next: u8, segment: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ethernet::HEADER_LENGTH + ipv6::HEADER_LENGTH];
    ethernet::Header {
        destination: OURS,
        source: PEER,
        kind: ethernet::TYPE_IPV6,
    }
    .write(&mut frame);
    ipv6::Header {
        payload_length: segment.len(),
        next,
        hop_limit: 64,
        source,
        destination,
    }
    .write(&mut frame[ethernet::HEADER_LENGTH..]);
    frame.extend_from_slice(segment);
    frame
}

/// A UDP datagram of `payload` from `source` to `destination`, in a frame from the peer.
fn udp6(source: SocketAddr, destination: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut segment = vec![0; udp::HEADER_LENGTH];
    segment.extend_from_slice(payload);
    udp::Header {
        source_port: source.port(),
        destination_port: destination.port(),
    }
    .write(&mut segment, source.ip(), destination.ip());
    let (IpAddr::V6(from), IpAddr::V6(to)) = (source.ip(), destination.ip()) else {
        panic!("IPv6 addresses");
    };
    frame6(from, to, ipv6::NEXT_UDP, &segment)
}

/// A TCP segment with `header` from the peer on the prefix to this host's address in it.
fn tcp6(header: &Header) -> Vec<u8> {
    let mut segment = vec![0; header.length()];
    header.write(
        &mut segment,
        PEER_GLOBAL.into(),
        GLOBAL.into(),
        &[] as &[&[u8]],
    );
    frame6(PEER_GLOBAL, GLOBAL, ipv6::NEXT_TCP, &segment)
}

/// A sent frame's link destination, its IPv6 header, and its payload.
fn sent6(frame: &[u8]) -> (MacAddress, ipv6::Header, Vec<u8>) {
    let ethernet = ethernet::Header::parse(frame).expect("Ethernet");
    assert_eq!(ethernet.kind, ethernet::TYPE_IPV6);
    let packet = &frame[ethernet::HEADER_LENGTH..];
    let header = ipv6::Header::parse(packet).expect("IPv6");
    (
        ethernet.destination,
        header,
        header.payload(packet).to_vec(),
    )
}

/// A sent UDP datagram's link destination, addresses and payload, its checksum verified.
fn sent_udp6(frame: &[u8]) -> (MacAddress, SocketAddr, SocketAddr, Vec<u8>) {
    let (mac, header, segment) = sent6(frame);
    assert_eq!(header.next, ipv6::NEXT_UDP);
    let (source, destination) = (header.source.into(), header.destination.into());
    let (udp, payload) = udp::Header::parse(source, destination, &segment).expect("checksum");
    (
        mac,
        SocketAddr::new(source, udp.source_port),
        SocketAddr::new(destination, udp.destination_port),
        payload.to_vec(),
    )
}

/// A sent TCP segment's link destination and header, its checksum verified.
fn sent_tcp6(frame: &[u8]) -> (MacAddress, ipv6::Header, Header) {
    let (mac, header, segment) = sent6(frame);
    assert_eq!(header.next, ipv6::NEXT_TCP);
    let (tcp, _) =
        Header::parse(header.source.into(), header.destination.into(), &segment).expect("checksum");
    (mac, header, tcp)
}

#[test]
fn sends_and_receives_udp_over_ipv6() {
    let (mut stack, now) = routed();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let socket = stack.open_udp();
    stack
        .bind_udp(socket, at(Ipv6Addr::UNSPECIFIED, 7))
        .unwrap();
    // Received from a peer on the prefix.
    let query = udp6(at(PEER_GLOBAL, 9), at(GLOBAL, 7), b"query");
    stack.receive(&query, now, &mut frames, &mut wakers);
    let datagram = stack.take_received(socket).unwrap().unwrap();
    assert_eq!(
        (datagram.source, &datagram.payload[..]),
        (at(PEER_GLOBAL, 9), &b"query"[..])
    );
    // Answered: held while the peer is asked for, from this host's address in the prefix, and sent when it answers, with its checksum.
    let sent = stack.send_udp(
        socket,
        Some(at(PEER_GLOBAL, 9)),
        &[b"reply"],
        false,
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(sent, Ok(5));
    let (mac, header, message) = sent_icmp(&frames.sent[0]);
    let group = ipv6::solicited_node(PEER_GLOBAL);
    assert_eq!(
        (mac, header.source, header.destination),
        (ipv6::multicast_mac(group), GLOBAL, group)
    );
    assert_eq!(
        message,
        Message::NeighborSolicitation {
            target: PEER_GLOBAL,
            source_link: Some(OURS)
        }
    );
    frames.sent.clear();
    let answer = advertisement(PEER_GLOBAL, PEER, GLOBAL);
    stack.receive(&answer, now, &mut frames, &mut wakers);
    assert_eq!(
        sent_udp6(&frames.sent[0]),
        (PEER, at(GLOBAL, 7), at(PEER_GLOBAL, 9), b"reply".to_vec())
    );
    // Then at once, its checksum completed by the device.
    frames.sent.clear();
    stack
        .send_udp(
            socket,
            Some(at(PEER_GLOBAL, 9)),
            &[b"again"],
            false,
            now,
            &mut frames,
            &mut wakers,
        )
        .unwrap();
    assert_eq!(sent_udp6(&frames.sent[0]).3, b"again");
    // Beyond the prefix, through the router; to a group, at its multicast link address; and not beyond the link with `dont_route`.
    frames.sent.clear();
    stack
        .send_udp(
            socket,
            Some(at(REMOTE, 53)),
            &[b"far"],
            false,
            now,
            &mut frames,
            &mut wakers,
        )
        .unwrap();
    stack
        .send_udp(
            socket,
            Some(at(ipv6::ALL_NODES, 9)),
            &[b"all"],
            false,
            now,
            &mut frames,
            &mut wakers,
        )
        .unwrap();
    assert_eq!(sent_udp6(&frames.sent[0]).0, ROUTER);
    let (mac, source, _, _) = sent_udp6(&frames.sent[1]);
    assert_eq!(
        (mac, source.ip()),
        (ipv6::multicast_mac(ipv6::ALL_NODES), GLOBAL.into())
    );
    assert_eq!(
        stack.send_udp(
            socket,
            Some(at(REMOTE, 53)),
            &[b"far"],
            true,
            now,
            &mut frames,
            &mut wakers
        ),
        Err(Error::Unreachable)
    );
    assert_eq!(
        stack.send_udp(
            socket,
            Some(at(PEER_GLOBAL, 9)),
            &[b"near"],
            true,
            now,
            &mut frames,
            &mut wakers
        ),
        Ok(4)
    );
    // What fits IPv6's frame, after its longer header.
    let largest = vec![0; MTU - ipv6::HEADER_LENGTH - udp::HEADER_LENGTH];
    assert_eq!(
        stack.send_udp(
            socket,
            Some(at(REMOTE, 53)),
            &[&largest],
            false,
            now,
            &mut frames,
            &mut wakers
        ),
        Ok(largest.len())
    );
    assert_eq!(
        stack.send_udp(
            socket,
            Some(at(REMOTE, 53)),
            &[&largest, b"x"],
            false,
            now,
            &mut frames,
            &mut wakers
        ),
        Err(Error::MessageTooLong)
    );
    // A full device.
    let mut full = Frames {
        full: true,
        ..Frames::default()
    };
    assert_eq!(
        stack.send_udp(
            socket,
            Some(at(REMOTE, 53)),
            &[b"far"],
            false,
            now,
            &mut full,
            &mut wakers
        ),
        Err(Error::QueueFull)
    );
}

#[test]
fn drops_udp_that_ipv6_does_not_allow() {
    let (mut stack, now) = routed();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let socket = stack.open_udp();
    stack
        .bind_udp(socket, at(Ipv6Addr::UNSPECIFIED, 7))
        .unwrap();
    // Without a checksum, which IPv6 requires.
    let mut unchecked = udp6(at(PEER_GLOBAL, 9), at(GLOBAL, 7), b"x");
    let checksum = ethernet::HEADER_LENGTH + ipv6::HEADER_LENGTH + udp::CHECKSUM_OFFSET;
    unchecked[checksum..checksum + 2].copy_from_slice(&[0, 0]);
    let dropped = stack.dropped;
    stack.receive(&unchecked, now, &mut frames, &mut wakers);
    assert_eq!(stack.dropped, dropped + 1);
    // From the unspecified address, which nothing could answer; or to a group.
    let unspecified = udp6(at(Ipv6Addr::UNSPECIFIED, 9), at(GLOBAL, 7), b"x");
    stack.receive(&unspecified, now, &mut frames, &mut wakers);
    let grouped = udp6(at(PEER_GLOBAL, 9), at(ipv6::ALL_NODES, 7), b"x");
    stack.receive(&grouped, now, &mut frames, &mut wakers);
    // To another protocol.
    let other = frame6(PEER_GLOBAL, GLOBAL, 50, &[0; 8]);
    stack.receive(&other, now, &mut frames, &mut wakers);
    // From an IPv4-mapped address, posing as an IPv4 host.
    let posing = Ipv4Addr::new(10, 0, 0, 5).to_ipv6_mapped();
    let dropped = stack.dropped;
    stack.receive(
        &udp6(at(posing, 9), at(GLOBAL, 7), b"x"),
        now,
        &mut frames,
        &mut wakers,
    );
    assert_eq!(stack.dropped, dropped + 1);
    assert_eq!(stack.take_received(socket), Ok(None));
    assert!(frames.sent.is_empty());
}

#[test]
fn sends_udp_to_itself_over_ipv6_and_keeps_families_apart() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let receiver = stack.open_udp();
    stack
        .bind_udp(receiver, at(Ipv6Addr::UNSPECIFIED, 7))
        .unwrap();
    // To loopback, and to the unspecified address, which means it.
    let sender = stack.open_udp();
    for destination in [Ipv6Addr::LOCALHOST, Ipv6Addr::UNSPECIFIED] {
        stack
            .send_udp(
                sender,
                Some(at(destination, 7)),
                &[b"here"],
                false,
                0,
                &mut frames,
                &mut wakers,
            )
            .unwrap();
        let datagram = stack.take_received(receiver).unwrap().unwrap();
        assert_eq!(datagram.source.ip(), IpAddr::from(Ipv6Addr::LOCALHOST));
    }
    // An unbound socket is bound to IPv6's wildcard, which reaches IPv4 too.
    assert_eq!(
        stack.local_address(sender).unwrap().unwrap().ip(),
        IpAddr::from(Ipv6Addr::UNSPECIFIED)
    );
    // With IPv4: its loopback reached from IPv6's wildcard; and a socket bound to IPv4 reaches no IPv6 address.
    #[cfg(feature = "ipv4")]
    {
        stack
            .send_udp(
                sender,
                Some(loopback(7)),
                &[b"four"],
                false,
                0,
                &mut frames,
                &mut wakers,
            )
            .unwrap();
        assert_eq!(
            stack.take_received(receiver).unwrap().unwrap().source.ip(),
            IpAddr::from(Ipv4Addr::LOCALHOST)
        );
        let ipv4 = stack.open_udp();
        stack.bind_udp(ipv4, loopback(0)).unwrap();
        assert_eq!(
            stack.send_udp(
                ipv4,
                Some(at(Ipv6Addr::LOCALHOST, 7)),
                &[b"x"],
                false,
                0,
                &mut frames,
                &mut wakers
            ),
            Err(Error::Unreachable)
        );
    }
    // One bound to loopback reaches nothing beyond the host; and without an interface, nothing beyond it is reachable.
    let local = stack.open_udp();
    stack.bind_udp(local, at(Ipv6Addr::LOCALHOST, 0)).unwrap();
    assert_eq!(
        stack.send_udp(
            local,
            Some(at(REMOTE, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut wakers
        ),
        Err(Error::Unreachable)
    );
    assert_eq!(
        stack.send_udp(
            sender,
            Some(at(REMOTE, 7)),
            &[b"x"],
            false,
            0,
            &mut frames,
            &mut wakers
        ),
        Err(Error::Unreachable)
    );
    // Nor without a router, beyond the link, nor to an address not this host's.
    let (mut stack, now) = configured();
    let socket = stack.open_udp();
    assert_eq!(
        stack.send_udp(
            socket,
            Some(at(REMOTE, 7)),
            &[b"x"],
            false,
            now,
            &mut frames,
            &mut wakers
        ),
        Err(Error::Unreachable)
    );
    assert_eq!(
        stack.bind_udp(socket, at(REMOTE, 7)),
        Err(Error::AddressNotAvailable)
    );
    assert!(frames.sent.is_empty());
}

#[test]
fn connects_and_accepts_tcp_over_ipv6() {
    let (mut stack, now) = routed();
    meet_peer(&mut stack, now);
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    // A dual-stack listener answers a SYN over IPv6, offering IPv6's segment size.
    let listening = stack.tcp_open();
    stack
        .tcp_bind(listening, at(Ipv6Addr::UNSPECIFIED, 80))
        .unwrap();
    stack.tcp_listen(listening, 8).unwrap();
    stack.receive(&tcp6(&syn(80)), now, &mut frames, &mut wakers);
    let (mac, header, answer) = sent_tcp6(&frames.sent[0]);
    assert_eq!(
        (mac, header.source, header.destination),
        (PEER, GLOBAL, PEER_GLOBAL)
    );
    assert_eq!(answer.flags, Flags::SYN | Flags::ACK);
    assert_eq!(answer.options.maximum_segment_size, Some(1440));
    assert!(stack.has_tcp_connection(at(GLOBAL, 80), at(PEER_GLOBAL, PEER_PORT)));
    // And one over IPv4.
    #[cfg(feature = "ipv4")]
    {
        stack.receive(&tcp_frame(&syn(80), &[]), now, &mut frames, &mut wakers);
        assert!(stack.has_tcp_connection(
            socket_address(OUR_ADDRESS, 80),
            socket_address(PEER_ADDRESS, PEER_PORT)
        ));
    }
    // Connecting beyond the prefix: through the router, from this host's address in it.
    frames.sent.clear();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, at(REMOTE, 443), now, &mut frames)
        .unwrap();
    let (mac, header, opening) = sent_tcp6(&frames.sent[0]);
    assert_eq!(
        (mac, header.source, header.destination),
        (ROUTER, GLOBAL, REMOTE)
    );
    assert_eq!(opening.flags, Flags::SYN);
    assert_eq!(
        stack.tcp_local_address(client).unwrap().unwrap().ip(),
        IpAddr::from(GLOBAL)
    );
    // Over loopback, to the dual-stack listener, at once.
    let looped = stack.tcp_open();
    stack
        .tcp_connect(looped, at(Ipv6Addr::LOCALHOST, 80), now, &mut frames)
        .unwrap();
    assert_eq!(stack.tcp_connected(looped), Ok(true));
    let ours = stack.tcp_open();
    stack
        .tcp_connect(ours, at(Ipv6Addr::UNSPECIFIED, 80), now, &mut frames)
        .unwrap();
    assert_eq!(stack.tcp_connected(ours), Ok(true));
}

#[test]
fn refuses_tcp_connections_ipv6_cannot_route() {
    let (mut stack, now) = configured();
    let mut frames = Frames::default();
    // Without a router, beyond the link.
    let client = stack.tcp_open();
    assert_eq!(
        stack.tcp_connect(client, at(REMOTE, 443), now, &mut frames),
        Err(Error::Unreachable)
    );
    // From a socket bound to an IPv4 address, or to loopback.
    let (mut routed, now) = routed();
    let bound = routed.tcp_open();
    #[cfg(feature = "ipv4")]
    {
        routed
            .tcp_bind(bound, socket_address(OUR_ADDRESS, 0))
            .unwrap();
        assert_eq!(
            routed.tcp_connect(bound, at(REMOTE, 443), now, &mut frames),
            Err(Error::Unreachable)
        );
    }
    // Without IPv4, none of its addresses is this host's.
    #[cfg(not(feature = "ipv4"))]
    assert_eq!(
        routed.tcp_bind(bound, socket_address(OUR_ADDRESS, 0)),
        Err(Error::AddressNotAvailable)
    );
    let local = routed.tcp_open();
    routed.tcp_bind(local, at(Ipv6Addr::LOCALHOST, 0)).unwrap();
    assert_eq!(
        routed.tcp_connect(local, at(REMOTE, 443), now, &mut frames),
        Err(Error::Unreachable)
    );
    // Nor to an address not this host's, to bind to.
    let elsewhere = routed.tcp_open();
    assert_eq!(
        routed.tcp_bind(elsewhere, at(REMOTE, 1)),
        Err(Error::AddressNotAvailable)
    );
    assert!(frames.sent.is_empty());
}

/// A device that segments, keeping the bursts it is handed.
#[derive(Default)]
struct Bursts {
    sent: Vec<Vec<u8>>,
    bursts: Vec<(Segmentation, Vec<u8>)>,
}

impl FrameSink for Bursts {
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        let mut frame = vec![0; FRAME_LIMIT];
        if let Some(length) = write(&mut frame) {
            frame.truncate(length);
            self.sent.push(frame);
        }
        true
    }

    fn send_segmented(
        &mut self,
        segmentation: Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        let mut frame = vec![0; 70_000];
        if let Some(length) = write(&mut frame) {
            frame.truncate(length);
            self.bursts.push((segmentation, frame));
        }
        true
    }
}

#[test]
fn hands_ipv6_bursts_to_a_device_that_segments() {
    let (mut stack, now) = routed();
    meet_peer(&mut stack, now);
    stack.set_segmentation(64_000, true);
    let mut device = Bursts::default();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, at(PEER_GLOBAL, 80), now, &mut device)
        .unwrap();
    let (_, _, opening) = sent_tcp6(&device.sent[0]);
    let answer = Header {
        source_port: 80,
        destination_port: opening.source_port,
        sequence: crate::tcp::Sequence(1000),
        acknowledgment: opening.sequence + 1,
        flags: Flags::SYN | Flags::ACK,
        window: 65_535,
        options: crate::tcp::header::Options {
            maximum_segment_size: Some(1440),
            window_scale: Some(7),
            ..Default::default()
        },
    };
    let mut segment = vec![0; answer.length()];
    answer.write(
        &mut segment,
        PEER_GLOBAL.into(),
        GLOBAL.into(),
        &[] as &[&[u8]],
    );
    let frame = frame6(PEER_GLOBAL, GLOBAL, ipv6::NEXT_TCP, &segment);
    stack.receive(&frame, now, &mut device, &mut Vec::new());
    assert_eq!(stack.tcp_connected(client), Ok(true));
    stack
        .tcp_write(client, &[&vec![7; 20_000]], now, &mut device)
        .unwrap();
    let (segmentation, burst) = &device.bursts[0];
    let start = ethernet::HEADER_LENGTH + ipv6::HEADER_LENGTH;
    assert_eq!(
        *segmentation,
        Segmentation {
            start,
            offset: crate::tcp::header::CHECKSUM_OFFSET,
            headers: start + crate::tcp::header::HEADER_LENGTH,
            size: 1440,
            ipv6: true,
        }
    );
    assert!(burst.len() > start + 1440);
}

#[test]
#[should_panic(expected = "does not fit an IPv6 packet")]
fn refuses_ipv6_bursts_larger_than_a_packet() {
    Stack::default().set_segmentation(65_535 - crate::tcp::header::HEADER_LIMIT + 1, true);
}

#[test]
fn with_a_flow_key_the_bound_address_decides_the_shard() {
    let key = flow_key();
    let peer = at(PEER_GLOBAL, PEER_PORT);
    // A port that maps to different shards for this host's two addresses.
    let port = (1024..2048)
        .find(|&port| {
            key.shard(at(LINK_LOCAL, port), peer, 3) != key.shard(at(GLOBAL, port), peer, 3)
        })
        .unwrap();
    for index in 0..3 {
        let (mut stack, now) = routed();
        stack.set_shard(index, 3);
        stack.set_flow_key(key);
        // A socket bound to the wildcard address connects from the route's address, which is the global one.
        for (bound, local) in [(LINK_LOCAL, LINK_LOCAL), (Ipv6Addr::UNSPECIFIED, GLOBAL)] {
            let id = stack.tcp_open();
            stack.tcp_bind(id, at(bound, port)).unwrap();
            let expected = if key.shard(at(local, port), peer, 3) == index {
                Ok(())
            } else {
                Err(Error::AddressNotAvailable)
            };
            let connected = stack.tcp_connect(id, peer, now, &mut Frames::default());
            assert_eq!(connected, expected);
            stack.tcp_close(id, now, &mut Frames::default()).unwrap();
        }
    }
}

#[test]
fn steers_ipv6_transport_to_its_shards() {
    let (source, now) = routed();
    let mut stack = Stack::new(Some(interface(None)));
    stack.configure_ipv6(source.ipv6().clone());
    stack.set_shard(1, 4);
    let datagram = udp6(at(PEER_GLOBAL, 9), at(GLOBAL, 7), b"x");
    assert_eq!(stack.steer(&datagram), Steering::Shard(0));
    let opening = tcp6(&syn(80));
    assert_eq!(
        stack.steer(&opening),
        Steering::Connection {
            local: at(GLOBAL, 80),
            remote: at(PEER_GLOBAL, PEER_PORT),
            first: 0
        }
    );
    // Malformed, or of a kind no shard handles: here.
    assert_eq!(stack.steer(&opening[..30]), Steering::Here);
    let mut other = opening.clone();
    other[12..14].copy_from_slice(&0x88B5_u16.to_be_bytes());
    assert_eq!(stack.steer(&other), Steering::Here);
    let _ = now;
}

mod dhcpv6;

/// A frame from the peer on the prefix refusing, by ICMPv6, the datagram from `local` to `peer`.
fn refusal6(local: SocketAddr, peer: SocketAddr) -> Vec<u8> {
    let (IpAddr::V6(from), IpAddr::V6(to)) = (local.ip(), peer.ip()) else {
        panic!("IPv6 addresses");
    };
    let mut message = vec![0; 8 + ipv6::HEADER_LENGTH];
    message[..2].copy_from_slice(&icmpv6::PORT_UNREACHABLE);
    ipv6::Header {
        payload_length: udp::HEADER_LENGTH,
        next: ipv6::NEXT_UDP,
        hop_limit: 64,
        source: from,
        destination: to,
    }
    .write(&mut message[8..]);
    message.extend_from_slice(&local.port().to_be_bytes());
    message.extend_from_slice(&peer.port().to_be_bytes());
    message.extend_from_slice(&[0, 8, 0, 0]);
    let sum = ipv6::checksum(PEER_GLOBAL, GLOBAL, ipv6::NEXT_ICMP, &message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    frame6(PEER_GLOBAL, GLOBAL, ipv6::NEXT_ICMP, &message)
}

#[test]
fn hears_refusals_by_icmpv6_on_the_connected_socket() {
    let (mut stack, now) = routed();
    let mut frames = Frames::default();
    let (ours, peer) = (at(GLOBAL, 7), at(PEER_GLOBAL, 9));
    let socket = stack.open_udp();
    stack.bind_udp(socket, ours).unwrap();
    stack.connect_udp(socket, peer).unwrap();
    let (_, waker) = waker();
    assert_eq!(stack.poll_receive(socket, &waker), Ok(None));
    let mut wakers = Vec::new();
    // Of a datagram from an address not the one it came to: not heard.
    let elsewhere = refusal6(at(LINK_LOCAL, 7), peer);
    stack.receive(&elsewhere, now, &mut frames, &mut wakers);
    // Nor from a host other than the datagram's destination, such as a router on the way, though Linux hears it.
    let remote = stack.open_udp();
    stack.bind_udp(remote, at(GLOBAL, 8)).unwrap();
    stack.connect_udp(remote, at(REMOTE, 9)).unwrap();
    assert_eq!(stack.poll_receive(remote, &waker), Ok(None));
    stack.receive(
        &refusal6(at(GLOBAL, 8), at(REMOTE, 9)),
        now,
        &mut frames,
        &mut wakers,
    );
    assert!(wakers.is_empty());
    let refusal = refusal6(ours, peer);
    stack.receive(&refusal, now, &mut frames, &mut wakers);
    assert_eq!(wakers.len(), 1);
    assert_eq!(
        stack.poll_receive(socket, &waker),
        Err(Error::ConnectionRefused)
    );
    assert!(frames.sent.is_empty(), "a refusal is not answered");
    // Steered to the first shard, whose UDP sockets it concerns.
    stack.set_shard(1, 4);
    assert_eq!(stack.steer(&refusal), Steering::Shard(0));
    assert_eq!(stack.steer(&elsewhere), Steering::Shard(0));
}

#[test]
fn sends_from_no_ipv6_address_the_host_has_lost() {
    let (mut stack, now) = routed();
    let socket = stack.open_udp();
    stack
        .bind_udp(socket, at(Ipv6Addr::UNSPECIFIED, 0))
        .unwrap();
    stack.connect_udp(socket, at(PEER_GLOBAL, 9)).unwrap();
    assert_eq!(stack.local_address(socket).unwrap().unwrap().ip(), GLOBAL);
    // Autoconfiguration, in another shard, gives the address up.
    let mut configuration = stack.ipv6().clone();
    configuration
        .addresses
        .retain(|assigned| assigned.address != GLOBAL);
    stack.configure_ipv6(configuration);
    let mut frames = Frames::default();
    assert_eq!(
        stack.send_udp(
            socket,
            None,
            &[b"x"],
            false,
            now,
            &mut frames,
            &mut Vec::new()
        ),
        Err(Error::AddressNotAvailable)
    );
    assert!(frames.sent.is_empty());
}
