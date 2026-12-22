// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A connection's receive queue: the in-order data its application has yet to read, copied into the queue, or, where the device lent the buffer a segment arrived in (`Lender`), kept in that buffer, whose payload is then copied once, into the application's, rather than twice.
//!
//! Copied bytes are kept together, in one ring, in the order they arrived, and the queue's pieces say how its data alternates between them and the buffers lent; a connection that is lent none keeps one piece of copied bytes, as a plain ring would.

use alloc::collections::VecDeque;
use core::ptr::NonNull;

/// A buffer a device lent, holding a frame it received, which TCP may keep a segment's payload in, rather than copy it: given back to the device's driver, through `release`, when dropped.
pub struct Lease {
    bytes: NonNull<u8>,
    length: usize,
    context: *const (),
    id: usize,
    release: unsafe fn(*const (), usize),
}

// SAFETY: The bytes are only read, and, as `new` requires, stay as they are until the lease is dropped, wherever it is; `release` may be called from any thread.
unsafe impl Send for Lease {}

impl Lease {
    /// A lease of `bytes`, given back by calling `release(context, id)` when dropped.
    ///
    /// # Safety
    ///
    /// `bytes` must stay valid, and unchanged, until `release` is called; and `release(context, id)` must be safe to call once, from any thread.
    pub unsafe fn new(
        bytes: &[u8],
        context: *const (),
        id: usize,
        release: unsafe fn(*const (), usize),
    ) -> Self {
        Self {
            bytes: NonNull::from(bytes).cast(),
            length: bytes.len(),
            context,
            id,
            release,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: Valid and unchanged until the lease is dropped, as `new` requires.
        unsafe { core::slice::from_raw_parts(self.bytes.as_ptr(), self.length) }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // SAFETY: Called once, as `new` requires.
        unsafe { (self.release)(self.context, self.id) }
    }
}

impl core::fmt::Debug for Lease {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Lease")
            .field("length", &self.length)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// What a received frame's buffer may be lent by, to TCP, once, for a segment's payload that it keeps: a device's driver, as far as it has buffers to spare; `()` lends none.
pub trait Lender {
    fn lend(&mut self) -> Option<Lease>;
}

impl Lender for () {
    fn lend(&mut self) -> Option<Lease> {
        None
    }
}

/// The shortest payload TCP keeps in a lent buffer: a shorter one costs less to copy than its buffer costs the device to be without.
pub const LEND_AT: usize = 512;

/// A run of the queue's data: so many of the copied bytes, or a lent buffer's bytes from `start` to `end`.
#[derive(Debug)]
enum Piece {
    Copied(usize),
    Lent {
        lease: Lease,
        start: usize,
        end: usize,
    },
}

#[derive(Debug, Default)]
pub struct ReceiveQueue {
    copied: VecDeque<u8>,
    pieces: VecDeque<Piece>,
    length: usize,
}

impl ReceiveQueue {
    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Copy `bytes` to the queue's end.
    pub fn extend<I: IntoIterator>(&mut self, bytes: I)
    where
        VecDeque<u8>: Extend<I::Item>,
    {
        let before = self.copied.len();
        self.copied.extend(bytes);
        let added = self.copied.len() - before;
        if added == 0 {
            return;
        }
        self.length += added;
        match self.pieces.back_mut() {
            Some(Piece::Copied(count)) => *count += added,
            _ => self.pieces.push_back(Piece::Copied(added)),
        }
    }

    /// Keep `payload` at the queue's end where it is, in `lease`'s buffer, if it lies within it; otherwise copy it, and give the lease back.
    pub fn lend(&mut self, lease: Lease, payload: &[u8]) {
        let base = lease.bytes().as_ptr() as usize;
        let start = (payload.as_ptr() as usize).wrapping_sub(base);
        let end = start.wrapping_add(payload.len());
        if payload.is_empty() || start > end || end > lease.bytes().len() {
            self.extend(payload);
            return;
        }
        self.length += payload.len();
        self.pieces.push_back(Piece::Lent { lease, start, end });
    }

    /// Copy the queue's data from `skip` bytes in into `out`, as far as it goes. Returns how many bytes.
    pub fn copy_out(&self, mut skip: usize, out: &mut [u8]) -> usize {
        let mut written = 0;
        // Where the piece's bytes start among the copied ones.
        let mut at = 0;
        for piece in &self.pieces {
            if written == out.len() {
                break;
            }
            let length = match piece {
                Piece::Copied(count) => *count,
                Piece::Lent { start, end, .. } => end - start,
            };
            if skip >= length {
                skip -= length;
                if let Piece::Copied(count) = piece {
                    at += count;
                }
                continue;
            }
            let take = (length - skip).min(out.len() - written);
            let into = &mut out[written..written + take];
            match piece {
                Piece::Copied(count) => {
                    let (front, back) = self.copied.as_slices();
                    let (from, to) = (at + skip, at + skip + take);
                    let first = &front[from.min(front.len())..to.min(front.len())];
                    let second =
                        &back[from.saturating_sub(front.len())..to.saturating_sub(front.len())];
                    into[..first.len()].copy_from_slice(first);
                    into[first.len()..].copy_from_slice(second);
                    at += count;
                }
                Piece::Lent { lease, start, .. } => {
                    into.copy_from_slice(&lease.bytes()[start + skip..start + skip + take]);
                }
            }
            written += take;
            skip = 0;
        }
        written
    }

    /// Drop the first `count` bytes, as read, giving back the buffers lent that they finish.
    pub fn drain(&mut self, mut count: usize) {
        debug_assert!(count <= self.length);
        self.length -= count;
        while count > 0 {
            let Some(piece) = self.pieces.front_mut() else {
                break;
            };
            let finished = match piece {
                Piece::Copied(left) => {
                    let taken = count.min(*left);
                    self.copied.drain(..taken);
                    *left -= taken;
                    count -= taken;
                    *left == 0
                }
                Piece::Lent { start, end, .. } => {
                    let taken = count.min(*end - *start);
                    *start += taken;
                    count -= taken;
                    start == end
                }
            };
            if finished {
                self.pieces.pop_front();
            }
        }
    }

    /// Everything gone, the buffers lent given back, as for a connection done with receiving.
    pub fn clear(&mut self) {
        self.pieces.clear();
        self.copied = VecDeque::new();
        self.length = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicUsize, Ordering};

    static RELEASED: AtomicUsize = AtomicUsize::new(0);

    /// Gives back a buffer leaked for the test, and counts it.
    unsafe fn release(context: *const (), id: usize) {
        // SAFETY: The buffer `lease` leaked, of `id` bytes.
        drop(unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(context as *mut u8, id)) });
        RELEASED.fetch_add(1, Ordering::SeqCst);
    }

    /// A lease of a buffer of `bytes`, leaked until it is given back.
    fn lease(bytes: &[u8]) -> Lease {
        let buffer = Box::leak(bytes.to_vec().into_boxed_slice());
        // SAFETY: The buffer stays until `release` frees it, which is safe from any thread.
        unsafe { Lease::new(buffer, buffer.as_ptr().cast(), buffer.len(), release) }
    }

    fn read(queue: &ReceiveQueue, skip: usize, length: usize) -> Vec<u8> {
        let mut out = vec![0; length];
        let written = queue.copy_out(skip, &mut out);
        out.truncate(written);
        out
    }

    #[test]
    fn keeps_copied_and_lent_data_in_order() {
        let released = RELEASED.load(Ordering::SeqCst);
        let mut queue = ReceiveQueue::default();
        queue.extend(b"ab");
        queue.extend(b"cd");
        queue.extend(b"");
        // A frame, whose payload is past its headers.
        let frame = lease(b"headers:efgh");
        let payload = &frame.bytes()[8..] as *const [u8];
        // SAFETY: The lease's bytes, which stay while it is in the queue.
        queue.lend(frame, unsafe { &*payload });
        queue.extend(b"ij".iter());
        assert_eq!(queue.len(), 10);
        assert_eq!(read(&queue, 0, 20), b"abcdefghij");
        assert_eq!(read(&queue, 3, 4), b"defg");
        assert_eq!(read(&queue, 10, 4), b"");
        // Read across the pieces, and the lent buffer given back once read.
        queue.drain(5);
        assert_eq!(read(&queue, 0, 20), b"fghij");
        assert_eq!(RELEASED.load(Ordering::SeqCst), released);
        queue.drain(3);
        assert_eq!(RELEASED.load(Ordering::SeqCst), released + 1);
        assert_eq!(read(&queue, 0, 20), b"ij");
        queue.drain(2);
        assert!(queue.is_empty());
        assert!(alloc::format!("{queue:?}").starts_with("ReceiveQueue"));
    }

    #[test]
    fn copies_payloads_outside_their_lease() {
        let released = RELEASED.load(Ordering::SeqCst);
        let mut queue = ReceiveQueue::default();
        // Bytes elsewhere: copied, and the lease given back at once.
        queue.lend(lease(b"frame"), b"elsewhere");
        assert_eq!(RELEASED.load(Ordering::SeqCst), released + 1);
        assert_eq!(read(&queue, 0, 20), b"elsewhere");
        let frame = lease(b"kept");
        assert_eq!(
            alloc::format!("{frame:?}"),
            "Lease { length: 4, id: 4, .. }"
        );
        queue.lend(frame, b"");
        assert_eq!(queue.len(), 9);
        // Cleared, as a connection done receiving is: the buffers lent given back.
        let frame = lease(b"lent");
        let payload = frame.bytes() as *const [u8];
        // SAFETY: As above.
        queue.lend(frame, unsafe { &*payload });
        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(RELEASED.load(Ordering::SeqCst), released + 3);
        // No lender lends.
        assert!(().lend().is_none());
    }
}
