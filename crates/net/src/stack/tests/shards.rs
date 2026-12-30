// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A host's stacks as shards: steering received frames, partitioning ephemeral ports, and learning neighbors from ARP that another shard handled.

use super::tcp::{listener, neighborly_stack, sent_tcp, tcp_frame};
use super::*;
use crate::tcp::{Flags, Header, Sequence};

/// Shard `index` of `count`, knowing the peer's link address.
fn shard(index: usize, count: usize) -> Stack {
    let mut stack = neighborly_stack();
    stack.set_shard(index, count);
    stack
}

fn peer(port: u16) -> SocketAddr {
    socket_address(PEER_ADDRESS, port)
}

fn ours(port: u16) -> SocketAddr {
    socket_address(OUR_ADDRESS, port)
}

#[test]
fn steers_nothing_away_from_a_single_stack() {
    let stack = neighborly_stack();
    for frame in [
        udp_frame(ours(53), b"query"),
        arp_frame(true, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        tcp_frame(&syn(80), &[]),
    ] {
        assert_eq!(stack.steer(&frame), Steering::Here);
    }
}

#[test]
fn steers_frames_to_the_shards_that_handle_them() {
    let first = shard(0, 4);
    let mut stack = shard(1, 4);
    let mut frames = Frames::default();
    // ARP is handled where it arrives, and learned from everywhere.
    let arp = arp_frame(true, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS);
    assert_eq!(stack.steer(&arp), Steering::Everywhere);
    // UDP sockets belong to the first shard.
    let datagram = udp_frame(ours(53), b"query");
    assert_eq!(stack.steer(&datagram), Steering::Shard(0));
    assert_eq!(first.steer(&datagram), Steering::Here);
    assert_eq!(stack.steer(&echo_request(OUR_ADDRESS)), Steering::Here);
    // As do refusals of their datagrams.
    let refusal = super::connected_udp::refusal_frame(ours(53), peer(9));
    assert_eq!(stack.steer(&refusal), Steering::Shard(0));
    assert_eq!(first.steer(&refusal), Steering::Here);
    // What the shard cannot read, it drops itself.
    let mut other = datagram.clone();
    other[12..14].copy_from_slice(&0x86DDu16.to_be_bytes());
    let mut malformed = datagram.clone();
    malformed[ethernet::HEADER_LENGTH] = 0x60;
    // An IPv4 packet too short for a TCP header.
    let mut truncated = vec![0; ethernet::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH + 10];
    truncated[..ethernet::HEADER_LENGTH].copy_from_slice(&datagram[..ethernet::HEADER_LENGTH]);
    ipv4::Header::write(
        &mut truncated[ethernet::HEADER_LENGTH..],
        ipv4::PROTOCOL_TCP,
        PEER_ADDRESS,
        OUR_ADDRESS,
        10,
    );
    for frame in [&[0u8; 4][..], &other, &malformed, &truncated] {
        assert_eq!(stack.steer(frame), Steering::Here);
    }
    // A connection's first segment goes to whichever shard listens.
    let (server, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    let opening = tcp_frame(&syn(80), &[]);
    assert_eq!(stack.steer(&opening), Steering::Here);
    assert_eq!(
        stack.steer(&tcp_frame(&syn(8080), &[])),
        Steering::Connection {
            local: ours(8080),
            remote: peer(PEER_PORT),
            first: 8080 % 4,
        },
        "nobody listens on 8080 here"
    );
    // Other segments go to the shard with their connection, which a listener here is not.
    let mut answer = syn(80);
    answer.flags = Flags::SYN | Flags::ACK;
    let connection = Steering::Connection {
        local: ours(80),
        remote: peer(PEER_PORT),
        first: 0,
    };
    assert_eq!(stack.steer(&tcp_frame(&answer, &[])), connection);
    assert!(!stack.has_tcp_connection(ours(80), peer(PEER_PORT)));
    stack.receive(&opening, 0, &mut frames, &mut Vec::new());
    assert!(stack.has_tcp_connection(ours(80), peer(PEER_PORT)));
    let (syn_ack, _) = sent_tcp(&frames.sent[0]);
    let acknowledgment = tcp_frame(
        &Header {
            sequence: Sequence(1_001),
            acknowledgment: syn_ack.sequence + 1,
            flags: Flags::ACK,
            ..syn(80)
        },
        b"hello",
    );
    assert_eq!(stack.steer(&acknowledgment), Steering::Here);
    assert_eq!(first.steer(&acknowledgment), connection);
    stack.receive(&acknowledgment, 0, &mut frames, &mut Vec::new());
    assert!(stack.tcp_accept(server).is_ok());
}

#[test]
fn chooses_ephemeral_ports_from_its_own_partition() {
    let mut stack = shard(2, 4);
    let mut frames = Frames::default();
    for _ in 0..16 {
        let id = stack.tcp_open();
        let local = stack
            .tcp_bind(id, v4_socket(Ipv4Addr::UNSPECIFIED, 0))
            .unwrap();
        assert_eq!(local.port() % 4, 2);
        let client = stack.tcp_open();
        stack.tcp_connect(client, peer(80), 0, &mut frames).unwrap();
        let local = stack.tcp_local_address(client).unwrap().unwrap();
        assert_eq!(local.port() % 4, 2, "a connection's port names its shard");
    }
}

#[test]
#[should_panic(expected = "shard 4 of 4")]
fn rejects_a_shard_beyond_the_count() {
    Stack::default().set_shard(4, 4);
}

#[test]
fn learns_from_arp_another_shard_answered_without_answering_it() {
    let mut stack = routed_stack();
    stack.set_shard(1, 2);
    let mut frames = Frames::default();
    let client = stack.tcp_open();
    stack.tcp_connect(client, peer(80), 0, &mut frames).unwrap();
    assert_eq!(frames.sent.len(), 1, "the SYN waits for ARP");
    // Only ARP, for this host's link address or everyone's, teaches anything.
    let reply = arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS);
    let mut elsewhere = reply.clone();
    elsewhere[..6].copy_from_slice(&ROUTER.0);
    for frame in [&[0u8; 4][..], &udp_frame(ours(53), b"query"), &elsewhere] {
        stack.learn(frame, 1, &mut frames);
    }
    Stack::new(None).learn(&reply, 1, &mut frames);
    assert_eq!(frames.sent.len(), 1);
    assert!(stack.neighbors().lookup(PEER_ADDRESS).is_none());
    // The reply that another shard received releases the SYN that waited for it.
    stack.learn(&reply, 1, &mut frames);
    assert_eq!(sent_tcp(&frames.sent[1]).0.flags, Flags::SYN);
    // A request is learned from, broadcast or not, but answered only where it arrived.
    let router = arp_frame(true, (ROUTER, GATEWAY), OUR_ADDRESS, MacAddress::BROADCAST);
    stack.learn(&router, 2, &mut frames);
    assert_eq!(stack.neighbors().lookup(GATEWAY), Some(ROUTER));
    assert_eq!(frames.sent.len(), 2, "nothing answered");
}
