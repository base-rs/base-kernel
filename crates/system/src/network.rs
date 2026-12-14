// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The network: one IPv4 stack (`base_kernel_net::Stack`), with the virtio-net device if the image has one.
//!
//! Milestone 4 keeps the stack and the device behind one lock, which any thread takes to use its sockets; one owner, the selector's first worker, polls the device for received frames and timers, and is woken by its interrupt, or by a send on another thread that gives the stack an earlier timer. Senders reclaim transmitted buffers themselves, so sending needs nothing from the owner. Milestone 6 replaces the lock with a shard per CPU and messages between them (see the architecture). Readers' wakers are collected under the lock and woken after it is released.

use crate::drivers::net::virtio::{Transmitter, VirtioNet};
use crate::interrupt::{self, Registration};
use crate::thread::{Thread, scheduler};
use crate::{arch, thread, time};
use alloc::sync::Arc;
use alloc::vec::Vec;
use base_kernel_net::{FrameSink, Interface, Stack};
use core::sync::atomic::{AtomicU64, Ordering};
use core::task::Waker;
use spin::{Mutex, MutexGuard, Once};

/// The most frames one `poll` handles, so that a flood cannot starve the owner's other work.
const BATCH: usize = 64;

/// Frames received from the device.
pub static RECEIVED: AtomicU64 = AtomicU64::new(0);

pub struct Network {
    stack: Stack,
    device: Option<VirtioNet>,
    registration: Option<Registration>,
    /// The thread that polls the device, to wake when the stack's timers need it sooner.
    owner: Option<Arc<Thread>>,
    /// Senders waiting for room in the device's transmit queue.
    transmit_waiters: Vec<Waker>,
}

fn network(stack: Stack, device: Option<VirtioNet>) -> Mutex<Network> {
    let mut stack = stack;
    // Unpredictable ephemeral ports, from the processor's random number generator.
    stack.seed_ephemeral_ports(arch::rdrand().unwrap_or(0));
    Mutex::new(Network {
        stack,
        device,
        registration: None,
        owner: None,
        transmit_waiters: Vec::new(),
    })
}

/// Transmits through the device's queue, or drops frames without a device.
struct Sink<'a, 'device>(Option<&'a mut Transmitter<'device>>);

impl FrameSink for Sink<'_, '_> {
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.0
            .as_mut()
            .is_some_and(|transmitter| transmitter.send(write))
    }
}

static NETWORK: Once<Mutex<Network>> = Once::new();

/// Set up the network, with `device` configured as `interface` if the image has one.
pub(crate) fn init(device: Option<(VirtioNet, Interface)>) {
    NETWORK.call_once(|| {
        let (device, interface) = device.unzip();
        network(Stack::new(interface), device)
    });
}

/// Lock the network. Hold it briefly: every socket operation and the device's owner share it.
pub fn lock() -> MutexGuard<'static, Network> {
    NETWORK.call_once(|| network(Stack::new(None), None));
    NETWORK.get().expect("initialized above").lock()
}

/// Wake readers whose datagrams arrived, after the network's lock is released.
pub fn wake(wakers: &mut Vec<Waker>) {
    wakers.drain(..).for_each(Waker::wake);
}

impl Network {
    /// The stack, for socket operations that send nothing.
    pub fn stack(&mut self) -> &mut Stack {
        &mut self.stack
    }

    /// The stack, to inspect.
    pub fn stack_ref(&self) -> &Stack {
        &self.stack
    }

    pub fn has_device(&self) -> bool {
        self.device.is_some()
    }

    /// Send a UDP datagram (see `Stack::send_udp`), reclaiming transmitted buffers first and notifying the device of any frame. If the send gives the stack an earlier timer, such as an ARP retry, the owner is woken to keep it. Fails with `QueueFull` when the transmit queue has no room; the sender may then `wait_for_transmit`.
    pub fn send_udp(
        &mut self,
        id: base_kernel_net::SocketId,
        destination: core::net::SocketAddrV4,
        payload: &[&[u8]],
        dont_route: bool,
        wakers: &mut Vec<Waker>,
    ) -> Result<usize, base_kernel_net::Error> {
        let now = time::monotonic_nanoseconds();
        let before = self.stack.next_deadline();
        if let Some(device) = &mut self.device
            && device.reclaim() > 0
            && !self.transmit_waiters.is_empty()
        {
            // The room this sender found is there for those waiting too.
            device.disable_transmit_interrupts();
            wakers.append(&mut self.transmit_waiters);
        }
        let mut transmitter = self.device.as_mut().map(VirtioNet::transmitter);
        let result = self.stack.send_udp(
            id,
            destination,
            payload,
            dont_route,
            now,
            &mut Sink(transmitter.as_mut()),
            wakers,
        );
        if let Some(device) = &mut self.device {
            device.flush();
        }
        let after = self.stack.next_deadline();
        if let (Some(after), Some(owner)) = (after, &self.owner)
            && before.is_none_or(|before| after < before)
        {
            scheduler::unpark(owner);
        }
        result
    }

    /// Register a sender to wake when the transmit queue has room, after `send_udp` failed with `QueueFull`. Returns `true` if transmitted frames have completed already, so that the sender should retry at once instead of waiting.
    pub fn wait_for_transmit(&mut self, waker: &Waker) -> bool {
        // Without an owner, nothing takes the transmit interrupt: the sender retries, reclaiming as it does.
        let (Some(device), Some(_)) = (&mut self.device, &self.owner) else {
            return true;
        };
        if !device.enable_transmit_interrupts() {
            return true;
        }
        if !self
            .transmit_waiters
            .iter()
            .any(|waiter| waiter.will_wake(waker))
        {
            self.transmit_waiters.push(waker.clone());
        }
        false
    }

    /// Become the device's owner: its interrupts wake the running thread, on the running thread's CPU.
    pub fn enter(&mut self) -> Result<(), &'static str> {
        // Only an owner that takes the device's interrupts is one: senders wait for transmit interrupts only when there is one.
        let Some(device) = &self.device else {
            self.owner = Some(thread::current());
            return Ok(());
        };
        let registration =
            interrupt::register(thread::current()).ok_or("no free interrupt vector")?;
        device.route_interrupts(registration.apic_id, registration.vector)?;
        self.registration = Some(registration);
        self.owner = Some(thread::current());
        Ok(())
    }

    /// For the owner: handle a batch of received frames and the stack's due timers, and reclaim transmitted buffers. Returns whether frames arrived.
    pub fn poll(&mut self, wakers: &mut Vec<Waker>) -> bool {
        let Some(device) = &mut self.device else {
            return false;
        };
        let stack = &mut self.stack;
        // Room in the transmit queue wakes the senders waiting for it.
        if device.reclaim() > 0 && !self.transmit_waiters.is_empty() {
            device.disable_transmit_interrupts();
            wakers.append(&mut self.transmit_waiters);
        }
        let now = time::monotonic_nanoseconds();
        let received = device.receive(BATCH, |frame, transmitter| {
            stack.receive(frame, now, &mut Sink(Some(transmitter)), wakers);
        });
        if stack
            .next_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            stack.poll(now, &mut Sink(Some(&mut device.transmitter())));
        }
        device.flush();
        RECEIVED.fetch_add(received as u64, Ordering::Relaxed);
        received > 0
    }

    /// When the stack's timers next need `poll`.
    pub fn next_deadline(&self) -> Option<u64> {
        self.stack.next_deadline()
    }

    /// For the owner, before it parks: ask for an interrupt when frames arrive. Returns `false` if frames arrived already, so that the owner must poll instead.
    pub fn prepare_wait(&mut self) -> bool {
        self.device
            .as_mut()
            .is_none_or(VirtioNet::enable_receive_interrupts)
    }

    /// For the owner, after it wakes: stop interrupts while it polls.
    pub fn finish_wait(&mut self) {
        if let Some(device) = &mut self.device {
            device.disable_receive_interrupts();
        }
    }
}
