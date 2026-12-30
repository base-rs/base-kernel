// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.

//! Shards with exclusive owners. Each belongs to one thread for as long as the program runs, and that thread uses it without its lock.
//!
//! This is for programs that run an event loop on each thread, and never share a connection between threads. `design/exclusive-network-ownership.md` says what such a program must guarantee.
//!
//! [`claim`] locks every shard for good, and returns an [`Assignment`] for each one. The thread that is to own a shard turns the assignment into an [`ExclusiveShard`], which is then the only way to use that shard. The thread's event loop repeats these steps:
//!
//! 1. Run the tasks that are ready. They use the shard's stack through [`ExclusiveShard::stack`] and [`ExclusiveShard::run`].
//! 2. Call [`ExclusiveShard::poll`], which receives packets, runs the stack's timers, and sends what is queued. Pass `Wait::Prepare` if no task is ready.
//! 3. If the result is `Polled::Prepared`, call `scheduler::park` with its deadline, and then poll with `Wait::Finish`.
//! 4. Wake the tasks that polling made ready, and drop the output that TCP has finished with.
//!
//! Other threads can end the owner's `park` with `scheduler::unpark`, as for any thread.
//!
//! # Which shard owns a connection
//!
//! Every shard finds a connection's owner by hashing its addresses with the same key (`tcp::FlowKey`), so no shard has to look into another. If the device can use the key too, it delivers each packet to its owner's queue pair. Otherwise the shard that receives a packet puts a copy in the owner's inbox. A packet is dropped if the inbox is full, and TCP sends it again.

use super::{BATCH, Forward, Polled, Shard, Sink, Wait};
use crate::padded::Padded;
use crate::thread::{self, Thread, scheduler};
use alloc::sync::Arc;
use alloc::vec::Vec;
use base_kernel_net::tcp::{FlowKey, Owner};
use base_kernel_net::{Stack, Steering};
use concurrent_queue::ConcurrentQueue;
use core::marker::PhantomData;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::task::Waker;
use spin::{Mutex, MutexGuard, Once};

mod reset;
use reset::Reset;
pub use reset::reset_device;

// The signals for an owner, as bits.
/// Its inbox has packets.
const PACKETS: usize = 1;
/// The interface's IPv6 configuration changed.
pub(super) const IPV6_CHANGED: usize = 2;
/// The interface's DHCP lease changed.
#[cfg(feature = "ipv4")]
pub(super) const LEASE_CHANGED: usize = 4;
/// The device is to be reset, or has been.
const RESET: usize = 8;

/// A packet that another shard received, copied, because the device reuses its buffer.
enum Packet {
    /// A packet for this shard, and whether its checksum has been verified.
    Receive(Vec<u8>, bool),
    /// ARP or neighbor discovery to learn from. The shard that received it has answered it.
    Learn(Vec<u8>),
}

/// The part of a shard that other threads can use.
struct Inbox {
    packets: ConcurrentQueue<Packet>,
    /// The signals that the owner has not taken yet. They are apart from the packets, so that a full inbox cannot lose one.
    signals: AtomicUsize,
    /// The owner's thread, once it has entered.
    owner: Once<Arc<Thread>>,
}

impl Inbox {
    /// Leave the owner a signal, after storing what it is about. The first one since the owner last polled unparks it.
    fn notify(&self, signal: usize) {
        if self.signals.fetch_or(signal, Ordering::AcqRel) == 0
            && let Some(owner) = self.owner.get()
        {
            scheduler::unpark(owner);
        }
    }

    /// Add a packet. Returns `false` if there is no room, and the packet is lost.
    fn push(&self, packet: Packet) -> bool {
        let pushed = self.packets.push(packet).is_ok();
        if pushed {
            self.notify(PACKETS);
        }
        pushed
    }
}

/// What the owners share.
struct Owners {
    key: FlowKey,
    inboxes: Vec<Padded<Inbox>>,
    reset: Mutex<Reset>,
}

static OWNERS: Once<Owners> = Once::new();

/// Whether the shards have exclusive owners.
pub(super) fn claimed() -> bool {
    OWNERS.get().is_some()
}

/// Leave `signal` for the exclusive owner of shard `index`. Returns `false` if the shards have no exclusive owners.
pub(super) fn notify(index: usize, signal: usize) -> bool {
    OWNERS
        .get()
        .inspect(|owners| owners.inboxes[index].notify(signal))
        .is_some()
}

/// Claim every shard for exclusive owners, and return them in order. From then on, the functions of `network` that lock a shard panic.
///
/// Fails if the network is in use: if a shard is locked, has an owner, such as a scheduler's worker, or has a socket, or a connection that is still finishing after its socket was closed. So claim the shards before the program opens a socket. Also fails if there are more shards than [`FlowKey::BUCKETS`].
pub fn claim() -> Result<Vec<Assignment>, &'static str> {
    let shards = super::shards();
    if shards.len() > FlowKey::BUCKETS {
        return Err("the network has more shards than a flow key can tell apart");
    }
    let mut claimed = Vec::with_capacity(shards.len());
    for shard in shards {
        // The key could give a connection made without it to another shard, which would reset it. And no socket's user could reach it any more.
        let shard = shard
            .try_lock()
            .filter(|shard| shard.owner.is_none() && !shard.stack.has_sockets());
        claimed.push(shard.ok_or("the network is in use")?);
    }
    let mut key = [0; FlowKey::LENGTH];
    for word in key.as_chunks_mut().0 {
        *word = super::random().to_ne_bytes();
    }
    let key = FlowKey::new(key);
    let owners = OWNERS.call_once(|| Owners {
        key,
        inboxes: shards
            .iter()
            .map(|_| {
                Padded(Inbox {
                    packets: ConcurrentQueue::bounded(4 * BATCH),
                    signals: AtomicUsize::new(0),
                    owner: Once::new(),
                })
            })
            .collect(),
        reset: Mutex::new(Reset::new(shards.len())),
    });
    crate::drivers::net::set_flow_key(&key);
    let assign = |shard| {
        // The lock is never released, so this is the only reference to the shard from now on.
        let shard: &'static mut Shard = MutexGuard::leak(shard);
        shard.stack.set_flow_key(key);
        Assignment { shard, owners }
    };
    Ok(claimed.into_iter().map(assign).collect())
}

/// A claimed shard, to send to the thread that will own it. Every one needs an owner: connections that map to a shard without one get no answer.
pub struct Assignment {
    shard: &'static mut Shard,
    owners: &'static Owners,
}

impl Assignment {
    /// The shard's number.
    pub fn index(&self) -> usize {
        self.shard.index
    }

    /// Make the calling thread the shard's owner. The queue pair's interrupts unpark it from now on. Fails if no interrupt vector is free.
    pub fn enter(self) -> Result<ExclusiveShard, &'static str> {
        let Self { shard, owners } = self;
        // Boot may have left the queue pair's interrupts on.
        shard.finish_wait();
        shard.enter()?;
        let inbox = &owners.inboxes[shard.index];
        inbox.owner.call_once(thread::current);
        // `Inbox::notify` changes the signals and then looks for the owner. This is the reverse, so either it finds the owner, or the owner's first poll finds the signal.
        inbox.signals.fetch_or(0, Ordering::AcqRel);
        Ok(ExclusiveShard {
            shard,
            owners,
            forwards: Vec::new(),
            counters: Counters::default(),
            _thread: PhantomData,
        })
    }
}

/// A shard, held by the thread that owns it. It cannot be sent to another thread, because the device's interrupts go to this one.
///
/// Keep polling it for as long as the program runs. Its connections stop if it is not polled, and so does a reset of the device.
pub struct ExclusiveShard {
    shard: &'static mut Shard,
    owners: &'static Owners,
    /// Packets for other shards, from the current poll. It is kept for its capacity.
    forwards: Vec<Forward>,
    counters: Counters,
    _thread: PhantomData<*const ()>,
}

/// What a shard has counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Packets received from the device since boot.
    pub received: u64,
    /// Packets received for another shard, and put in its inbox. If the device uses the flow key, only UDP packets are.
    pub forwarded: u64,
    /// Packets lost because another shard's inbox was full.
    pub dropped: u64,
    /// How many times the shard got a new queue pair, after a reset of the device.
    pub resets: u64,
}

impl ExclusiveShard {
    /// The shard's number.
    pub fn index(&self) -> usize {
        self.shard.index
    }

    pub fn counters(&self) -> Counters {
        Counters {
            received: self.shard.received,
            ..self.counters
        }
    }

    /// The shard's stack, for operations that send nothing.
    pub fn stack(&mut self) -> &mut Stack {
        &mut self.shard.stack
    }

    /// Run a stack operation that may send packets. They are queued until the next `flush` or `poll`. The next `poll` also returns the tasks that the operation makes ready.
    pub fn run<T>(&mut self, operation: impl FnOnce(&mut Stack, u64, &mut Sink<'_, '_>) -> T) -> T {
        self.shard.run(operation)
    }

    /// Send the packets that are queued, by notifying the device once for all of them. `poll` does this too, but only after it has received a batch.
    pub fn flush(&mut self) {
        self.shard.flush();
    }

    /// Receive a batch of packets, from the device and from other shards; run the stack's timers that are due; and send the packets that are queued.
    ///
    /// The tasks that can continue are added to `wakers`, and the output that TCP has finished with to `released`. Wake the one and drop the other once this has returned, because both run the program's own code, which may use this shard or make a task ready.
    ///
    /// `wait` is as for `network::poll`. The result is `Polled::Received` if there was anything to do, or if there is anything to wake or drop, so it is safe to park after `Polled::Prepared`.
    pub fn poll(
        &mut self,
        wakers: &mut Vec<Waker>,
        released: &mut Vec<Owner>,
        wait: Wait,
    ) -> Polled {
        let Self {
            shard,
            owners,
            forwards,
            counters,
            ..
        } = self;
        if wait == Wait::Finish {
            shard.finish_wait();
        }
        if shard.index == 0 {
            owners.reset_if_requested();
        }
        let inbox = &owners.inboxes[shard.index];
        // Nearly every poll finds no signal, and then writes nothing that other CPUs read.
        let signals = match inbox.signals.load(Ordering::Acquire) {
            0 => 0,
            _ => inbox.signals.swap(0, Ordering::AcqRel),
        };
        if signals & RESET != 0 && owners.exchange_queue_pair(shard) {
            counters.resets += 1;
        }
        #[cfg(feature = "ipv4")]
        if signals & LEASE_CHANGED != 0 {
            shard.stack.configure(super::lease().as_ref());
        }
        if signals & IPV6_CHANGED != 0 {
            shard.stack.configure_ipv6(super::ipv6());
        }
        let mut worked = signals != 0;
        // Looked at first, because taking from an empty queue costs a memory fence.
        if !inbox.packets.is_empty() {
            worked = true;
            shard.run(|stack, now, sink| {
                // One acknowledgment for each connection, as for a batch from the device.
                stack.defer_transmissions();
                for packet in inbox.packets.try_iter().take(BATCH) {
                    match packet {
                        Packet::Receive(frame, verified) => {
                            super::receive_into(stack, &frame, verified, now, sink, wakers);
                        }
                        Packet::Learn(frame) => stack.learn(&frame, now, sink),
                    }
                }
                stack.transmit_deferred(now, sink);
            });
        }
        // This also sends what is queued.
        worked |= shard.poll(wakers, forwards);
        for (steering, frame, verified) in forwards.drain(..) {
            match steering {
                Steering::Shard(owner) => {
                    counters.forwarded += 1;
                    if !owners.inboxes[owner].push(Packet::Receive(frame, verified)) {
                        counters.dropped += 1;
                    }
                }
                Steering::Everywhere => {
                    for (index, inbox) in owners.inboxes.iter().enumerate() {
                        if index != shard.index && !inbox.push(Packet::Learn(frame.clone())) {
                            counters.dropped += 1;
                        }
                    }
                }
                Steering::Here | Steering::Connection { .. } => {
                    unreachable!("a flow key names the owner of every connection")
                }
            }
        }
        if let Some(change) = shard.take_effects(wakers, released) {
            super::hand_on_changes(shard.index, *change);
        }
        if worked || !wakers.is_empty() || !released.is_empty() {
            return Polled::Received;
        }
        if wait != Wait::Prepare {
            return Polled::Nothing;
        }
        // The inbox is looked at once more after asking for interrupts. Anything later unparks the thread.
        if shard.prepare_wait() && inbox.signals.load(Ordering::Acquire) == 0 {
            return Polled::Prepared(shard.next_deadline());
        }
        shard.finish_wait();
        Polled::Received
    }
}
