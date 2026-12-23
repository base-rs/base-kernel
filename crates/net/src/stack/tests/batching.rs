// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Transmissions held back for a batch of received frames, so that each connection answers them all at once.

use super::tcp::{listener, neighborly_stack, sent_tcp, tcp_frame};
use super::*;
use crate::tcp::{Flags, Header, Sequence};

/// A connection the peer opens to `port`, accepted: its acknowledgment's header, for the data that follows.
fn accepted(stack: &mut Stack, frames: &mut Frames, port: u16) -> (crate::tcp::SocketId, Header) {
    let (listening, _) = listener(stack, v4_socket(Ipv4Addr::UNSPECIFIED, port));
    stack.receive(&tcp_frame(&syn(port), &[]), 0, frames, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(frames.sent.last().unwrap());
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(port)
    };
    stack.receive(&tcp_frame(&ack, &[]), 0, frames, &mut Vec::new());
    (stack.tcp_accept(listening).unwrap().0, ack)
}

#[test]
fn acknowledges_a_batch_of_segments_at_once_after_it() {
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    // A connection the server closed, waiting out TIME-WAIT, whose addresses a new SYN takes in the batch.
    let (old, old_ack) = accepted(&mut stack, &mut frames, 80);
    stack.tcp_close(old, 0, &mut frames).unwrap();
    let (fin, _) = sent_tcp(frames.sent.last().unwrap());
    let fin_ack = Header {
        acknowledgment: fin.sequence + 1,
        flags: Flags::ACK | Flags::FIN,
        ..old_ack
    };
    stack.receive(&tcp_frame(&fin_ack, &[]), 0, &mut frames, &mut Vec::new());
    let (_, ack) = accepted(&mut stack, &mut frames, 81);
    let data = |sequence: u32| Header {
        sequence: Sequence(sequence),
        ..ack
    };
    // Three segments in a batch: nothing sent until it ends, and then one acknowledgment for all.
    let sent = frames.sent.len();
    stack.defer_transmissions();
    for (index, sequence) in [1_001, 2_001, 3_001].into_iter().enumerate() {
        let frame = tcp_frame(&data(sequence), &[index as u8; 1000]);
        stack.receive(&frame, 1, &mut frames, &mut Vec::new());
    }
    let reopen = Header {
        sequence: Sequence(900_000),
        ..syn(80)
    };
    stack.receive(&tcp_frame(&reopen, &[]), 1, &mut frames, &mut Vec::new());
    // The SYN is answered at once, for no connection held it back.
    assert_eq!(frames.sent.len(), sent + 1);
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.flags,
        Flags::SYN | Flags::ACK
    );
    stack.transmit_deferred(1, &mut frames);
    assert_eq!(frames.sent.len(), sent + 2);
    let (answer, _) = sent_tcp(frames.sent.last().unwrap());
    assert_eq!(answer.acknowledgment, Sequence(4_001));
    // Data beyond a gap is acknowledged at once, even in a batch, as a duplicate for a sender that counts them.
    stack.defer_transmissions();
    stack.receive(
        &tcp_frame(&data(5_001), &[9; 1000]),
        2,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), sent + 3);
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.acknowledgment,
        Sequence(4_001)
    );
    stack.transmit_deferred(2, &mut frames);
    assert_eq!(frames.sent.len(), sent + 3, "nothing held back");
    // And no batch, no holding back.
    stack.receive(
        &tcp_frame(&data(4_001), &[8; 1000]),
        3,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.acknowledgment,
        Sequence(6_001)
    );
    // A batch bringing more than a merged segment would is acknowledged once it has brought that much, as Linux's would be.
    let sent = frames.sent.len();
    stack.defer_transmissions();
    for step in 0..66 {
        let frame = tcp_frame(&data(6_001 + 1000 * step), &[7; 1000]);
        stack.receive(&frame, 4, &mut frames, &mut Vec::new());
    }
    assert_eq!(frames.sent.len(), sent + 1);
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.acknowledgment,
        Sequence(72_001)
    );
    stack.transmit_deferred(4, &mut frames);
    assert_eq!(frames.sent.len(), sent + 1, "nothing left to acknowledge");
    // A segment that ends what its sender wrote goes on at once, as GRO delivers one, with what came before it in the batch.
    let sent = frames.sent.len();
    stack.defer_transmissions();
    for step in 0..2 {
        let frame = tcp_frame(&data(72_001 + 1000 * step), &[6; 1000]);
        stack.receive(&frame, 5, &mut frames, &mut Vec::new());
    }
    assert_eq!(frames.sent.len(), sent);
    let push = Header {
        flags: Flags::ACK | Flags::PSH,
        ..data(74_001)
    };
    stack.receive(
        &tcp_frame(&push, &[5; 1000]),
        5,
        &mut frames,
        &mut Vec::new(),
    );
    assert_eq!(frames.sent.len(), sent + 1);
    assert_eq!(
        sent_tcp(frames.sent.last().unwrap()).0.acknowledgment,
        Sequence(75_001)
    );
    stack.transmit_deferred(5, &mut frames);
    assert_eq!(frames.sent.len(), sent + 1);
}
