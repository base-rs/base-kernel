// Released under the MIT License.
// Copyright, 2026-2027, by Samuel Williams.

//! Split virtqueues (virtio 1.x, section 2.7).
//!
//! Each descriptor is paired permanently with one buffer, so posting buffer `i` is writing `i` into the available ring, and the used ring returns `i` with the length the device wrote. Memory is identity-mapped, so buffer addresses are the device's addresses too.
//!
//! The queue keeps which buffers it has posted and the device has yet to return, and hands on only those the used ring names: an entry naming another, out of range, a split chain's second descriptor, or one returned already, is dropped and counted (`refused`), as gVNIC's driver drops a completion naming a buffer not posted, so that nothing the device writes reaches a buffer, a descriptor or a driver's free list that is not its own to return.
//!
//! A queue's rings lie in one region, from a page: the descriptors, then the available ring, and the used ring from the next page, as a legacy device requires (virtio 1.x, section 2.7.2) and a modern one allows.

#[cfg(virtio_legacy)]
use crate::arch::outw;
use crate::memory;
use core::alloc::Layout;
use core::ptr::{self, read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};

const DESCRIPTOR_NEXT: u16 = 1;
const DESCRIPTOR_WRITE: u16 = 2;
/// In the available ring's flags: the driver does not want interrupts.
const AVAILABLE_NO_INTERRUPT: u16 = 1;
/// In the used ring's flags: the device does not need notifications.
const USED_NO_NOTIFY: u16 = 1;

#[repr(C)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

/// A buffer the device returned: its index and the bytes the device wrote.
#[derive(Clone, Copy, Debug)]
pub struct Used {
    pub index: u16,
    pub length: u32,
}

/// How the device is told of buffers made available: a write to a modern device's notification register, or of the queue's index to a legacy device's port.
#[derive(Clone, Copy, Debug)]
pub enum Notify {
    Memory(u64),
    #[cfg(virtio_legacy)]
    Port {
        port: u16,
        queue: u16,
    },
}

/// The most buffers a queue has, whatever its size.
pub const MOST_BUFFERS: u16 = 1024;

pub struct Queue {
    pub size: u16,
    buffered: u16,
    /// The buffers posted and not yet returned, a bit each.
    posted: [u64; MOST_BUFFERS as usize / 64],
    /// Used-ring entries dropped, as naming no buffer the device held.
    refused: u64,
    descriptors: *mut Descriptor,
    /// flags, index, ring[size], used_event
    available: *mut u16,
    /// flags, index, then ring[size] of (id: u32, length: u32), avail_event
    used: *mut u16,
    notify: Notify,
    /// The next available-ring index to publish.
    available_index: u16,
    /// The next used-ring index to consume.
    used_index: u16,
    buffers: *mut u8,
    buffer_size: u32,
    /// With a header split from its frame (`split_header`), the header's length.
    split: Option<u32>,
}

// SAFETY: The queue's memory is owned by the queue and the device; the queue is used by one thread at a time.
unsafe impl Send for Queue {}

fn zeroed(size: usize, align: usize) -> Option<*mut u8> {
    let memory = memory::allocate(Layout::from_size_align(size, align).ok()?);
    if memory.is_null() {
        return None;
    }
    // SAFETY: A fresh allocation of `size` bytes.
    unsafe { ptr::write_bytes(memory, 0, size) };
    Some(memory)
}

impl Queue {
    /// Allocate a queue of `size` entries, a power of two, the first `MOST_BUFFERS` of them, or all if fewer, each paired with a buffer of `buffer_size` bytes that the device writes if `device_writes`, or reads otherwise: a legacy device may insist on a ring larger than the driver needs.
    pub fn new(size: u16, buffer_size: u32, device_writes: bool) -> Option<Self> {
        debug_assert!(size.is_power_of_two());
        let count = usize::from(size);
        let buffered = count.min(usize::from(MOST_BUFFERS));
        let available_offset = 16 * count;
        let used_offset = (available_offset + 6 + 2 * count).next_multiple_of(4096);
        let rings = zeroed(used_offset + 6 + 8 * count, 4096)?;
        // SAFETY: The offsets lie within the region, suitably aligned.
        let (descriptors, available, used) = unsafe {
            (
                rings.cast::<Descriptor>(),
                rings.add(available_offset).cast::<u16>(),
                rings.add(used_offset).cast::<u16>(),
            )
        };
        let buffers = zeroed(buffered * buffer_size as usize, 4096)?;
        for index in 0..buffered {
            // SAFETY: Within the allocations above.
            unsafe {
                descriptors.add(index).write(Descriptor {
                    address: buffers as u64 + (index * buffer_size as usize) as u64,
                    length: buffer_size,
                    flags: if device_writes { DESCRIPTOR_WRITE } else { 0 },
                    next: 0,
                });
            }
        }
        Some(Self {
            size,
            buffered: buffered as u16,
            posted: [0; MOST_BUFFERS as usize / 64],
            refused: 0,
            descriptors,
            available,
            used,
            notify: Notify::Memory(0),
            available_index: 0,
            used_index: 0,
            buffers,
            buffer_size,
            split: None,
        })
    }

    /// Give each buffer's first `header` bytes, its `virtio_net_hdr`, a descriptor of their own, as a legacy device without `ANY_LAYOUT` needs (virtio 1.x, section 5.1.6.6): buffer `k`'s header is descriptor `2k`, chained to `2k + 1`, the rest of it, so that a buffer stays one piece of memory, written as before, and the queue has half as many. Before any buffer is posted.
    pub fn split_header(&mut self, header: u32) {
        debug_assert!(
            self.split.is_none() && self.available_index == 0,
            "a queue's headers are split once, before any buffer is posted"
        );
        // Whether the device writes the buffers, as the first descriptor, which every queue has, says.
        // SAFETY: Within the descriptor table.
        let flags = unsafe { (*self.descriptors).flags } & DESCRIPTOR_WRITE;
        self.buffered = self.buffered.min(self.size / 2);
        self.split = Some(header);
        for index in 0..self.buffered {
            let address = self.buffer_address(index);
            // SAFETY: Both descriptors lie within the table, which the device reads only once a buffer is posted.
            unsafe {
                let (head, rest) = self.pair(index);
                head.write(Descriptor {
                    address,
                    length: header,
                    flags: flags | DESCRIPTOR_NEXT,
                    next: 2 * index + 1,
                });
                rest.write(Descriptor {
                    address: address + u64::from(header),
                    length: self.buffer_size - header,
                    flags,
                    next: 0,
                });
            }
        }
    }

    /// Buffer `index`'s address.
    fn buffer_address(&self, index: u16) -> u64 {
        self.buffers as u64 + u64::from(index) * u64::from(self.buffer_size)
    }

    /// The descriptors of buffer `index`: with its header split, the header's and the rest's; otherwise, its one, twice.
    fn pair(&self, index: u16) -> (*mut Descriptor, *mut Descriptor) {
        // SAFETY: Within the descriptor table, for a buffer the queue has.
        unsafe {
            match self.split {
                Some(_) => (
                    self.descriptors.add(2 * usize::from(index)),
                    self.descriptors.add(2 * usize::from(index) + 1),
                ),
                None => {
                    let descriptor = self.descriptors.add(usize::from(index));
                    (descriptor, descriptor)
                }
            }
        }
    }

    /// How many buffers the queue has: its descriptors from zero, the only ones to post.
    pub fn buffered(&self) -> u16 {
        self.buffered
    }

    /// The ring addresses for `Transport::enable_queue`: descriptors, driver (available) and device (used).
    pub fn addresses(&self) -> (u64, u64, u64) {
        (
            self.descriptors as u64,
            self.available as u64,
            self.used as u64,
        )
    }

    /// Chain buffers `readable`, each with the length of its contents, for the device to read, and then buffer `written`, for it to write: posting the first then gives the device them all, as control commands need. Each part in a descriptor of its own, since some devices, as Cloud Hypervisor's, read each part of a command from its own, though virtio 1.0 lets the driver lay them out as it will.
    pub fn chain(&mut self, readable: &[(u16, u32)], written: u16) {
        let mut next = readable
            .iter()
            .skip(1)
            .map(|&(index, _)| index)
            .chain([written]);
        // SAFETY: The descriptors lie within the table; the device reads them only once the first is posted.
        unsafe {
            for &(index, length) in readable {
                let descriptor = self.descriptors.add(usize::from(index));
                (*descriptor).flags = DESCRIPTOR_NEXT;
                (*descriptor).next = next.next().expect("`written` follows the last");
                write_volatile(&raw mut (*descriptor).length, length);
            }
            (*self.descriptors.add(usize::from(written))).flags = DESCRIPTOR_WRITE;
        }
    }

    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = notify;
    }

    /// Buffer `index`'s memory.
    pub fn buffer(&mut self, index: u16) -> &mut [u8] {
        debug_assert!(index < self.buffered, "a buffer the queue does not have");
        // SAFETY: Buffer `index` lies within the buffer allocation; the caller owns it while the device does not.
        unsafe {
            core::slice::from_raw_parts_mut(
                self.buffers
                    .add(usize::from(index) * self.buffer_size as usize),
                self.buffer_size as usize,
            )
        }
    }

    /// Give the device `length` bytes at `address` in place of buffer `index`, for a frame too large for it, until `restore`. Takes effect at the next `publish`.
    pub fn post_at(&mut self, index: u16, address: u64, length: u32) {
        self.point(index, address);
        self.post(index, length);
    }

    /// Point buffer `index`'s descriptors at its own memory again, after `post_at`, once the device has returned it.
    pub fn restore(&mut self, index: u16) {
        self.point(index, self.buffer_address(index));
    }

    /// Point buffer `index`'s descriptors at `address`: its header's at it, and the rest's after the header.
    fn point(&mut self, index: u16, address: u64) {
        let (head, rest) = self.pair(index);
        // SAFETY: Within the descriptor table; the device reads the descriptors only once they are posted, or after it has returned them.
        unsafe {
            write_volatile(&raw mut (*head).address, address);
            if let Some(header) = self.split {
                write_volatile(&raw mut (*rest).address, address + u64::from(header));
            }
        }
    }

    /// Give buffer `index` to the device, `length` bytes of it, its header's included, for the device to read (ignored for device-written buffers). Takes effect at the next `publish`.
    pub fn post(&mut self, index: u16, length: u32) {
        debug_assert!(index < self.buffered, "a buffer the queue does not have");
        let (word, bit) = (usize::from(index / 64), 1 << (index % 64));
        debug_assert!(self.posted[word] & bit == 0, "a buffer posted twice");
        self.posted[word] |= bit;
        let (_, rest) = self.pair(index);
        let (first, header) = match self.split {
            Some(header) => (2 * index, header),
            None => (index, 0),
        };
        // SAFETY: Within the rings; the device reads these entries only after `publish`.
        unsafe {
            if (*rest).flags & DESCRIPTOR_WRITE == 0 {
                debug_assert!(length >= header, "a frame posted without its header");
                write_volatile(&raw mut (*rest).length, length - header);
            }
            let slot = usize::from(self.available_index % self.size);
            write_volatile(self.available.add(2 + slot), first);
        }
        self.available_index = self.available_index.wrapping_add(1);
    }

    /// Make posted buffers visible to the device, and notify it unless it has asked not to be.
    pub fn publish(&mut self) {
        fence(Ordering::Release);
        // SAFETY: The available ring's index field.
        unsafe { write_volatile(self.available.add(1), self.available_index) };
        // The index must be visible before reading whether the device wants a notification.
        fence(Ordering::SeqCst);
        // SAFETY: The used ring's flags field, and the queue's notification register.
        unsafe {
            if read_volatile(self.used) & USED_NO_NOTIFY == 0 {
                match self.notify {
                    Notify::Memory(address) => write_volatile(address as *mut u16, 0),
                    #[cfg(virtio_legacy)]
                    Notify::Port { port, queue } => outw(port, queue),
                }
            }
        }
    }

    /// The next buffer the device has returned, if any, past entries that name none it held, which are dropped (`refused`).
    pub fn take_used(&mut self) -> Option<Used> {
        // SAFETY: The used ring's index field.
        let device_index = unsafe { read_volatile(self.used.add(1)) };
        if device_index == self.used_index {
            return None;
        }
        // Read the entries only after seeing the index that covers them.
        fence(Ordering::Acquire);
        loop {
            let slot = usize::from(self.used_index % self.size);
            // SAFETY: Ring entries are 8 bytes, after the 4-byte header.
            let (id, length) = unsafe {
                let entry = self.used.add(2).cast::<u32>().add(slot * 2);
                (read_volatile(entry), read_volatile(entry.add(1)))
            };
            self.used_index = self.used_index.wrapping_add(1);
            // A split chain's first descriptor, `2k`, names its buffer, `k`; an odd one, a chain's second, is rotated beyond any buffer.
            let index = if self.split.is_some() {
                id.rotate_right(1)
            } else {
                id
            };
            // SECURITY: The device chooses `id`. Only a buffer posted and not yet returned is handed on, to be read, posted again or freed: one out of range would reach outside the queue's buffers and descriptors, and one returned twice would be posted again, or put on a free list twice, while the device still holds it.
            let bit = 1 << (index % 64);
            if let Some(word) = self.posted.get_mut((index / 64) as usize)
                && *word & bit != 0
            {
                *word &= !bit;
                return Some(Used {
                    index: index as u16,
                    length,
                });
            }
            self.refuse(id);
            if self.used_index == device_index {
                return None;
            }
        }
    }

    /// Drop a used-ring entry naming descriptor `id`, which names no buffer the device held: counted, and said the first time, the tenth, the hundredth and so on, as the device's fault, which the driver can do nothing about but ignore.
    #[cold]
    #[inline(never)]
    fn refuse(&mut self, id: u32) {
        self.refused += 1;
        let number = self.refused;
        if number == 10u64.pow(number.ilog10()) {
            crate::kprintln!(
                "base-kernel: virtio: a device has returned a buffer not posted to it {number} time{}, each dropped, the last as descriptor {id} of a queue of {}",
                if number == 1 { "" } else { "s" },
                self.size,
            );
        }
    }

    /// How many used-ring entries were dropped, as naming no buffer the device held.
    pub fn refused(&self) -> u64 {
        self.refused
    }

    /// Whether the device has returned buffers not yet taken.
    pub fn has_used(&self) -> bool {
        // SAFETY: The used ring's index field.
        unsafe { read_volatile(self.used.add(1)) != self.used_index }
    }

    /// Ask the device to interrupt (or not) when it returns buffers. After enabling, check `has_used` again: a buffer returned just before may have raised no interrupt.
    pub fn set_interrupts(&mut self, enabled: bool) {
        // SAFETY: The available ring's flags field.
        unsafe {
            write_volatile(
                self.available,
                if enabled { 0 } else { AVAILABLE_NO_INTERRUPT },
            )
        };
        fence(Ordering::SeqCst);
    }
}
