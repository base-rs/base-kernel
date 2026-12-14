// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The network: one IPv4 stack (`base_kernel_net::Stack`), with the virtio-net device if the image has one.
//!
//! Until milestone 6, the stack and the device share one lock, which any thread takes to use its sockets; one owner, the selector's first worker, polls the device for received frames and runs the stack's timers, woken by the device's interrupt, or by an operation on another thread that gives the stack an earlier timer. Senders reclaim transmitted buffers themselves, so sending needs nothing from the owner. Milestone 6 replaces the lock with a shard per CPU and messages between them (see the architecture).
//!
//! Operations run through `with`, which wakes the tasks they made ready, and drops the owned output TCP has finished with, after releasing the lock.

use crate::drivers::net::virtio::{Transmitter, VirtioNet};
use crate::interrupt::{self, Registration};
use crate::thread::{Thread, scheduler};
use crate::{arch, thread, time};
use alloc::sync::Arc;
use alloc::vec::Vec;
use base_kernel_net::tcp::Owner;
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
    /// Tasks made ready, to wake once the lock is released.
    woken: Vec<Waker>,
}

fn network(stack: Stack, device: Option<VirtioNet>) -> Mutex<Network> {
    let mut stack = stack;
    // Unpredictable ephemeral ports and TCP sequence numbers, from the processor's random number generator.
    let random = || arch::rdrand().unwrap_or(0);
    stack.seed_ephemeral_ports(random());
    stack.seed_tcp([random(), random(), random()]);
    Mutex::new(Network {
        stack,
        device,
        registration: None,
        owner: None,
        transmit_waiters: Vec::new(),
        woken: Vec::new(),
    })
}

/// Transmits through the device's queue, or drops frames without a device.
pub struct Sink<'a, 'device>(Option<&'a mut Transmitter<'device>>);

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

/// Run `operation` on the locked network; then, with the lock released, wake the tasks it made ready, and drop the owned output TCP has finished with.
pub fn with<T>(operation: impl FnOnce(&mut Network) -> T) -> T {
    let (mut wakers, mut released) = (Vec::new(), Vec::<Owner>::new());
    let result = {
        let mut network = lock();
        let result = operation(&mut network);
        wakers.append(&mut network.woken);
        network.stack.take_effects(&mut wakers, &mut released);
        result
    };
    wake(&mut wakers);
    drop(released);
    result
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

    /// Run a stack operation that may transmit: reclaim transmitted buffers first, retrying connections that found the device full; give the operation the device's transmitter and the time; notify the device of its frames; and wake the owner if the stack's timers now need it sooner.
    pub fn transmit<T>(
        &mut self,
        operation: impl FnOnce(&mut Stack, u64, &mut Sink<'_, '_>) -> T,
    ) -> T {
        let now = time::monotonic_nanoseconds();
        let before = self.stack.next_deadline();
        if let Some(device) = &mut self.device
            && device.reclaim() > 0
        {
            if !self.transmit_waiters.is_empty() {
                device.disable_transmit_interrupts();
                self.woken.append(&mut self.transmit_waiters);
            }
            if self.stack.is_blocked() {
                self.stack
                    .retry_blocked(now, &mut Sink(Some(&mut device.transmitter())));
            }
        }
        let mut transmitter = self.device.as_mut().map(VirtioNet::transmitter);
        let result = operation(&mut self.stack, now, &mut Sink(transmitter.as_mut()));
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

    /// Send a UDP datagram (see `Stack::send_udp`), reclaiming transmitted buffers first and notifying the device of any frame. If the send gives the stack an earlier timer, such as an ARP retry, the owner is woken to keep it. Fails with `QueueFull` when the transmit queue has no room; the sender may then `wait_for_transmit`.
    pub fn send_udp(
        &mut self,
        id: base_kernel_net::SocketId,
        destination: core::net::SocketAddrV4,
        payload: &[&[u8]],
        dont_route: bool,
        wakers: &mut Vec<Waker>,
    ) -> Result<usize, base_kernel_net::Error> {
        self.transmit(|stack, now, sink| {
            stack.send_udp(id, destination, payload, dont_route, now, sink, wakers)
        })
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

    /// For the owner: handle a batch of received frames and the stack's due timers, reclaim transmitted buffers, and transmit again for connections that found the device full. Returns whether frames arrived.
    pub fn poll(&mut self, wakers: &mut Vec<Waker>) -> bool {
        let now = time::monotonic_nanoseconds();
        let due = self
            .stack
            .next_deadline()
            .is_some_and(|deadline| deadline <= now);
        let Some(device) = &mut self.device else {
            // Without a device, only loopback's timers run.
            if due {
                self.stack.poll(now, &mut Sink(None));
            }
            return false;
        };
        let stack = &mut self.stack;
        // Room in the transmit queue wakes the senders waiting for it, and lets blocked connections go on.
        if device.reclaim() > 0 && !self.transmit_waiters.is_empty() {
            device.disable_transmit_interrupts();
            wakers.append(&mut self.transmit_waiters);
        }
        if stack.is_blocked() {
            stack.retry_blocked(now, &mut Sink(Some(&mut device.transmitter())));
        }
        let received = device.receive(BATCH, |frame, transmitter| {
            stack.receive(frame, now, &mut Sink(Some(transmitter)), wakers);
        });
        if due {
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

    /// For the owner, before it parks: ask for an interrupt when frames arrive, and when transmitted frames complete if a connection waits for room. Returns `false` if either happened already, so that the owner must poll instead.
    pub fn prepare_wait(&mut self) -> bool {
        let blocked = self.stack.is_blocked();
        self.device.as_mut().is_none_or(|device| {
            device.enable_receive_interrupts() && (!blocked || device.enable_transmit_interrupts())
        })
    }

    /// For the owner, after it wakes: stop interrupts while it polls.
    pub fn finish_wait(&mut self) {
        if let Some(device) = &mut self.device {
            device.disable_receive_interrupts();
            if self.transmit_waiters.is_empty() {
                device.disable_transmit_interrupts();
            }
        }
    }
}
