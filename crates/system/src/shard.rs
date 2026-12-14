// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Network shards: a device queue pair and the protocols, run by one thread.
//!
//! Milestone 3 has one shard, on the single queue pair, answering ARP and ping. Its owner (the selector's first worker) calls `enter` once, then `poll` in each turn, and `prepare_wait`/`finish_wait` around parking, so that a frame arriving while it is parked raises an interrupt that unparks it.

use crate::drivers::net::virtio::VirtioNet;
use crate::interrupt::{self, Registration};
use crate::thread;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

/// The most frames one `poll` handles, so that a flood cannot starve the owner's other work.
const BATCH: usize = 64;

pub struct Shard {
    device: VirtioNet,
    interface: base_kernel_net::Interface,
    registration: Option<Registration>,
}

/// Frames received, answered, and dropped for want of a transmit buffer, across shards.
pub static RECEIVED: AtomicU64 = AtomicU64::new(0);
pub static ANSWERED: AtomicU64 = AtomicU64::new(0);
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

static SHARD: Mutex<Option<Shard>> = Mutex::new(None);

/// Make the shard for `device`, configured as `interface`, available to `take`.
pub(crate) fn install(device: VirtioNet, interface: base_kernel_net::Interface) {
    *SHARD.lock() = Some(Shard {
        device,
        interface,
        registration: None,
    });
}

/// Take the shard, if the image has a network device and an address. Only one owner can hold it.
pub fn take() -> Option<Shard> {
    SHARD.lock().take()
}

impl Shard {
    pub fn interface(&self) -> &base_kernel_net::Interface {
        &self.interface
    }

    /// Become the shard's owner: its device interrupts the running thread's CPU and wakes the running thread.
    pub fn enter(&mut self) -> Result<(), &'static str> {
        let registration =
            interrupt::register(thread::current()).ok_or("no free interrupt vector")?;
        self.device
            .route_interrupts(registration.apic_id, registration.vector)?;
        self.registration = Some(registration);
        Ok(())
    }

    /// Handle a batch of received frames, send the answers, and reclaim transmitted buffers. Returns whether any frames arrived.
    pub fn poll(&mut self) -> bool {
        self.device.reclaim();
        let interface = &mut self.interface;
        let received = self.device.receive(BATCH, |frame, transmitter| {
            let mut answered = false;
            let sent = transmitter.send(|buffer| {
                let length = interface.receive(frame, buffer);
                answered = length.is_some();
                length
            });
            if !sent {
                DROPPED.fetch_add(1, Ordering::Relaxed);
            } else if answered {
                ANSWERED.fetch_add(1, Ordering::Relaxed);
            }
        });
        self.device.flush();
        RECEIVED.fetch_add(received as u64, Ordering::Relaxed);
        received > 0
    }

    /// Before the owner parks: ask for an interrupt when frames arrive. Returns `false` if frames arrived already, so that the owner must poll instead of parking.
    pub fn prepare_wait(&mut self) -> bool {
        self.device.enable_receive_interrupts()
    }

    /// After the owner wakes: stop interrupts while it polls.
    pub fn finish_wait(&mut self) {
        self.device.disable_receive_interrupts();
    }
}
