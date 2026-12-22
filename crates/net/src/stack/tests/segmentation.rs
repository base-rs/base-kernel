// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! TCP segmentation offload: bursts handed to a device that cuts them into segments.

use super::tcp::{listener, neighborly_stack, sent_tcp, tcp_frame};
use super::*;
use super::{arp_frame, sent_arp};
use crate::tcp::{Flags, Header, Sequence};

const BURST: usize = 64_000;

/// A device that segments: frames sent whole, and bursts with how it was asked to cut them; holding, if asked, the chunks of payloads it is given, as one that transmits from them does.
#[derive(Default)]
struct Segmenting {
    sent: Vec<Vec<u8>>,
    bursts: Vec<(Segmentation, Vec<u8>)>,
    holding: bool,
    held: Vec<alloc::sync::Arc<crate::tcp::send_queue::Chunk>>,
}

fn written(write: impl FnOnce(&mut [u8]) -> Option<usize>, room: usize) -> Option<Vec<u8>> {
    let mut frame = vec![0; room];
    let length = write(&mut frame)?;
    frame.truncate(length);
    Some(frame)
}

impl FrameSink for Segmenting {
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.sent.extend(written(write, FRAME_LIMIT));
        true
    }

    fn send_segmented(
        &mut self,
        segmentation: Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        let frame = written(
            write,
            SEGMENT_START + crate::tcp::header::HEADER_LIMIT + BURST,
        );
        self.bursts.extend(frame.map(|frame| (segmentation, frame)));
        true
    }

    fn send_gathered(
        &mut self,
        start: usize,
        offset: usize,
        segmentation: Option<Segmentation>,
        headers: usize,
        write: impl Fn(&mut [u8]),
        payload: &[crate::tcp::send_queue::Fragment<'_>],
    ) -> bool {
        if self.holding {
            let chunks = payload
                .iter()
                .filter_map(|fragment| fragment.chunk.cloned());
            self.held.extend(chunks);
        }
        self.send_gathered_copied(start, offset, segmentation, headers, write, payload)
    }
}

/// The TCP payload of a frame, and the IPv4 header's length field.
fn payload(frame: &[u8]) -> (usize, &[u8]) {
    let packet = &frame[ethernet::HEADER_LENGTH..];
    let header = ipv4::Header::parse(packet).unwrap();
    let segment = &packet[header.header_length..header.total_length];
    let offset = usize::from(segment[12] >> 4) * 4;
    (header.total_length, &segment[offset..])
}

/// A connection from this host to the peer, established.
fn connected(stack: &mut Stack, device: &mut Segmenting) -> crate::tcp::SocketId {
    let client = stack.tcp_open();
    stack
        .tcp_connect(client, socket_address(PEER_ADDRESS, 80), 0, device)
        .unwrap();
    let (syn_sent, _) = sent_tcp(device.sent.last().unwrap());
    let local = stack.tcp_local_address(client).unwrap().unwrap();
    let syn_ack = Header {
        source_port: 80,
        destination_port: local.port(),
        sequence: Sequence(5_000),
        acknowledgment: syn_sent.sequence + 1,
        flags: Flags::SYN | Flags::ACK,
        window: 65_535,
        ..Header::default()
    };
    stack.receive(&tcp_frame(&syn_ack, &[]), 0, device, &mut Vec::new());
    assert_eq!(stack.tcp_connected(client), Ok(true));
    stack
        .tcp_set_settings(
            client,
            crate::tcp::Settings {
                nodelay: true,
                ..Default::default()
            },
            0,
            device,
        )
        .unwrap();
    client
}

#[test]
fn sends_segments_whole_where_the_device_cuts_none_of_their_size() {
    let mut stack = neighborly_stack();
    stack.set_segmentation(BURST, false);
    // A device that cuts segments of 2000 bytes or more, longer than this connection's.
    stack.set_segmentation_sizes(2_000, 9_728);
    let mut device = Segmenting::default();
    let client = connected(&mut stack, &mut device);
    stack
        .tcp_write(client, &[&[7; 4096]], 1, &mut device)
        .unwrap();
    assert!(device.bursts.is_empty());
    assert!(device.sent.len() > 2, "{} frames", device.sent.len());
}

#[test]
fn hands_bursts_to_a_device_that_segments() {
    let mut stack = neighborly_stack();
    stack.set_segmentation(BURST, false);
    let mut device = Segmenting::default();
    let client = connected(&mut stack, &mut device);
    stack
        .tcp_write(client, &[&[7; 4096]], 1, &mut device)
        .unwrap();
    let (segmentation, frame) = device.bursts.pop().unwrap();
    assert_eq!(
        segmentation,
        Segmentation {
            start: SEGMENT_START,
            offset: crate::tcp::header::CHECKSUM_OFFSET,
            headers: SEGMENT_START + crate::tcp::header::HEADER_LENGTH,
            size: 536,
            ipv6: false,
        },
        "cut at the peer's segment size, which it did not offer"
    );
    let (total_length, data) = payload(&frame);
    assert_eq!(
        total_length,
        ipv4::MINIMUM_HEADER_LENGTH + crate::tcp::header::HEADER_LENGTH + 4096
    );
    assert_eq!(data, &[7; 4096][..]);
    // A connection the peer opens takes the burst too.
    let (server, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 81));
    stack.receive(&tcp_frame(&syn(81), &[]), 0, &mut device, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(device.sent.last().unwrap());
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(81)
    };
    stack.receive(&tcp_frame(&ack, &[]), 0, &mut device, &mut Vec::new());
    let (accepted, peer) = stack.tcp_accept(server).unwrap();
    assert_eq!(peer, socket_address(PEER_ADDRESS, PEER_PORT));
    stack
        .tcp_set_settings(
            accepted,
            crate::tcp::Settings {
                nodelay: true,
                ..Default::default()
            },
            1,
            &mut device,
        )
        .unwrap();
    stack
        .tcp_write(accepted, &[&[8; 2000]], 1, &mut device)
        .unwrap();
    assert_eq!(payload(&device.bursts.pop().unwrap().1).1, &[8; 2000][..]);
}

#[test]
fn holds_a_burst_for_a_neighbor_whole() {
    let mut stack = neighborly_stack();
    stack.set_segmentation(BURST, false);
    let mut device = Segmenting::default();
    let client = connected(&mut stack, &mut device);
    // The peer's link address forgotten, the burst waits for it, and so does a segment after it.
    stack.neighbors = crate::neighbors::Neighbors::default();
    stack
        .tcp_write(client, &[&[7; 4096]], 1, &mut device)
        .unwrap();
    stack
        .tcp_write(client, &[&[6; 10]], 1, &mut device)
        .unwrap();
    assert!(device.bursts.is_empty());
    assert!(sent_arp(device.sent.last().unwrap()).is_request());
    let sent = device.sent.len();
    stack.receive(
        &arp_frame(false, (PEER, PEER_ADDRESS), OUR_ADDRESS, OURS),
        1,
        &mut device,
        &mut Vec::new(),
    );
    let (segmentation, frame) = device.bursts.pop().unwrap();
    assert_eq!(segmentation.size, 536);
    assert_eq!(payload(&frame).1, &[7; 4096][..]);
    // Left for the device to complete, as a burst sent at once is: the pseudo-header's sum, not the segment's.
    let checksum = |frame: &[u8]| {
        let at = SEGMENT_START + crate::tcp::header::CHECKSUM_OFFSET;
        u16::from_be_bytes([frame[at], frame[at + 1]])
    };
    let mut whole = frame.clone();
    crate::checksum::complete(
        &mut whole,
        SEGMENT_START,
        crate::tcp::header::CHECKSUM_OFFSET,
    );
    assert_ne!(checksum(&frame), checksum(&whole));
    assert_eq!(device.sent.len(), sent + 1);
    assert_eq!(payload(device.sent.last().unwrap()).1, &[6; 10][..]);
    assert_eq!(stack.dropped, 0);
}

#[test]
fn keeps_bursts_off_loopback() {
    let mut stack = Stack::new(None);
    stack.set_segmentation(BURST, false);
    let (listening, local) = listener(&mut stack, loopback(0));
    let client = stack.tcp_open();
    let mut device = Segmenting::default();
    stack.tcp_connect(client, local, 0, &mut device).unwrap();
    let (server, _) = stack.tcp_accept(listening).unwrap();
    stack
        .tcp_write(client, &[&[9; 100_000]], 0, &mut device)
        .unwrap();
    assert!(device.bursts.is_empty() && device.sent.is_empty());
    let mut buffer = vec![0; 200_000];
    let read = stack
        .tcp_read(server, &mut [&mut buffer[..]], false, 0, &mut device)
        .unwrap();
    assert_eq!(read, 100_000);
}

#[test]
#[should_panic(expected = "segmentation was not set up for this sink")]
fn refuses_bursts_for_a_sink_that_cannot_cut_them() {
    Frames::default().send_segmented(
        Segmentation {
            start: SEGMENT_START,
            offset: crate::tcp::header::CHECKSUM_OFFSET,
            headers: SEGMENT_START + crate::tcp::header::HEADER_LENGTH,
            size: 1460,
            ipv6: false,
        },
        |_| None,
    );
}

#[test]
#[should_panic(expected = "does not fit an IPv4 packet")]
fn refuses_bursts_larger_than_a_packet() {
    Stack::default().set_segmentation(65_535, false);
}

#[test]
fn releases_owners_a_device_holds_once_it_does_not_after_their_connection_goes() {
    let mut stack = neighborly_stack();
    stack.set_segmentation(BURST, false);
    let mut device = Segmenting {
        holding: true,
        ..Segmenting::default()
    };
    let client = connected(&mut stack, &mut device);
    stack
        .tcp_submit(
            client,
            alloc::boxed::Box::new(vec![7; 4096]),
            1,
            &mut device,
        )
        .map_err(|(error, _)| error)
        .unwrap();
    assert_eq!(
        device.bursts.pop().unwrap().1.len(),
        SEGMENT_START + crate::tcp::header::HEADER_LENGTH + 4096
    );
    assert!(
        !device.held.is_empty(),
        "the device holds the owner's chunk"
    );
    // The peer resets the connection, and its owner closes it: gone, with the device holding its output still.
    let local = stack.tcp_local_address(client).unwrap().unwrap();
    let reset = Header {
        source_port: 80,
        destination_port: local.port(),
        sequence: Sequence(5_001),
        flags: Flags::RST,
        ..Header::default()
    };
    stack.receive(&tcp_frame(&reset, &[]), 2, &mut device, &mut Vec::new());
    stack.tcp_close(client, 2, &mut device).unwrap();
    let (_, released) = super::tcp::effects(&mut stack);
    assert!(released.is_empty(), "held by the device");
    // Released, to be dropped where the stack's caller drops owners, once the device lets it go.
    device.held.clear();
    let (_, released) = super::tcp::effects(&mut stack);
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].bytes(), &[7; 4096][..]);
    let (_, released) = super::tcp::effects(&mut stack);
    assert!(released.is_empty());
}
