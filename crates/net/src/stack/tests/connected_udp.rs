// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Connected UDP sockets: their peers, their shutdowns, and refusals from closed ports, over loopback and by ICMP.

use super::*;
use crate::tcp::Shutdown;

/// A frame from the peer refusing, by ICMP, the datagram from `local` to `peer`.
pub(super) fn refusal_frame(local: SocketAddr, peer: SocketAddr) -> Vec<u8> {
    let address = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => Address(ip.octets()),
        IpAddr::V6(_) => unreachable!("an IPv4 packet"),
    };
    let mut message = vec![0; icmp::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH];
    message[..2].copy_from_slice(&icmp::PORT_UNREACHABLE);
    ipv4::Header::write(
        &mut message[icmp::HEADER_LENGTH..],
        ipv4::PROTOCOL_UDP,
        address(local.ip()),
        address(peer.ip()),
        udp::HEADER_LENGTH,
    );
    message.extend_from_slice(&local.port().to_be_bytes());
    message.extend_from_slice(&peer.port().to_be_bytes());
    message.extend_from_slice(&[0, 8, 0, 0]);
    let sum = crate::checksum::checksum(&message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    let mut frame = vec![0; SEGMENT_START];
    ethernet::Header {
        destination: OURS,
        source: PEER,
        kind: ethernet::TYPE_IPV4,
    }
    .write(&mut frame);
    ipv4::Header::write(
        &mut frame[ethernet::HEADER_LENGTH..],
        ipv4::PROTOCOL_ICMP,
        PEER_ADDRESS,
        OUR_ADDRESS,
        message.len(),
    );
    frame.extend_from_slice(&message);
    frame
}

/// Send `payload` from `sender` to `destination` over loopback, returning the wakers of the readers it woke.
fn send(
    stack: &mut Stack,
    sender: SocketId,
    destination: SocketAddr,
    payload: &[u8],
) -> Vec<Waker> {
    let mut wakers = Vec::new();
    let sent = stack.send_udp(
        sender,
        Some(destination),
        &[payload],
        false,
        0,
        &mut Frames::default(),
        &mut wakers,
    );
    assert_eq!(sent, Ok(payload.len()));
    wakers
}

/// A loopback port that was bound, and is closed now.
fn closed_port(stack: &mut Stack) -> SocketAddr {
    let (id, address) = bound(stack, loopback(0));
    stack.close_udp(id).unwrap();
    address
}

#[test]
fn connected_sockets_hear_only_their_peer() {
    let mut stack = Stack::new(None);
    let (peer, peer_address) = bound(&mut stack, loopback(0));
    let (other, other_address) = bound(&mut stack, loopback(0));
    let (receiver, receiver_address) = bound(&mut stack, loopback(0));
    stack.connect_udp(receiver, peer_address).unwrap();
    assert_eq!(stack.udp_peer_address(receiver), Ok(Some(peer_address)));
    assert_eq!(stack.udp_peer_address(peer), Ok(None));
    send(&mut stack, other, receiver_address, b"other");
    assert_eq!(stack.dropped, 1, "only the peer is heard");
    send(&mut stack, peer, receiver_address, b"peer");
    let datagram = stack.take_received(receiver).unwrap().unwrap();
    assert_eq!(
        (datagram.source, datagram.payload.as_slice()),
        (peer_address, &b"peer"[..])
    );
    // Connected again, to another peer, it hears that one instead.
    stack.connect_udp(receiver, other_address).unwrap();
    send(&mut stack, other, receiver_address, b"other");
    send(&mut stack, peer, receiver_address, b"peer");
    assert_eq!(
        stack.take_received(receiver).unwrap().unwrap().payload,
        b"other"
    );
    assert_eq!(stack.take_received(receiver), Ok(None));
    assert_eq!(stack.dropped, 2);
}

#[test]
fn connecting_binds_the_socket_and_checks_the_peer() {
    let mut stack = Stack::new(None);
    let unbound = stack.open_udp();
    stack.connect_udp(unbound, loopback(9)).unwrap();
    // Bound to IPv6's wildcard, its address is the one it sends to the peer from.
    let binding = stack.sockets.binding(unbound).unwrap().unwrap();
    assert!(binding.is_ipv6() && binding.ip().is_unspecified() && binding.port() != 0);
    assert_eq!(
        stack.local_address(unbound),
        Ok(Some(loopback(binding.port())))
    );
    // The unspecified address is this host.
    stack
        .connect_udp(unbound, v4_socket(Ipv4Addr::UNSPECIFIED, 9))
        .unwrap();
    assert_eq!(stack.udp_peer_address(unbound), Ok(Some(loopback(9))));
    // No route reaches a peer off this host without an interface.
    let off = stack.open_udp();
    assert_eq!(
        stack.connect_udp(off, socket_address(PEER_ADDRESS, 9)),
        Err(Error::Unreachable)
    );
    assert_eq!(stack.udp_peer_address(off), Ok(None));
    let (ipv4, _) = bound(&mut stack, loopback(0));
    assert_eq!(
        stack.connect_udp(ipv4, loopback(0)),
        Err(Error::InvalidDestination)
    );
    let ipv6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), 9);
    assert_eq!(stack.connect_udp(ipv4, ipv6), Err(Error::Unreachable));
    assert_eq!(stack.udp_peer_address(ipv4), Ok(None));
    stack.close_udp(ipv4).unwrap();
    assert_eq!(
        stack.connect_udp(ipv4, loopback(9)),
        Err(Error::InvalidSocket)
    );
    assert_eq!(stack.udp_peer_address(ipv4), Err(Error::InvalidSocket));
    assert_eq!(
        stack.shutdown_udp(ipv4, Shutdown::Both).err(),
        Some(Error::InvalidSocket)
    );
}

#[test]
fn refuses_datagrams_to_closed_ports_over_loopback() {
    let mut stack = Stack::new(None);
    let (sender, sender_address) = bound(&mut stack, loopback(0));
    let closed = closed_port(&mut stack);
    stack.connect_udp(sender, closed).unwrap();
    let (counter, waker) = waker();
    assert_eq!(stack.poll_receive(sender, &waker), Ok(None));
    let woken = send(&mut stack, sender, closed, b"refused");
    assert_eq!(woken.len(), 1, "the waiting reader learns of the refusal");
    woken.into_iter().for_each(Waker::wake);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    assert_eq!(
        stack.poll_receive(sender, &waker),
        Err(Error::ConnectionRefused)
    );
    assert_eq!(stack.poll_receive(sender, &waker), Ok(None), "only once");
    // The refusal comes before what its peer sent earlier, as on Linux.
    let (peer, _) = bound(&mut stack, closed);
    send(&mut stack, peer, sender_address, b"first");
    stack.close_udp(peer).unwrap();
    send(&mut stack, sender, closed, b"refused");
    assert_eq!(
        stack.poll_receive(sender, &waker).err(),
        Some(Error::ConnectionRefused)
    );
    assert_eq!(
        stack.take_received(sender).unwrap().unwrap().payload,
        b"first"
    );
    assert_eq!(stack.poll_receive(sender, &waker), Ok(None));
    // A refusal not yet received is forgotten when the socket connects again.
    send(&mut stack, sender, closed, b"refused");
    stack.connect_udp(sender, loopback(9)).unwrap();
    assert_eq!(stack.poll_receive(sender, &waker), Ok(None));
    // An unconnected sender hears of no refusal.
    let (unconnected, _) = bound(&mut stack, loopback(0));
    assert!(send(&mut stack, unconnected, closed, b"refused").is_empty());
    assert_eq!(stack.poll_receive(unconnected, &waker), Ok(None));
    // Nor does a sender connected elsewhere, or bound to another address.
    let (elsewhere, _) = bound(&mut stack, v4_socket(Ipv4Addr::new(127, 0, 0, 2), 0));
    stack.connect_udp(elsewhere, loopback(9)).unwrap();
    assert!(send(&mut stack, elsewhere, closed, b"refused").is_empty());
    assert_eq!(stack.poll_receive(elsewhere, &waker), Ok(None));
}

#[test]
fn shuts_down_reads_and_writes() {
    let mut stack = Stack::new(None);
    let (peer, peer_address) = bound(&mut stack, loopback(0));
    let (receiver, receiver_address) = bound(&mut stack, loopback(0));
    assert_eq!(
        stack.shutdown_udp(receiver, Shutdown::Read).err(),
        Some(Error::NotConnected),
        "only a connected socket shuts down"
    );
    stack.connect_udp(receiver, peer_address).unwrap();
    stack.connect_udp(peer, receiver_address).unwrap();
    // A pending read is woken, and finds the reads shut down.
    let (_, waker) = waker();
    assert_eq!(stack.poll_receive(receiver, &waker), Ok(None));
    assert_eq!(
        stack.shutdown_udp(receiver, Shutdown::Read).unwrap().len(),
        1
    );
    assert_eq!(
        stack.poll_receive(receiver, &waker),
        Err(Error::ReadShutDown)
    );
    // What arrives afterwards is dropped, without a refusal: the port is open.
    assert!(send(&mut stack, peer, receiver_address, b"late").is_empty());
    assert_eq!(stack.dropped, 1);
    assert_eq!(stack.poll_receive(peer, &waker), Ok(None));
    assert_eq!(
        stack.poll_receive(receiver, &waker),
        Err(Error::ReadShutDown)
    );
    // Its writes go on.
    send(&mut stack, receiver, peer_address, b"still");
    assert_eq!(
        stack.take_received(peer).unwrap().unwrap().payload,
        b"still"
    );
    // After a write shutdown, nothing is sent; reads go on.
    assert!(
        stack
            .shutdown_udp(peer, Shutdown::Write)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        stack.send_udp(
            peer,
            Some(receiver_address),
            &[b"x"],
            false,
            0,
            &mut Frames::default(),
            &mut Vec::new()
        ),
        Err(Error::BrokenPipe)
    );
    send(&mut stack, receiver, peer_address, b"read");
    assert_eq!(stack.take_received(peer).unwrap().unwrap().payload, b"read");
    // What was queued before a read shutdown is received first.
    let (both, both_address) = bound(&mut stack, loopback(0));
    stack.connect_udp(both, receiver_address).unwrap();
    send(&mut stack, receiver, both_address, b"queued");
    assert!(stack.shutdown_udp(both, Shutdown::Both).unwrap().is_empty());
    assert_eq!(
        stack.take_received(both).unwrap().unwrap().payload,
        b"queued"
    );
    assert_eq!(stack.poll_receive(both, &waker), Err(Error::ReadShutDown));
}

#[test]
fn hears_refusals_by_icmp_only_on_the_connected_socket() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let ours = socket_address(OUR_ADDRESS, 7);
    let peer = socket_address(PEER_ADDRESS, 9);
    let (connected, _) = bound(&mut stack, ours);
    stack.connect_udp(connected, peer).unwrap();
    let (unconnected, _) = bound(&mut stack, socket_address(OUR_ADDRESS, 8));
    let (_, waker) = waker();
    assert_eq!(stack.poll_receive(connected, &waker), Ok(None));
    assert_eq!(stack.poll_receive(unconnected, &waker), Ok(None));
    let mut wakers = Vec::new();
    // Refusals of datagrams to another peer's port, from another socket, from another address, and to a port with no socket: none is heard.
    for (local, peer) in [
        (ours, socket_address(PEER_ADDRESS, 10)),
        (socket_address(OUR_ADDRESS, 8), peer),
        (socket_address(Address([10, 77, 0, 3]), 7), peer),
        (socket_address(OUR_ADDRESS, 11), peer),
    ] {
        stack.receive(&refusal_frame(local, peer), 0, &mut frames, &mut wakers);
    }
    // Nor one from a host other than the datagram's destination, such as a router on the way, though Linux hears it.
    let (routed, _) = bound(&mut stack, socket_address(OUR_ADDRESS, 12));
    let beyond = socket_address(Address([10, 77, 0, 5]), 9);
    stack.connect_udp(routed, beyond).unwrap();
    assert_eq!(stack.poll_receive(routed, &waker), Ok(None));
    stack.receive(
        &refusal_frame(socket_address(OUR_ADDRESS, 12), beyond),
        0,
        &mut frames,
        &mut wakers,
    );
    assert!(wakers.is_empty());
    stack.receive(&refusal_frame(ours, peer), 0, &mut frames, &mut wakers);
    assert_eq!(wakers.len(), 1);
    assert_eq!(
        stack.poll_receive(connected, &waker),
        Err(Error::ConnectionRefused)
    );
    assert_eq!(stack.poll_receive(unconnected, &waker), Ok(None));
    assert!(frames.sent.is_empty(), "a refusal is not answered");
}

#[test]
fn reports_no_refusal_once_reads_are_shut_down() {
    let mut stack = Stack::new(None);
    let (sender, _) = bound(&mut stack, loopback(0));
    let closed = closed_port(&mut stack);
    stack.connect_udp(sender, closed).unwrap();
    let (_, waker) = waker();
    // A refusal before the shutdown is forgotten at it.
    send(&mut stack, sender, closed, b"refused");
    assert!(
        stack
            .shutdown_udp(sender, Shutdown::Read)
            .unwrap()
            .is_empty()
    );
    assert_eq!(stack.poll_receive(sender, &waker), Err(Error::ReadShutDown));
    // One after it is not recorded.
    assert!(send(&mut stack, sender, closed, b"refused").is_empty());
    assert_eq!(stack.poll_receive(sender, &waker), Err(Error::ReadShutDown));
}

#[test]
fn sends_without_a_destination_to_the_peer() {
    let mut stack = Stack::new(None);
    let (receiver, receiver_address) = bound(&mut stack, loopback(0));
    let sender = stack.open_udp();
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    let mut send_to_peer = |stack: &mut Stack| {
        stack.send_udp(
            sender,
            None,
            &[b"to the peer"],
            false,
            0,
            &mut frames,
            &mut wakers,
        )
    };
    assert_eq!(
        send_to_peer(&mut stack),
        Err(Error::DestinationRequired),
        "a socket not connected needs a destination"
    );
    stack.connect_udp(sender, receiver_address).unwrap();
    assert_eq!(send_to_peer(&mut stack), Ok(11));
    let datagram = stack.take_received(receiver).unwrap().unwrap();
    assert_eq!(datagram.payload, b"to the peer");
    assert_eq!(Ok(Some(datagram.source)), stack.local_address(sender));
    stack.close_udp(sender).unwrap();
    assert_eq!(send_to_peer(&mut stack), Err(Error::InvalidSocket));
}

#[test]
fn connecting_a_wildcard_takes_the_route_s_source() {
    let mut stack = routed_stack();
    let (socket, binding) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    stack
        .connect_udp(socket, socket_address(PEER_ADDRESS, 9))
        .unwrap();
    assert_eq!(
        stack.local_address(socket),
        Ok(Some(socket_address(OUR_ADDRESS, binding.port())))
    );
    // It receives at that address alone, from the peer, as on Linux.
    let mut frames = Frames::default();
    let mut wakers = Vec::new();
    for destination in [OUR_ADDRESS, Address([10, 77, 0, 255])] {
        stack.receive(
            &udp_frame(socket_address(destination, binding.port()), b"x"),
            0,
            &mut frames,
            &mut wakers,
        );
    }
    assert!(stack.take_received(socket).unwrap().is_some());
    assert_eq!(stack.take_received(socket), Ok(None));
    // Connected again, to this host, it takes the peer's address.
    stack.connect_udp(socket, loopback(9)).unwrap();
    assert_eq!(
        stack.local_address(socket),
        Ok(Some(loopback(binding.port())))
    );
}

#[test]
fn sends_from_the_source_taken_at_connect() {
    let mut stack = routed_stack();
    let (remote, binding) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    stack
        .connect_udp(remote, socket_address(PEER_ADDRESS, 9))
        .unwrap();
    // To this host, from the address taken at connect, rather than the destination's, as a wildcard would send.
    let (receiver, receiver_address) = bound(&mut stack, loopback(0));
    send(&mut stack, remote, receiver_address, b"from ours");
    assert_eq!(
        stack.take_received(receiver).unwrap().unwrap().source,
        socket_address(OUR_ADDRESS, binding.port())
    );
    // Connected over loopback, it reaches no other host.
    let (local, _) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    stack.connect_udp(local, receiver_address).unwrap();
    stack.neighbors.learn(PEER_ADDRESS, PEER, 0);
    assert_eq!(
        stack.send_udp(
            local,
            Some(socket_address(PEER_ADDRESS, 9)),
            &[b"x"],
            false,
            0,
            &mut Frames::default(),
            &mut Vec::new()
        ),
        Err(Error::Unreachable)
    );
}

#[test]
fn sends_from_no_address_the_host_has_lost() {
    let mut stack = routed_stack();
    let (socket, _) = bound(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    stack
        .connect_udp(socket, socket_address(PEER_ADDRESS, 9))
        .unwrap();
    let (fixed, _) = bound(&mut stack, socket_address(OUR_ADDRESS, 0));
    // The lease moves the interface to another address.
    stack.configure(Some(&crate::dhcp::Lease {
        address: Cidr {
            address: Address([10, 77, 0, 9]),
            prefix: 24,
        },
        router: Some(GATEWAY),
        dns: Vec::new(),
        mtu: None,
        server: GATEWAY,
        seconds: 3_600,
    }));
    let mut frames = Frames::default();
    for (id, destination) in [
        (socket, None),
        (fixed, Some(socket_address(PEER_ADDRESS, 9))),
    ] {
        assert_eq!(
            stack.send_udp(
                id,
                destination,
                &[b"x"],
                false,
                0,
                &mut frames,
                &mut Vec::new()
            ),
            Err(Error::AddressNotAvailable)
        );
    }
    assert!(frames.sent.is_empty());
}
