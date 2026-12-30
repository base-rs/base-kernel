// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! What the selector offers resolvers (`ResolverNetwork`): the kernel's clock and random numbers, the interface's configuration, and exchanges of datagrams with DNS servers, which wait on the selector's timers.
//!
//! The timers are the selector's own, since Native's belong to its executor: wakers to wake at deadlines, which each driver's turn fires when they are due, and parks no later than the earliest of. A timer earlier than every other wakes every driver, so that whichever is free fires it, rather than one that may be running a long task.

use super::Core;
use super::socket::io_error;
use crate::resolver::{Exchange, ResolverNetwork};
use base_kernel_net::{EPHEMERAL_PORTS, SocketId};
use base_kernel_system::{arch, network, time};
use base_scheduler::{Cancellation, OperationResult};
use std::future::{Future, poll_fn};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Poll, Waker};
use std::time::Duration;

/// Wakers to wake at deadlines, in nanoseconds of the monotonic clock; and the earliest of them, `u64::MAX` for none, kept as they change, under the lock, so that a turn with none due, as nearly every turn is, since only DNS's exchanges wait on them, looks without locking or allocating.
pub(super) struct Timers {
    waiting: Mutex<Vec<(u64, Waker)>>,
    earliest: AtomicU64,
}

impl Default for Timers {
    fn default() -> Self {
        Self {
            waiting: Mutex::new(Vec::new()),
            earliest: AtomicU64::new(u64::MAX),
        }
    }
}

/// The earliest of `waiting`'s deadlines, or `u64::MAX`.
fn earliest(waiting: &[(u64, Waker)]) -> u64 {
    waiting
        .iter()
        .map(|&(deadline, _)| deadline)
        .min()
        .unwrap_or(u64::MAX)
}

impl Timers {
    /// Wake `waker` at `deadline`, in place of any earlier registration of the same task. Returns whether this is earlier than every deadline before, the task's own included, so that the drivers should park again for it: registering the same deadline again wakes none.
    fn wake_at(&self, deadline: u64, waker: &Waker) -> bool {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let first = waiting.iter().all(|&(other, _)| deadline < other);
        waiting.retain(|(_, waiting)| !waiting.will_wake(waker));
        waiting.push((deadline, waker.clone()));
        self.earliest.store(earliest(&waiting), Ordering::Release);
        first
    }

    /// Forget `waker`'s registration, if it has one.
    fn forget(&self, waker: &Waker) {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        waiting.retain(|(_, waiting)| !waiting.will_wake(waker));
        self.earliest.store(earliest(&waiting), Ordering::Release);
    }

    /// Wake those due at `now`, returning whether there were any, and the earliest deadline left: at once, without the lock, if none is due.
    pub(super) fn fire(&self, now: u64) -> (bool, Option<u64>) {
        let first = self.earliest.load(Ordering::Acquire);
        if first > now {
            return (false, (first < u64::MAX).then_some(first));
        }
        let (due, left) = {
            let mut waiting = self
                .waiting
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let (due, left): (Vec<_>, Vec<_>) = waiting
                .drain(..)
                .partition(|&(deadline, _)| deadline <= now);
            *waiting = left;
            let left = earliest(&waiting);
            self.earliest.store(left, Ordering::Release);
            (due, left)
        };
        let fired = !due.is_empty();
        due.into_iter().for_each(|(_, waker)| waker.wake());
        (fired, (left < u64::MAX).then_some(left))
    }
}

/// The kernel's network, as resolvers see it through `core`.
pub(super) struct KernelNetwork<'a> {
    pub(super) core: &'a Core,
}

/// An exchange's UDP socket, in shard `network::UDP`, and the timer it waits on: when dropped, as when a lookup is abandoned, the timer is forgotten and the socket closed, with its waiter.
struct Exchanging<'a> {
    socket: SocketId,
    timers: &'a Timers,
    waiting: Option<Waker>,
}

impl Drop for Exchanging<'_> {
    fn drop(&mut self) {
        if let Some(waker) = &self.waiting {
            self.timers.forget(waker);
        }
        let mut wakers = network::with(network::UDP, |shard| {
            shard.stack().close_udp(self.socket).unwrap_or_default()
        });
        network::wake(&mut wakers);
    }
}

/// How many random ports an exchange tries before taking the stack's choice.
const PORT_TRIES: usize = 8;

impl KernelNetwork<'_> {
    /// Send `query` from `socket` to `server`, waiting while the transmit queue is full.
    async fn send(&self, socket: SocketId, server: SocketAddr, query: &[u8]) -> io::Result<()> {
        let mut wakers = Vec::new();
        poll_fn(|context| {
            self.core.check_open()?;
            let mut shard = network::lock(network::UDP);
            match shard.send_udp(socket, Some(server), &[query], false, &mut wakers) {
                Err(base_kernel_net::Error::QueueFull) => {
                    if shard.wait_for_transmit(context.waker()) {
                        context.waker().wake_by_ref();
                    }
                    Poll::Pending
                }
                sent => {
                    drop(shard);
                    network::wake(&mut wakers);
                    Poll::Ready(sent.map(drop).map_err(io_error))
                }
            }
        })
        .await
    }

    /// Bind `socket` to IPv6's wildcard, which reaches servers of either family, on an ephemeral port chosen with the processor's random numbers (RFC 5452), rather than the stack's sequence, which other sockets' ports would reveal; or, if those are taken, the stack's choice.
    fn bind(&self, socket: SocketId) -> io::Result<()> {
        let bind = |port| {
            network::with(network::UDP, |shard| {
                shard
                    .stack()
                    .bind_udp(socket, SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), port))
            })
        };
        let count = u64::from(EPHEMERAL_PORTS.end() - EPHEMERAL_PORTS.start()) + 1;
        let random = (0..PORT_TRIES)
            .map(|_| EPHEMERAL_PORTS.start() + (ResolverNetwork::random(self) % count) as u16)
            .find_map(|port| bind(port).ok());
        match random {
            Some(_) => Ok(()),
            None => bind(0).map(drop).map_err(io_error),
        }
    }

    async fn exchange(
        &self,
        server: SocketAddr,
        queries: &[Vec<u8>],
        answered: &(dyn Fn(&[Vec<u8>]) -> usize + Sync),
        timeout: Duration,
        cancellation: &Cancellation,
    ) -> OperationResult<Vec<Vec<u8>>> {
        cancellation.check()?;
        self.core.check_open()?;
        let mut exchanging = Exchanging {
            socket: network::with(network::UDP, |shard| shard.stack().open_udp()),
            timers: &self.core.timers,
            waiting: None,
        };
        let socket = exchanging.socket;
        self.bind(socket)?;
        for query in queries {
            self.send(socket, server, query).await?;
        }
        let deadline = time::monotonic_nanoseconds()
            .saturating_add(u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX));
        let watched = !cancellation.is_never();
        let mut cancelled = pin!(cancellation.cancelled());
        // At most a datagram for each query: one is kept only if it answers a query that those before did not.
        let mut received = Vec::new();
        let mut count = 0;
        poll_fn(|context| {
            if let Err(error) = self.core.check_open() {
                return Poll::Ready(Err(error.into()));
            }
            // Take what has come; then, unless it answers every query, wait for the next datagram.
            let gathered = network::with(network::UDP, |shard| {
                let stack = shard.stack();
                loop {
                    match stack.take_received(socket) {
                        Ok(Some(datagram)) if datagram.source == server => {
                            received.push(datagram.payload);
                            let now = answered(&received);
                            if now > count {
                                count = now;
                            } else {
                                received.pop();
                            }
                        }
                        // From elsewhere: not an answer.
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(error) => return Err(io_error(error)),
                    }
                }
                if count >= queries.len() {
                    return Ok(true);
                }
                // A datagram that came since is taken by the next poll.
                if stack
                    .poll_receive(socket, context.waker())
                    .map_err(io_error)?
                    .is_some()
                {
                    context.waker().wake_by_ref();
                }
                Ok(false)
            });
            match gathered {
                Err(error) => return Poll::Ready(Err(error.into())),
                Ok(true) => return Poll::Ready(Ok(())),
                Ok(false) => {}
            }
            if time::monotonic_nanoseconds() >= deadline {
                return Poll::Ready(Ok(()));
            }
            if self.core.timers.wake_at(deadline, context.waker()) {
                self.core.wake_drivers();
            }
            exchanging.waiting = Some(context.waker().clone());
            if watched
                && cancelled.as_mut().poll(context).is_ready()
                && let Err(error) = cancellation.check()
            {
                return Poll::Ready(Err(error.into()));
            }
            Poll::Pending
        })
        .await
        .map(|()| received)
    }
}

impl ResolverNetwork for KernelNetwork<'_> {
    fn now(&self) -> u64 {
        time::monotonic_nanoseconds()
    }

    fn random(&self) -> u64 {
        arch::random().unwrap_or_else(|| time::monotonic_nanoseconds().rotate_left(29))
    }

    fn name_servers(&self) -> Vec<IpAddr> {
        network::name_servers()
    }

    fn configured(&self) -> (bool, bool) {
        let global_ipv6 = network::ipv6()
            .addresses
            .iter()
            .any(|assigned| !assigned.address.is_unicast_link_local());
        (network::has_ipv4_address(), global_ipv6)
    }

    fn exchange<'a>(
        &'a self,
        server: SocketAddr,
        queries: &'a [Vec<u8>],
        answered: &'a (dyn Fn(&[Vec<u8>]) -> usize + Sync),
        timeout: Duration,
        cancellation: &'a Cancellation,
    ) -> Exchange<'a> {
        Box::pin(self.exchange(server, queries, answered, timeout, cancellation))
    }
}
