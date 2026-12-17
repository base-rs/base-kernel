// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Checksums left to a device that computes them, and trusted from one that verified them.

use super::tcp::{listener, neighborly_stack, sent_tcp, syn, tcp_frame};
use super::*;
use crate::checksum;
use crate::tcp::Flags;

/// A frame sent, with where the device was asked to complete its checksum.
type Sent = (Vec<u8>, Option<(usize, usize)>);

/// A device that computes checksums.
#[derive(Default)]
struct Offloading {
    sent: Vec<Sent>,
}

impl Offloading {
    fn record(
        &mut self,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
        checksum: Option<(usize, usize)>,
    ) {
        let mut frame = vec![0; FRAME_LIMIT];
        if let Some(length) = write(&mut frame) {
            frame.truncate(length);
            self.sent.push((frame, checksum));
        }
    }
}

impl FrameSink for Offloading {
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.record(write, None);
        true
    }

    fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.record(write, Some((start, offset)));
        true
    }
}

/// Complete the checksum the device was asked to, as it would.
fn completed((mut frame, checksum): Sent) -> Vec<u8> {
    let (start, offset) = checksum.expect("the checksum was left to the device");
    checksum::complete(&mut frame, start, offset);
    frame
}

#[test]
fn leaves_checksums_to_a_device_that_computes_them() {
    let mut stack = neighborly_stack();
    let mut device = Offloading::default();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, socket_address(PEER_ADDRESS, 80), 0, &mut device)
        .unwrap();
    let (id, _) = bound(&mut stack, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0));
    stack
        .send_udp(
            id,
            socket_address(PEER_ADDRESS, 9),
            &[b"datagram"],
            false,
            0,
            &mut device,
            &mut Vec::new(),
        )
        .unwrap();
    let [syn, datagram] = <[_; 2]>::try_from(device.sent).unwrap();
    assert_eq!(syn.1, Some((34, crate::tcp::header::CHECKSUM_OFFSET)));
    assert_eq!(datagram.1, Some((34, udp::CHECKSUM_OFFSET)));
    // Until completed, the checksum holds the pseudo-header's sum, which does not verify.
    let packet = &syn.0[ethernet::HEADER_LENGTH..];
    let header = ipv4::Header::parse(packet).unwrap();
    let segment = &packet[header.header_length..header.total_length];
    assert!(
        crate::tcp::Header::parse(v4(header.source), v4(header.destination), segment).is_none()
    );
    assert_eq!(
        segment[16..18],
        checksum::pseudo_header(
            v4(OUR_ADDRESS),
            v4(PEER_ADDRESS),
            ipv4::PROTOCOL_TCP,
            segment.len()
        )
        .to_be_bytes()
    );
    assert_eq!(sent_tcp(&completed(syn)).0.flags, Flags::SYN);
    let datagram = completed(datagram);
    let packet = &datagram[ethernet::HEADER_LENGTH..];
    let header = ipv4::Header::parse(packet).unwrap();
    let (_, payload) = udp::Header::parse(
        v4(header.source),
        v4(header.destination),
        &packet[header.header_length..header.total_length],
    )
    .unwrap();
    assert_eq!(payload, b"datagram");
}

#[test]
fn completes_checksums_itself_for_a_device_that_does_not() {
    let mut frames = Frames::default();
    assert!(frames.send_checksummed(0, 0, |_| None), "nothing to send");
    assert!(frames.sent.is_empty());
}

#[test]
fn completes_the_checksums_of_what_waits_for_a_neighbor() {
    let mut stack = routed_stack();
    let mut device = Offloading::default();
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, socket_address(PEER_ADDRESS, 80), 0, &mut device)
        .unwrap();
    stack.receive(
        &arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        0,
        &mut device,
        &mut Vec::new(),
    );
    let (syn, checksum) = device.sent.pop().unwrap();
    assert_eq!(checksum, None, "sent as it was held");
    assert_eq!(sent_tcp(&syn).0.flags, Flags::SYN);
}

#[test]
fn trusts_checksums_that_a_device_verified() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    listener(&mut stack, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 80));
    let (receiver, _) = bound(&mut stack, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 7));
    // Frames whose checksums are wrong, or were left for this host's device to complete.
    let mut opening = tcp_frame(&syn(80), &[]);
    let mut datagram = udp_frame(socket_address(OUR_ADDRESS, 7), b"unchecked");
    for (frame, offset) in [
        (&mut opening, crate::tcp::header::CHECKSUM_OFFSET),
        (&mut datagram, udp::CHECKSUM_OFFSET),
    ] {
        frame[SEGMENT_START + offset] ^= 0x5A;
    }
    stack.receive(&opening, 0, &mut frames, &mut Vec::new());
    stack.receive(&datagram, 0, &mut frames, &mut Vec::new());
    assert!(frames.sent.is_empty());
    assert_eq!(stack.take_received(receiver), Ok(None));
    stack.receive_verified(&opening, 0, &mut frames, &mut Vec::new());
    stack.receive_verified(&datagram, 0, &mut frames, &mut Vec::new());
    assert_eq!(sent_tcp(&frames.sent[0]).0.flags, Flags::SYN | Flags::ACK);
    assert_eq!(
        stack.take_received(receiver).unwrap().unwrap().payload,
        b"unchecked"
    );
}
