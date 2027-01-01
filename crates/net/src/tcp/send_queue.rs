// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! A connection's send queue: the bytes sent and not yet acknowledged, and those yet to be sent, in chunks that a device may transmit from directly, holding them until it is done with them.
//!
//! Each chunk is shared (`Arc<Chunk>`): the queue holds it while any of its bytes are unacknowledged, and a device that transmits from it, rather than copying it, holds a clone until the transmission completes, which may be after the peer has acknowledged it. A chunk holds either an owner's bytes, adopted whole rather than copied (`adopt`), or a kernel buffer, which borrowed bytes are copied into (`extend`) and which only grows at its end: a device reads only bytes written before it was given them, and the queue writes only past them, so the two never touch the same bytes. A chunk the queue is done with is released once no device holds it: an owner, for its writer to have back (`take_released`), or a kernel buffer, kept to write into next.

use super::sockets::Owner;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering, fence};

/// A kernel buffer's largest size, a burst's, so that a burst seldom spans two; and its smallest. Each is sized to what the queue holds, rounded up to a power of two between them, so that a connection sending little keeps little.
pub const CHUNK: usize = 64 * 1024;
pub const SMALLEST_CHUNK: usize = 4 * 1024;

/// The most fragments one segment's payload is given in; a segment that would span more is cut short.
pub const FRAGMENTS: usize = 16;

/// Bytes that a send queue holds and a device may transmit from, which stay where they are, unchanged, while any holds the chunk: `filled` of them, from `start`, written; in a kernel buffer, which the chunk frees, or an owner's, which it releases.
pub struct Chunk {
    kernel: bool,
    owner: Option<Owner>,
    start: *mut u8,
    capacity: usize,
    filled: AtomicUsize,
}

// SAFETY: The bytes are read only below `filled` and written only above it, by the queue holding the chunk, which its `&mut` makes one at a time; an owner is only read through `start`, fixed as it was adopted, and dropped. A kernel buffer is written from its start again, once recycled, only when the queue sees itself its sole holder, by `Arc::strong_count`. That is after a device's last read. A device's clone is dropped only once the device has said that it is done, with the frame or, having been reset, with everything it was given; the drop is a release, and `recycle` has the acquire that pairs with it. So it does not matter which CPU drops the clone: the queue's own, as the frame completes, or, where shards have exclusive owners, another that resets the device while the queue goes on.
unsafe impl Send for Chunk {}
// SAFETY: As for `Send`.
unsafe impl Sync for Chunk {}

impl Chunk {
    /// A kernel buffer of `capacity` bytes, none written: left as the allocator gives it, since only bytes written are ever read, rather than zeroed, which, a chunk made for each burst a connection sends, cost 2.6% of the samples of 8 connections' 64 KiB echo.
    fn kernel(capacity: usize) -> Arc<Self> {
        let start = Box::into_raw(Box::<[u8]>::new_uninit_slice(capacity)).cast::<u8>();
        Arc::new(Self {
            kernel: true,
            owner: None,
            start,
            capacity,
            filled: AtomicUsize::new(0),
        })
    }

    /// `owner`'s bytes, all written, found once it is where it stays, in the chunk's allocation.
    fn owned(owner: Owner) -> Arc<Self> {
        let mut chunk = Arc::new(Self {
            kernel: false,
            owner: Some(owner),
            start: core::ptr::null_mut(),
            capacity: 0,
            filled: AtomicUsize::new(0),
        });
        let fresh = Arc::get_mut(&mut chunk).expect("a chunk just made has no other holder");
        let bytes = fresh.owner.as_ref().expect("just given").bytes();
        (fresh.start, fresh.capacity) = (bytes.as_ptr().cast_mut(), bytes.len());
        fresh.filled = AtomicUsize::new(bytes.len());
        chunk
    }

    /// The bytes written, which no one changes while the chunk is held.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: The first `filled` bytes of the chunk's own, from a pointer that is never null, written and never written again (see `Send`).
        unsafe { core::slice::from_raw_parts(self.start, self.filled.load(Ordering::Acquire)) }
    }

    /// Room past the written bytes: a kernel buffer's, none for an owner's.
    fn room(&self) -> usize {
        if self.kernel {
            self.capacity - self.filled.load(Ordering::Relaxed)
        } else {
            0
        }
    }

    /// Copy what fits of `bytes` past the written ones, returning how many: only the queue holding the chunk, through its `&mut`, does.
    fn append(&self, bytes: &[u8]) -> usize {
        let filled = self.filled.load(Ordering::Relaxed);
        let count = bytes.len().min(self.room());
        // SAFETY: Within the kernel buffer, past the written bytes, which no one reads (see `Send`).
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.start.add(filled), count) };
        self.filled.store(filled + count, Ordering::Release);
        count
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        if self.kernel {
            // SAFETY: The kernel buffer `kernel` allocated, of `capacity` bytes, which no one holds now; as uninitialized bytes, which need no dropping.
            drop(unsafe {
                Box::from_raw(core::ptr::slice_from_raw_parts_mut(
                    self.start.cast::<core::mem::MaybeUninit<u8>>(),
                    self.capacity,
                ))
            });
        }
    }
}

/// A piece of a segment's payload: its bytes, and the chunk they are in, which a device that transmits from them, rather than copying them, keeps a clone of until it is done; or none, for bytes a device must copy.
#[derive(Clone, Copy)]
pub struct Fragment<'a> {
    pub bytes: &'a [u8],
    pub chunk: Option<&'a Arc<Chunk>>,
}

impl<'a> Fragment<'a> {
    /// Bytes a device must copy, in no chunk.
    pub fn copied(bytes: &'a [u8]) -> Self {
        Self { bytes, chunk: None }
    }
}

impl core::ops::Deref for Fragment<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.bytes
    }
}

impl AsRef<[u8]> for Fragment<'_> {
    fn as_ref(&self) -> &[u8] {
        self.bytes
    }
}

impl core::borrow::Borrow<[u8]> for Fragment<'_> {
    fn borrow(&self) -> &[u8] {
        self.bytes
    }
}

/// A segment's payload: its fragments, up to `FRAGMENTS`, without allocating.
pub struct Payload<'a> {
    fragments: [Fragment<'a>; FRAGMENTS],
    count: usize,
}

impl<'a> Payload<'a> {
    pub fn fragments(&self) -> &[Fragment<'a>] {
        &self.fragments[..self.count]
    }

    /// Whether it has no fragments, and so no bytes.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Its bytes, all told.
    pub fn len(&self) -> usize {
        self.fragments()
            .iter()
            .map(|fragment| fragment.bytes.len())
            .sum()
    }
}

/// The send queue: its chunks, from the oldest unacknowledged byte, `head` bytes into the first; those acknowledged that a device still holds; a kernel buffer free to write into next; and owners released, for their writers to have back.
#[derive(Default)]
pub struct SendQueue {
    chunks: VecDeque<Arc<Chunk>>,
    head: usize,
    length: usize,
    retired: Vec<Arc<Chunk>>,
    spare: Option<Arc<Chunk>>,
    released: Vec<Owner>,
}

impl core::fmt::Debug for SendQueue {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SendQueue")
            .field("length", &self.length)
            .field("chunks", &self.chunks.len())
            .field("retired", &self.retired.len())
            .finish_non_exhaustive()
    }
}

impl SendQueue {
    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// Copy `bytes` to the queue's end, into kernel buffers.
    pub fn extend(&mut self, mut bytes: &[u8]) {
        self.length += bytes.len();
        while !bytes.is_empty() {
            let chunk = match self.chunks.back() {
                Some(chunk) if chunk.room() > 0 => chunk,
                _ => {
                    let size = self.length.next_power_of_two().clamp(SMALLEST_CHUNK, CHUNK);
                    let chunk = self.spare.take().unwrap_or_else(|| Chunk::kernel(size));
                    self.chunks.push_back(chunk);
                    self.chunks.back().expect("just pushed")
                }
            };
            bytes = &bytes[chunk.append(bytes)..];
        }
    }

    /// Take `owner`'s bytes to the queue's end, without copying them: the owner is released once they are acknowledged and no device holds them.
    pub fn adopt(&mut self, owner: Owner) {
        if owner.bytes().is_empty() {
            self.released.push(owner);
            return;
        }
        let chunk = Chunk::owned(owner);
        self.length += chunk.capacity;
        self.chunks.push_back(chunk);
    }

    /// Drop `count` acknowledged bytes from the front, retiring the chunks they finish, but the last kernel buffer, which more is written into.
    pub fn drain(&mut self, count: usize) {
        debug_assert!(count <= self.length);
        self.length -= count;
        let mut left = self.head + count;
        while let Some(front) = self.chunks.front() {
            let length = front.bytes().len();
            if left < length || left == length && self.chunks.len() == 1 && front.room() > 0 {
                break;
            }
            left -= length;
            let chunk = self.chunks.pop_front().expect("the front was found above");
            self.retire(chunk);
        }
        self.head = left;
        self.release();
        // Nothing to send: no spare kept, for a connection that may send nothing more for long.
        if self.length == 0 {
            self.spare = None;
        }
    }

    /// Everything gone, as `clear` does, and the kernel buffers freed too, as for a connection done with sending, which needs none to write into.
    pub fn free(&mut self) {
        self.clear();
        self.spare = None;
    }

    /// Everything gone, as when the connection resets: its owners released, as far as no device holds them.
    pub fn clear(&mut self) {
        while let Some(chunk) = self.chunks.pop_front() {
            self.retire(chunk);
        }
        (self.head, self.length) = (0, 0);
        self.release();
    }

    /// The payload of `length` bytes from `offset`, as fragments of the chunks holding them, cut short at `FRAGMENTS` of them.
    pub fn payload(&self, offset: usize, length: usize) -> Payload<'_> {
        let mut payload = Payload {
            fragments: [Fragment::copied(&[]); FRAGMENTS],
            count: 0,
        };
        let (mut skip, mut left) = (self.head + offset, length);
        for chunk in &self.chunks {
            if left == 0 || payload.count == FRAGMENTS {
                break;
            }
            let bytes = chunk.bytes();
            if skip >= bytes.len() {
                skip -= bytes.len();
                continue;
            }
            let piece = &bytes[skip..bytes.len().min(skip + left)];
            payload.fragments[payload.count] = Fragment {
                bytes: piece,
                chunk: Some(chunk),
            };
            payload.count += 1;
            left -= piece.len();
            skip = 0;
        }
        payload
    }

    /// How many of `length` bytes from `offset` one payload's fragments hold.
    pub fn fit(&self, offset: usize, length: usize) -> usize {
        self.payload(offset, length).len()
    }

    /// Hand the owners released, and those no device holds now, to `released`, for their writers.
    pub fn take_released(&mut self, released: &mut Vec<Owner>) {
        self.release();
        released.append(&mut self.released);
    }

    /// Hand the chunks of owners that a device still holds to `held`, as a queue going away does, for `release_held` to release once no device does, so that their owners are still dropped where the stack's caller drops the others; kernel buffers the device frees itself.
    pub fn give_up_held(&mut self, held: &mut Vec<Arc<Chunk>>) {
        self.release();
        held.extend(self.retired.drain(..).filter(|chunk| !chunk.kernel));
    }

    /// Whether chunks wait for a device to release them.
    pub fn is_held(&self) -> bool {
        !self.retired.is_empty()
    }

    /// Done with `chunk`: released at once if no device holds it, or else once none does.
    fn retire(&mut self, chunk: Arc<Chunk>) {
        if Arc::strong_count(&chunk) == 1 {
            self.recycle(chunk);
        } else {
            self.retired.push(chunk);
        }
    }

    /// Release the retired chunks no device holds now.
    fn release(&mut self) {
        let mut index = 0;
        while index < self.retired.len() {
            if Arc::strong_count(&self.retired[index]) == 1 {
                let chunk = self.retired.swap_remove(index);
                self.recycle(chunk);
            } else {
                index += 1;
            }
        }
    }

    /// A chunk no one else holds: an owner, released; a kernel buffer, kept to write into next, emptied, or freed if one is kept already.
    fn recycle(&mut self, chunk: Arc<Chunk>) {
        if !chunk.kernel {
            self.released.push(owner(chunk));
        } else if self.spare.is_none() {
            // Before anything is written here again, all that came before the device's clone was dropped, perhaps on another CPU (see `Send`).
            fence(Ordering::Acquire);
            chunk.filled.store(0, Ordering::Relaxed);
            self.spare = Some(chunk);
        }
    }
}

/// The owner of `chunk`, an owner's, which no one else holds.
fn owner(chunk: Arc<Chunk>) -> Owner {
    let mut chunk = Arc::try_unwrap(chunk)
        .ok()
        .expect("held by the queue alone");
    chunk.owner.take().expect("an owner's chunk")
}

/// Release to `released` the owners of the chunks in `held`, given up by queues gone (`give_up_held`), that no device holds now.
pub fn release_held(held: &mut Vec<Arc<Chunk>>, released: &mut Vec<Owner>) {
    let mut index = 0;
    while index < held.len() {
        if Arc::strong_count(&held[index]) == 1 {
            released.push(owner(held.swap_remove(index)));
        } else {
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use alloc::vec;

    fn bytes(payload: &Payload<'_>) -> Vec<u8> {
        payload
            .fragments()
            .iter()
            .flat_map(|fragment| fragment.bytes.iter().copied())
            .collect()
    }

    #[test]
    fn copies_borrowed_bytes_into_kernel_buffers() {
        let mut queue = SendQueue::default();
        let data: Vec<u8> = (0..CHUNK + 100).map(|index| index as u8).collect();
        // A little, in a small buffer; much more, in buffers sized to what the queue holds, up to the largest.
        queue.extend(&data[..10]);
        queue.extend(&data[10..]);
        assert_eq!(queue.len(), data.len());
        let sizes: Vec<usize> = queue.chunks.iter().map(|chunk| chunk.capacity).collect();
        assert_eq!(sizes, [SMALLEST_CHUNK, CHUNK]);
        // Spanning two kernel buffers.
        let payload = queue.payload(SMALLEST_CHUNK - 5, 10);
        assert_eq!(payload.fragments().len(), 2);
        assert_eq!(
            bytes(&payload),
            &data[SMALLEST_CHUNK - 5..SMALLEST_CHUNK + 5]
        );
        assert_eq!(payload.len(), 10);
        assert!(
            payload
                .fragments()
                .iter()
                .all(|fragment| fragment.chunk.is_some())
        );
        queue.drain(SMALLEST_CHUNK + 1);
        assert_eq!(
            bytes(&queue.payload(0, 4)),
            &data[SMALLEST_CHUNK + 1..SMALLEST_CHUNK + 5]
        );
        queue.clear();
        assert!(queue.is_empty());
    }

    #[test]
    fn reuses_a_buffer_only_after_another_cpu_is_done_with_it() {
        // As when another shard's owner resets the device, and drops what the device held, while this queue goes on. The thread's read stands for the device's last. Run this under Miri, which finds a write that is not ordered after it.
        let mut queue = SendQueue::default();
        queue.extend(&[1; SMALLEST_CHUNK]);
        queue.extend(b"more");
        let held = queue.payload(0, 1).fragments()[0].chunk.unwrap().clone();
        queue.drain(SMALLEST_CHUNK);
        assert!(queue.is_held(), "acknowledged, but the device holds it");
        std::thread::scope(|scope| {
            scope.spawn(move || assert!(held.bytes().iter().all(|&byte| byte == 1)));
            while queue.is_held() {
                std::thread::yield_now();
                queue.release();
            }
            let again = queue.spare.as_ref().unwrap().start;
            // More than the last buffer has room for, so that the rest goes to the one that was released.
            queue.extend(&[2; 3 * SMALLEST_CHUNK]);
            assert_eq!(queue.chunks[1].start, again);
        });
        assert_eq!(
            bytes(&queue.payload(4, 3 * SMALLEST_CHUNK)),
            [2; 3 * SMALLEST_CHUNK]
        );
    }

    #[test]
    fn keeps_no_spare_once_empty_and_frees_its_buffers() {
        let mut queue = SendQueue::default();
        queue.extend(&[1; SMALLEST_CHUNK]);
        queue.extend(b"more");
        // The first buffer, drained, is kept to write into next, while there is more to send.
        queue.drain(SMALLEST_CHUNK);
        assert!(queue.spare.is_some());
        // None, once there is nothing to send; the buffer being written into stays.
        queue.drain(4);
        assert!(queue.spare.is_none());
        assert_eq!(queue.chunks.len(), 1);
        // Freed, as a connection done with sending is.
        queue.extend(b"last");
        queue.free();
        assert!(queue.is_empty() && queue.chunks.is_empty() && queue.spare.is_none());
    }

    #[test]
    fn adopts_owners_and_releases_them_when_no_device_holds_them() {
        let mut queue = SendQueue::default();
        queue.extend(b"head");
        queue.adopt(Box::new(b"owned".to_vec()));
        queue.adopt(Box::new(Vec::<u8>::new()));
        queue.extend(b"tail");
        assert_eq!(queue.len(), 13);
        let payload = queue.payload(2, 9);
        assert_eq!(bytes(&payload), b"adownedta");
        // A device holds the owner's chunk while it transmits.
        let held = payload.fragments()[1].chunk.cloned().expect("in a chunk");
        assert_eq!(held.bytes(), b"owned");
        let mut released = Vec::new();
        queue.take_released(&mut released);
        assert_eq!(released.len(), 1, "the empty owner, at once");
        queue.drain(9);
        assert!(queue.is_held());
        queue.take_released(&mut released);
        assert_eq!(released.len(), 1, "the device still holds the owner");
        drop(held);
        queue.take_released(&mut released);
        assert_eq!(released.len(), 2);
        assert!(!queue.is_held());
        let owner = released.pop().unwrap();
        assert_eq!(owner.bytes(), b"owned");
        assert_eq!(bytes(&queue.payload(0, 4)), b"tail");
    }

    #[test]
    fn keeps_a_kernel_buffer_being_written_and_recycles_others() {
        let mut queue = SendQueue::default();
        queue.extend(b"abc");
        queue.drain(3);
        // The buffer stays, being written into still.
        queue.extend(b"de");
        assert_eq!(bytes(&queue.payload(0, 2)), b"de");
        // A full one, once drained, is kept to write into next, if no device holds it.
        let full = vec![7u8; CHUNK - 5];
        queue.extend(&full);
        let held = queue.payload(0, 1).fragments()[0].chunk.cloned().unwrap();
        queue.extend(b"next");
        queue.drain(CHUNK);
        assert!(queue.is_held());
        drop(held);
        queue.clear();
        assert!(!queue.is_held());
        // The spare is written into from its start.
        queue.extend(b"again");
        assert_eq!(bytes(&queue.payload(0, 5)), b"again");
        assert!(alloc::format!("{queue:?}").starts_with("SendQueue"));
    }

    #[test]
    fn cuts_a_payload_at_its_most_fragments() {
        let mut queue = SendQueue::default();
        for index in 0..FRAGMENTS + 2 {
            queue.adopt(Box::new(vec![index as u8; 3]));
        }
        let payload = queue.payload(1, 3 * (FRAGMENTS + 2));
        assert_eq!(payload.fragments().len(), FRAGMENTS);
        assert_eq!(payload.len(), 3 * FRAGMENTS - 1);
        assert!(queue.payload(0, 0).is_empty());
    }
}
