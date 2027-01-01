// Released under the MIT License.
// Copyright, 2026-2027, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

use super::*;
use alloc::vec;
use core::net::SocketAddrV4;

mod simulation;

const CLIENT: SocketAddr = SocketAddr::V4(SocketAddrV4::new(
    core::net::Ipv4Addr::new(10, 77, 0, 1),
    40_000,
));
const SERVER: SocketAddr = SocketAddr::V4(SocketAddrV4::new(
    core::net::Ipv4Addr::new(10, 77, 0, 2),
    80,
));
/// Initial sequence numbers near the wrap, so that every test crosses it.
const CLIENT_ISS: Sequence = Sequence(u32::MAX - 100);
const SERVER_ISS: Sequence = Sequence(u32::MAX - 5_000);
const SEGMENT: usize = 1460;

type Segment = (Header, Vec<u8>);

/// The segments a connection emits now.
fn emitted(connection: &mut Connection, now: u64) -> Vec<Segment> {
    let mut segments = Vec::new();
    connection.transmit(now, &mut |header, payload| {
        segments.push((*header, payload.concat()));
        true
    });
    segments
}

fn deliver(connection: &mut Connection, segments: &[Segment], now: u64) {
    for (header, payload) in segments {
        connection.receive(header, payload, now);
    }
}

/// Exchange segments until both sides are quiet, returning how many crossed.
fn settle(a: &mut Connection, b: &mut Connection, now: u64) -> usize {
    let mut crossed = 0;
    loop {
        let from_a = emitted(a, now);
        deliver(b, &from_a, now);
        let from_b = emitted(b, now);
        deliver(a, &from_b, now);
        if from_a.is_empty() && from_b.is_empty() {
            return crossed;
        }
        crossed += from_a.len() + from_b.len();
    }
}

/// A connected pair, after the three-way handshake at time zero, without timestamps, so that segments carry `SEGMENT` bytes, and without selective acknowledgments, so that loss recovery is NewReno's.
fn pair() -> (Connection, Connection) {
    pair_with(false, false)
}

/// A connected pair, with timestamps if `timestamps`, selective acknowledgments if `sack`, and Reno's congestion control.
fn pair_with(timestamps: bool, sack: bool) -> (Connection, Connection) {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    client.offer_timestamps = timestamps;
    client.offer_sack = sack;
    let syn = emitted(&mut client, 0);
    let mut server = Connection::accept(SERVER, CLIENT, &syn[0].0, SERVER_ISS, SEGMENT, 0);
    settle(&mut client, &mut server, 0);
    assert_eq!(
        (client.state(), server.state()),
        (State::Established, State::Established)
    );
    // The SYN-ACK's window is unscaled: let each side learn the scaled one, as the first segment from the other would teach it. And acknowledgments are delayed from the start, unless a test asks for quick ones.
    client.quick_acks = 0;
    server.quick_acks = 0;
    client.ack_pending = true;
    server.ack_pending = true;
    settle(&mut client, &mut server, 0);
    // Reno, whose window tests can follow by hand; the simulator measures CUBIC.
    client.algorithm = Algorithm::Reno;
    server.algorithm = Algorithm::Reno;
    (client, server)
}

/// Fill `connection`'s receive buffer but for `room` bytes, as though its peer had sent the data, filling the window it was offered, so that nothing of that offer is left to keep.
fn fill(connection: &mut Connection, room: usize) {
    let fill = connection.receive_window() - room;
    connection
        .receive_buffer
        .extend(core::iter::repeat_n(0, fill));
    connection.advertised = 0;
}

fn read_all(connection: &mut Connection) -> Vec<u8> {
    let mut buffer = vec![0; BUFFER];
    match connection.read([&mut buffer[..]], false) {
        Ok(length) => buffer[..length].to_vec(),
        Err(Error::WouldBlock) => Vec::new(),
        Err(error) => panic!("{error}"),
    }
}

fn read_some(connection: &mut Connection, length: usize) -> Vec<u8> {
    let mut buffer = vec![0; length];
    let length = connection.read([&mut buffer[..]], false).unwrap();
    buffer.truncate(length);
    buffer
}

#[test]
fn shakes_hands_and_negotiates_options() {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    assert_eq!(client.connected(), Ok(false));
    assert!(!client.writable());
    assert_eq!(client.write([&b"early"[..]]), Err(Error::WouldBlock));
    let syn = emitted(&mut client, 0);
    let (header, _) = &syn[0];
    assert_eq!(header.flags, Flags::SYN);
    assert_eq!(header.sequence, CLIENT_ISS);
    assert_eq!(header.options.maximum_segment_size, Some(SEGMENT as u16));
    assert_eq!(header.options.window_scale, Some(shift_for(BUFFER_LIMIT)));
    assert_eq!(header.window, u16::MAX, "a SYN's window is not scaled");
    assert_eq!(
        header.options.timestamp,
        Some(Timestamp { value: 0, echo: 0 }),
        "the clock, from the offset the socket table sets, here none"
    );
    assert!(
        emitted(&mut client, 0).is_empty(),
        "one SYN until the timer expires"
    );
    let mut server = Connection::accept(SERVER, CLIENT, header, SERVER_ISS, 9000, 0);
    server.set_timestamp_offset(7);
    assert_eq!(server.connected(), Ok(false));
    let syn_ack = emitted(&mut server, 0);
    let (reply, _) = &syn_ack[0];
    assert_eq!(reply.flags, Flags::SYN | Flags::ACK);
    assert_eq!(reply.acknowledgment, CLIENT_ISS + 1);
    assert_eq!(reply.options.maximum_segment_size, Some(9000));
    assert_eq!(
        reply.options.timestamp,
        Some(Timestamp { value: 7, echo: 0 })
    );
    deliver(&mut client, &syn_ack, 1_000);
    assert_eq!(client.connected(), Ok(true));
    // The smaller of the two, less the timestamps that every segment carries.
    assert_eq!(client.segment_size, SEGMENT - TIMESTAMP_LENGTH);
    assert_eq!(server.segment_size, SEGMENT - TIMESTAMP_LENGTH);
    let ack = emitted(&mut client, 1_000);
    assert_eq!(ack[0].0.flags, Flags::ACK);
    assert_eq!(ack[0].0.options.timestamp.unwrap().echo, 7);
    deliver(&mut server, &ack, 2_000);
    assert_eq!(server.connected(), Ok(true));
    assert_eq!(client.smoothed, Some(1_000), "the SYN was timed");
    assert_eq!(server.smoothed, Some(2_000), "and the SYN-ACK");
    assert_eq!(
        (client.send_shift, server.send_shift),
        (shift_for(BUFFER_LIMIT), shift_for(BUFFER_LIMIT))
    );
    assert!(client.writable() && !client.readable());
}

#[test]
fn sends_timestamps_only_if_both_offer_them() {
    // A peer that offers none: neither side sends them, and segments keep their room.
    let syn = Header {
        sequence: Sequence(7),
        flags: Flags::SYN,
        window: 1000,
        options: Options {
            maximum_segment_size: Some(SEGMENT as u16),
            ..Options::default()
        },
        ..Header::default()
    };
    let mut server = Connection::accept(SERVER, CLIENT, &syn, SERVER_ISS, SEGMENT, 0);
    assert_eq!(emitted(&mut server, 0)[0].0.options.timestamp, None);
    assert!(!server.timestamps);
    assert_eq!(server.segment_size, SEGMENT);
    // This side, told not to offer them, takes none that the peer offers.
    let (client, server) = pair_with(false, false);
    assert!(!client.timestamps && !server.timestamps);
    let (client, server) = pair_with(true, false);
    assert!(client.timestamps && server.timestamps);
}

#[test]
fn echoes_the_latest_timestamp_and_rejects_older_ones() {
    let (mut client, mut server) = pair_with(true, false);
    client.set_nodelay(true);
    client.write([&b"one"[..]]).unwrap();
    let first = emitted(&mut client, 5 * TIMESTAMP_TICK);
    let stamp = first[0].0.options.timestamp.unwrap().value;
    assert_eq!(stamp, 5);
    deliver(&mut server, &first, 5 * TIMESTAMP_TICK);
    assert_eq!(server.recent, stamp);
    let delayed = server.next_deadline().unwrap();
    server.poll(delayed);
    let acknowledgment = emitted(&mut server, delayed);
    assert_eq!(acknowledgment[0].0.options.timestamp.unwrap().echo, stamp);
    // Data beyond a gap is held, but its timestamp is not the one to echo: it does not reach the window's left edge.
    let later = Header {
        sequence: first[0].0.sequence + 100,
        options: Options {
            timestamp: Some(Timestamp {
                value: stamp + 50,
                echo: 0,
            }),
            ..Options::default()
        },
        ..first[0].0
    };
    server.receive(&later, b"x", 6 * TIMESTAMP_TICK);
    assert_eq!(server.recent, stamp);
    // An old duplicate, in sequence but with an older timestamp, is dropped and answered.
    emitted(&mut server, 6 * TIMESTAMP_TICK);
    let old = Header {
        sequence: first[0].0.sequence + 3,
        options: Options {
            timestamp: Some(Timestamp {
                value: stamp - 1,
                echo: 0,
            }),
            ..Options::default()
        },
        ..first[0].0
    };
    server.receive(&old, b"two", 7 * TIMESTAMP_TICK);
    assert!(server.ack_pending, "answered");
    assert_eq!(read_all(&mut server), b"one", "not taken");
    // So is one carrying nothing, if only so often; a reset is judged by its sequence number.
    server.receive(&old, &[], 8 * TIMESTAMP_TICK);
    let reset = Header {
        flags: Flags::RST,
        ..old
    };
    server.receive(&reset, &[], 9 * TIMESTAMP_TICK);
    assert_eq!(server.state(), State::Closed);
    assert_eq!(server.error(), Some(Error::ConnectionReset));
}

#[test]
fn forgets_a_timestamp_after_24_days() {
    let (mut client, mut server) = pair_with(true, false);
    client.set_nodelay(true);
    client.write([&b"one"[..]]).unwrap();
    let first = emitted(&mut client, 0);
    deliver(&mut server, &first, 0);
    let recent = server.recent;
    server.poll(server.next_deadline().unwrap());
    emitted(&mut server, ACK_DELAY);
    // Long idle, the peer's clock may have wrapped past what was recorded: its next segment is taken, and its timestamp, at the window's left edge, recorded.
    let much_later = Header {
        sequence: first[0].0.sequence + 3,
        options: Options {
            timestamp: Some(Timestamp {
                value: recent.wrapping_sub(1_000),
                echo: 0,
            }),
            ..Options::default()
        },
        ..first[0].0
    };
    server.receive(&much_later, b"two", TIMESTAMP_LIFETIME);
    assert_eq!(read_all(&mut server), b"onetwo");
    assert_eq!(server.recent, recent.wrapping_sub(1_000));
}

#[test]
fn takes_the_handshakes_timestamp_however_long_the_machine_has_run() {
    // Booted 25 days ago: the timestamp the SYN brought has only just been recorded, so a connection's start reordered is not mistaken for an old duplicate.
    let boot = 25 * 24 * 3_600 * 1_000_000_000;
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let syn = emitted(&mut client, boot);
    let mut server = Connection::accept(SERVER, CLIENT, &syn[0].0, SERVER_ISS, SEGMENT, boot);
    deliver(&mut client, &emitted(&mut server, boot), boot);
    deliver(&mut server, &emitted(&mut client, boot), boot);
    client.set_nodelay(true);
    client.write([&b"first"[..]]).unwrap();
    let first = emitted(&mut client, boot + TIMESTAMP_TICK);
    client.write([&b"second"[..]]).unwrap();
    let second = emitted(&mut client, boot + 2 * TIMESTAMP_TICK);
    deliver(&mut server, &second, boot + 3 * TIMESTAMP_TICK);
    assert_eq!(
        server.recent,
        syn[0].0.options.timestamp.unwrap().value,
        "held data's timestamp is not the latest"
    );
    deliver(&mut server, &first, boot + 3 * TIMESTAMP_TICK);
    assert_eq!(read_all(&mut server), b"firstsecond");
}

#[test]
fn takes_a_silent_peers_timestamp_after_24_days() {
    // A bare handshake, after which the server says nothing for 25 days: the timestamp its SYN-ACK brought has expired, so its next segment is taken.
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let syn = emitted(&mut client, 0);
    let mut server = Connection::accept(SERVER, CLIENT, &syn[0].0, SERVER_ISS, SEGMENT, 0);
    deliver(&mut client, &emitted(&mut server, 0), 0);
    deliver(&mut server, &emitted(&mut client, 0), 0);
    assert!(client.timestamps && server.timestamps);
    let later = 25 * 24 * 3_600 * 1_000_000_000;
    server.set_nodelay(true);
    server.write([&b"news"[..]]).unwrap();
    let mut news = emitted(&mut server, later);
    // Its clock has wrapped past half its range since: older, by comparison.
    let stamp = news[0].0.options.timestamp.as_mut().unwrap();
    stamp.value = client.recent.wrapping_sub(1);
    deliver(&mut client, &news, later);
    assert_eq!(read_all(&mut client), b"news");
}

#[test]
fn takes_no_timestamp_from_a_segment_whose_acknowledgment_is_refused() {
    let (mut client, mut server) = pair_with(true, false);
    client.set_nodelay(true);
    client.write([&b"one"[..]]).unwrap();
    let mut first = emitted(&mut client, TIMESTAMP_TICK);
    let recent = server.recent;
    // In sequence, but acknowledging what the server never sent, and from a far future: refused, and its timestamp not taken.
    first[0].0.acknowledgment = server.high + 1_000;
    first[0].0.options.timestamp.as_mut().unwrap().value = recent.wrapping_add(1 << 30);
    deliver(&mut server, &first, TIMESTAMP_TICK);
    assert_eq!(server.recent, recent);
    assert!(read_all(&mut server).is_empty());
}

#[test]
fn measures_retransmissions_by_their_timestamps() {
    let (mut client, mut server) = pair_with(true, false);
    client.set_nodelay(true);
    client.write([&b"lost"[..]]).unwrap();
    emitted(&mut client, 0);
    // Lost, and sent again when the timer expires: Karn's algorithm cannot time it, but the echo can.
    let timeout = client.next_deadline().unwrap();
    client.poll(timeout);
    let again = emitted(&mut client, timeout);
    assert_eq!(client.sample, None);
    deliver(&mut server, &again, timeout + 30 * TIMESTAMP_TICK);
    server.poll(server.next_deadline().unwrap());
    let acknowledgment = emitted(&mut server, timeout + 30 * TIMESTAMP_TICK);
    let before = client.smoothed;
    deliver(&mut client, &acknowledgment, timeout + 50 * TIMESTAMP_TICK);
    assert_ne!(client.smoothed, before);
    assert_eq!(
        client.variation,
        (3 * before.unwrap() / 2 + before.unwrap().abs_diff(50 * TIMESTAMP_TICK)) / 4
    );
    // An echo of a time this side has not reached measures nothing.
    let (mut client, mut server) = pair_with(true, false);
    client.set_nodelay(true);
    client.write([&b"lost"[..]]).unwrap();
    emitted(&mut client, 0);
    let timeout = client.next_deadline().unwrap();
    client.poll(timeout);
    let again = emitted(&mut client, timeout);
    deliver(&mut server, &again, timeout);
    server.poll(server.next_deadline().unwrap());
    let mut acknowledgment = emitted(&mut server, timeout);
    let before = (client.smoothed, client.variation);
    // Nor does an echo of zero, as a peer that echoes nothing sends, which would otherwise seem hours old; it still acknowledges.
    let mut zero = acknowledgment.clone();
    zero[0].0.options.timestamp.as_mut().unwrap().echo = 0;
    zero[0].0.acknowledgment = client.unacknowledged + 1;
    deliver(&mut client, &zero, timeout + TIMESTAMP_TICK);
    assert_eq!((client.smoothed, client.variation), before);
    assert_eq!(client.retransmissions, 0, "it acknowledged data");
    client.retransmissions = 1;
    let stamp = acknowledgment[0].0.options.timestamp.as_mut().unwrap();
    stamp.echo = stamp.echo.wrapping_add(1_000_000);
    deliver(&mut client, &acknowledgment, timeout + TIMESTAMP_TICK);
    assert_eq!((client.smoothed, client.variation), before);
    assert_eq!(
        client.unacknowledged, client.high,
        "acknowledged all the same"
    );
}

#[test]
fn scales_windows_only_if_both_offer_to() {
    // A peer that offers no scaling: neither side scales, and the default segment size applies.
    let mut server = Connection::accept(
        SERVER,
        CLIENT,
        &Header {
            sequence: Sequence(7),
            flags: Flags::SYN,
            window: 1000,
            ..Header::default()
        },
        SERVER_ISS,
        SEGMENT,
        0,
    );
    let syn_ack = emitted(&mut server, 0);
    assert_eq!(syn_ack[0].0.options.window_scale, None);
    assert_eq!((server.send_shift, server.receive_shift), (0, 0));
    assert_eq!(server.segment_size, DEFAULT_SEGMENT_SIZE);
    assert_eq!(server.window, 1000);
    // A SYN-ACK without scaling turns the client's off.
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    emitted(&mut client, 0);
    client.receive(
        &Header {
            sequence: Sequence(7),
            acknowledgment: CLIENT_ISS + 1,
            flags: Flags::SYN | Flags::ACK,
            window: 1000,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.receive_shift, 0);
    let ack = emitted(&mut client, 0);
    assert_eq!(ack[0].0.window, u16::MAX, "an unscaled window is capped");
    // Shifts beyond 14 are taken as 14 (RFC 7323, section 2.3).
    let mut wide = Connection::accept(
        SERVER,
        CLIENT,
        &Header {
            flags: Flags::SYN,
            options: Options {
                maximum_segment_size: Some(0),
                window_scale: Some(20),
                ..Options::default()
            },
            ..Header::default()
        },
        SERVER_ISS,
        SEGMENT,
        0,
    );
    assert_eq!(wide.send_shift, 14);
    assert_eq!(
        wide.segment_size, MINIMUM_SEGMENT_SIZE,
        "a tiny segment size is raised"
    );
    wide.set_nodelay(true);
    assert!(wide.nodelay());
}

#[test]
fn transfers_data_both_ways_and_acknowledges_it() {
    let (mut client, mut server) = pair();
    assert_eq!(client.write([&b"hello, "[..], &b"server"[..]]), Ok(13));
    assert_eq!(client.write([&b""[..]]), Ok(0));
    let segments = emitted(&mut client, 10);
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0].0.flags, Flags::ACK | Flags::PSH);
    deliver(&mut server, &segments, 10);
    assert!(server.readable());
    // The acknowledgment is delayed, then sent when its timer expires, while nobody reads.
    assert!(emitted(&mut server, 10).is_empty());
    assert_eq!(server.next_deadline(), Some(10 + ACK_DELAY));
    server.poll(10 + ACK_DELAY - 1);
    assert!(emitted(&mut server, 10 + ACK_DELAY - 1).is_empty());
    server.poll(10 + ACK_DELAY);
    let ack = emitted(&mut server, 10 + ACK_DELAY);
    assert_eq!(ack[0].0.acknowledgment, client.next);
    deliver(&mut client, &ack, 10 + ACK_DELAY);
    assert_eq!(client.unacknowledged, client.next);
    assert_eq!(client.retransmit_deadline, None);
    let mut peeked = [0; 5];
    assert_eq!(server.read([&mut peeked[..]], true), Ok(5));
    assert_eq!(&peeked, b"hello");
    let (mut first, mut second) = ([0; 4], [0; 32]);
    assert_eq!(
        server.read([&mut first[..], &mut second[..]], false),
        Ok(13)
    );
    assert_eq!(
        (&first[..], &second[..9]),
        (&b"hell"[..], &b"o, server"[..])
    );
    assert_eq!(server.read([&mut first[..]], false), Err(Error::WouldBlock));
    // A reader that takes everything has its delayed acknowledgment sent at once.
    client.write([&b"more"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, 20), 20);
    assert!(emitted(&mut server, 20).is_empty());
    assert_eq!(read_all(&mut server), b"more");
    let ack = emitted(&mut server, 20);
    assert_eq!(ack[0].0.acknowledgment, client.next);
    deliver(&mut client, &ack, 20);
    // A reply carries the acknowledgment instead.
    client.write([&b"again"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, 25), 25);
    server.write([&b"reply"[..]]).unwrap();
    let reply = emitted(&mut server, 30);
    assert_eq!(reply.len(), 1);
    assert_eq!(reply[0].0.acknowledgment, client.next);
    deliver(&mut client, &reply, 30);
    assert_eq!(read_all(&mut client), b"reply");
}

#[test]
fn leaves_an_interactive_connections_acknowledgments_to_its_answers() {
    let (mut client, mut server) = pair();
    // A request, read: acknowledged at once, the connection not yet known to answer.
    client.write([&b"request"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, 10), 10);
    assert_eq!(read_all(&mut server), b"request");
    let ack = emitted(&mut server, 10);
    assert_eq!((ack.len(), ack[0].1.len()), (1, 0));
    deliver(&mut client, &ack, 10);
    // Answered soon after: interactive.
    server.write([&b"answer"[..]]).unwrap();
    deliver(&mut client, &emitted(&mut server, 20), 20);
    assert!(server.interactive);
    // The next request, read, is acknowledged by its answer alone.
    client.write([&b"again"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, 30), 30);
    assert_eq!(read_all(&mut server), b"again");
    assert!(emitted(&mut server, 30).is_empty(), "the answer carries it");
    server.write([&b"answered"[..]]).unwrap();
    let answer = emitted(&mut server, 40);
    assert_eq!(answer.len(), 1);
    assert_eq!(answer[0].0.acknowledgment, client.next);
    deliver(&mut client, &answer, 40);
    // Quick acknowledgments wait for the answer too.
    server.quick_acks = 1;
    client.write([&b"unanswered"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, 50), 50);
    assert!(emitted(&mut server, 50).is_empty());
    assert_eq!(server.quick_acks, 1);
    server.quick_acks = 0;
    // A request read but not answered at once: acknowledged soon, as a peer may wait for it, and the connection interactive again only once it answers.
    assert_eq!(read_all(&mut server), b"unanswered");
    assert!(emitted(&mut server, 50).is_empty());
    assert_eq!(server.next_deadline(), Some(50 + ANSWER_DELAY));
    server.poll(50 + ANSWER_DELAY);
    let ack = emitted(&mut server, 50 + ANSWER_DELAY);
    assert_eq!(ack[0].0.acknowledgment, client.next);
    deliver(&mut client, &ack, 50 + ANSWER_DELAY);
    assert!(!server.interactive);
    server.write([&b"answer"[..]]).unwrap();
    deliver(
        &mut client,
        &emitted(&mut server, 50 + ANSWER_DELAY),
        50 + ANSWER_DELAY,
    );
    assert!(server.interactive);
    // One not read: acknowledged when its timer expires, and the connection no longer interactive.
    let unread = 60 + ANSWER_DELAY;
    client.write([&b"unread"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, unread), unread);
    assert!(emitted(&mut server, unread).is_empty());
    server.poll(unread + ACK_DELAY);
    let ack = emitted(&mut server, unread + ACK_DELAY);
    assert_eq!(ack[0].0.acknowledgment, client.next);
    deliver(&mut client, &ack, unread + ACK_DELAY);
    assert!(!server.interactive);
    assert_eq!(read_all(&mut server), b"unread");
    // So the next, read, is acknowledged at once again; and data sent long after it arrived is no answer.
    let late = 100 + 3 * ACK_DELAY;
    client.write([&b"late"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, late), late);
    assert_eq!(read_all(&mut server), b"late");
    assert_eq!(emitted(&mut server, late).len(), 1);
    server.write([&b"news"[..]]).unwrap();
    deliver(
        &mut client,
        &emitted(&mut server, late + ACK_DELAY),
        late + ACK_DELAY,
    );
    assert!(!server.interactive);
    assert_eq!(read_all(&mut client), b"answeransweredanswernews");
}

#[test]
fn takes_no_retransmission_for_an_answer() {
    let (mut client, mut server) = pair();
    // Data the server sent before any arrived, lost.
    server.write([&b"lost"[..]]).unwrap();
    assert_eq!(emitted(&mut server, 0).len(), 1);
    let timeout = server.next_deadline().expect("the retransmission timer");
    // Data from the client, just before the timer expires: what is sent again then is no answer.
    client.write([&b"request"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, timeout - 1), timeout - 1);
    server.poll(timeout);
    let resent = emitted(&mut server, timeout);
    assert_eq!(resent[0].1, b"lost");
    assert!(!server.interactive);
}

#[test]
fn acknowledges_every_second_full_segment_at_once() {
    let (mut client, mut server) = pair();
    client.write([&[7; 2 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 2);
    deliver(&mut server, &segments[..1], 0);
    assert!(emitted(&mut server, 0).is_empty(), "one segment waits");
    deliver(&mut server, &segments[1..], 0);
    assert_eq!(
        emitted(&mut server, 0).len(),
        1,
        "the second is acknowledged at once"
    );
}

#[test]
fn counts_what_reassembly_takes_as_unacknowledged() {
    let (mut client, mut server) = pair();
    client.write([&[7; 2 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    // The second first, held beyond the gap; then the first, which fills it.
    deliver(&mut server, &segments[1..], 0);
    assert!(server.acknowledges_at_once());
    deliver(&mut server, &segments[..1], 0);
    assert_eq!(server.unacknowledged_received, 2 * SEGMENT);
    assert!(!server.acknowledges_at_once());
}

#[test]
fn moves_more_than_both_buffers_hold() {
    let (mut client, mut server) = pair();
    let total = 3 * BUFFER + 12_345;
    let data: Vec<u8> = (0..total).map(|index| (index % 251) as u8).collect();
    let (mut written, mut received) = (0, Vec::new());
    let mut now = 0;
    while received.len() < total {
        if written < total {
            match client.write([&data[written..]]) {
                Ok(count) => written += count,
                Err(Error::WouldBlock) => assert!(!client.writable()),
                Err(error) => panic!("{error}"),
            }
        }
        now += 1_000;
        settle(&mut client, &mut server, now);
        // Read in odd amounts, so that the buffers wrap at odd places.
        received.extend(read_some(&mut server, 70_001));
        // The opened window is advertised as the reader makes room; the delayed acknowledgments go out with their timers.
        server.poll(now + ACK_DELAY);
        client.poll(now + ACK_DELAY);
    }
    assert!(received == data);
    assert!(client.send_buffer.is_empty());
}

#[test]
fn probes_a_closed_window_until_it_opens() {
    let (mut client, mut server) = pair();
    // Fill the server's receive buffer without reading it.
    let data = vec![1; BUFFER + 10_000];
    let mut written = client.write([&data[..]]).unwrap();
    let mut now = 0;
    for _ in 0..50 {
        // Time passes as delayed acknowledgments go out.
        now += ACK_DELAY;
        client.poll(now);
        server.poll(now);
        settle(&mut client, &mut server, now);
        written += client.write([&data[written..]]).unwrap_or(0);
    }
    // The scaled window cannot describe the last few bytes of room, which stay empty.
    assert!(server.receive_window() < 1 << server.receive_shift);
    assert_eq!(client.window, 0);
    assert_eq!(
        client.high, client.unacknowledged,
        "probes take no sequence space"
    );
    let probe_at = client.next_deadline().expect("the persist timer");
    let congestion_window = client.congestion_window;
    // The probe, one before the unacknowledged data and empty, draws the closed window again; its answer draws no answer.
    client.poll(probe_at);
    let probe = emitted(&mut client, probe_at);
    assert_eq!(probe.len(), 1);
    assert_eq!(
        (probe[0].0.sequence, probe[0].1.len()),
        (client.unacknowledged + u32::MAX, 0)
    );
    deliver(&mut server, &probe, probe_at);
    let refusal = emitted(&mut server, probe_at);
    assert_eq!(refusal[0].0.window, 0);
    deliver(&mut client, &refusal, probe_at);
    assert!(emitted(&mut client, probe_at).is_empty());
    assert_eq!(
        client.congestion_window, congestion_window,
        "probing is not loss"
    );
    assert!(
        client.next_deadline().unwrap() > probe_at,
        "the next probe waits longer"
    );
    // The reader makes room, and the window update lets the data flow again.
    let opened = read_some(&mut server, 100_000);
    assert_eq!(opened.len(), 100_000);
    let update = emitted(&mut server, probe_at + 1);
    assert!(update[0].0.window > 0);
    deliver(&mut client, &update, probe_at + 1);
    settle(&mut client, &mut server, probe_at + 2);
    for step in 3..50 {
        let now = probe_at + step * ACK_DELAY;
        client.poll(now);
        server.poll(now);
        settle(&mut client, &mut server, now);
    }
    assert_eq!(read_all(&mut server).len(), BUFFER - 100_000 + 10_000);
}

#[test]
fn takes_acknowledgments_while_its_own_window_is_closed() {
    let (mut client, mut server) = pair();
    // Fill the server's receive buffer exactly, which a scaled window cannot quite do.
    fill(&mut server, 0);
    assert_eq!(server.receive_window(), 0);
    // The server sends data; the client's acknowledgment of it arrives with data the server cannot take.
    server.write([&b"reply"[..]]).unwrap();
    let reply = emitted(&mut server, 50);
    deliver(&mut client, &reply, 50);
    // A peer that ignores the closed window: its data cannot be taken, but its acknowledgment can.
    let carrying = Header {
        sequence: server.receive_next,
        acknowledgment: client.receive_next,
        flags: Flags::ACK,
        window: 100,
        ..Header::default()
    };
    server.receive(&carrying, b"x", 50);
    assert_eq!(
        server.unacknowledged, server.high,
        "the reply is acknowledged"
    );
    assert_eq!(server.receive_buffer.len(), BUFFER, "and the data refused");
}

fn lengths(segments: &[Segment]) -> Vec<usize> {
    segments.iter().map(|(_, payload)| payload.len()).collect()
}

#[test]
fn bursts_only_within_the_sizes_the_device_cuts() {
    // A device that cuts segments larger than the connection's alone: each segment sent as it is.
    let (mut client, _) = pair();
    client.set_burst(64_000);
    client.set_burst_sizes(Some((SEGMENT + 1, 9_728)));
    client.set_nodelay(true);
    client.write([&[1u8; 4096][..]]).unwrap();
    assert!(
        lengths(&emitted(&mut client, 1))
            .iter()
            .all(|&length| length <= SEGMENT)
    );
    // One that cuts the connection's: a burst.
    let (mut client, _) = pair();
    client.set_burst(64_000);
    client.set_burst_sizes(Some((88, SEGMENT)));
    client.set_nodelay(true);
    client.write([&[1u8; 4096][..]]).unwrap();
    assert_eq!(lengths(&emitted(&mut client, 1)), [4096]);
}

#[test]
fn hands_a_device_bursts_of_whole_segments_to_cut() {
    let (mut client, mut server) = pair();
    client.set_burst(64_000);
    client.set_nodelay(true);
    assert_eq!(client.segment_size(), SEGMENT);
    client.write([&[1u8; 4096][..]]).unwrap();
    let first = emitted(&mut client, 1);
    assert_eq!(
        lengths(&first),
        [4096],
        "the last of the data goes, short end and all"
    );
    assert!(first[0].0.flags.contains(Flags::PSH));
    // With that in flight, the congestion window of ten segments cuts the next burst short of a whole one: its short end waits.
    client.write([&[2u8; 20_000][..]]).unwrap();
    let cut = emitted(&mut client, 1);
    assert_eq!(
        lengths(&cut),
        [10 * SEGMENT - 4096 - (10 * SEGMENT - 4096) % SEGMENT]
    );
    assert!(!cut[0].0.flags.contains(Flags::PSH));
    deliver(&mut server, &first, 1);
    deliver(&mut server, &cut, 1);
    let mut received = read_all(&mut server);
    assert_eq!(&received[..4096], &[1u8; 4096][..]);
    settle(&mut client, &mut server, 2);
    received.extend(read_all(&mut server));
    assert_eq!(
        received.len(),
        24_096,
        "the rest follows as acknowledgments open the window"
    );
}

#[test]
fn cuts_a_burst_at_the_fragments_a_payload_has() {
    // Owned output in pieces of 100 bytes: a burst spans more of them than a payload has fragments, and is cut to the whole segments they hold; in pieces of 50, they hold less than a segment, which goes short.
    for (piece, first) in [(100, SEGMENT), (50, 16 * 50)] {
        let (mut client, mut server) = pair();
        client.set_burst(64_000);
        client.set_nodelay(true);
        let mut sent = Vec::new();
        for index in 0..200 {
            let bytes = alloc::vec![index as u8; piece];
            sent.extend_from_slice(&bytes);
            client.adopt(alloc::boxed::Box::new(bytes));
        }
        let segments = emitted(&mut client, 1);
        assert_eq!(lengths(&segments)[0], first);
        deliver(&mut server, &segments, 1);
        let mut received = read_all(&mut server);
        for now in 2..200 {
            settle(&mut client, &mut server, now);
            received.extend(read_all(&mut server));
        }
        assert!(received == sent);
        let mut released = Vec::new();
        client.take_released(&mut released);
        assert_eq!(released.len(), 200);
    }
}

#[test]
fn closes_with_a_burst_that_carries_the_rest() {
    let (mut client, mut server) = pair();
    client.set_burst(64_000);
    client.write([&[3u8; 5000][..]]).unwrap();
    client.close(1);
    let sent = emitted(&mut client, 1);
    assert_eq!(lengths(&sent), [5000]);
    assert!(sent[0].0.flags.contains(Flags::FIN | Flags::PSH));
    deliver(&mut server, &sent, 1);
    assert_eq!(read_all(&mut server), [3u8; 5000]);
    assert_eq!(server.state(), State::CloseWait);
}

#[test]
fn retransmits_a_lost_burst_a_segment_at_a_time() {
    let (mut client, mut server) = pair();
    client.set_burst(64_000);
    client.set_nodelay(true);
    client.write([&[4u8; 8000][..]]).unwrap();
    assert_eq!(lengths(&emitted(&mut client, 1)), [8000]);
    // Lost: after the timeout, the congestion window is a segment, and so is what goes again.
    let timeout = client.next_deadline().unwrap();
    client.poll(timeout);
    let again = emitted(&mut client, timeout);
    assert_eq!(lengths(&again), [SEGMENT]);
    deliver(&mut server, &again, timeout);
    // The server's delayed acknowledgment opens the window for the rest, which goes as a burst again.
    let delayed = server.next_deadline().unwrap();
    server.poll(delayed);
    settle(&mut client, &mut server, delayed);
    assert!(read_all(&mut server) == [4u8; 8000]);
}

#[test]
fn holds_a_bursts_short_end_for_nagle() {
    let (mut client, mut server) = pair();
    client.set_burst(64_000);
    client.write([&[1u8; 100][..]]).unwrap();
    let short = emitted(&mut client, 1);
    assert_eq!(lengths(&short), [100]);
    // Behind an unacknowledged short segment, a burst sends its whole segments and holds the short end.
    client.write([&[2u8; 4096][..]]).unwrap();
    let burst = emitted(&mut client, 1);
    assert_eq!(lengths(&burst), [2 * SEGMENT]);
    deliver(&mut server, &short, 1);
    deliver(&mut server, &burst, 1);
    let acknowledgment = emitted(&mut server, 1);
    deliver(&mut client, &acknowledgment, 1);
    assert_eq!(lengths(&emitted(&mut client, 1)), [4096 - 2 * SEGMENT]);
}

#[test]
fn delays_short_segments_while_data_is_in_flight_unless_told_not_to() {
    let (mut client, _) = pair();
    client.write([&b"a"[..]]).unwrap();
    assert_eq!(emitted(&mut client, 0).len(), 1);
    client.write([&b"b"[..]]).unwrap();
    assert!(emitted(&mut client, 0).is_empty(), "Nagle holds the second");
    client.set_nodelay(true);
    let sent = emitted(&mut client, 0);
    assert_eq!(sent[0].1, b"b");
}

#[test]
fn reassembles_segments_that_arrive_out_of_order() {
    let (mut client, mut server) = pair();
    client
        .write([
            &[1; SEGMENT][..],
            &[2; SEGMENT][..],
            &[3; SEGMENT][..],
            &[4; 10][..],
        ])
        .unwrap();
    client.shutdown_write();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 4);
    assert!(segments[3].0.flags.contains(Flags::FIN));
    // The last two, then the first, then a duplicate of the last, then the second.
    deliver(&mut server, &segments[2..], 0);
    assert_eq!(
        server.out_of_order.len(),
        1,
        "adjacent, so held as one range"
    );
    assert!(!server.fin_received, "the FIN waits for the data before it");
    let duplicates = emitted(&mut server, 0);
    assert_eq!(duplicates.len(), 1);
    deliver(&mut server, &segments[..1], 0);
    deliver(&mut server, &segments[3..], 0);
    deliver(&mut server, &segments[1..2], 0);
    assert!(server.out_of_order.is_empty());
    assert!(server.fin_received);
    assert_eq!(server.state(), State::CloseWait);
    let data = read_all(&mut server);
    assert_eq!(data.len(), 3 * SEGMENT + 10);
    assert!(data[SEGMENT..2 * SEGMENT].iter().all(|&byte| byte == 2));
    assert_eq!(
        server.read([&mut [0; 1][..]], false),
        Ok(0),
        "the end of the data"
    );
    // Overlapping segments: a held one that the in-order data has partly covered.
    let (mut client, mut server) = pair();
    client.write([&[5; 30][..]]).unwrap();
    client.set_nodelay(true);
    let whole = emitted(&mut client, 0);
    let (header, payload) = &whole[0];
    let tail = Header {
        sequence: header.sequence + 10,
        ..*header
    };
    server.receive(&tail, &payload[10..], 0);
    let middle = Header {
        sequence: header.sequence + 5,
        ..*header
    };
    server.receive(&middle, &payload[5..15], 0);
    server.receive(header, &payload[..20], 0);
    assert_eq!(read_all(&mut server).len(), 30);
    // A held range that in-order data covers entirely adds nothing.
    let (mut client, mut server) = pair();
    client.write([&[6; 30][..]]).unwrap();
    client.set_nodelay(true);
    let whole = emitted(&mut client, 0);
    let (header, payload) = &whole[0];
    let inner = Header {
        sequence: header.sequence + 10,
        ..*header
    };
    server.receive(&inner, &payload[10..15], 0);
    server.receive(header, payload, 0);
    assert!(server.out_of_order.is_empty());
    assert_eq!(read_all(&mut server), [6; 30]);
}

#[test]
fn holds_a_bounded_number_of_segments_out_of_order() {
    let (_, mut server) = pair();
    let start = server.receive_next;
    for index in 0..OUT_OF_ORDER_LIMIT as u32 + 5 {
        let header = Header {
            sequence: start + 10 + index * 10,
            acknowledgment: server.next,
            flags: Flags::ACK,
            window: 100,
            ..Header::default()
        };
        server.receive(&header, &[0; 5], 0);
    }
    assert_eq!(server.out_of_order.len(), OUT_OF_ORDER_LIMIT);
}

#[test]
fn holds_out_of_order_data_as_merged_ranges() {
    let (_, mut server) = pair();
    let start = server.receive_next;
    let window = server.receive_window();
    let at = |offset: usize, bytes: &[u8], server: &mut Connection| {
        let header = Header {
            sequence: start + offset as u32,
            acknowledgment: server.next,
            flags: Flags::ACK,
            window: 100,
            ..Header::default()
        };
        server.receive(&header, bytes, 0);
    };
    let ranges = |server: &Connection| {
        server
            .out_of_order
            .iter()
            .map(|(sequence, bytes, _)| {
                (
                    (*sequence - start) as usize,
                    bytes.iter().copied().collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>()
    };
    // Apart, then the next after the first, a retransmission within it, and one before the second that touches it.
    at(10, &[1; 10], &mut server);
    at(40, &[4; 10], &mut server);
    at(20, &[2; 5], &mut server);
    at(12, &[1; 3], &mut server);
    at(35, &[3; 5], &mut server);
    assert_eq!(
        ranges(&server),
        [
            (10, [vec![1; 10], vec![2; 5]].concat()),
            (35, [vec![3; 5], vec![4; 10]].concat())
        ]
    );
    // One that bridges the two, overlapping both, makes one range.
    at(24, &[9; 12], &mut server);
    assert_eq!(
        ranges(&server),
        [(
            10,
            [
                vec![1; 10],
                vec![2; 5],
                vec![9; 10],
                vec![3; 5],
                vec![4; 10]
            ]
            .concat()
        )]
    );
    // However they overlap, what is held stays within the window.
    for index in 0..4 {
        at(1 + index, &vec![0; window / 3], &mut server);
    }
    let held: usize = server
        .out_of_order
        .iter()
        .map(|(_, bytes, _)| bytes.len())
        .sum();
    assert!(held <= window);
    assert_eq!(server.out_of_order.len(), 1);
}

#[test]
fn retransmits_on_three_duplicate_acknowledgments_and_recovers() {
    let (mut client, mut server) = pair();
    client.write([&vec![9; 8 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 8);
    // The first is lost; the others each draw a duplicate acknowledgment.
    let mut duplicates = Vec::new();
    for segment in &segments[1..] {
        deliver(&mut server, core::slice::from_ref(segment), 0);
        duplicates.extend(emitted(&mut server, 0));
    }
    assert_eq!(duplicates.len(), 7);
    deliver(&mut client, &duplicates[..3], 0);
    assert!(client.recovery.is_some());
    let retransmitted = emitted(&mut client, 0);
    assert_eq!(retransmitted[0].0.sequence, segments[0].0.sequence);
    let window_in_recovery = client.congestion_window;
    deliver(&mut client, &duplicates[3..], 0);
    assert_eq!(
        client.congestion_window,
        window_in_recovery + 4 * SEGMENT,
        "each further duplicate inflates the window"
    );
    deliver(&mut server, &retransmitted[..1], 0);
    settle(&mut client, &mut server, 0);
    assert_eq!(client.recovery, None, "a full acknowledgment ends recovery");
    assert_eq!(client.congestion_window, client.threshold);
    assert_eq!(read_all(&mut server).len(), 8 * SEGMENT);
}

#[test]
fn retransmits_the_next_hole_on_a_partial_acknowledgment() {
    let (mut client, mut server) = pair();
    client.write([&vec![9; 8 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    // The first and third are lost.
    let mut duplicates = Vec::new();
    for segment in [&segments[1], &segments[3], &segments[4], &segments[5]] {
        deliver(&mut server, core::slice::from_ref(segment), 0);
        duplicates.extend(emitted(&mut server, 0));
    }
    deliver(&mut client, &duplicates[..3], 0);
    let first = emitted(&mut client, 0);
    deliver(&mut server, &first[..1], 0);
    let partial = emitted(&mut server, 0);
    assert_eq!(partial[0].0.acknowledgment, segments[2].0.sequence);
    deliver(&mut client, &partial, 0);
    assert!(client.recovery.is_some(), "still recovering");
    let next_hole = emitted(&mut client, 0);
    assert_eq!(next_hole[0].0.sequence, segments[2].0.sequence);
    deliver(&mut server, &next_hole[..1], 0);
    deliver(&mut server, &segments[6..], 0);
    settle(&mut client, &mut server, 0);
    assert_eq!(client.recovery, None);
    assert_eq!(read_all(&mut server).len(), 8 * SEGMENT);
}

#[test]
fn takes_selective_acknowledgments_only_if_both_offer_them() {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let syn = emitted(&mut client, 0);
    assert!(syn[0].0.options.sack_permitted);
    let mut server = Connection::accept(SERVER, CLIENT, &syn[0].0, SERVER_ISS, SEGMENT, 0);
    let syn_ack = emitted(&mut server, 0);
    assert!(syn_ack[0].0.options.sack_permitted);
    deliver(&mut client, &syn_ack, 0);
    assert!(client.sack && server.sack);
    // A peer that offers none is offered none in reply.
    let plain = Header {
        options: Options {
            sack_permitted: false,
            ..syn[0].0.options
        },
        ..syn[0].0
    };
    let mut server = Connection::accept(SERVER, CLIENT, &plain, SERVER_ISS, SEGMENT, 0);
    assert!(!server.sack);
    assert!(!emitted(&mut server, 0)[0].0.options.sack_permitted);
    // A side that does not offer them takes none.
    let (client, server) = pair_with(false, false);
    assert!(!client.sack && !server.sack);
}

/// The blocks of the last of `segments`.
fn blocks(segments: &[Segment]) -> Vec<(Sequence, Sequence)> {
    segments.last().unwrap().0.options.sack.iter().collect()
}

/// Where a segment's data starts and ends.
fn edges(segment: &Segment) -> (Sequence, Sequence) {
    (
        segment.0.sequence,
        segment.0.sequence + segment.1.len() as u32,
    )
}

#[test]
fn reports_held_data_in_sack_blocks_latest_first() {
    let (mut client, mut server) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![7; 10 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 10);
    // Each segment beyond the gap is acknowledged at once: its block first, then the others by how recently they grew.
    deliver(&mut server, &segments[1..2], 0);
    assert_eq!(blocks(&emitted(&mut server, 0)), [edges(&segments[1])]);
    deliver(&mut server, &segments[3..4], 0);
    assert_eq!(
        blocks(&emitted(&mut server, 0)),
        [edges(&segments[3]), edges(&segments[1])]
    );
    for index in [5, 7, 9] {
        deliver(&mut server, &segments[index..=index], 0);
    }
    assert_eq!(
        blocks(&emitted(&mut server, 0)),
        [9, 7, 5, 3].map(|index| edges(&segments[index])),
        "four at most"
    );
    // A segment that joins two ranges makes their union the latest.
    deliver(&mut server, &segments[2..3], 0);
    assert_eq!(
        blocks(&emitted(&mut server, 0)),
        [
            (segments[1].0.sequence, edges(&segments[3]).1),
            edges(&segments[9]),
            edges(&segments[7]),
            edges(&segments[5])
        ]
    );
    // Data that fills the first gap, but not the others, is acknowledged at once.
    deliver(&mut server, &segments[..1], 0);
    let acknowledgment = emitted(&mut server, 0);
    assert_eq!(acknowledgment[0].0.acknowledgment, segments[4].0.sequence);
    assert_eq!(
        blocks(&acknowledgment),
        [9, 7, 5].map(|index| edges(&segments[index]))
    );
    // While data is held, a segment of data carries no blocks, and an acknowledgment that does follows it; with nothing to acknowledge, none follows.
    server.set_nodelay(true);
    server.write([&b"reply"[..]]).unwrap();
    deliver(&mut server, &segments[6..7], 0);
    let sent = emitted(&mut server, 0);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].1, b"reply");
    assert!(sent[0].0.options.sack.is_empty());
    assert!(sent[1].1.is_empty());
    assert_eq!(
        blocks(&sent),
        [
            (segments[5].0.sequence, edges(&segments[7]).1),
            edges(&segments[9])
        ]
    );
    server.write([&b"more"[..]]).unwrap();
    assert_eq!(emitted(&mut server, 0).len(), 1);
    // Beside a timestamp, three at most.
    let (mut client, mut server) = pair_with(true, true);
    client.set_nodelay(true);
    client.write([&vec![7; 10 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    for index in [1, 3, 5, 7] {
        deliver(&mut server, &segments[index..=index], 0);
    }
    assert_eq!(
        blocks(&emitted(&mut server, 0)),
        [7, 5, 3].map(|index| edges(&segments[index]))
    );
}

/// A block whose edges are each within half the sequence space of the first byte unacknowledged, the highest sent and each other may still span more than half of it, as a confused or hostile peer may send: it is beyond what was sent, and ignored.
#[test]
fn ignores_sack_blocks_that_span_half_the_sequence_space() {
    let (mut client, mut server) = pair_with(false, true);
    client.write([&vec![7; 10 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 10);
    let (unacknowledged, high) = (client.unacknowledged, client.high);
    deliver(&mut server, &segments[1..2], 0);
    let mut acknowledgment = emitted(&mut server, 0);
    assert_eq!(blocks(&acknowledgment), [edges(&segments[1])]);
    // A block from a sixteenth of the space beyond to more than half; and one from the highest sequence number sent to half the space beyond it, as far behind it as beyond.
    let sack = &mut acknowledgment[0].0.options.sack;
    sack.push(unacknowledged + 0x1000_0000, unacknowledged + 0x8800_0000);
    sack.push(high, high + 0x8000_0000);
    deliver(&mut client, &acknowledgment, 0);
    assert_eq!(client.sacked, [edges(&segments[1])]);
    assert_eq!(client.recovery, None);
}

/// Such a block, taken, would have counted half the sequence space as held by the peer, and the pipe as nearly all of it, so that recovery began, retransmitted the first segment, and sent nothing more.
#[test]
fn keeps_sending_after_a_sack_block_that_spans_half_the_sequence_space() {
    let (mut client, mut server) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![7; 12 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 10, "the initial window");
    let unacknowledged = client.unacknowledged;
    deliver(&mut server, &segments[..2], 0);
    let mut acknowledgment = emitted(&mut server, 0);
    assert_eq!(acknowledgment[0].0.acknowledgment, edges(&segments[1]).1);
    acknowledgment[0]
        .0
        .options
        .sack
        .push(unacknowledged + 0x1000_0000, unacknowledged + 0x8800_0000);
    deliver(&mut client, &acknowledgment, 0);
    // The two segments acknowledged make room for two new ones, which go.
    let first_new = edges(&segments[9]).1;
    assert_eq!(
        emitted(&mut client, 0)
            .iter()
            .map(|(header, _)| header.sequence)
            .collect::<Vec<_>>(),
        [first_new, first_new + SEGMENT as u32]
    );
    assert!(client.sacked.is_empty());
    assert_eq!(client.recovery, None);
    assert_eq!(client.pipe(), 10 * SEGMENT);
}

/// Nagle's algorithm holds a short segment while an earlier one is unacknowledged. Once acknowledged, the earlier one is forgotten: remembered through more than half the sequence space sent since in full segments, it would read as ahead of what is acknowledged, and hold every short segment from then on, with nothing in flight to release it.
#[test]
fn sends_a_short_segment_after_half_the_sequence_space_of_full_ones() {
    let (mut client, mut server) = pair();
    client.write([&[1u8; 100][..]]).unwrap();
    server.quick_acks = 1;
    deliver(&mut server, &emitted(&mut client, 0), 0);
    let mut acknowledgment = emitted(&mut server, 0);
    deliver(&mut client, &acknowledgment, 0);
    assert_eq!(client.unacknowledged, client.high);
    // Three quarters of the sequence space, sent as full segments and acknowledged a quarter at a time.
    for _ in 0..3 {
        client.next = client.high + 0x4000_0000;
        client.high = client.next;
        acknowledgment[0].0.acknowledgment = client.high;
        deliver(&mut client, &acknowledgment, 0);
        assert_eq!(client.unacknowledged, client.high);
    }
    client.write([&[2u8; 100][..]]).unwrap();
    assert_eq!(lengths(&emitted(&mut client, 0)), [100]);
}

#[test]
fn retransmits_every_lost_hole_at_once_with_sack() {
    let (mut client, mut server) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![9; 10 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 10);
    // The second, fourth and sixth are lost.
    let mut acknowledgments = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        if ![1, 3, 5].contains(&index) {
            deliver(&mut server, core::slice::from_ref(segment), 0);
            acknowledgments.extend(emitted(&mut server, 0));
        }
    }
    deliver(&mut client, &acknowledgments, 0);
    assert!(client.recovery.is_some());
    assert_eq!(client.statistics().fast_recoveries, 1);
    assert_eq!(
        client.congestion_window,
        9 * SEGMENT / 2,
        "half what was in flight when the third report came, uninflated"
    );
    // A device without room takes none of them; they wait.
    client.transmit(0, &mut |_, _| false);
    assert!(client.retransmit_first);
    // Every hole that so much beyond it shows lost goes at once, rather than one a round trip.
    let retransmitted = emitted(&mut client, 0);
    assert_eq!(
        retransmitted
            .iter()
            .map(|(header, _)| header.sequence)
            .collect::<Vec<_>>(),
        [1, 3, 5].map(|index| segments[index].0.sequence)
    );
    assert_eq!(client.pipe(), 3 * SEGMENT);
    deliver(&mut server, &retransmitted, 0);
    let acknowledgment = emitted(&mut server, 0);
    assert_eq!(acknowledgment.len(), 1);
    assert_eq!(acknowledgment[0].0.acknowledgment, edges(&segments[9]).1);
    assert!(acknowledgment[0].0.options.sack.is_empty());
    deliver(&mut client, &acknowledgment, 0);
    assert_eq!(client.recovery, None);
    assert!(client.sacked.is_empty());
    assert_eq!(client.congestion_window, client.threshold);
    assert_eq!(client.statistics().retransmitted_segments, 3);
    assert_eq!(read_all(&mut server).len(), 10 * SEGMENT);
}

#[test]
fn sends_new_data_before_holes_not_yet_lost() {
    let (mut client, mut server) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![9; 12 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    assert_eq!(segments.len(), 10, "the initial window");
    // The first and the ninth are lost: too little arrives beyond the ninth to show it lost.
    let mut acknowledgments = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        if index != 0 && index != 8 {
            deliver(&mut server, core::slice::from_ref(segment), 0);
            acknowledgments.extend(emitted(&mut server, 0));
        }
    }
    deliver(&mut client, &acknowledgments, 0);
    assert_eq!(client.congestion_window, 5 * SEGMENT);
    // The first, which is lost; then new data, as the window less the pipe allows; then the ninth, which keeps acknowledgments coming.
    let sent = emitted(&mut client, 0);
    let first_new = segments[9].0.sequence + SEGMENT as u32;
    assert_eq!(
        sent.iter()
            .map(|(header, _)| header.sequence)
            .collect::<Vec<_>>(),
        [
            segments[0].0.sequence,
            first_new,
            first_new + SEGMENT as u32,
            segments[8].0.sequence
        ]
    );
    assert_eq!(client.pipe(), client.congestion_window);
    deliver(&mut server, &sent, 0);
    settle(&mut client, &mut server, 0);
    assert_eq!(client.recovery, None);
    assert_eq!(read_all(&mut server).len(), 12 * SEGMENT);
}

#[test]
fn times_nothing_in_sack_recovery() {
    let millisecond = 1_000_000;
    let (mut client, mut server) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![9; 30 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    let mut acknowledgments = Vec::new();
    for segment in &segments[1..] {
        deliver(&mut server, core::slice::from_ref(segment), 5 * millisecond);
        acknowledgments.extend(emitted(&mut server, 5 * millisecond));
    }
    deliver(&mut client, &acknowledgments, 10 * millisecond);
    // The first segment again, then new data, which is not timed: its acknowledgment waits for the holes below it.
    let sent = emitted(&mut client, 10 * millisecond);
    assert_eq!(sent[0].0.sequence, segments[0].0.sequence);
    assert!(sent.len() > 1);
    assert_eq!(client.sample, None);
    // Once recovery ends, timing begins again.
    deliver(&mut server, &sent, 15 * millisecond);
    settle(&mut client, &mut server, 20 * millisecond);
    assert_eq!(client.recovery, None);
    client.write([&vec![9; SEGMENT][..]]).unwrap();
    emitted(&mut client, 20 * millisecond);
    assert!(client.sample.is_some());
}

#[test]
fn times_no_segment_sent_again_in_newreno_recovery() {
    let (mut client, mut server) = pair();
    client.set_nodelay(true);
    client.write([&vec![9; 20 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    // The first and third are lost.
    let mut duplicates = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        if index != 0 && index != 2 {
            deliver(&mut server, core::slice::from_ref(segment), 0);
            duplicates.extend(emitted(&mut server, 0));
        }
    }
    deliver(&mut client, &duplicates, 0);
    // The first again, then new data, which the inflated window allows, and which is not timed: its acknowledgment waits for the holes below it, which go again.
    let sent = emitted(&mut client, 0);
    assert_eq!(sent[0].0.sequence, segments[0].0.sequence);
    assert!(sent.len() > 1);
    assert_eq!(client.sample, None);
    // The partial acknowledgment sends the third again, and more new data, still untimed.
    deliver(&mut server, &sent[..1], 0);
    deliver(&mut client, &emitted(&mut server, 0), 0);
    let hole = emitted(&mut client, 0);
    assert_eq!(hole[0].0.sequence, segments[2].0.sequence);
    assert_eq!(client.sample, None);
}

#[test]
fn counts_no_duplicate_that_reports_nothing_new() {
    let (mut client, mut server) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![9; 10 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    deliver(&mut server, &segments[..5], 0);
    let acknowledgment = emitted(&mut server, 0);
    deliver(&mut client, &acknowledgment, 0);
    assert_eq!(client.unacknowledged, segments[5].0.sequence);
    // Three acknowledgments of nothing new, each reporting a duplicate below the cumulative acknowledgment (RFC 2883): no loss.
    let mut duplicate = acknowledgment.last().unwrap().0;
    let mut sack = SackBlocks::default();
    sack.push(segments[2].0.sequence, segments[3].0.sequence);
    duplicate.options.sack = sack;
    for _ in 0..3 {
        client.receive(&duplicate, &[], 0);
    }
    assert_eq!(client.duplicates, 0);
    assert_eq!(client.recovery, None);
    // Three that report nothing at all, from a peer that takes SACK and sends no blocks, still mean a loss.
    duplicate.options.sack = SackBlocks::default();
    for _ in 0..3 {
        client.receive(&duplicate, &[], 0);
    }
    assert!(client.recovery.is_some());
}

/// A peer may send duplicate acknowledgments for as long as it likes, which only new data acknowledged or a timeout stops counting: the count saturates rather than overflowing.
#[test]
fn counts_duplicates_without_overflowing() {
    let (mut client, mut server) = pair();
    client.write([&vec![9; 4 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, 0);
    deliver(&mut server, &segments[1..2], 0);
    let duplicate = emitted(&mut server, 0);
    assert_eq!(duplicate[0].0.acknowledgment, client.unacknowledged);
    client.duplicates = u32::MAX;
    deliver(&mut client, &duplicate, 0);
    assert_eq!(client.duplicates, u32::MAX);
    assert!(client.recovery.is_some());
}

/// A round of bulk data from `client` at `now`: as much as the windows allow, delivered after 5 ms, and acknowledged 5 ms later.
fn bulk_round(client: &mut Connection, server: &mut Connection, now: u64) {
    let millisecond = 1_000_000;
    let _ = client.write([&vec![1; BUFFER][..]]);
    let segments = emitted(client, now);
    deliver(server, &segments, now + 5 * millisecond);
    read_all(server);
    server.poll(server.next_deadline().unwrap().max(now + 5 * millisecond));
    let acknowledgments = emitted(server, now + 5 * millisecond);
    deliver(client, &acknowledgments, now + 10 * millisecond);
}

#[test]
fn counts_no_idle_time_in_cubics_epoch() {
    let millisecond = 1_000_000;
    // How much the window grows in three round trips after `idle`, in congestion avoidance after a loss at 30 segments.
    let growth = |idle: u64| {
        let (mut client, mut server) = pair_with(false, false);
        client.algorithm = Algorithm::Cubic;
        client.set_nodelay(true);
        client.smoothed = Some(10 * millisecond);
        client.congestion_window = 30 * SEGMENT;
        client.threshold = client.reduce(30 * SEGMENT);
        client.congestion_window = client.threshold;
        let mut now = 0;
        for _ in 0..10 {
            bulk_round(&mut client, &mut server, now);
            now += 10 * millisecond;
        }
        // Everything acknowledged, and nothing sent while idle.
        assert_eq!(client.unacknowledged, client.high);
        now += idle;
        let before = client.congestion_window;
        for _ in 0..3 {
            bulk_round(&mut client, &mut server, now);
            now += 10 * millisecond;
        }
        client.congestion_window - before
    };
    let busy = growth(0);
    let idle = growth(60_000 * millisecond);
    assert!(idle <= busy + SEGMENT, "{busy} {idle}");
}

#[test]
fn probes_an_idle_peer_and_gives_up_on_a_silent_one() {
    let (mut client, mut server) = pair();
    assert_eq!(client.next_deadline(), None, "off by default");
    client.set_keepalive(true, 1_000);
    assert!(client.keepalive());
    let first = 1_000 + KEEPALIVE_TIME;
    assert_eq!(client.next_deadline(), Some(first));
    client.poll(first - 1);
    assert!(emitted(&mut client, first - 1).is_empty());
    // Idle long enough: a probe, one before the next sequence number to send, which the peer answers.
    client.poll(first);
    let probe = emitted(&mut client, first);
    assert_eq!(probe.len(), 1);
    assert_eq!(probe[0].0.sequence, client.unacknowledged + u32::MAX);
    assert_eq!(probe[0].0.flags, Flags::ACK);
    assert!(probe[0].1.is_empty());
    assert_eq!(client.next_deadline(), Some(first + KEEPALIVE_INTERVAL));
    deliver(&mut server, &probe, first);
    let answer = emitted(&mut server, first);
    assert_eq!(answer.len(), 1);
    deliver(&mut client, &answer, first + 10);
    assert_eq!(
        client.next_deadline(),
        Some(first + 10 + KEEPALIVE_TIME),
        "heard from: idle again from the answer"
    );
    // A silent peer: a probe each interval, then a timeout and a reset.
    let mut now = first + 10 + KEEPALIVE_TIME;
    for _ in 0..KEEPALIVE_PROBES {
        assert_eq!(client.next_deadline(), Some(now));
        client.poll(now);
        assert_eq!(emitted(&mut client, now).len(), 1);
        now += KEEPALIVE_INTERVAL;
    }
    client.poll(now);
    assert_eq!(client.state(), State::Closed);
    assert_eq!(client.error(), Some(Error::TimedOut));
    assert_eq!(emitted(&mut client, now)[0].0.flags, Flags::RST);
}

#[test]
fn hears_a_live_peer_through_timestamps_and_a_rebooted_one_reset() {
    for reset in [false, true] {
        let (mut client, mut server) = pair_with(true, true);
        client.set_keepalive(true, 0);
        let due = client.next_deadline().unwrap();
        client.poll(due);
        let probe = emitted(&mut client, due);
        assert_eq!(probe.len(), 1);
        if reset {
            // The peer rebooted: it answers an acknowledgment of nothing it knows with a reset at that acknowledgment (RFC 9293, section 3.10.7.1).
            let rst = Header {
                source_port: probe[0].0.destination_port,
                destination_port: probe[0].0.source_port,
                sequence: probe[0].0.acknowledgment,
                acknowledgment: Sequence(0),
                flags: Flags::RST,
                window: 0,
                options: Options::default(),
            };
            client.receive(&rst, &[], due + 1_000_000);
            assert_eq!(client.state(), State::Closed);
            assert_eq!(client.error(), Some(Error::ConnectionReset));
        } else {
            // A live peer, with timestamps: its answer passes PAWS, and counts as hearing from it.
            deliver(&mut server, &probe, due + 1_000_000);
            let answer = emitted(&mut server, due + 1_000_000);
            assert_eq!(answer.len(), 1);
            deliver(&mut client, &answer, due + 2_000_000);
            assert_eq!(client.keepalive_probes, 0);
            assert_eq!(
                client.next_deadline(),
                Some(due + 2_000_000 + KEEPALIVE_TIME)
            );
        }
    }
}

#[test]
fn keeps_alive_only_an_idle_synchronized_connection() {
    let (mut client, mut server) = pair();
    client.set_nodelay(true);
    client.set_keepalive(true, 0);
    // Data in flight: the retransmission timer watches the peer instead.
    client.write([&b"data"[..]]).unwrap();
    let data = emitted(&mut client, 5);
    assert_eq!(client.next_deadline(), client.retransmit_deadline);
    deliver(&mut server, &data, 5);
    server.poll(server.next_deadline().unwrap());
    deliver(&mut client, &emitted(&mut server, 5), 7);
    assert_eq!(client.next_deadline(), Some(7 + KEEPALIVE_TIME));
    // Turned off, nothing; on again, idle from then.
    client.set_keepalive(false, 9);
    assert_eq!(client.next_deadline(), None);
    client.set_keepalive(true, 20);
    client.set_keepalive(true, 30);
    assert_eq!(
        client.next_deadline(),
        Some(20 + KEEPALIVE_TIME),
        "already on"
    );
    // Closed for writing, waiting for the peer's FIN, it still probes.
    client.shutdown_write();
    let fin = emitted(&mut client, 40);
    deliver(&mut server, &fin, 40);
    deliver(&mut client, &emitted(&mut server, 40), 50);
    assert_eq!(client.state(), State::FinWait2);
    assert_eq!(client.next_deadline(), Some(50 + KEEPALIVE_TIME));
    // A device without room keeps the probe until it has some.
    client.poll(50 + KEEPALIVE_TIME);
    client.transmit(50 + KEEPALIVE_TIME, &mut |_, _| false);
    assert_eq!(emitted(&mut client, 50 + KEEPALIVE_TIME).len(), 1);
    // One due, then turned off before it went: it does not go.
    client.poll(50 + KEEPALIVE_TIME + KEEPALIVE_INTERVAL);
    client.set_keepalive(false, 60 + KEEPALIVE_TIME + KEEPALIVE_INTERVAL);
    assert!(emitted(&mut client, 60 + KEEPALIVE_TIME + KEEPALIVE_INTERVAL).is_empty());
    // Before the handshake finishes, nothing.
    let mut opening = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    opening.set_keepalive(true, 0);
    emitted(&mut opening, 0);
    assert_eq!(opening.next_deadline(), opening.retransmit_deadline);
}

#[test]
fn counts_no_reads_from_before_the_first_round_trip_towards_growth() {
    let millisecond = 1_000_000;
    let (mut client, mut server) = pair_with(true, true);
    client.set_nodelay(true);
    // Small requests, 500 bytes every 100 ms, each read at once, for a minute: no full segment, so no receive round trip, and nothing asked for.
    let mut now = 0;
    for _ in 0..600 {
        now += 100 * millisecond;
        client.write([&[1; 500][..]]).unwrap();
        let segments = emitted(&mut client, now);
        deliver(&mut server, &segments, now + millisecond);
        read_all(&mut server);
        deliver(
            &mut client,
            &emitted(&mut server, now + millisecond),
            now + 2 * millisecond,
        );
    }
    assert_eq!(server.receive_round_trip, None);
    assert_eq!(server.growth(), 0);
    // Then a full-sized request: the first round trip, from which reads are measured.
    now += 100 * millisecond;
    client.write([&vec![1; 2 * SEGMENT][..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, now), now + millisecond);
    assert!(server.receive_round_trip.is_some());
    assert_eq!(
        server.growth(),
        0,
        "the minute's reads are not one round trip's"
    );
}

/// A peer can stretch the receiver's round trip as far as it likes, as by sending a segment without a timestamp, which measures it by the window's arrival, and the next a day later, so that the application may read any amount in one: what it asks for saturates, within `BUFFER_LIMIT`, rather than overflowing.
#[test]
fn asks_for_no_more_than_the_limit_however_much_is_read_in_a_round_trip() {
    // After a round trip whose read was a buffer's, so that the product saturates; and after one whose read was a byte, so that the growth it divides by that also saturates.
    for (space, read) in [(BUFFER, 1 << 41), (1, 1 << 40)] {
        let (_, mut server) = pair();
        server.receive_round_trip = Some(86_400 * 1_000_000_000);
        server.space_since = (0, 0);
        server.space = space;
        server.read_total = read;
        server.adjust_receive_space(86_400 * 1_000_000_000);
        assert_eq!(server.receive_wanted, BUFFER_LIMIT);
        assert_eq!(server.space, read as usize);
    }
}

#[test]
fn never_takes_back_the_window_it_offered_nor_offers_beyond_the_buffer() {
    let (mut client, mut server) = pair();
    let shift = server.receive_shift;
    assert_eq!(shift, 8);
    // An offer of 512 bytes, then a byte: the room, 511, rounds down to 256, which would move the right edge back; what was offered is kept, rounded up.
    fill(&mut server, 512);
    server.ack_pending = true;
    let offer = emitted(&mut server, 0);
    assert_eq!(usize::from(offer[0].0.window) << shift, 512);
    client.set_nodelay(true);
    client.write([&b"x"[..]]).unwrap();
    deliver(&mut server, &emitted(&mut client, 0), 0);
    server.ack_pending = true;
    let kept = emitted(&mut server, 0);
    assert_eq!(usize::from(kept[0].0.window) << shift, 512);
    // Data up to that edge is taken, a byte beyond the buffer's end; past it, none.
    let segment = Header {
        sequence: server.receive_next,
        acknowledgment: server.high,
        flags: Flags::ACK,
        window: client.window_field(client.receive_shift) as u16,
        ..Header::default()
    };
    server.receive(&segment, &[2; 600], 0);
    assert_eq!(server.receive_buffer.len(), BUFFER + 1);
    // Full, it offers nothing, whatever was offered before.
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 0);
}

#[test]
fn forgets_the_least_round_trip_on_a_timeout() {
    // The path may have changed: HyStart judges against round trips measured from here.
    let (mut client, _) = pair();
    client.least_round_trip = Some(5);
    client.write([&b"lost"[..]]).unwrap();
    emitted(&mut client, 0);
    client.poll(client.next_deadline().unwrap());
    assert_eq!(client.least_round_trip, None);
}

#[test]
fn takes_what_was_sent_into_its_offer_after_its_buffer_fills() {
    let (client, mut server) = pair();
    // Room for 300 bytes: an offer of 256, the scale's step.
    fill(&mut server, 300);
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 1);
    let segment = |server: &Connection| Header {
        sequence: server.receive_next,
        acknowledgment: client.receive_next,
        flags: Flags::ACK,
        window: 100,
        ..Header::default()
    };
    // The client sends 200 bytes, which leaves the buffer 100 bytes of room, less than a step: the offer of the 56 bytes left is kept, rounded up to a step, rather than taken back.
    server.receive(&segment(&server), &[1; 200], 0);
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 1);
    // Then 150, filling the room and more, as that offer allowed: with none left, what is left of the offer is still kept, rather than taken back from under the 106 bytes the client may have sent after.
    server.receive(&segment(&server), &[2; 150], 0);
    assert_eq!(server.receive_window(), 0);
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 1);
    server.receive(&segment(&server), &[3; 106], 0);
    assert_eq!(server.receive_buffer.len(), BUFFER - 300 + 456);
    // Each acknowledgment rounds up what is left of the offer, which creeps by less than a step; a peer that fills it to its edge, as one sending whole segments does, closes it.
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 1);
    let left = server.promised();
    server.receive(&segment(&server), &vec![4; left], 0);
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 0);
    // Overfilled by `OVERFILL`, as only a peer making the edge creep could make it, the buffer keeps no offer: it closes, and takes nothing.
    fill(&mut server, 0);
    server.receive_buffer.extend(vec![0; OVERFILL]);
    server.advertised = 1 << server.receive_shift;
    server.ack_pending = true;
    assert_eq!(emitted(&mut server, 0)[0].0.window, 0);
    let length = server.receive_buffer.len();
    server.receive(&segment(&server), &[3], 0);
    assert_eq!(server.receive_buffer.len(), length);
}

#[test]
fn keeps_a_bounded_scoreboard_of_plausible_blocks() {
    let (mut client, _) = pair_with(false, true);
    client.set_nodelay(true);
    client.write([&vec![9; 10 * SEGMENT][..]]).unwrap();
    emitted(&mut client, 0);
    let first = client.unacknowledged;
    let sack = |blocks: &[(Sequence, Sequence)]| {
        let mut sack = SackBlocks::default();
        for &(start, end) in blocks {
            sack.push(start, end);
        }
        sack
    };
    // From the first unacknowledged byte, which the cumulative acknowledgment would cover; from before it, as a duplicate's report (RFC 2883); beyond what was sent; and backwards: all ignored.
    let implausible = sack(&[
        (first, first + 100),
        (Sequence(first.0.wrapping_sub(100)), first + 10),
        (first + 100, client.high + 1),
        (first + 200, first + 100),
    ]);
    assert_eq!(client.take_sack(&implausible), 0);
    assert!(client.sacked.is_empty());
    // Ranges merge with those they touch or overlap, counting only what is new.
    assert_eq!(
        client.take_sack(&sack(&[
            (first + 100, first + 200),
            (first + 300, first + 400)
        ])),
        200
    );
    assert_eq!(client.mark_sacked(first + 150, first + 350), 100);
    assert_eq!(client.mark_sacked(first + 400, first + 450), 50);
    assert_eq!(client.sacked, [(first + 100, first + 450)]);
    // At most `SCOREBOARD_LIMIT` ranges: one more is ignored, though ranges still merge.
    for index in 0..SCOREBOARD_LIMIT as u32 {
        client.mark_sacked(first + 1000 + 2 * index, first + 1001 + 2 * index);
    }
    assert_eq!(client.sacked.len(), SCOREBOARD_LIMIT);
    assert_eq!(client.mark_sacked(first + 5000, first + 5001), 0);
    assert_eq!(client.mark_sacked(first + 450, first + 460), 10);
    assert_eq!(client.sacked.len(), SCOREBOARD_LIMIT);
}

#[test]
fn skips_what_the_peer_holds_when_sending_again_after_a_timeout() {
    for cut in [false, true] {
        let (mut client, mut server) = pair_with(false, true);
        client.set_nodelay(true);
        client.write([&vec![9; 10 * SEGMENT][..]]).unwrap();
        let segments = emitted(&mut client, 0);
        // The first two are lost, and every acknowledgment of the rest: the timer expires, and what was reported is forgotten.
        deliver(&mut server, &segments[2..], 0);
        emitted(&mut server, 0);
        client.mark_sacked(segments[2].0.sequence, client.high);
        let timeout = client.next_deadline().unwrap();
        client.poll(timeout);
        assert!(client.sacked.is_empty());
        let first = emitted(&mut client, timeout);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0.sequence, segments[0].0.sequence);
        deliver(&mut server, &first, timeout);
        let mut acknowledgment = emitted(&mut server, timeout);
        assert_eq!(
            blocks(&acknowledgment),
            [(segments[2].0.sequence, client.high)]
        );
        if cut {
            // A block that starts within the next segment cuts it short, however short.
            let mut sack = SackBlocks::default();
            sack.push(segments[1].0.sequence + 500, client.high);
            acknowledgment[0].0.options.sack = sack;
        }
        // The acknowledgment reports what the peer holds: only the rest is sent again.
        deliver(&mut client, &acknowledgment, timeout);
        let again = emitted(&mut client, timeout);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].0.sequence, segments[1].0.sequence);
        assert_eq!(again[0].1.len(), if cut { 500 } else { SEGMENT });
        assert_eq!(client.next, client.high);
        if !cut {
            deliver(&mut server, &again, timeout);
            settle(&mut client, &mut server, timeout);
            assert_eq!(read_all(&mut server).len(), 10 * SEGMENT);
            assert_eq!(client.statistics().retransmitted_segments, 2);
        }
    }
}

#[test]
fn retransmits_when_the_timer_expires_and_backs_off() {
    let (mut client, mut server) = pair();
    client.write([&vec![3; 3 * SEGMENT][..]]).unwrap();
    let lost = emitted(&mut client, 0);
    assert_eq!(lost.len(), 3);
    let deadline = client.next_deadline().unwrap();
    let timeout = client.timeout;
    client.poll(deadline - 1);
    assert!(emitted(&mut client, deadline - 1).is_empty());
    client.poll(deadline);
    assert_eq!(client.congestion_window, SEGMENT, "one segment's window");
    let again = emitted(&mut client, deadline);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].0.sequence, lost[0].0.sequence);
    assert_eq!(client.timeout, 2 * timeout);
    deliver(&mut server, &again, deadline);
    // An acknowledgment of data sent before going back moves the next sequence number forward.
    deliver(&mut server, &lost[1..], deadline);
    settle(&mut client, &mut server, deadline);
    assert_eq!(client.next, client.high);
    assert_eq!(read_all(&mut server).len(), 3 * SEGMENT);
}

#[test]
fn grows_by_a_segment_an_acknowledgment_after_a_timeout() {
    // A flight of ten segments, the first lost: the timeout sends it again, and the acknowledgment that fills the hole acknowledges all ten. The window grows by a segment, not to the threshold at once, which would send half the flight in one burst.
    let (mut client, mut server) = pair();
    client.write([&vec![4; 10 * SEGMENT][..]]).unwrap();
    let flight = emitted(&mut client, 0);
    assert_eq!(flight.len(), 10);
    deliver(&mut server, &flight[1..], 0);
    emitted(&mut server, 0);
    let deadline = client.next_deadline().unwrap();
    client.poll(deadline);
    assert_eq!(client.congestion_window, SEGMENT);
    let threshold = client.threshold;
    assert!(threshold >= 2 * SEGMENT);
    let again = emitted(&mut client, deadline);
    assert_eq!(again.len(), 1);
    deliver(&mut server, &again, deadline);
    let acknowledgment = emitted(&mut server, deadline + ACK_DELAY);
    assert_eq!(
        acknowledgment.last().unwrap().0.acknowledgment,
        flight.last().unwrap().0.sequence + SEGMENT as u32,
        "all ten acknowledged at once"
    );
    deliver(&mut client, &acknowledgment, deadline + ACK_DELAY);
    assert_eq!(
        client.congestion_window,
        2 * SEGMENT,
        "a segment, not {threshold}"
    );
    // With what was sent before the timeout acknowledged, slow start grows by all an acknowledgment acknowledges again.
    assert_eq!(client.timed_out_to, None);
    client.write([&vec![5; 2 * SEGMENT][..]]).unwrap();
    let more = emitted(&mut client, deadline + ACK_DELAY);
    assert_eq!(more.len(), 2);
    deliver(&mut server, &more, deadline + ACK_DELAY);
    let both = emitted(&mut server, deadline + 2 * ACK_DELAY);
    deliver(
        &mut client,
        &both[both.len() - 1..],
        deadline + 2 * ACK_DELAY,
    );
    assert_eq!(client.congestion_window, 4 * SEGMENT);
}

#[test]
fn gives_up_after_too_many_retransmissions() {
    let (mut client, _) = pair();
    client.write([&b"lost"[..]]).unwrap();
    emitted(&mut client, 0);
    let mut now;
    for _ in 0..RETRANSMISSIONS {
        now = client.next_deadline().unwrap();
        client.poll(now);
        assert_eq!(emitted(&mut client, now).len(), 1);
    }
    assert_eq!(client.timeout, MAXIMUM_TIMEOUT, "backed off to the most");
    now = client.next_deadline().unwrap();
    client.poll(now);
    assert_eq!(client.error(), Some(Error::TimedOut));
    assert_eq!(client.connected(), Err(Error::TimedOut));
    let reset = emitted(&mut client, now);
    assert_eq!(reset[0].0.flags, Flags::RST);
    assert!(client.is_finished());
    assert_eq!(client.read([&mut [0; 4][..]], false), Err(Error::TimedOut));
    assert_eq!(client.write([&b"x"[..]]), Err(Error::TimedOut));
    assert!(client.readable() && client.writable());
}

#[test]
fn retries_the_handshake_then_gives_up() {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    emitted(&mut client, 0);
    let mut now;
    for attempt in 1..SYN_ATTEMPTS {
        now = client.next_deadline().unwrap();
        client.poll(now);
        let syn = emitted(&mut client, now);
        assert_eq!(syn[0].0.flags, Flags::SYN, "attempt {attempt}");
    }
    now = client.next_deadline().unwrap();
    client.poll(now);
    assert_eq!(client.connected(), Err(Error::TimedOut));
    assert!(emitted(&mut client, now).is_empty());
    // A server whose SYN-ACK goes unanswered gives up too.
    let mut server = Connection::accept(
        SERVER,
        CLIENT,
        &Header {
            flags: Flags::SYN,
            ..Header::default()
        },
        SERVER_ISS,
        SEGMENT,
        0,
    );
    emitted(&mut server, 0);
    for _ in 1..SYN_ATTEMPTS {
        let now = server.next_deadline().unwrap();
        server.poll(now);
        assert_eq!(
            emitted(&mut server, now)[0].0.flags,
            Flags::SYN | Flags::ACK
        );
    }
    let now = server.next_deadline().unwrap();
    server.poll(now);
    assert_eq!(server.state(), State::Closed);
}

#[test]
fn sends_the_syn_ack_again_when_the_syn_repeats() {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let syn = emitted(&mut client, 0);
    let mut server = Connection::accept(SERVER, CLIENT, &syn[0].0, SERVER_ISS, SEGMENT, 0);
    emitted(&mut server, 0);
    deliver(&mut server, &syn, 5);
    let again = emitted(&mut server, 5);
    assert_eq!(again[0].0.flags, Flags::SYN | Flags::ACK);
    deliver(&mut client, &again, 5);
    settle(&mut client, &mut server, 5);
    assert_eq!(server.state(), State::Established);
    assert_eq!(
        server.smoothed, None,
        "a retransmitted SYN-ACK is not timed"
    );
}

#[test]
fn opens_simultaneously() {
    let mut a = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let mut b = Connection::connect(SERVER, CLIENT, SERVER_ISS, SEGMENT);
    let syn_a = emitted(&mut a, 0);
    let syn_b = emitted(&mut b, 0);
    deliver(&mut a, &syn_b, 0);
    deliver(&mut b, &syn_a, 0);
    assert_eq!(
        (a.state(), b.state()),
        (State::SynReceived, State::SynReceived)
    );
    // Each SYN-ACK is out of sequence for the other side, which answers it with an acknowledgment (RFC 9293, figure 8); one side's SYN-ACK crossed before the other had sent its own, so that side finishes when it sends its SYN-ACK again.
    settle(&mut a, &mut b, 0);
    assert_eq!(b.state(), State::Established);
    let now = a.next_deadline().unwrap();
    a.poll(now);
    settle(&mut a, &mut b, now);
    assert_eq!(
        (a.state(), b.state()),
        (State::Established, State::Established)
    );
}

#[test]
fn reports_a_refused_connection() {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    emitted(&mut client, 0);
    // A reset without an acknowledgment, or with an unacceptable one, is ignored.
    client.receive(
        &Header {
            flags: Flags::RST,
            ..Header::default()
        },
        &[],
        0,
    );
    client.receive(
        &Header {
            acknowledgment: CLIENT_ISS + 5,
            flags: Flags::RST | Flags::ACK,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.connected(), Ok(false));
    assert!(emitted(&mut client, 0).is_empty(), "and draws no reply");
    // Neither a segment without SYN.
    client.receive(
        &Header {
            acknowledgment: CLIENT_ISS + 1,
            flags: Flags::ACK,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.connected(), Ok(false));
    client.receive(
        &Header {
            acknowledgment: CLIENT_ISS + 1,
            flags: Flags::RST | Flags::ACK,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.connected(), Err(Error::ConnectionRefused));
    assert!(client.readable());
}

#[test]
fn resets_in_reply_to_unacceptable_acknowledgments_while_connecting() {
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    emitted(&mut client, 0);
    client.receive(
        &Header {
            acknowledgment: Sequence(12_345),
            flags: Flags::SYN | Flags::ACK,
            ..Header::default()
        },
        &[],
        0,
    );
    let reset = emitted(&mut client, 0);
    assert_eq!(
        (reset[0].0.flags, reset[0].0.sequence),
        (Flags::RST, Sequence(12_345))
    );
    assert_eq!(client.connected(), Ok(false), "still connecting");
    let mut server = Connection::accept(
        SERVER,
        CLIENT,
        &Header {
            sequence: Sequence(10),
            flags: Flags::SYN,
            ..Header::default()
        },
        SERVER_ISS,
        SEGMENT,
        0,
    );
    emitted(&mut server, 0);
    server.receive(
        &Header {
            sequence: Sequence(11),
            acknowledgment: Sequence(77),
            flags: Flags::ACK,
            ..Header::default()
        },
        &[],
        0,
    );
    let reset = emitted(&mut server, 0);
    assert_eq!(
        (reset[0].0.flags, reset[0].0.sequence),
        (Flags::RST, Sequence(77))
    );
    assert_eq!(server.state(), State::SynReceived);
}

#[test]
fn believes_only_resets_at_the_next_sequence_number() {
    let (mut client, _) = pair();
    let next = client.receive_next;
    client.receive(
        &Header {
            sequence: next + 100,
            flags: Flags::RST,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.state(), State::Established);
    let challenge = emitted(&mut client, 0);
    assert_eq!(challenge[0].0.flags, Flags::ACK);
    // One outside the window draws nothing.
    client.receive(
        &Header {
            sequence: next + BUFFER as u32 + 1,
            flags: Flags::RST,
            ..Header::default()
        },
        &[],
        0,
    );
    assert!(emitted(&mut client, 0).is_empty());
    client.receive(
        &Header {
            sequence: next,
            flags: Flags::RST,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.error(), Some(Error::ConnectionReset));
    assert_eq!(
        client.read([&mut [0; 1][..]], false),
        Err(Error::ConnectionReset)
    );
    // A reset in LAST-ACK reports no error: the peer had finished.
    let (mut client, mut server) = pair();
    client.shutdown_write();
    settle(&mut client, &mut server, 0);
    server.shutdown_write();
    assert_eq!(server.state(), State::LastAck);
    let next = server.receive_next;
    server.receive(
        &Header {
            sequence: next,
            flags: Flags::RST,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!((server.state(), server.error()), (State::Closed, None));
}

#[test]
fn challenges_syns_and_ignores_segments_without_acknowledgments() {
    let (mut client, _) = pair();
    let next = client.receive_next;
    client.receive(
        &Header {
            sequence: next,
            flags: Flags::SYN,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.state(), State::Established);
    assert_eq!(emitted(&mut client, 0)[0].0.flags, Flags::ACK);
    client.receive(
        &Header {
            sequence: next,
            ..Header::default()
        },
        b"data",
        0,
    );
    assert!(client.receive_buffer.is_empty());
    // An acknowledgment of what was never sent is answered, as often as the rate limit allows, and its segment dropped.
    let later = INVALID_ACK_INTERVAL;
    client.receive(
        &Header {
            sequence: next,
            acknowledgment: client.high + 10,
            flags: Flags::ACK,
            ..Header::default()
        },
        b"data",
        later,
    );
    assert!(client.receive_buffer.is_empty());
    assert_eq!(emitted(&mut client, later).len(), 1);
    // A segment outside the window is answered with an acknowledgment.
    client.receive(
        &Header {
            sequence: next + 1_000_000,
            acknowledgment: client.high,
            flags: Flags::ACK,
            ..Header::default()
        },
        b"far",
        0,
    );
    assert_eq!(emitted(&mut client, 0).len(), 1);
    // An old duplicate acknowledgment changes nothing.
    client.receive(
        &Header {
            sequence: next,
            acknowledgment: client.unacknowledged + u32::MAX,
            flags: Flags::ACK,
            window: 7,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(client.unacknowledged, client.high);
}

#[test]
fn acknowledges_retransmitted_data_again() {
    let (mut client, mut server) = pair();
    client.write([&b"once"[..]]).unwrap();
    let data = emitted(&mut client, 0);
    deliver(&mut server, &data, 0);
    deliver(&mut server, &data, 0);
    let ack = emitted(&mut server, 0);
    assert_eq!(ack.len(), 1, "the duplicate is acknowledged at once");
    assert_eq!(read_all(&mut server), b"once");
}

#[test]
fn closes_actively_through_time_wait() {
    let (mut client, mut server) = pair();
    client.write([&b"bye"[..]]).unwrap();
    client.shutdown_write();
    assert_eq!(client.state(), State::FinWait1);
    assert!(client.writable());
    assert_eq!(client.write([&b"x"[..]]), Err(Error::BrokenPipe));
    let segments = emitted(&mut client, 0);
    assert_eq!(segments[0].0.flags, Flags::ACK | Flags::PSH | Flags::FIN);
    deliver(&mut server, &segments, 0);
    assert_eq!(server.state(), State::CloseWait);
    assert_eq!(read_all(&mut server), b"bye");
    assert_eq!(server.read([&mut [0; 1][..]], false), Ok(0));
    deliver(&mut client, &emitted(&mut server, 0), 0);
    assert_eq!(client.state(), State::FinWait2);
    assert_eq!(
        client.next_deadline(),
        None,
        "an open socket waits in FIN-WAIT-2 for as long as it takes"
    );
    // The server may still send before it closes.
    server.write([&b"last words"[..]]).unwrap();
    server.shutdown_write();
    assert_eq!(server.state(), State::LastAck);
    deliver(&mut client, &emitted(&mut server, 1), 1);
    assert_eq!(client.state(), State::TimeWait);
    assert_eq!(read_all(&mut client), b"last words");
    let ack = emitted(&mut client, 1);
    deliver(&mut server, &ack, 1);
    assert!(server.is_finished());
    // A retransmitted FIN restarts TIME-WAIT; its end closes the connection.
    let fin = Header {
        sequence: client.receive_next + u32::MAX,
        acknowledgment: client.next,
        flags: Flags::ACK | Flags::FIN,
        ..Header::default()
    };
    client.receive(&fin, &[], 5);
    assert_eq!(emitted(&mut client, 5).len(), 1);
    client.close_deadline = Some(5 + TIME_WAIT);
    client.poll(5 + TIME_WAIT);
    assert!(client.is_finished());
    assert_eq!(client.read([&mut [0; 1][..]], false), Ok(0));
    assert_eq!(client.write([&b"x"[..]]), Err(Error::BrokenPipe));
}

#[test]
fn closes_simultaneously_through_closing() {
    let (mut client, mut server) = pair();
    client.shutdown_write();
    server.shutdown_write();
    let from_client = emitted(&mut client, 0);
    let from_server = emitted(&mut server, 0);
    deliver(&mut client, &from_server, 0);
    deliver(&mut server, &from_client, 0);
    assert_eq!(
        (client.state(), server.state()),
        (State::Closing, State::Closing)
    );
    settle(&mut client, &mut server, 0);
    assert_eq!(
        (client.state(), server.state()),
        (State::TimeWait, State::TimeWait)
    );
    // A segment with a FIN in TIME-WAIT restarts its timer.
    let fin = Header {
        sequence: client.receive_next,
        acknowledgment: client.next,
        flags: Flags::ACK | Flags::FIN,
        ..Header::default()
    };
    client.receive(&fin, &[], 9);
    assert_eq!(client.close_deadline, Some(9 + TIME_WAIT));
}

#[test]
fn closes_an_abandoned_connection_whose_peer_never_finishes() {
    let (mut client, mut server) = pair();
    client.close(0);
    assert!(client.is_orphaned());
    settle(&mut client, &mut server, 0);
    assert_eq!(client.state(), State::FinWait2);
    assert_eq!(client.next_deadline(), Some(FIN_TIMEOUT));
    client.poll(FIN_TIMEOUT);
    assert!(client.is_finished());
    // Closing in FIN-WAIT-2 starts the same timer.
    let (mut client, mut server) = pair();
    client.shutdown_write();
    settle(&mut client, &mut server, 0);
    client.close(3);
    assert_eq!(client.next_deadline(), Some(3 + FIN_TIMEOUT));
}

#[test]
fn closes_passively() {
    let (mut client, mut server) = pair();
    client.shutdown_write();
    settle(&mut client, &mut server, 0);
    server.close(0);
    assert_eq!(server.state(), State::LastAck);
    settle(&mut client, &mut server, 0);
    assert!(server.is_finished());
    assert_eq!(client.state(), State::TimeWait);
}

#[test]
fn resets_when_closed_with_unread_data() {
    let (mut client, mut server) = pair();
    client.write([&b"unread"[..]]).unwrap();
    settle(&mut client, &mut server, 0);
    server.close(0);
    let reset = emitted(&mut server, 0);
    assert_eq!(reset[0].0.flags, Flags::RST);
    assert!(server.is_finished());
    deliver(&mut client, &reset, 0);
    assert_eq!(client.error(), Some(Error::ConnectionReset));
    // A reset that finds no room to go out waits for the next transmission.
    let mut connecting = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    connecting.close(0);
    assert!(connecting.is_finished(), "an unanswered SYN needs no reset");
    let (mut client, _) = pair();
    client.abort();
    client.transmit(0, &mut |_, _| false);
    assert!(!client.is_finished());
    assert_eq!(emitted(&mut client, 0)[0].0.flags, Flags::RST);
    assert!(client.is_finished());
}

#[test]
fn shuts_down_reading_and_unfinished_connections() {
    let (mut client, mut server) = pair();
    client.write([&b"ignored"[..]]).unwrap();
    settle(&mut client, &mut server, 0);
    server.shutdown_read();
    assert!(server.readable());
    assert_eq!(server.read([&mut [0; 8][..]], false), Ok(0));
    let mut connecting = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    connecting.shutdown_write();
    assert_eq!(connecting.state(), State::Closed);
    // Shutting down a half-open connection sends its FIN once the handshake completes.
    let mut client = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let syn = emitted(&mut client, 0);
    let mut server = Connection::accept(SERVER, CLIENT, &syn[0].0, SERVER_ISS, SEGMENT, 0);
    server.shutdown_write();
    assert_eq!(server.state(), State::SynReceived);
    settle(&mut client, &mut server, 0);
    assert_eq!(server.state(), State::FinWait2);
    assert_eq!(client.state(), State::CloseWait);
    server.shutdown_write();
    assert_eq!(
        server.state(),
        State::FinWait2,
        "shutting down twice changes nothing"
    );
}

#[test]
fn lends_its_buffered_data_a_run_at_a_time() {
    let (_, mut server) = pair();
    // A buffer whose data goes around its end, and so is in two runs.
    server.receive_buffer = VecDeque::with_capacity(8);
    let before = server.receive_buffer.capacity() - 2;
    server.receive_buffer.extend(vec![0; before]);
    server.receive_buffer.extend(b"ab");
    server.receive_buffer.drain(..before);
    server.receive_buffer.extend(b"cde");
    assert_eq!(server.receive_buffer.as_slices(), (&b"ab"[..], &b"cde"[..]));
    let mut lend = |most: usize| {
        let mut lent = Vec::new();
        let taken = server.read_with(|bytes| {
            lent.push(bytes.to_vec());
            most.min(bytes.len())
        });
        (taken, lent)
    };
    assert_eq!(lend(0), (Ok(0), vec![b"ab".to_vec()]), "nothing is taken");
    assert_eq!(lend(1), (Ok(1), vec![b"ab".to_vec()]), "nor lent more");
    assert_eq!(lend(2), (Ok(3), vec![b"b".to_vec(), b"cde".to_vec()]));
    assert_eq!(lend(2), (Ok(1), vec![b"e".to_vec()]));
    assert_eq!(lend(2), (Err(Error::WouldBlock), vec![]));
}

#[test]
#[should_panic(expected = "took more than it was lent")]
fn takes_no_more_than_it_was_lent() {
    let (_, mut server) = pair();
    server.receive_buffer.extend(b"abc");
    let _ = server.read_with(|_| 4);
}

#[test]
fn reports_a_full_send_buffer() {
    let (mut client, _) = pair();
    assert_eq!(client.write([&vec![0; BUFFER + 1][..]]), Ok(BUFFER));
    assert_eq!(client.send_room(), 0);
    assert!(!client.writable());
    assert_eq!(client.write([&b"x"[..]]), Err(Error::WouldBlock));
}

#[test]
fn keeps_what_it_cannot_send_for_later() {
    let (mut client, mut server) = pair();
    client.write([&b"queued"[..]]).unwrap();
    client.transmit(0, &mut |_, _| false);
    assert_eq!(client.next, client.unacknowledged, "nothing went");
    // A pure acknowledgment that finds no room stays due.
    client.ack_pending = true;
    client.transmit(0, &mut |header, payload| {
        payload.is_empty() && header.flags == Flags::ACK && false
    });
    assert!(client.ack_pending);
    settle(&mut client, &mut server, 0);
    assert_eq!(read_all(&mut server), b"queued");
    // The SYN too.
    let mut connecting = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    connecting.transmit(0, &mut |_, _| false);
    assert_eq!(connecting.next_deadline(), None);
    assert_eq!(emitted(&mut connecting, 0).len(), 1);
}

#[test]
fn times_round_trips_and_ignores_retransmitted_segments() {
    let (mut client, mut server) = pair();
    client.write([&b"timed"[..]]).unwrap();
    let data = emitted(&mut client, 100);
    deliver(&mut server, &data, 100);
    server.poll(100 + ACK_DELAY);
    deliver(
        &mut client,
        &emitted(&mut server, 100 + ACK_DELAY),
        300_000_100,
    );
    // The handshake, at time zero, took no time: the new sample weighs an eighth.
    assert_eq!(client.smoothed, Some(300_000_000 / 8));
    assert!(
        client.timeout >= 300_000_000 / 8 + MINIMUM_VARIATION && client.timeout < INITIAL_TIMEOUT
    );
}

#[test]
fn keeps_the_timeout_clear_of_a_steady_round_trip() {
    // A path of 220 ms, as to a cloud far away, and one of 100 µs, as in a data center: however steady, the timeout stays the variation's least beyond the round trip, so that an acknowledgment a little late does not time a segment out.
    for round_trip in [220_000_000, 100_000] {
        let (mut client, _) = pair();
        for _ in 0..256 {
            client.measure(round_trip);
        }
        // Steady: the estimates settle within their rounding of the round trip.
        let smoothed = client.smoothed.unwrap();
        assert!(
            smoothed.abs_diff(round_trip) < 8 && client.variation < 8,
            "{smoothed} {}",
            client.variation
        );
        assert_eq!(client.base_timeout(), smoothed + MINIMUM_VARIATION);
    }
    // A varying one: four times its variation, where that is more.
    let (mut client, _) = pair();
    client.measure(100_000_000);
    client.measure(500_000_000);
    assert!(4 * client.variation > MINIMUM_VARIATION);
    assert_eq!(
        client.base_timeout(),
        client.smoothed.unwrap() + 4 * client.variation
    );
}

#[test]
fn forgets_a_half_open_connection_that_the_peer_resets() {
    let mut server = Connection::accept(
        SERVER,
        CLIENT,
        &Header {
            sequence: Sequence(10),
            flags: Flags::SYN,
            ..Header::default()
        },
        SERVER_ISS,
        SEGMENT,
        0,
    );
    emitted(&mut server, 0);
    server.receive(
        &Header {
            sequence: Sequence(11),
            flags: Flags::RST,
            ..Header::default()
        },
        &[],
        0,
    );
    assert_eq!(
        (server.state(), server.connected()),
        (State::Closed, Err(Error::ConnectionReset))
    );
    // A closed connection resets whatever acknowledgment still arrives, and ignores resets.
    server.receive(
        &Header {
            sequence: Sequence(11),
            acknowledgment: Sequence(99),
            flags: Flags::ACK,
            ..Header::default()
        },
        b"late",
        0,
    );
    let reset = emitted(&mut server, 0);
    assert_eq!(
        (reset[0].0.flags, reset[0].0.sequence),
        (Flags::RST, Sequence(99))
    );
    server.receive(
        &Header {
            flags: Flags::RST | Flags::ACK,
            ..Header::default()
        },
        &[],
        0,
    );
    assert!(emitted(&mut server, 0).is_empty());
}

#[test]
fn takes_acknowledgments_at_the_edge_of_a_closed_window() {
    let (mut client, mut server) = pair();
    let room = server.receive_window();
    server.receive_buffer.extend(core::iter::repeat_n(0, room));
    server.write([&b"data"[..]]).unwrap();
    deliver(&mut client, &emitted(&mut server, 0), 0);
    let ack = Header {
        sequence: server.receive_next,
        acknowledgment: server.high,
        flags: Flags::ACK,
        window: 100,
        ..Header::default()
    };
    server.receive(&ack, &[], 0);
    assert_eq!(server.unacknowledged, server.high);
}

#[test]
fn takes_the_new_part_of_overlapping_retransmissions() {
    let (mut client, mut server) = pair();
    client.set_nodelay(true);
    client.write([&b"abcdef"[..]]).unwrap();
    let whole = emitted(&mut client, 0);
    let (header, payload) = &whole[0];
    server.receive(header, &payload[..2], 0);
    assert_eq!(server.next_deadline(), Some(ACK_DELAY));
    // A second short segment does not delay the acknowledgment further.
    server.receive(
        &Header {
            sequence: header.sequence + 2,
            ..*header
        },
        &payload[2..3],
        5,
    );
    assert_eq!(server.next_deadline(), Some(ACK_DELAY));
    server.receive(header, payload, 6);
    assert_eq!(read_all(&mut server), b"abcdef");
    // A final segment retransmitted after its data arrived: only its FIN is new.
    client.shutdown_write();
    let fin = emitted(&mut client, 7);
    let (fin_header, _) = &fin[0];
    server.receive(
        &Header {
            sequence: fin_header.sequence + (u32::MAX - 2),
            ..*fin_header
        },
        b"def",
        8,
    );
    assert!(server.fin_received);
    assert_eq!(read_all(&mut server), b"");
}

#[test]
fn retransmits_a_final_segment_with_its_fin() {
    let (mut client, _) = pair();
    client.write([&b"end"[..]]).unwrap();
    client.shutdown_write();
    let sent = emitted(&mut client, 0);
    assert!(sent[0].0.flags.contains(Flags::FIN));
    client.retransmit_first = true;
    client.transmit(0, &mut |_, _| false);
    assert!(client.retransmit_first, "still due when there was no room");
    let again = emitted(&mut client, 0);
    assert_eq!(
        (again[0].0.flags, again[0].1.as_slice()),
        (Flags::ACK | Flags::FIN, &b"end"[..])
    );
}

#[test]
fn keeps_an_acknowledgment_due_in_syn_received() {
    let mut a = Connection::connect(CLIENT, SERVER, CLIENT_ISS, SEGMENT);
    let mut b = Connection::connect(SERVER, CLIENT, SERVER_ISS, SEGMENT);
    let syn_b = emitted(&mut b, 0);
    emitted(&mut a, 0);
    deliver(&mut a, &syn_b, 0);
    emitted(&mut a, 0);
    a.ack_pending = true;
    a.transmit(0, &mut |_, _| false);
    assert!(a.ack_pending);
}

#[test]
fn refuses_writes_once_aborted() {
    let (mut client, _) = pair();
    client.abort();
    assert!(client.writable());
    assert_eq!(client.write([&b"x"[..]]), Err(Error::BrokenPipe));
}

#[test]
fn challenges_implausibly_old_acknowledgments() {
    let (mut client, mut server) = pair();
    let old = Header {
        sequence: client.receive_next,
        acknowledgment: client.unacknowledged + (u32::MAX - client.largest_window as u32 - 10),
        flags: Flags::ACK,
        window: 7,
        ..Header::default()
    };
    client.receive(&old, b"ignored", 0);
    assert!(client.receive_buffer.is_empty(), "its data is dropped");
    assert_eq!(
        emitted(&mut client, 0).len(),
        1,
        "with a challenge acknowledgment"
    );
    // Another so soon draws none (RFC 5961, section 7).
    client.receive(&old, b"ignored", 1);
    assert!(emitted(&mut client, 1).is_empty());
    client.receive(&old, b"ignored", INVALID_ACK_INTERVAL + 1);
    assert_eq!(emitted(&mut client, INVALID_ACK_INTERVAL + 1).len(), 1);
    let _ = &mut server;
}

#[test]
fn grows_the_congestion_window_slowly_past_the_threshold() {
    let (mut client, mut server) = pair();
    client.threshold = 2 * SEGMENT;
    client.congestion_window = 2 * SEGMENT;
    client.write([&vec![1; 2 * SEGMENT][..]]).unwrap();
    settle(&mut client, &mut server, 0);
    // Its two segments acknowledged at once, as one delayed acknowledgment does: a segment, for a window's worth of bytes acknowledged, however many acknowledgments.
    assert_eq!(
        client.congestion_window,
        3 * SEGMENT,
        "one segment per window of acknowledgments"
    );
}

#[test]
fn grows_in_slow_start_by_all_that_a_stretch_acknowledgment_acknowledges() {
    // A flight of ten segments, acknowledged in one acknowledgment, as a peer that coalesces segmentation offload's bursts sends: the window doubles, as if each had been acknowledged, rather than growing by a segment.
    for (threshold, expected) in [(usize::MAX, 20 * SEGMENT), (15 * SEGMENT, 15 * SEGMENT)] {
        let (mut client, mut server) = pair();
        client.threshold = threshold;
        let window = client.congestion_window;
        assert_eq!(window, 10 * SEGMENT, "the initial window");
        client.write([&vec![1; window][..]]).unwrap();
        let flight = emitted(&mut client, 0);
        assert_eq!(flight.len(), 10);
        deliver(&mut server, &flight, 0);
        let acknowledgments = emitted(&mut server, ACK_DELAY);
        let last = acknowledgments.last().expect("acknowledged").clone();
        assert_eq!(
            last.0.acknowledgment,
            flight.last().unwrap().0.sequence + SEGMENT as u32
        );
        deliver(&mut client, &[last], ACK_DELAY);
        assert_eq!(client.congestion_window, expected, "up to the threshold");
    }
}

#[test]
fn ignores_data_beyond_the_fin() {
    let (mut client, mut server) = pair();
    client.shutdown_write();
    settle(&mut client, &mut server, 0);
    assert!(server.fin_received);
    // A FIN held out of order bounds the data after it too.
    let (mut client, mut server) = pair();
    let next = server.receive_next;
    let fin = Header {
        sequence: next + 4,
        acknowledgment: server.next,
        flags: Flags::ACK | Flags::FIN,
        window: 100,
        ..Header::default()
    };
    server.receive(&fin, &[], 0);
    let beyond = Header {
        sequence: next + 4,
        acknowledgment: server.next,
        flags: Flags::ACK,
        window: 100,
        ..Header::default()
    };
    server.receive(&beyond, b"late", 0);
    let first = Header {
        sequence: next,
        flags: Flags::ACK,
        ..beyond
    };
    server.receive(&first, b"datalate", 0);
    assert_eq!(read_all(&mut server), b"data");
    assert!(server.fin_received);
    let _ = &mut client;
}

#[test]
fn resets_when_data_arrives_for_a_closed_socket() {
    let (mut client, mut server) = pair();
    client.close(0);
    settle(&mut client, &mut server, 0);
    assert_eq!(client.state(), State::FinWait2);
    server.write([&b"unwanted"[..]]).unwrap();
    deliver(&mut client, &emitted(&mut server, 1), 1);
    assert_eq!(emitted(&mut client, 1)[0].0.flags, Flags::RST);
    assert!(client.is_finished());
}

#[test]
fn probes_again_when_the_probe_found_no_room() {
    let (mut client, _) = pair();
    client.write([&b"waiting"[..]]).unwrap();
    client.window = 0;
    client.probe = true;
    client.transmit(0, &mut |_, _| false);
    assert!(client.probe, "still due");
    let probe = emitted(&mut client, 0);
    assert_eq!(
        (probe[0].0.sequence, probe[0].1.len()),
        (client.unacknowledged + u32::MAX, 0)
    );
    assert_eq!(client.probes, 1);
    // A probe that comes due once the window has opened again sends nothing.
    client.window = 1_000;
    client.probe = true;
    let segments = emitted(&mut client, 0);
    assert!(
        segments.iter().all(|(_, payload)| !payload.is_empty()),
        "only data"
    );
    assert!(!client.probe);
}

#[test]
fn probes_instead_when_the_window_closes_on_data_in_flight() {
    let (mut client, mut server) = pair();
    client.write([&b"in flight"[..]]).unwrap();
    emitted(&mut client, 0);
    // The peer shrinks its window to nothing without taking the data.
    let closed = Header {
        sequence: client.receive_next,
        acknowledgment: client.unacknowledged,
        flags: Flags::ACK,
        window: 0,
        ..Header::default()
    };
    client.receive(&closed, &[], 0);
    assert_eq!(client.window, 0);
    let deadline = client.next_deadline().unwrap();
    client.poll(deadline);
    assert_eq!(client.next, client.unacknowledged, "it goes back");
    assert_eq!(
        client.high,
        client.unacknowledged + 9,
        "but remembers what it sent"
    );
    let probe = emitted(&mut client, deadline);
    assert_eq!(probe[0].1.len(), 0);
    // Once the window opens, the data goes again from the start.
    deliver(&mut server, &probe, deadline);
    deliver(&mut client, &emitted(&mut server, deadline), deadline);
    settle(&mut client, &mut server, deadline);
    assert_eq!(read_all(&mut server), b"in flight");
}

#[test]
fn gives_up_probing_for_a_closed_socket() {
    let (mut client, mut server) = pair();
    fill(&mut server, 0);
    // The server's window closes; its socket then closes with output it cannot send.
    client.ack_pending = true;
    settle(&mut client, &mut server, 0);
    server.write([&b"never read"[..]]).unwrap();
    fill(&mut client, 0);
    client.ack_pending = true;
    settle(&mut client, &mut server, 0);
    assert_eq!(server.window, 0);
    server.orphan();
    let mut last = Vec::new();
    for _ in 0..=ORPHAN_PROBES {
        let now = server.next_deadline().unwrap();
        server.poll(now);
        last = emitted(&mut server, now);
        deliver(&mut client, &last, now);
        deliver(
            &mut server,
            &emitted(&mut client, now + INVALID_ACK_INTERVAL),
            now,
        );
    }
    assert_eq!(server.error(), Some(Error::TimedOut));
    assert_eq!(last[0].0.flags, Flags::RST);
}

#[test]
fn takes_the_late_acknowledgment_of_data_sent_into_a_shrunk_window() {
    let (mut client, mut server) = pair();
    client.write([&[1; 100][..]]).unwrap();
    let data = emitted(&mut client, 0);
    // The server shrinks its window to nothing, without the data.
    server.ack_pending = true;
    let mut shrink = emitted(&mut server, 0);
    shrink[0].0.window = 0;
    deliver(&mut client, &shrink, 0);
    let timeout = client.next_deadline().unwrap();
    client.poll(timeout);
    emitted(&mut client, timeout);
    // The data arrives after all, and the server takes it and opens its window again.
    deliver(&mut server, &data, timeout);
    server.ack_pending = true;
    deliver(&mut client, &emitted(&mut server, timeout), timeout);
    assert_eq!(client.unacknowledged, client.high);
    assert_ne!(
        client.next_deadline(),
        Some(timeout + client.timeout),
        "the probes' backoff ended"
    );
    client.write([&[2; 100][..]]).unwrap();
    settle(&mut client, &mut server, timeout);
    assert_eq!(read_all(&mut server).len(), 200);
}

#[test]
fn starts_fast_recovery_again_once_past_the_last() {
    let (mut client, mut server) = pair();
    // A timeout marks where it happened; duplicate acknowledgments below that start no recovery.
    client.write([&[1; 10][..]]).unwrap();
    emitted(&mut client, 0);
    let timeout = client.next_deadline().unwrap();
    client.poll(timeout);
    assert_eq!(client.recover, Some(client.high));
    let duplicate = Header {
        sequence: client.receive_next,
        acknowledgment: client.unacknowledged,
        flags: Flags::ACK,
        window: (client.window >> client.send_shift) as u16,
        ..Header::default()
    };
    for _ in 0..4 {
        client.receive(&duplicate, &[], timeout);
    }
    assert_eq!(
        client.recovery, None,
        "duplicates from before the timeout start no recovery (RFC 6582)"
    );
    settle(&mut client, &mut server, timeout);
    server.poll(timeout + ACK_DELAY);
    settle(&mut client, &mut server, timeout + ACK_DELAY);
    assert_eq!(
        client.recover, None,
        "forgotten once passed, so it never falls far behind"
    );
    read_all(&mut server);
    // The timeout left a window of one segment; let it have grown back.
    client.congestion_window = 10 * SEGMENT;
    client.write([&vec![9; 8 * SEGMENT][..]]).unwrap();
    let segments = emitted(&mut client, timeout);
    let mut duplicates = Vec::new();
    for segment in &segments[1..] {
        deliver(&mut server, core::slice::from_ref(segment), timeout);
        duplicates.extend(emitted(&mut server, timeout));
    }
    // The first carries a window update, so the next three are the duplicates that count.
    deliver(&mut client, &duplicates[..4], timeout);
    assert!(client.recovery.is_some());
}

#[test]
fn gives_up_on_a_closed_window_with_data_in_flight_for_a_closed_socket() {
    let (mut client, _) = pair();
    client.write([&[1; 100][..]]).unwrap();
    emitted(&mut client, 0);
    // The peer shrinks its window to nothing over the data, and answers probes, but never opens it.
    let closed = Header {
        sequence: client.receive_next,
        acknowledgment: client.unacknowledged,
        flags: Flags::ACK,
        window: 0,
        ..Header::default()
    };
    client.receive(&closed, &[], 0);
    client.orphan();
    let mut polls = 0;
    while client.error().is_none() {
        let now = client.next_deadline().unwrap();
        client.poll(now);
        emitted(&mut client, now);
        client.receive(&closed, &[], now);
        polls += 1;
    }
    assert_eq!(client.error(), Some(Error::TimedOut));
    assert!(
        polls <= ORPHAN_PROBES as usize + 1,
        "after its probes, not its retransmissions: {polls} polls"
    );
}
