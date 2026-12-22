// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Received payloads kept in the buffers a device lends, rather than copied.

use super::tcp::{listener, neighborly_stack, sent_tcp, tcp_frame};
use super::*;
use crate::tcp::receive_queue::{Lease, Lender};
use crate::tcp::{Flags, Header, Sequence};
use alloc::boxed::Box;

static RELEASED: AtomicUsize = AtomicUsize::new(0);

/// Gives back a frame's buffer leaked for the test, and counts it.
unsafe fn release(context: *const (), length: usize) {
    // SAFETY: The buffer `Frame::new` leaked, of `length` bytes.
    drop(unsafe {
        Box::from_raw(core::ptr::slice_from_raw_parts_mut(
            context as *mut u8,
            length,
        ))
    });
    RELEASED.fetch_add(1, Ordering::SeqCst);
}

/// A received frame, in a buffer a device would lend: lent once, if asked.
struct Frame {
    buffer: &'static [u8],
    lent: bool,
}

impl Frame {
    fn new(bytes: &[u8]) -> Self {
        Self {
            buffer: Box::leak(bytes.to_vec().into_boxed_slice()),
            lent: false,
        }
    }
}

impl Lender for Frame {
    fn lend(&mut self) -> Option<Lease> {
        if core::mem::replace(&mut self.lent, true) {
            return None;
        }
        // SAFETY: The buffer stays until `release` frees it, once, from any thread.
        Some(unsafe {
            Lease::new(
                self.buffer,
                self.buffer.as_ptr().cast(),
                self.buffer.len(),
                release,
            )
        })
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // One not lent is the test's to free.
        if !self.lent {
            // SAFETY: The buffer `new` leaked, which nothing holds.
            unsafe { release(self.buffer.as_ptr().cast(), self.buffer.len()) };
        }
    }
}

#[test]
fn keeps_long_payloads_in_the_buffers_a_device_lends() {
    let released = RELEASED.load(Ordering::SeqCst);
    let mut stack = neighborly_stack();
    let mut frames = Frames::default();
    let (server, _) = listener(&mut stack, v4_socket(Ipv4Addr::UNSPECIFIED, 81));
    stack.receive(&tcp_frame(&syn(81), &[]), 0, &mut frames, &mut Vec::new());
    let (syn_ack, _) = sent_tcp(frames.sent.last().unwrap());
    let ack = Header {
        sequence: Sequence(1_001),
        acknowledgment: syn_ack.sequence + 1,
        flags: Flags::ACK,
        ..syn(81)
    };
    stack.receive(&tcp_frame(&ack, &[]), 0, &mut frames, &mut Vec::new());
    let (accepted, _) = stack.tcp_accept(server).unwrap();
    // A payload long enough: kept in its frame's buffer.
    let data = |sequence: u32| Header {
        sequence: Sequence(sequence),
        flags: Flags::ACK | Flags::PSH,
        ..ack
    };
    let mut long = Frame::new(&tcp_frame(&data(1_001), &[9; 1000]));
    stack.receive_leased(
        long.buffer,
        false,
        &mut long,
        1,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(long.lent);
    drop(long);
    // A short one: copied, and its buffer not taken.
    let mut short = Frame::new(&tcp_frame(&data(2_001), &[8; 100]));
    stack.receive_leased(
        short.buffer,
        true,
        &mut short,
        1,
        &mut frames,
        &mut Vec::new(),
    );
    assert!(!short.lent);
    drop(short);
    assert_eq!(RELEASED.load(Ordering::SeqCst), released + 1);
    // Read across both, and the buffer lent given back once read.
    let mut buffer = [0; 600];
    let read = stack.tcp_read(accepted, &mut [&mut buffer], false, 2, &mut frames);
    assert_eq!(read, Ok(600));
    assert_eq!(buffer, [9; 600]);
    assert_eq!(RELEASED.load(Ordering::SeqCst), released + 1);
    let mut rest = [0; 1000];
    let read = stack.tcp_read(accepted, &mut [&mut rest], false, 2, &mut frames);
    assert_eq!(read, Ok(500));
    assert_eq!(rest[..400], [9; 400]);
    assert_eq!(rest[400..500], [8; 100]);
    assert_eq!(RELEASED.load(Ordering::SeqCst), released + 2);
}
