// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Split virtqueues (virtio 1.x, section 2.7).
//!
//! Each descriptor is paired permanently with one buffer, so posting buffer `i` is writing `i` into the available ring, and the used ring returns `i` with the length the device wrote. Memory is identity-mapped, so buffer addresses are the device's addresses too.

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

pub struct Queue {
    pub size: u16,
    descriptors: *mut Descriptor,
    /// flags, index, ring[size], used_event
    available: *mut u16,
    /// flags, index, then ring[size] of (id: u32, length: u32), avail_event
    used: *mut u16,
    notify: u64,
    /// The next available-ring index to publish.
    available_index: u16,
    /// The next used-ring index to consume.
    used_index: u16,
    buffers: *mut u8,
    buffer_size: u32,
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
    /// Allocate a queue of `size` entries, each paired with a buffer of `buffer_size` bytes that the device writes if `device_writes`, or reads otherwise.
    pub fn new(size: u16, buffer_size: u32, device_writes: bool) -> Option<Self> {
        let count = usize::from(size);
        let descriptors = zeroed(16 * count, 4096)?.cast::<Descriptor>();
        let available = zeroed(6 + 2 * count, 4096)?.cast::<u16>();
        let used = zeroed(6 + 8 * count, 4096)?.cast::<u16>();
        let buffers = zeroed(count * buffer_size as usize, 4096)?;
        for index in 0..count {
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
            descriptors,
            available,
            used,
            notify: 0,
            available_index: 0,
            used_index: 0,
            buffers,
            buffer_size,
        })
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

    pub fn set_notify(&mut self, notify: u64) {
        self.notify = notify;
    }

    /// Buffer `index`'s memory.
    pub fn buffer(&mut self, index: u16) -> &mut [u8] {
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
        // SAFETY: Within the descriptor table; the device reads the descriptor only once it is posted.
        unsafe {
            write_volatile(
                &raw mut (*self.descriptors.add(usize::from(index))).address,
                address,
            )
        };
        self.post(index, length);
    }

    /// Point descriptor `index` at its own buffer again, after `post_at`, once the device has returned it.
    pub fn restore(&mut self, index: u16) {
        let address = self.buffers as u64 + u64::from(index) * u64::from(self.buffer_size);
        // SAFETY: As for `post_at`; the device has returned the descriptor.
        unsafe {
            write_volatile(
                &raw mut (*self.descriptors.add(usize::from(index))).address,
                address,
            )
        };
    }

    /// Give buffer `index` to the device, `length` bytes of it for the device to read (ignored for device-written buffers). Takes effect at the next `publish`.
    pub fn post(&mut self, index: u16, length: u32) {
        // SAFETY: Within the rings; the device reads these entries only after `publish`.
        unsafe {
            let descriptor = self.descriptors.add(usize::from(index));
            if (*descriptor).flags & DESCRIPTOR_WRITE == 0 {
                write_volatile(&raw mut (*descriptor).length, length);
            }
            let slot = usize::from(self.available_index % self.size);
            write_volatile(self.available.add(2 + slot), index);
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
                write_volatile(self.notify as *mut u16, 0);
            }
        }
    }

    /// The next buffer the device has returned, if any.
    pub fn take_used(&mut self) -> Option<Used> {
        // SAFETY: The used ring's index field.
        let device_index = unsafe { read_volatile(self.used.add(1)) };
        if device_index == self.used_index {
            return None;
        }
        // Read the entry only after seeing the index that covers it.
        fence(Ordering::Acquire);
        let slot = usize::from(self.used_index % self.size);
        // SAFETY: Ring entries are 8 bytes, after the 4-byte header.
        let (id, length) = unsafe {
            let entry = self.used.add(2).cast::<u32>().add(slot * 2);
            (read_volatile(entry), read_volatile(entry.add(1)))
        };
        self.used_index = self.used_index.wrapping_add(1);
        Some(Used {
            index: id as u16,
            length,
        })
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
