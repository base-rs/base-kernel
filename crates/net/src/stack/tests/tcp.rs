// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! TCP through the stack: over loopback, where segments are delivered at once, and over the interface.

use super::*;
use crate::tcp::connection::{BUFFER, BUFFER_LIMIT, TIME_WAIT};
use crate::tcp::{Flags, Header, Sequence, Shutdown, SocketId as TcpId};
use alloc::boxed::Box;
use alloc::format;

pub(super) fn effects(stack: &mut Stack) -> (Vec<Waker>, Vec<Owner>) {
    let (mut wakers, mut released) = (Vec::new(), Vec::new());
    stack.take_effects(&mut wakers, &mut released);
    (wakers, released)
}

pub(super) fn listener(stack: &mut Stack, address: SocketAddr) -> (TcpId, SocketAddr) {
    let id = stack.tcp_open();
    let local = stack.tcp_bind(id, address).unwrap();
    stack.tcp_listen(id, 8).unwrap();
    (id, local)
}

/// A connected pair over loopback: the client, and the server's accepted socket.
fn connected(stack: &mut Stack) -> (TcpId, TcpId, TcpId) {
    let (listening, local) = listener(stack, loopback(0));
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, local, 0, &mut Frames::default())
        .unwrap();
    assert_eq!(
        stack.tcp_connected(client),
        Ok(true),
        "loopback connects at once"
    );
    let (server, peer) = stack.tcp_accept(listening).unwrap();
    assert_eq!(Some(peer), stack.tcp_local_address(client).unwrap());
    (listening, client, server)
}

fn read(stack: &mut Stack, id: TcpId, length: usize) -> Result<Vec<u8>, Error> {
    let mut buffer = vec![0; length];
    let count = stack.tcp_read(id, &mut [&mut buffer[..]], false, 0, &mut Frames::default())?;
    buffer.truncate(count);
    Ok(buffer)
}

#[test]
fn has_sockets_until_their_connections_finish() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    assert!(!stack.has_sockets());
    let datagrams = stack.open_udp();
    assert!(stack.has_sockets());
    stack.close_udp(datagrams).unwrap();
    assert!(!stack.has_sockets());
    let (listening, client, server) = connected(&mut stack);
    for id in [listening, client, server] {
        stack.tcp_close(id, 0, &mut frames).unwrap();
    }
    assert!(stack.has_sockets(), "the connection waits out TIME-WAIT");
    stack.poll(TIME_WAIT, &mut frames);
    assert!(!stack.has_sockets());
}

#[test]
fn connects_transfers_and_closes_over_loopback() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    assert!(EPHEMERAL_PORTS.contains(&local.port()));
    assert_eq!(stack.tcp_accept(listening), Err(Error::WouldBlock));
    assert_eq!(stack.tcp_readable(listening), Ok(false));
    let (_, accepting) = waker();
    stack
        .tcp_wait_readable(listening, &accepting, None)
        .unwrap();
    let client = stack.tcp_open();
    let client_local = stack.tcp_bind(client, loopback(0)).unwrap();
    assert_eq!(stack.tcp_peer_address(client), Err(Error::NotConnected));
    stack.tcp_connect(client, local, 0, &mut frames).unwrap();
    assert_eq!(
        effects(&mut stack).0.len(),
        1,
        "the listener's waiter is woken"
    );
    assert_eq!(stack.tcp_readable(listening), Ok(true));
    let (server, peer) = stack.tcp_accept(listening).unwrap();
    assert_eq!(peer, client_local);
    assert_eq!(
        stack.tcp_local_address(client),
        Ok(Some(client_local)),
        "the bound address is kept"
    );
    assert_eq!(stack.tcp_peer_address(client), Ok(local));
    assert_eq!(stack.tcp_local_address(server), Ok(Some(local)));
    assert_eq!(stack.tcp_peer_address(server), Ok(peer));
    // Data and its end.
    let (woken, reader) = waker();
    let registration = stack.tcp_wait_readable(server, &reader, None).unwrap();
    assert_eq!(
        stack.tcp_wait_readable(server, &reader, Some(registration)),
        Ok(registration)
    );
    assert_eq!(stack.tcp_waiters(server), Ok(1), "one waiter per operation");
    assert_eq!(
        stack.tcp_write(client, &[b"hello, ", b"world"], 0, &mut frames),
        Ok(12)
    );
    let (wakers, _) = effects(&mut stack);
    wakers.into_iter().for_each(Waker::wake);
    assert_eq!(woken.0.load(Ordering::SeqCst), 1);
    let mut peeked = [0; 5];
    assert_eq!(
        stack.tcp_read(server, &mut [&mut peeked[..]], true, 0, &mut frames),
        Ok(5)
    );
    assert_eq!(&peeked, b"hello");
    assert_eq!(read(&mut stack, server, 64).unwrap(), b"hello, world");
    assert_eq!(read(&mut stack, server, 64), Err(Error::WouldBlock));
    stack
        .tcp_shutdown(client, Shutdown::Write, 0, &mut frames)
        .unwrap();
    assert_eq!(
        read(&mut stack, server, 64).unwrap(),
        b"",
        "the end of the data"
    );
    assert_eq!(
        stack.tcp_write(client, &[b"x"], 0, &mut frames),
        Err(Error::BrokenPipe)
    );
    // The server replies, then closes; the client closes too, and waits out TIME-WAIT.
    stack.tcp_write(server, &[b"bye"], 0, &mut frames).unwrap();
    stack.tcp_close(server, 0, &mut frames).unwrap();
    assert_eq!(read(&mut stack, client, 64).unwrap(), b"bye");
    assert_eq!(read(&mut stack, client, 64).unwrap(), b"");
    stack.tcp_close(client, 0, &mut frames).unwrap();
    assert_eq!(
        stack.tcp_read(client, &mut [], false, 0, &mut frames),
        Err(Error::InvalidSocket)
    );
    assert_eq!(stack.tcp.exact_deadline(), Some(TIME_WAIT));
    stack.poll(TIME_WAIT, &mut frames);
    assert_eq!(stack.next_deadline(), None);
    assert!(frames.sent.is_empty(), "loopback sends no frames");
    stack.tcp_close(listening, 0, &mut frames).unwrap();
    assert!(format!("{stack:?}").contains("TcpSockets"));
}

#[test]
fn takes_owned_output_that_fits_without_copying_it() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    // Short output is copied, and its owner released at once.
    stack
        .tcp_submit(client, Box::new(b"short".to_vec()), 0, &mut frames)
        .map_err(|(error, _)| error)
        .unwrap();
    let (_, released) = effects(&mut stack);
    assert_eq!(released.len(), 1);
    assert_eq!(read(&mut stack, server, 100).unwrap(), b"short");
    // Output long enough is taken whole.
    let owned: Vec<u8> = (0..crate::tcp::sockets::ADOPT_AT)
        .map(|index| index as u8)
        .collect();
    stack
        .tcp_submit(client, Box::new(owned.clone()), 0, &mut frames)
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(stack.tcp_flushed(client), Ok(true), "taken whole, at once");
    let mut received = Vec::new();
    while received.len() < owned.len() {
        received.extend(read(&mut stack, server, 100_000).unwrap());
    }
    assert!(received == owned);
    // Released once acknowledged, at the latest when the peer's delayed acknowledgment is due; over loopback, at once (the send queue's tests hold it while a device does).
    stack.poll(crate::tcp::connection::ACK_DELAY, &mut frames);
    let (_, released) = effects(&mut stack);
    assert_eq!(released.len(), 1);
    assert!(released[0].bytes() == &owned[..]);
}

#[test]
fn sends_owned_output_without_its_writer() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    // More than the send buffer can grow to hold.
    let total = BUFFER_LIMIT + BUFFER;
    let first: Vec<u8> = (0..total).map(|index| (index % 253) as u8).collect();
    stack
        .tcp_submit(client, Box::new(first.clone()), 0, &mut frames)
        .map_err(|(error, _)| error)
        .unwrap();
    stack
        .tcp_submit(client, Box::new(b"tail".to_vec()), 0, &mut frames)
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(stack.tcp_flushed(client), Ok(false));
    assert_eq!(
        stack.tcp_write(client, &[b"x"], 0, &mut frames),
        Err(Error::WouldBlock),
        "borrowed writes wait for owned ones"
    );
    assert_eq!(
        stack.tcp_shutdown(client, Shutdown::Write, 0, &mut frames),
        Err(Error::WouldBlock)
    );
    let (_, flushing) = waker();
    stack.tcp_wait_writable(client, &flushing, None).unwrap();
    // The reader alone drives the output.
    let mut received = Vec::new();
    while received.len() < total + 4 {
        received.extend(read(&mut stack, server, 100_000).unwrap());
    }
    assert!(received[..total] == first[..]);
    assert_eq!(&received[total..], b"tail");
    assert_eq!(stack.tcp_flushed(client), Ok(true));
    let (wakers, released) = effects(&mut stack);
    assert_eq!(released.len(), 2, "both owners are released");
    assert!(!wakers.is_empty(), "the flushing writer is woken");
    // Abandoned output is released without being sent: output too large to be taken whole, which owned output that fits is, as a copy would be.
    stack
        .tcp_submit(
            client,
            Box::new(vec![0; BUFFER_LIMIT + BUFFER]),
            0,
            &mut frames,
        )
        .map_err(|(error, _)| error)
        .unwrap();
    stack.tcp_cancel_submissions(client).unwrap();
    assert_eq!(stack.tcp_flushed(client), Ok(true));
    assert_eq!(effects(&mut stack).1.len(), 1);
    // A socket that cannot send refuses output, and returns it.
    let unconnected = stack.tcp_open();
    let (error, owner) = stack
        .tcp_submit(unconnected, Box::new(b"no".to_vec()), 0, &mut frames)
        .unwrap_err();
    assert_eq!((error, owner.bytes()), (Error::NotConnected, &b"no"[..]));
    stack
        .tcp_shutdown(client, Shutdown::Write, 0, &mut frames)
        .unwrap();
    let (error, _) = stack
        .tcp_submit(client, Box::new(b"late".to_vec()), 0, &mut frames)
        .unwrap_err();
    assert_eq!(error, Error::BrokenPipe);
    let (error, _) = stack
        .tcp_submit(
            TcpId::default_for_tests(),
            Box::new(Vec::new()),
            0,
            &mut frames,
        )
        .unwrap_err();
    assert_eq!(error, Error::InvalidSocket);
}

#[test]
fn reports_a_failed_connection_to_flushing_writers_and_releases_closed_output() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    stack
        .tcp_submit(
            client,
            Box::new(vec![1; BUFFER_LIMIT + BUFFER]),
            0,
            &mut frames,
        )
        .map_err(|(error, _)| error)
        .unwrap();
    // The server leaves without reading: its unread data draws a reset.
    stack.tcp_close(server, 0, &mut frames).unwrap();
    assert_eq!(stack.tcp_flushed(client), Err(Error::ConnectionReset));
    assert_eq!(read(&mut stack, client, 8), Err(Error::ConnectionReset));
    stack.tcp_close(client, 0, &mut frames).unwrap();
    assert_eq!(
        effects(&mut stack).1.len(),
        1,
        "closing releases the output"
    );
    assert_eq!(
        stack.tcp.exact_deadline(),
        None,
        "both connections are gone"
    );
}

#[test]
fn refuses_connections_to_ports_nobody_listens_on() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, loopback(9), 0, &mut frames)
        .unwrap();
    assert_eq!(stack.tcp_connected(client), Err(Error::ConnectionRefused));
    // The unspecified address means this host.
    let (listening, local) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    let other = stack.tcp_open();
    stack
        .tcp_connect(
            other,
            v4_socket(Ipv4Addr::UNSPECIFIED, local.port()),
            0,
            &mut frames,
        )
        .unwrap();
    assert_eq!(stack.tcp_connected(other), Ok(true));
    assert!(stack.tcp_accept(listening).is_ok());
}

#[test]
fn holds_connections_to_the_backlog_and_takes_more_as_they_retry() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let listening = stack.tcp_open();
    stack.tcp_listen(listening, 1).unwrap();
    let local = stack.tcp_local_address(listening).unwrap().unwrap();
    assert!(
        local.ip().is_unspecified(),
        "listening binds an unbound socket"
    );
    stack.tcp_listen(listening, 0).unwrap();
    let local = v4_socket(Ipv4Addr::LOCALHOST, local.port());
    let first = stack.tcp_open();
    stack.tcp_connect(first, local, 0, &mut frames).unwrap();
    let second = stack.tcp_open();
    stack.tcp_connect(second, local, 0, &mut frames).unwrap();
    assert_eq!(
        stack.tcp_connected(second),
        Ok(false),
        "its SYN was dropped"
    );
    stack.tcp_accept(listening).unwrap();
    let retry = stack.next_deadline().unwrap();
    stack.poll(retry, &mut frames);
    assert_eq!(stack.tcp_connected(second), Ok(true));
    assert!(stack.tcp_accept(listening).is_ok());
}

#[test]
fn resets_the_connections_nobody_accepted_when_the_listener_closes() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    let client = stack.tcp_open();
    stack.tcp_connect(client, local, 0, &mut frames).unwrap();
    stack.tcp_close(listening, 0, &mut frames).unwrap();
    assert_eq!(read(&mut stack, client, 8), Err(Error::ConnectionReset));
    // A connection being established is abandoned too: a listener that never answers keeps it half open.
    let mut network = routed_stack();
    let (listening, _) = listener(&mut network, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    network.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    network.tcp_close(listening, 0, &mut frames).unwrap();
    assert_eq!(
        network.tcp.exact_deadline(),
        None,
        "the half-open connection is gone"
    );
}

#[test]
fn hands_on_a_connection_reset_before_it_is_accepted() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (listening, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    stack.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(&frames.sent[0]);
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(80)
    };
    stack.receive(&tcp_frame(&ack, b"x"), 0, &mut frames, &mut Vec::new());
    stack.receive(
        &tcp_frame(
            &Header {
                sequence: Sequence(1_002),
                flags: Flags::RST,
                ..syn(80)
            },
            &[],
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    // Accepted after the reset, it gives its data, then reports the reset.
    let (server, _) = stack.tcp_accept(listening).unwrap();
    assert_eq!(read(&mut stack, server, 8).unwrap(), b"x");
    assert_eq!(read(&mut stack, server, 8), Err(Error::ConnectionReset));
    stack.tcp_close(server, 0, &mut frames).unwrap();
    assert_eq!(stack.tcp.exact_deadline(), None, "and is gone once closed");
}

#[test]
fn rejects_operations_that_do_not_fit_the_socket() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    let socket = stack.tcp_open();
    assert_eq!(stack.tcp_local_address(socket), Ok(None));
    assert_eq!(
        stack.tcp_bind(socket, socket_address(Address([192, 0, 2, 1]), 0)),
        Err(Error::AddressNotAvailable)
    );
    assert_eq!(stack.tcp_bind(socket, local), Err(Error::AddressInUse));
    assert_eq!(
        stack.tcp_bind(socket, v4_socket(Ipv4Addr::UNSPECIFIED, local.port())),
        Err(Error::AddressInUse),
        "the wildcard overlaps"
    );
    stack
        .tcp_bind(socket, socket_address(OUR_ADDRESS, local.port()))
        .unwrap();
    assert_eq!(
        stack.tcp_bind(socket, loopback(0)),
        Err(Error::AddressInUse),
        "bound already"
    );
    assert_eq!(stack.tcp_accept(socket), Err(Error::NotConnected));
    assert_eq!(
        stack.tcp_readable(socket),
        Ok(true),
        "an unconnected socket's reads fail at once"
    );
    assert_eq!(
        stack.tcp_connect(socket, loopback(0), 0, &mut frames),
        Err(Error::InvalidDestination)
    );
    let (_, client, _) = connected(&mut stack);
    assert_eq!(
        stack.tcp_connect(client, local, 0, &mut frames),
        Err(Error::AlreadyConnected)
    );
    assert_eq!(stack.tcp_listen(client, 1), Err(Error::AlreadyConnected));
    assert_eq!(
        stack.tcp_bind(client, loopback(0)),
        Err(Error::AddressInUse)
    );
    assert_eq!(
        stack.tcp_shutdown(listening, Shutdown::Read, 0, &mut frames),
        Err(Error::NotConnected)
    );
    stack.tcp_close(socket, 0, &mut frames).unwrap();
    assert_eq!(
        stack.tcp_close(socket, 0, &mut frames),
        Err(Error::InvalidSocket)
    );
    assert_eq!(
        stack.tcp_settings(socket).map(|settings| settings.nodelay),
        Err(Error::InvalidSocket)
    );
    // A socket bound to loopback reaches nothing beyond this host; without an interface, nothing does.
    let local_only = stack.tcp_open();
    stack.tcp_bind(local_only, loopback(0)).unwrap();
    assert_eq!(
        stack.tcp_connect(local_only, socket_address(PEER_ADDRESS, 80), 0, &mut frames),
        Err(Error::Unreachable)
    );
    let mut isolated = Stack::new(None);
    let lonely = isolated.tcp_open();
    assert_eq!(
        isolated.tcp_connect(lonely, socket_address(PEER_ADDRESS, 80), 0, &mut frames),
        Err(Error::Unreachable)
    );
    let mut unrouted = Stack::new(Some(interface(None)));
    let stranded = unrouted.tcp_open();
    assert_eq!(
        unrouted.tcp_connect(
            stranded,
            socket_address(Address([192, 0, 2, 1]), 80),
            0,
            &mut frames
        ),
        Err(Error::Unreachable)
    );
}

#[test]
fn runs_out_of_ephemeral_ports() {
    let mut stack = Stack::new(None);
    for _ in EPHEMERAL_PORTS {
        let id = stack.tcp_open();
        stack.tcp_bind(id, loopback(0)).unwrap();
    }
    let id = stack.tcp_open();
    assert_eq!(stack.tcp_bind(id, loopback(0)), Err(Error::PortsExhausted));
    assert_eq!(stack.tcp_listen(id, 1), Err(Error::PortsExhausted));
    assert_eq!(
        stack.tcp_connect(id, loopback(80), 0, &mut Frames::default()),
        Err(Error::PortsExhausted)
    );
}

#[test]
fn turns_off_nagles_algorithm_before_and_after_connecting() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    let both = crate::tcp::Settings {
        nodelay: true,
        keepalive: true,
    };
    stack
        .tcp_set_settings(listening, both, 0, &mut frames)
        .unwrap();
    assert_eq!(stack.tcp_settings(listening), Ok(both));
    let client = stack.tcp_open();
    stack
        .tcp_set_settings(
            client,
            crate::tcp::Settings {
                nodelay: true,
                ..Default::default()
            },
            0,
            &mut frames,
        )
        .unwrap();
    stack.tcp_connect(client, local, 0, &mut frames).unwrap();
    let (server, _) = stack.tcp_accept(listening).unwrap();
    assert_eq!(
        stack.tcp_settings(server),
        Ok(both),
        "inherited from the listener"
    );
    stack
        .tcp_set_settings(
            client,
            crate::tcp::Settings {
                nodelay: false,
                ..Default::default()
            },
            0,
            &mut frames,
        )
        .unwrap();
    assert_eq!(
        stack.tcp_settings(client).map(|settings| settings.nodelay),
        Ok(false)
    );
}

#[test]
fn wakes_every_waiter_when_asked_and_forgets_abandoned_ones() {
    let mut stack = Stack::new(None);
    let (_, client, server) = connected(&mut stack);
    let (_, waiting) = waker();
    stack.tcp_wait_readable(server, &waiting, None).unwrap();
    let writing = stack.tcp_wait_writable(client, &waiting, None).unwrap();
    // One task reading and writing the same socket: forgetting its read leaves its write.
    let reading = stack.tcp_wait_readable(client, &waiting, None).unwrap();
    assert_ne!(reading, writing);
    stack.tcp_forget_waiter(client, reading);
    assert_eq!(stack.tcp_waiters(client), Ok(1));
    stack.tcp_forget_waiter(client, writing);
    stack.tcp_forget_waiter(TcpId::default_for_tests(), writing);
    assert_eq!(stack.tcp_waiters(client), Ok(0));
    // Another task's waker, polled for the same operation, replaces the first's.
    let (other, another) = waker();
    let registration = stack.tcp_wait_readable(client, &waiting, None).unwrap();
    stack
        .tcp_wait_readable(client, &another, Some(registration))
        .unwrap();
    assert_eq!(stack.tcp_waiters(client), Ok(1));
    let wakers = stack.take_all_waiters();
    assert_eq!(wakers.len(), 2);
    wakers.into_iter().for_each(Waker::wake);
    assert_eq!(other.0.load(Ordering::SeqCst), 1);
    // Once woken, an operation polled again waits by a new registration, which another's forgetting does not reach.
    let again = stack
        .tcp_wait_readable(client, &waiting, Some(registration))
        .unwrap();
    assert_ne!(again, registration);
    stack.tcp_forget_waiter(client, registration);
    assert_eq!(stack.tcp_waiters(client), Ok(1));
    // An operation that waited to read and now waits to write waits only to write.
    let writing = stack
        .tcp_wait_writable(client, &waiting, Some(again))
        .unwrap();
    assert_eq!(stack.tcp_waiters(client), Ok(1));
    stack.tcp_forget_waiter(client, writing);
    assert_eq!(stack.tcp_waiters(client), Ok(0));
    assert_eq!(
        stack.tcp_wait_readable(TcpId::default_for_tests(), &waiting, None),
        Err(Error::InvalidSocket)
    );
    stack
        .tcp_shutdown(server, Shutdown::Both, 0, &mut Frames::default())
        .unwrap();
    assert_eq!(read(&mut stack, server, 4).unwrap(), b"");
}

// Over the interface.

/// A frame carrying a TCP segment from the peer to this host.
pub(super) fn tcp_frame(header: &Header, payload: &[u8]) -> Vec<u8> {
    tcp_frame_from(PEER_ADDRESS, header, payload)
}

/// A frame carrying a TCP segment from `source`, through the peer, to this host.
fn tcp_frame_from(source: Address, header: &Header, payload: &[u8]) -> Vec<u8> {
    let length = ipv4::MINIMUM_HEADER_LENGTH + header.length() + payload.len();
    let mut frame = vec![0; ethernet::HEADER_LENGTH + length];
    ethernet::Header {
        destination: OURS,
        source: PEER,
        kind: ethernet::TYPE_IPV4,
    }
    .write(&mut frame);
    let packet = &mut frame[ethernet::HEADER_LENGTH..];
    ipv4::Header::write(
        packet,
        ipv4::PROTOCOL_TCP,
        source,
        OUR_ADDRESS,
        length - ipv4::MINIMUM_HEADER_LENGTH,
    );
    let segment = &mut packet[ipv4::MINIMUM_HEADER_LENGTH..];
    header.write(segment, v4(source), v4(OUR_ADDRESS), &[payload]);
    segment[header.length()..].copy_from_slice(payload);
    frame
}

/// The TCP segment in a frame the stack sent to the peer.
pub(super) fn sent_tcp(frame: &[u8]) -> (Header, Vec<u8>) {
    let packet = &frame[ethernet::HEADER_LENGTH..];
    let header = ipv4::Header::parse(packet).unwrap();
    assert_eq!(header.protocol, ipv4::PROTOCOL_TCP);
    let (segment, payload) = Header::parse(
        v4(header.source),
        v4(header.destination),
        &packet[header.header_length..header.total_length],
    )
    .unwrap();
    (segment, payload.to_vec())
}

/// A stack that knows the peer's link address.
pub(super) fn neighborly_stack() -> Stack {
    let mut stack = routed_stack();
    stack.neighbors.learn(PEER_ADDRESS, PEER, 0);
    stack
}

#[test]
fn connects_to_a_peer_after_resolving_it() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, socket_address(PEER_ADDRESS, 80), 0, &mut frames)
        .unwrap();
    assert_eq!(
        sent_arp(&frames.sent[0]).target_address,
        PEER_ADDRESS,
        "the SYN waits for ARP"
    );
    stack.receive(
        &arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    let (syn_sent, _) = sent_tcp(&frames.sent[1]);
    assert_eq!(syn_sent.flags, Flags::SYN);
    assert_eq!(
        syn_sent.options.maximum_segment_size,
        Some(SEGMENT_LIMIT as u16)
    );
    let local = stack.tcp_local_address(client).unwrap().unwrap();
    assert_eq!(local.ip(), v4(OUR_ADDRESS));
    let syn_ack = Header {
        source_port: 80,
        destination_port: local.port(),
        sequence: Sequence(5_000),
        acknowledgment: syn_sent.sequence + 1,
        flags: Flags::SYN | Flags::ACK,
        window: 65_535,
        ..Header::default()
    };
    stack.receive(&tcp_frame(&syn_ack, &[]), 1, &mut frames, &mut Vec::new());
    assert_eq!(stack.tcp_connected(client), Ok(true));
    let (ack, _) = sent_tcp(&frames.sent[2]);
    assert_eq!(
        (ack.flags, ack.acknowledgment),
        (Flags::ACK, Sequence(5_001))
    );
    // A full device holds segments back until it has room.
    let mut full = Frames {
        full: true,
        ..Frames::default()
    };
    stack
        .tcp_write(client, &[b"request"], 2, &mut full)
        .unwrap();
    assert!(stack.is_blocked());
    stack.retry_blocked(3, &mut frames);
    assert!(!stack.is_blocked());
    let (data, payload) = sent_tcp(frames.sent.last().unwrap());
    assert_eq!(
        (data.flags, payload.as_slice()),
        (Flags::ACK | Flags::PSH, &b"request"[..])
    );
}

#[test]
fn accepts_connections_from_the_network() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (wildcard, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    let (exact, _) = listener(&mut stack, socket_address(OUR_ADDRESS, 8080));
    let (_, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 8081));
    let _ = exact;
    stack.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(&frames.sent[0]);
    assert_eq!(syn_ack.flags, Flags::SYN | Flags::ACK);
    assert_eq!(
        syn_ack.options.maximum_segment_size,
        Some(SEGMENT_LIMIT as u16)
    );
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(80)
    };
    stack.receive(&tcp_frame(&ack, b"GET /"), 0, &mut frames, &mut Vec::new());
    let (server, peer) = stack.tcp_accept(wildcard).unwrap();
    assert_eq!(peer, socket_address(PEER_ADDRESS, PEER_PORT));
    assert_eq!(read(&mut stack, server, 16).unwrap(), b"GET /");
    stack.tcp_write(server, &[b"200"], 0, &mut frames).unwrap();
    let (reply, payload) = sent_tcp(frames.sent.last().unwrap());
    assert_eq!(
        (reply.destination_port, payload.as_slice()),
        (PEER_PORT, &b"200"[..])
    );
    // An exact listener takes precedence over a wildcard one on its port.
    stack.receive(&tcp_frame(&syn(8080), &[]), 0, &mut frames, &mut Vec::new());
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.flags,
        Flags::SYN | Flags::ACK
    );
}

#[test]
fn resets_segments_for_nobody() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    // A SYN to a closed port: reset, acknowledging it.
    stack.receive(&tcp_frame(&syn(81), &[]), 0, &mut frames, &mut Vec::new());
    let (reset, _) = sent_tcp(&frames.sent[0]);
    assert_eq!(
        (reset.flags, reset.acknowledgment),
        (Flags::RST | Flags::ACK, Sequence(1_001))
    );
    // An acknowledgment for no connection: reset at its acknowledgment number.
    let stray = Header {
        acknowledgment: Sequence(77),
        flags: Flags::ACK,
        ..syn(81)
    };
    stack.receive(&tcp_frame(&stray, b"x"), 0, &mut frames, &mut Vec::new());
    let (reset, _) = sent_tcp(&frames.sent[1]);
    assert_eq!((reset.flags, reset.sequence), (Flags::RST, Sequence(77)));
    assert_eq!(stack.tcp_resets(), 2);
    // Resets draw nothing; a listener ignores segments without SYN or ACK, and resets acknowledgments.
    stack.receive(
        &tcp_frame(
            &Header {
                flags: Flags::RST,
                ..syn(81)
            },
            &[],
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 81));
    stack.receive(
        &tcp_frame(
            &Header {
                flags: Flags::FIN,
                ..syn(81)
            },
            &[],
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), 2);
    stack.receive(&tcp_frame(&stray, &[]), 0, &mut frames, &mut Vec::new());
    assert_eq!(sent_tcp(&frames.sent[2]).0.flags, Flags::RST);
    stack.receive(
        &tcp_frame(
            &Header {
                flags: Flags::SYN | Flags::ACK,
                ..stray
            },
            &[],
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(sent_tcp(&frames.sent[3]).0.flags, Flags::RST);
    // A corrupt segment is dropped.
    let mut corrupt = tcp_frame(&syn(81), &[]);
    let last = corrupt.len() - 1;
    corrupt[last] ^= 1;
    stack.receive(&corrupt, 0, &mut frames, &mut Vec::new());
    assert_eq!(frames.sent.len(), 4);
}

#[test]
fn drops_segments_it_cannot_route() {
    // Without a gateway, a SYN from off the network cannot be answered.
    let mut stack = Stack::new(Some(interface(None)));
    let mut frames = Frames::default();
    listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    stack.receive(
        &tcp_frame_from(Address([192, 0, 2, 1]), &syn(80), &[]),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(frames.sent.is_empty());
    assert_eq!(stack.dropped, 1);
}

#[test]
fn drops_tcp_to_a_broadcast_address() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let mut frame = tcp_frame(&syn(80), &[]);
    // To the network's broadcast address.
    let packet = &mut frame[ethernet::HEADER_LENGTH..];
    packet[16..20].copy_from_slice(&[10, 77, 0, 255]);
    packet[10..12].copy_from_slice(&[0, 0]);
    let sum = crate::checksum::checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    stack.receive(&frame, 0, &mut frames, &mut Vec::new());
    assert!(frames.sent.is_empty());
}

#[test]
fn rejects_closed_and_unconnected_sockets() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    stack.seed_tcp([1, 2, 3]);
    let gone = TcpId::default_for_tests();
    let (_, waiting) = waker();
    let invalid = Err(Error::InvalidSocket);
    assert_eq!(
        stack.tcp_bind(gone, loopback(0)),
        invalid.map(|()| loopback(0))
    );
    assert_eq!(stack.tcp_listen(gone, 1), invalid);
    assert_eq!(stack.tcp_accept(gone).map(|_| ()), invalid);
    assert_eq!(
        stack.tcp_connect(gone, loopback(80), 0, &mut frames),
        invalid
    );
    assert_eq!(stack.tcp_connected(gone).map(|_| ()), invalid);
    assert_eq!(stack.tcp_local_address(gone).map(|_| ()), invalid);
    assert_eq!(stack.tcp_peer_address(gone).map(|_| ()), invalid);
    assert_eq!(read(&mut stack, gone, 1).map(|_| ()), invalid);
    assert_eq!(
        stack
            .tcp_read_with(gone, <[u8]>::len, 0, &mut frames)
            .map(|_| ()),
        invalid
    );
    assert_eq!(
        stack.tcp_write(gone, &[b"x"], 0, &mut frames).map(|_| ()),
        invalid
    );
    assert_eq!(stack.tcp_flushed(gone).map(|_| ()), invalid);
    assert_eq!(stack.tcp_cancel_submissions(gone), invalid);
    assert_eq!(stack.tcp_readable(gone).map(|_| ()), invalid);
    assert_eq!(
        stack.tcp_shutdown(gone, Shutdown::Write, 0, &mut frames),
        invalid
    );
    assert_eq!(
        stack.tcp_set_settings(
            gone,
            crate::tcp::Settings {
                nodelay: true,
                ..Default::default()
            },
            0,
            &mut frames
        ),
        invalid
    );
    assert_eq!(
        stack.tcp_wait_writable(gone, &waiting, None).map(|_| ()),
        invalid
    );
    assert_eq!(stack.tcp_waiters(gone).map(|_| ()), invalid);
    // An unconnected socket has no connection to use.
    let unconnected = stack.tcp_open();
    let not_connected = Err(Error::NotConnected);
    assert_eq!(stack.tcp_connected(unconnected).map(|_| ()), not_connected);
    assert_eq!(read(&mut stack, unconnected, 1).map(|_| ()), not_connected);
    assert_eq!(
        stack
            .tcp_read_with(unconnected, <[u8]>::len, 0, &mut frames)
            .map(|_| ()),
        not_connected
    );
    assert_eq!(
        stack
            .tcp_write(unconnected, &[b"x"], 0, &mut frames)
            .map(|_| ()),
        not_connected
    );
    assert_eq!(stack.tcp_flushed(unconnected), Ok(true), "nothing to flush");
    assert!(format!("{stack:?}").contains("Unconnected"));
}

#[test]
fn keeps_bindings_apart() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    assert_eq!(
        stack.tcp_bind(server, loopback(0)),
        Err(Error::AddressInUse),
        "an accepted socket is bound already"
    );
    // Two sockets share a port on different addresses; closing one leaves the other bound.
    let first = stack.tcp_open();
    let port = stack.tcp_bind(first, loopback(0)).unwrap().port();
    let second = stack.tcp_open();
    stack
        .tcp_bind(second, socket_address(OUR_ADDRESS, port))
        .unwrap();
    stack.tcp_close(first, 0, &mut frames).unwrap();
    let third = stack.tcp_open();
    assert_eq!(
        stack.tcp_bind(third, socket_address(OUR_ADDRESS, port)),
        Err(Error::AddressInUse)
    );
    // A socket bound to a port whose old connection waits in TIME-WAIT cannot connect to the same peer again.
    let local = stack.tcp_local_address(client).unwrap().unwrap();
    let remote = stack.tcp_peer_address(client).unwrap();
    // The client closes first, so its side waits in TIME-WAIT.
    stack
        .tcp_shutdown(client, Shutdown::Write, 0, &mut frames)
        .unwrap();
    stack.tcp_close(server, 0, &mut frames).unwrap();
    stack.tcp_close(client, 0, &mut frames).unwrap();
    let again = stack.tcp_open();
    stack.tcp_bind(again, local).unwrap();
    assert_eq!(
        stack.tcp_connect(again, remote, 0, &mut frames),
        Err(Error::AddressInUse)
    );
    // A socket bound to a port, but not listening, does not answer SYNs: they are reset.
    let mut network = neighborly_stack();
    let idle = network.tcp_open();
    network
        .tcp_bind(idle, v4_socket(Ipv4Addr::UNSPECIFIED, 80))
        .unwrap();
    network.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.flags,
        Flags::RST | Flags::ACK
    );
}

#[test]
fn connects_through_the_gateway_and_to_its_own_address() {
    let mut stack = routed_stack();
    let mut frames = Frames::default();
    stack.neighbors.learn(GATEWAY, ROUTER, 0);
    let client = stack.tcp_open();
    stack
        .tcp_connect(
            client,
            socket_address(Address([192, 0, 2, 1]), 80),
            0,
            &mut frames,
        )
        .unwrap();
    let frame = &frames.sent[0];
    assert_eq!(&frame[..6], &ROUTER.0, "to the gateway's link address");
    assert_eq!(sent_tcp(frame).0.flags, Flags::SYN);
    // This host's own interface address is reached over loopback, from that address.
    let (listening, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 0));
    let port = stack.tcp_local_address(listening).unwrap().unwrap().port();
    let local = stack.tcp_open();
    stack
        .tcp_connect(local, socket_address(OUR_ADDRESS, port), 0, &mut frames)
        .unwrap();
    assert_eq!(
        stack.tcp_local_address(local).unwrap().unwrap().ip(),
        v4(OUR_ADDRESS)
    );
    assert_eq!(stack.tcp_connected(local), Ok(true));
    assert_eq!(frames.sent.len(), 1);
}

#[test]
fn forgets_a_half_open_connection_the_peer_resets() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (listening, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    stack.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    stack.receive(
        &tcp_frame(
            &Header {
                sequence: Sequence(1_001),
                flags: Flags::RST,
                ..syn(80)
            },
            &[],
        ),
        0,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(stack.tcp.exact_deadline(), None);
    assert_eq!(stack.tcp_accept(listening), Err(Error::WouldBlock));
    // Its place in the backlog is free again.
    stack.tcp_listen(listening, 1).unwrap();
    stack.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.flags,
        Flags::SYN | Flags::ACK
    );
}

#[test]
fn reads_shut_down_and_readiness_of_connections() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    assert_eq!(stack.tcp_readable(server), Ok(false));
    stack.tcp_write(client, &[b"x"], 0, &mut frames).unwrap();
    assert_eq!(stack.tcp_readable(server), Ok(true));
    stack
        .tcp_shutdown(server, Shutdown::Read, 0, &mut frames)
        .unwrap();
    assert_eq!(read(&mut stack, server, 1).unwrap(), b"");
    // A waiter registered and forgotten leaves nothing behind.
    let (_, waiting) = waker();
    let registration = stack.tcp_wait_readable(client, &waiting, None).unwrap();
    stack.tcp_forget_waiter(client, registration);
    assert_eq!(stack.tcp_waiters(client), Ok(0));
    // A connection blocked on a full device stays blocked while another one finishes.
    let blocked = stack.tcp_open();
    stack
        .tcp_connect(
            blocked,
            socket_address(PEER_ADDRESS, 80),
            0,
            &mut Frames {
                full: true,
                ..Frames::default()
            },
        )
        .unwrap();
    assert!(stack.is_blocked());
    stack.tcp_close(server, 0, &mut frames).unwrap();
    stack.tcp_close(client, 0, &mut frames).unwrap();
    stack.poll(
        TIME_WAIT,
        &mut Frames {
            full: true,
            ..Frames::default()
        },
    );
    assert!(stack.is_blocked());
}

// Regressions from the adversarial review.

fn submit(stack: &mut Stack, id: TcpId, length: usize, byte: u8) {
    stack
        .tcp_submit(id, Box::new(vec![byte; length]), 0, &mut Frames::default())
        .map_err(|(error, _)| error)
        .unwrap();
}

fn read_at(stack: &mut Stack, id: TcpId, length: usize, now: u64) -> Result<Vec<u8>, Error> {
    let mut buffer = vec![0; length];
    let count = stack.tcp_read(
        id,
        &mut [&mut buffer[..]],
        false,
        now,
        &mut Frames::default(),
    )?;
    buffer.truncate(count);
    Ok(buffer)
}

#[test]
fn settles_when_both_sides_probe_closed_windows() {
    // Window probes take no sequence space, and acknowledgments of segments carrying nothing acceptable are rate limited, so two closed windows cannot answer each other forever over loopback.
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    submit(&mut stack, client, 4 * BUFFER, 1);
    submit(&mut stack, server, 4 * BUFFER, 2);
    for _ in 0..40 {
        let deadline = stack.next_deadline().unwrap();
        stack.poll(deadline, &mut frames);
    }
    assert_eq!(read(&mut stack, server, 8).unwrap(), [1; 8]);
}

#[test]
fn resumes_as_soon_as_a_closed_window_opens() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    let total = 3 * BUFFER;
    submit(&mut stack, client, total, 7);
    // The reader is away while the window stays closed and the persist timer probes it.
    let mut now = 0;
    for _ in 0..20 {
        now = stack.next_deadline().unwrap();
        stack.poll(now, &mut frames);
    }
    // Once it reads, the rest arrives without waiting for a timer.
    let mut received = 0;
    while received < total {
        received += read_at(&mut stack, server, 1 << 20, now).unwrap().len();
    }
}

#[test]
fn chooses_ports_free_of_connections_waiting_out_time_wait() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    for _ in 0..2_000 {
        let client = stack.tcp_open();
        stack.tcp_connect(client, local, 0, &mut frames).unwrap();
        let (server, _) = stack.tcp_accept(listening).unwrap();
        // The client closes first, and waits out TIME-WAIT.
        stack.tcp_close(client, 0, &mut frames).unwrap();
        stack.tcp_close(server, 0, &mut frames).unwrap();
    }
}

#[test]
fn ignores_a_clock_that_goes_backwards() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    stack
        .tcp_write(client, &[&[0; 10]], 100, &mut frames)
        .unwrap();
    assert_eq!(read_at(&mut stack, server, 100, 50).unwrap().len(), 10);
}

#[test]
fn sends_owned_output_before_closing() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    // More than the send buffer can grow to hold, so that some is still to copy when the handle closes.
    let total = BUFFER_LIMIT + BUFFER;
    submit(&mut stack, client, total, 3);
    stack.tcp_close(client, 0, &mut frames).unwrap();
    let mut received = 0;
    loop {
        let data = read_at(&mut stack, server, 1 << 20, 0).unwrap();
        if data.is_empty() {
            break;
        }
        received += data.len();
    }
    assert_eq!(received, total);
    assert_eq!(
        effects(&mut stack).1.len(),
        1,
        "the owner is released once copied"
    );
}

#[test]
fn survives_hostile_segments() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (listening, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    let hostile = Header {
        options: crate::tcp::Options {
            maximum_segment_size: Some(0),
            window_scale: Some(200),
            ..crate::tcp::Options::default()
        },
        ..syn(80)
    };
    stack.receive(&tcp_frame(&hostile, &[]), 0, &mut frames, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(frames.sent.last().unwrap());
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(80)
    };
    stack.receive(&tcp_frame(&ack, &[]), 0, &mut frames, &mut Vec::new());
    let (server, _) = stack.tcp_accept(listening).unwrap();
    for index in 0..4_096u32 {
        let garbage = Header {
            sequence: Sequence(1_001u32.wrapping_add(index.wrapping_mul(0x9E37_79B9))),
            acknowledgment: Sequence(
                syn_ack
                    .sequence
                    .0
                    .wrapping_add(index.wrapping_mul(0x7F4A_7C15)),
            ),
            flags: Flags((index % 64) as u8),
            window: index as u16,
            ..syn(80)
        };
        stack.receive(
            &tcp_frame(&garbage, &vec![9; (index % 1400) as usize]),
            u64::from(index),
            &mut frames,
            &mut Vec::new(),
        );
    }
    let _ = stack.tcp_write(server, &[&[1; 5000]], 5_000, &mut frames);
    stack.poll(u64::MAX / 2, &mut frames);
}

#[test]
fn progresses_through_reads_alone() {
    // Without timers, as when nothing polls the stack: data moves as the reader reads, whatever the sizes.
    for chunk in [7, 1_000, 65_536, 1 << 20] {
        let mut stack = Stack::new(None);
        let (_, client, server) = connected(&mut stack);
        submit(&mut stack, client, 1 << 20, 5);
        let mut received = 0;
        while received < 1 << 20 {
            received += read_at(&mut stack, server, chunk, 0).unwrap().len();
        }
        for write in [1, 1_460, 65_496] {
            for nodelay in [false, true] {
                let mut stack = Stack::new(None);
                let mut frames = Frames::default();
                let (_, client, server) = connected(&mut stack);
                stack
                    .tcp_set_settings(
                        client,
                        crate::tcp::Settings {
                            nodelay,
                            ..Default::default()
                        },
                        0,
                        &mut frames,
                    )
                    .unwrap();
                let (total, data) = (200_000, vec![6; write]);
                let (mut sent, mut received) = (0, 0);
                while received < total {
                    let mut progressed = false;
                    if sent < total
                        && let Ok(count) = stack.tcp_write(
                            client,
                            &[&data[..write.min(total - sent)]],
                            0,
                            &mut frames,
                        )
                    {
                        sent += count;
                        progressed = true;
                    }
                    if let Ok(data) = read_at(&mut stack, server, chunk, 0) {
                        received += data.len();
                        progressed |= !data.is_empty();
                    }
                    assert!(
                        progressed,
                        "write {write}, read {chunk}, nodelay {nodelay}: stalled at {received}"
                    );
                }
            }
        }
    }
}

#[test]
fn progresses_through_borrowed_reads_alone() {
    // As `progresses_through_reads_alone`, with nothing to read into: taking the data reopens the window.
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    let mut read = |stack: &mut Stack| {
        let mut received = Vec::new();
        let taken = stack.tcp_read_with(
            server,
            |bytes| {
                let count = bytes.len().min(1_000);
                received.extend_from_slice(&bytes[..count]);
                count
            },
            0,
            &mut frames,
        );
        assert!(taken.is_err() || taken == Ok(received.len()));
        taken.map(|_| received)
    };
    assert_eq!(read(&mut stack), Err(Error::WouldBlock));
    submit(&mut stack, client, 1 << 20, 5);
    let mut received = 0;
    while received < 1 << 20 {
        let bytes = read(&mut stack).unwrap();
        assert!(!bytes.is_empty() && bytes.iter().all(|&byte| byte == 5));
        received += bytes.len();
    }
    stack.tcp_close(client, 0, &mut Frames::default()).unwrap();
    assert_eq!(read(&mut stack), Ok(vec![]), "the end of the data");
}

#[test]
fn echoes_through_reads_alone() {
    for chunk in [100, 1_460, 65_536, 1 << 20] {
        let mut stack = Stack::new(None);
        let mut frames = Frames::default();
        let (_, client, server) = connected(&mut stack);
        let (total, data) = (1 << 20, vec![1; chunk]);
        let (mut sent, mut received, mut pending) = (0, 0, Vec::new());
        while received < total {
            let mut progressed = false;
            if sent < total
                && let Ok(count) =
                    stack.tcp_write(client, &[&data[..chunk.min(total - sent)]], 0, &mut frames)
            {
                sent += count;
                progressed = true;
            }
            if pending.is_empty()
                && let Ok(data) = read_at(&mut stack, server, chunk, 0)
            {
                progressed |= !data.is_empty();
                pending = data;
            }
            if !pending.is_empty()
                && let Ok(count) = stack.tcp_write(server, &[&pending[..]], 0, &mut frames)
            {
                pending.drain(..count);
                progressed = true;
            }
            if let Ok(data) = read_at(&mut stack, client, chunk, 0) {
                received += data.len();
                progressed |= !data.is_empty();
            }
            assert!(progressed, "chunk {chunk}: stalled at {received}");
        }
    }
}

#[test]
fn acknowledges_a_new_connections_first_segments_at_once() {
    // Quick acknowledgments: a reader that peeks for a whole request, written in two pieces, sees it without a delayed acknowledgment's timer.
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    stack.tcp_write(client, &[b"HEAD"], 0, &mut frames).unwrap();
    stack.tcp_write(client, &[b"BODY"], 0, &mut frames).unwrap();
    let mut buffer = [0; 8];
    assert_eq!(
        stack.tcp_read(server, &mut [&mut buffer[..]], true, 0, &mut frames),
        Ok(8)
    );
}

#[test]
fn lets_a_new_syn_reopen_addresses_in_time_wait() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (listening, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 80));
    stack.receive(&tcp_frame(&syn(80), &[]), 0, &mut frames, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(frames.sent.last().unwrap());
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(80)
    };
    stack.receive(&tcp_frame(&ack, &[]), 0, &mut frames, &mut Vec::new());
    let (server, _) = stack.tcp_accept(listening).unwrap();
    // The server closes first, and waits out TIME-WAIT once the peer's FIN arrives.
    stack.tcp_close(server, 0, &mut frames).unwrap();
    let (fin, _) = sent_tcp(frames.sent.last().unwrap());
    let fin_ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: fin.sequence + 1,
        flags: Flags::ACK | Flags::FIN,
        ..syn(80)
    };
    stack.receive(&tcp_frame(&fin_ack, &[]), 0, &mut frames, &mut Vec::new());
    // A SYN beyond the old connection's sequence numbers starts a new one at once.
    stack.receive(
        &tcp_frame(
            &Header {
                sequence: Sequence(900_000),
                ..syn(80)
            },
            &[],
        ),
        1_000_000,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.flags,
        Flags::SYN | Flags::ACK
    );
}

/// A small deterministic generator for the fuzz test below.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

/// One run of the fuzz test: random writes and reads in one or both directions over loopback, with time jumping ahead by up to 30 s between single polls, as when the owner polls late; then the readers read everything with timers on time. Returns a description of any failure.
fn fuzz_late_timers(seed: u64, both: bool) -> Option<alloc::string::String> {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    if random.below(2) == 0 {
        stack
            .tcp_set_settings(
                client,
                crate::tcp::Settings {
                    nodelay: true,
                    ..Default::default()
                },
                0,
                &mut frames,
            )
            .unwrap();
    }
    let total = 200_000 + random.below(1_500_000) as usize;
    let ends = [(client, server), (server, client)];
    let directions = if both { 2 } else { 1 };
    let (mut sent, mut received) = ([0; 2], [0; 2]);
    let done = |sent: &[usize; 2], received: &[usize; 2]| {
        (0..directions).all(|direction| sent[direction] == total && received[direction] == total)
    };
    let jumps = [
        1_000_000,
        39_000_000,
        41_000_000,
        150_000_000,
        250_000_000,
        1_000_000_000,
        5_000_000_000,
        30_000_000_000,
    ];
    let mut now = 1;
    for _ in 0..3_000 {
        if done(&sent, &received) {
            break;
        }
        let direction = random.below(directions as u64) as usize;
        let (writer, reader) = ends[direction];
        if let Some(exact) = stack.tcp.exact_deadline() {
            assert!(
                stack
                    .tcp
                    .next_deadline()
                    .is_some_and(|known| known <= exact),
                "seed {seed}: a deadline was missed"
            );
        }
        match random.below(6) {
            0 | 1 if sent[direction] < total => {
                let length = (1 + random.below(200_000) as usize).min(total - sent[direction]);
                if let Ok(count) = stack.tcp_write(
                    writer,
                    &[&vec![direction as u8; length][..]],
                    now,
                    &mut frames,
                ) {
                    sent[direction] += count;
                }
            }
            0 | 1 => {}
            2 | 3 => {
                let length = 1 + random.below(300_000) as usize;
                if let Ok(data) = read_at(&mut stack, reader, length, now) {
                    received[direction] += data.len();
                }
            }
            4 => {
                now += jumps[random.below(jumps.len() as u64) as usize];
                stack.poll(now, &mut frames);
            }
            _ => {
                if let Some(deadline) = stack.next_deadline() {
                    now = now.max(deadline);
                    stack.poll(now, &mut frames);
                }
            }
        }
    }
    // Everything must arrive within 10 s of timer time, with the timers run on time.
    let start = now;
    while !done(&sent, &received) {
        let mut progressed = false;
        for (direction, &(writer, reader)) in ends.iter().enumerate().take(directions) {
            if sent[direction] < total
                && let Ok(count) = stack.tcp_write(
                    writer,
                    &[&vec![direction as u8; total - sent[direction]][..]],
                    now,
                    &mut frames,
                )
            {
                sent[direction] += count;
                progressed |= count > 0;
            }
            loop {
                match read_at(&mut stack, reader, 1 << 20, now) {
                    Ok(data) if !data.is_empty() => {
                        received[direction] += data.len();
                        progressed = true;
                    }
                    Ok(_) | Err(Error::WouldBlock) => break,
                    Err(error) => return Some(format!("seed {seed}, both {both}: {error}")),
                }
            }
        }
        if progressed {
            continue;
        }
        match stack.next_deadline() {
            Some(deadline) if deadline - start < 10_000_000_000 => {
                now = now.max(deadline);
                stack.poll(now, &mut frames);
            }
            _ => {
                return Some(format!(
                    "seed {seed}, both {both}: stalled with {received:?} of {total} received"
                ));
            }
        }
    }
    None
}

#[test]
fn delivers_everything_however_late_its_timers_run() {
    // `TCP_FUZZ_SEEDS` runs more; the review ran 4,000, which found one-way and two-way stalls in 4 of 8,000 runs before they were fixed.
    extern crate std;
    let seeds: u64 = std::env::var("TCP_FUZZ_SEEDS")
        .ok()
        .and_then(|seeds| seeds.parse().ok())
        .unwrap_or(100);
    let failures: Vec<_> = (1..=seeds)
        .flat_map(|seed| [false, true].map(|both| fuzz_late_timers(seed, both)))
        .flatten()
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn chooses_bound_ports_free_of_connections_waiting_out_time_wait() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    for _ in 0..2_000 {
        let client = stack.tcp_open();
        stack.tcp_bind(client, loopback(0)).unwrap();
        stack.tcp_connect(client, local, 0, &mut frames).unwrap();
        let (server, _) = stack.tcp_accept(listening).unwrap();
        stack.tcp_close(client, 0, &mut frames).unwrap();
        stack.tcp_close(server, 0, &mut frames).unwrap();
    }
}

#[test]
fn takes_the_acknowledgment_of_data_sent_before_a_window_closed() {
    // The receiver's scaled window cannot describe its last few bytes of room, so its right edge can move back a little; a timeout while the window looks closed must not forget the data sent into it.
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    let mut now = 1_000;
    for _ in 0..crate::tcp::connection::QUICK_ACKS {
        stack.tcp_write(client, &[b"x"], now, &mut frames).unwrap();
        read_at(&mut stack, server, 10, now).unwrap();
    }
    let fill = BUFFER - 130_997;
    assert_eq!(
        stack.tcp_write(client, &[&vec![1; fill][..]], now, &mut frames),
        Ok(fill)
    );
    now += 40_000_000;
    stack.poll(now, &mut frames);
    let burst = 130_992;
    assert_eq!(
        stack.tcp_write(client, &[&vec![2; burst][..]], now, &mut frames),
        Ok(burst)
    );
    // One late poll fires the retransmission timer and the delayed acknowledgment together.
    now += 300_000_000;
    stack.poll(now, &mut frames);
    stack
        .tcp_write(client, &[&[3; 1_000][..]], now, &mut frames)
        .unwrap();
    let total = fill + burst + 1_000;
    let mut received = 0;
    while received < total {
        let data = read_at(&mut stack, server, 1 << 20, now);
        match data {
            Ok(data) if !data.is_empty() => received += data.len(),
            _ => {
                let deadline = stack
                    .next_deadline()
                    .expect("a timer, while data is outstanding");
                assert!(
                    deadline < now + 10_000_000_000,
                    "stalled at {received} of {total}"
                );
                now = now.max(deadline);
                stack.poll(now, &mut frames);
            }
        }
    }
}

#[test]
fn keeps_a_new_connection_when_an_old_socket_on_its_addresses_closes() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (listening, local) = listener(&mut stack, loopback(0));
    let first = stack.tcp_open();
    stack.tcp_bind(first, loopback(45_000)).unwrap();
    stack.tcp_connect(first, local, 0, &mut frames).unwrap();
    let (old, _) = stack.tcp_accept(listening).unwrap();
    // The client leaves with data unread: a reset ends the server's connection, whose socket stays open.
    stack.tcp_write(old, &[b"unread"], 0, &mut frames).unwrap();
    stack.tcp_close(first, 0, &mut frames).unwrap();
    assert_eq!(stack.tcp_connected(old), Err(Error::ConnectionReset));
    // A new client from the same port takes the same addresses; then the server closes the old socket.
    let second = stack.tcp_open();
    stack.tcp_bind(second, loopback(45_000)).unwrap();
    stack.tcp_connect(second, local, 0, &mut frames).unwrap();
    let (new, _) = stack.tcp_accept(listening).unwrap();
    stack.tcp_close(old, 0, &mut frames).unwrap();
    stack
        .tcp_write(second, &[b"hello"], 0, &mut frames)
        .unwrap();
    assert_eq!(read(&mut stack, new, 16).unwrap(), b"hello");
    // Another connection to the listener's port comes and goes, while the first goes on.
    let third = stack.tcp_open();
    stack.tcp_connect(third, local, 0, &mut frames).unwrap();
    let (accepted, _) = stack.tcp_accept(listening).unwrap();
    stack.tcp_close(accepted, 0, &mut frames).unwrap();
    stack.tcp_close(third, 0, &mut frames).unwrap();
    stack.poll(TIME_WAIT, &mut frames);
    stack
        .tcp_write(second, &[b"still"], 0, &mut frames)
        .unwrap();
    assert_eq!(read(&mut stack, new, 16).unwrap(), b"still");
}

#[test]
fn offsets_each_connections_timestamps_by_a_keyed_hash() {
    let mut stack = neighborly_stack();
    stack.seed_tcp([1, 2, 3]);
    // A day after boot, a millisecond apart.
    let now = 86_400_000_000_000;
    let mut frames = Frames::default();
    let syn = |port: u16, now: u64, frames: &mut Frames, stack: &mut Stack| {
        let client = stack.tcp_open();
        stack
            .tcp_connect(client, socket_address(PEER_ADDRESS, port), now, frames)
            .unwrap();
        let (header, _) = sent_tcp(frames.sent.last().unwrap());
        (
            client,
            header.sequence,
            header.options.timestamp.unwrap().value,
        )
    };
    let (first, sequence, stamp) = syn(80, now, &mut frames, &mut stack);
    let (_, _, other) = syn(81, now + 1_000_000, &mut frames, &mut stack);
    let ticks = (now / 1_000_000) as u32;
    // Neither the clock nor the sequence number tells the offset, which differs between connections.
    assert_ne!(stamp.wrapping_sub(ticks), 0);
    assert_ne!(stamp.wrapping_sub(sequence.0), ticks);
    assert_ne!(stamp.wrapping_sub(ticks), other.wrapping_sub(ticks + 1));
    // The same addresses keep their offset, so that a new incarnation's timestamps follow on.
    let local = stack.tcp_local_address(first).unwrap().unwrap();
    stack.tcp_close(first, now, &mut frames).ok();
    let again = stack.tcp_open();
    stack.tcp_bind(again, local).ok();
    stack
        .tcp_connect(
            again,
            socket_address(PEER_ADDRESS, 80),
            now + 2_000_000,
            &mut frames,
        )
        .ok();
    let (header, _) = sent_tcp(frames.sent.last().unwrap());
    assert_eq!(
        header
            .options
            .timestamp
            .unwrap()
            .value
            .wrapping_sub(ticks + 2),
        stamp.wrapping_sub(ticks)
    );
}

#[test]
fn probes_an_idle_connection_when_keepalive_comes_due() {
    use crate::tcp::connection::KEEPALIVE_TIME;
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, socket_address(PEER_ADDRESS, 80), 0, &mut frames)
        .unwrap();
    let (syn, _) = sent_tcp(frames.sent.last().unwrap());
    let reply = Header {
        source_port: 80,
        destination_port: syn.source_port,
        sequence: Sequence(5_000),
        acknowledgment: syn.sequence + 1,
        flags: Flags::SYN | Flags::ACK,
        window: 65_535,
        ..Header::default()
    };
    stack.receive(&tcp_frame(&reply, &[]), 1_000, &mut frames, &mut Vec::new());
    assert_eq!(stack.tcp_connected(client), Ok(true));
    stack
        .tcp_set_settings(
            client,
            crate::tcp::Settings {
                keepalive: true,
                ..Default::default()
            },
            2_000,
            &mut frames,
        )
        .unwrap();
    // The SYN's retransmission timer, which the sockets' earliest deadline may still report, finds nothing due; then, idle from when it was turned on, the deadline is the probe's.
    stack.poll(1_000_000_000, &mut frames);
    // Idle from when it was turned on: the sockets' deadline is the probe's.
    assert_eq!(stack.tcp.next_deadline(), Some(2_000 + KEEPALIVE_TIME));
    let before = frames.sent.len();
    stack.poll(2_000 + KEEPALIVE_TIME, &mut frames);
    let (probe, payload) = sent_tcp(&frames.sent[before]);
    assert_eq!(probe.sequence, syn.sequence, "one before the next to send");
    assert_eq!(probe.flags, Flags::ACK);
    assert!(payload.is_empty());
}

#[test]
fn grows_buffers_for_fast_connections_within_a_budget() {
    // Two connections over loopback, read as fast as they are written, a millisecond a round: within the default budget, and within one of three buffers' worth.
    for budget in [None, Some(3 * BUFFER)] {
        let mut stack = Stack::new(None);
        let mut frames = Frames::default();
        if let Some(budget) = budget {
            stack.tcp.budget_buffer_memory(budget);
        }
        let (listening, local) = listener(&mut stack, loopback(0));
        let mut pairs = Vec::new();
        for _ in 0..2 {
            let client = stack.tcp_open();
            stack.tcp_connect(client, local, 0, &mut frames).unwrap();
            pairs.push((client, stack.tcp_accept(listening).unwrap().0));
        }
        for round in 1..200 {
            let now = round * 1_000_000;
            for &(client, server) in &pairs {
                let _ = stack.tcp_write(client, &[&[7; BUFFER]], now, &mut frames);
                while read_at(&mut stack, server, BUFFER, now).is_ok_and(|data| !data.is_empty()) {}
            }
        }
        let grown: Vec<usize> = pairs
            .iter()
            .flat_map(|&(client, server)| [stack.tcp.grown(client), stack.tcp.grown(server)])
            .collect();
        let (granted, total) = stack.tcp.granted();
        assert_eq!(granted, total);
        assert_eq!(total, grown.iter().sum::<usize>());
        match budget {
            // Every client's send buffer and every server's receive buffer grew.
            None => assert!(grown.iter().all(|&grown| grown > 0), "{grown:?}"),
            // The first pair grew until the budget was spent; the second, asking after, was given nothing.
            Some(budget) => {
                assert_eq!(grown[0] + grown[1], budget, "{grown:?}");
                assert_eq!(&grown[2..], [0, 0]);
            }
        }
        // Connections that go give back what they were granted.
        for (client, server) in pairs {
            stack.tcp_close(client, 300_000_000, &mut frames).unwrap();
            stack.tcp_close(server, 300_000_000, &mut frames).unwrap();
        }
        stack.poll(u64::MAX / 2, &mut frames);
        assert_eq!(stack.tcp.granted(), (0, 0));
    }
}

#[test]
fn advances_the_reader_epoch_whenever_readers_are_taken() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, server) = connected(&mut stack);
    let epoch = stack.tcp_reader_epoch(server).unwrap();
    assert!(
        Arc::ptr_eq(&epoch, &stack.tcp_reader_epoch(server).unwrap()),
        "made once"
    );
    let advanced = || epoch.load(Ordering::SeqCst);
    // Data with no reader waiting leaves it.
    stack.tcp_write(client, &[b"a"], 0, &mut frames).unwrap();
    effects(&mut stack);
    assert_eq!(advanced(), 0);
    assert_eq!(read(&mut stack, server, 8).unwrap(), b"a");
    // A reader woken by data advances it.
    let (woken, reader) = waker();
    stack.tcp_wait_readable(server, &reader, None).unwrap();
    stack.tcp_write(client, &[b"b"], 0, &mut frames).unwrap();
    assert_eq!(advanced(), 1);
    effects(&mut stack).0.into_iter().for_each(Waker::wake);
    assert_eq!(woken.0.load(Ordering::SeqCst), 1);
    assert_eq!(read(&mut stack, server, 8).unwrap(), b"b");
    // Forgetting a reader's registration does not, nor does moving it to the writers, nor waking a writer alone.
    let registration = stack.tcp_wait_readable(server, &reader, None).unwrap();
    stack.tcp_forget_waiter(server, registration);
    let registration = stack.tcp_wait_readable(server, &reader, None).unwrap();
    stack
        .tcp_wait_writable(server, &reader, Some(registration))
        .unwrap();
    assert_eq!(stack.tcp_waiters(server), Ok(1));
    assert_eq!(stack.take_all_waiters().len(), 1);
    assert_eq!(advanced(), 1);
    // Waking every waiter does, with a reader among them.
    stack.tcp_wait_readable(server, &reader, None).unwrap();
    assert_eq!(stack.take_all_waiters().len(), 1);
    assert_eq!(advanced(), 2);
    // So does closing the socket.
    stack.tcp_wait_readable(server, &reader, None).unwrap();
    stack.tcp_close(server, 0, &mut frames).unwrap();
    assert_eq!(advanced(), 3);
    assert_eq!(
        stack.tcp_reader_epoch(server).map(drop),
        Err(Error::InvalidSocket)
    );
}

#[test]
fn wakes_readers_when_reading_is_shut_down_before_owned_output_is_sent() {
    let mut stack = Stack::new(None);
    let mut frames = Frames::default();
    let (_, client, _server) = connected(&mut stack);
    // More than the send buffer can hold, so that some stays owned.
    let output: Vec<u8> = vec![7; BUFFER_LIMIT + BUFFER];
    stack
        .tcp_submit(client, Box::new(output), 0, &mut frames)
        .map_err(|(error, _)| error)
        .unwrap();
    effects(&mut stack);
    let epoch = stack.tcp_reader_epoch(client).unwrap();
    let (woken, reader) = waker();
    stack.tcp_wait_readable(client, &reader, None).unwrap();
    assert_eq!(
        stack.tcp_shutdown(client, Shutdown::Both, 0, &mut frames),
        Err(Error::WouldBlock),
        "writing waits for the owned output"
    );
    assert_eq!(
        epoch.load(Ordering::SeqCst),
        1,
        "reading is shut down at once"
    );
    effects(&mut stack).0.into_iter().for_each(Waker::wake);
    assert_eq!(woken.0.load(Ordering::SeqCst), 1);
    assert_eq!(read(&mut stack, client, 8).unwrap(), b"");
}
