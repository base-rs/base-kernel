// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! virtio-net (virtio 1.x, section 5.1), single queue pair.
//!
//! The driver posts buffers and returns used ones; it has no protocol knowledge. Every frame is preceded by a 12-byte `virtio_net_hdr`, which is zero for transmission since no offloads are negotiated yet.

use crate::drivers::pci::Function;
use crate::drivers::virtio::pci::{FEATURE_VERSION_1, Transport};
use crate::drivers::virtio::queue::Queue;
use alloc::vec::Vec;
use core::ptr::read_volatile;

const FEATURE_MAC: u64 = 1 << 5;
const HEADER_LENGTH: usize = 12;
/// Room for a 1514-byte frame and the header, without mergeable receive buffers.
const BUFFER_SIZE: u32 = 2048;
const QUEUE_SIZE: u16 = 256;
const RECEIVE: u16 = 0;
const TRANSMIT: u16 = 1;
/// The MSI-X entry both queues raise: their interrupts wake the same owner.
const QUEUE_ENTRY: u16 = 0;

pub const VENDOR: u16 = 0x1AF4;
pub const DEVICE: u16 = 0x1041;

pub struct VirtioNet {
    transport: Transport,
    mac: [u8; 6],
    receive: Queue,
    transmit: Queue,
    /// Transmit buffers the device has returned, free for reuse.
    free: Vec<u16>,
    /// Transmit buffers posted since the last `flush`.
    pending: bool,
}

impl VirtioNet {
    /// Initialize the virtio-net device at `function`.
    pub fn new(function: Function) -> Result<Self, &'static str> {
        let transport = Transport::new(function).ok_or("the device lacks a virtio capability")?;
        let features = transport
            .negotiate(FEATURE_VERSION_1 | FEATURE_MAC)
            .ok_or("feature negotiation failed")?;
        let mac = if features & FEATURE_MAC != 0 {
            // SAFETY: The device configuration was mapped by the transport; the MAC address is its first field.
            core::array::from_fn(|index| unsafe {
                read_volatile((transport.device_config() + index as u64) as *const u8)
            })
        } else {
            // A locally administered address.
            [0x02, 0x00, 0x00, 0x00, 0x00, 0x01]
        };
        let receive_size = QUEUE_SIZE.min(transport.queue_maximum(RECEIVE));
        let transmit_size = QUEUE_SIZE.min(transport.queue_maximum(TRANSMIT));
        if receive_size == 0 || transmit_size == 0 {
            return Err("the device lacks a queue pair");
        }
        let mut receive = Queue::new(receive_size, BUFFER_SIZE, true)
            .ok_or("out of memory for the receive queue")?;
        let mut transmit = Queue::new(transmit_size, BUFFER_SIZE, false)
            .ok_or("out of memory for the transmit queue")?;
        let (descriptors, driver, device) = receive.addresses();
        receive.set_notify(transport.enable_queue(
            RECEIVE,
            receive_size,
            descriptors,
            driver,
            device,
            QUEUE_ENTRY,
        ));
        let (descriptors, driver, device) = transmit.addresses();
        transmit.set_notify(transport.enable_queue(
            TRANSMIT,
            transmit_size,
            descriptors,
            driver,
            device,
            QUEUE_ENTRY,
        ));
        // Receive interrupts only when the waiting owner asks; senders reclaim transmit completions before they send.
        receive.set_interrupts(false);
        transmit.set_interrupts(false);
        transport.driver_ok();
        for index in 0..receive_size {
            receive.post(index, 0);
        }
        receive.publish();
        Ok(Self {
            transport,
            mac,
            receive,
            transmit,
            free: (0..transmit_size).rev().collect(),
            pending: false,
        })
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    /// Route the queues' interrupt to `vector` on the CPU with this APIC ID.
    pub fn route_interrupts(&self, apic_id: u32, vector: u8) -> Result<(), &'static str> {
        self.transport.route(QUEUE_ENTRY, apic_id, vector)
    }

    /// Hand up to `limit` received frames to `handle`, with a transmitter for any answers, and return the receive buffers to the device. Returns how many frames were received.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], &mut Transmitter<'_>),
    ) -> usize {
        let mut count = 0;
        while count < limit {
            let Some(used) = self.receive.take_used() else {
                break;
            };
            let length = (used.length as usize).min(BUFFER_SIZE as usize);
            let buffer = self.receive.buffer(used.index);
            // The device-written buffer is not touched by the device again until it is posted below.
            let frame = buffer.get(HEADER_LENGTH..length).unwrap_or(&[]);
            let mut transmitter = Transmitter {
                queue: &mut self.transmit,
                free: &mut self.free,
                pending: &mut self.pending,
            };
            handle(frame, &mut transmitter);
            self.receive.post(used.index, 0);
            count += 1;
        }
        if count > 0 {
            self.receive.publish();
        }
        count
    }

    /// A transmitter, for frames that are not answers to received ones.
    pub fn transmitter(&mut self) -> Transmitter<'_> {
        Transmitter {
            queue: &mut self.transmit,
            free: &mut self.free,
            pending: &mut self.pending,
        }
    }

    /// Notify the device of frames posted since the last flush.
    pub fn flush(&mut self) {
        if core::mem::take(&mut self.pending) {
            self.transmit.publish();
        }
    }

    /// Return transmitted buffers to the free list. Returns how many.
    pub fn reclaim(&mut self) -> usize {
        let mut count = 0;
        while let Some(used) = self.transmit.take_used() {
            self.free.push(used.index);
            count += 1;
        }
        count
    }

    /// Ask for an interrupt when frames arrive. Returns `false`, leaving interrupts off, if frames arrived already, so the caller must not wait.
    pub fn enable_receive_interrupts(&mut self) -> bool {
        self.receive.set_interrupts(true);
        if self.receive.has_used() {
            self.receive.set_interrupts(false);
            return false;
        }
        true
    }

    pub fn disable_receive_interrupts(&mut self) {
        self.receive.set_interrupts(false);
    }

    /// Ask for an interrupt when transmitted frames complete, for senders waiting for room. Returns `false`, leaving interrupts off, if some have completed already, so the caller may reclaim them at once.
    pub fn enable_transmit_interrupts(&mut self) -> bool {
        self.transmit.set_interrupts(true);
        if self.transmit.has_used() {
            self.transmit.set_interrupts(false);
            return false;
        }
        true
    }

    pub fn disable_transmit_interrupts(&mut self) {
        self.transmit.set_interrupts(false);
    }
}

/// Posts frames to the transmit queue; the device is notified at `VirtioNet::flush`.
pub struct Transmitter<'a> {
    queue: &'a mut Queue,
    free: &'a mut Vec<u16>,
    pending: &'a mut bool,
}

impl Transmitter<'_> {
    /// Transmit the frame that `write` writes into the buffer it is given (up to 1514 bytes), returning its length; `write` returning `None` sends nothing. Returns `false` if no transmit buffer is free.
    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        let Some(index) = self.free.pop() else {
            return false;
        };
        let buffer = self.queue.buffer(index);
        buffer[..HEADER_LENGTH].fill(0);
        match write(&mut buffer[HEADER_LENGTH..]) {
            Some(length) => {
                self.queue.post(index, (HEADER_LENGTH + length) as u32);
                *self.pending = true;
            }
            None => self.free.push(index),
        }
        true
    }
}
