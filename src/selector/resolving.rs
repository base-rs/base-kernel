// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! What the selector offers resolvers (`ResolverNetwork`): the kernel's clock and random numbers, the interface's configuration, and exchanges of datagrams with DNS servers, which wait on the selector's timers.
//!
//! The timers are the selector's own, since Native's belong to its executor: wakers to wake at deadlines, which each driver's turn fires when they are due, and parks no later than the earliest of. Under work stealing, the default, a timer earlier than every other wakes every driver, so that whichever is free fires it, rather than one that may be running a long task.
//!
//! Under Native's exclusive placement, a turn fires only its own worker's timers and those that threads other than workers registered, such as a root future's, since a task woken in another worker's turn would move to that worker for good; a held worker's timers wait for it. Each worker's earliest is kept apart, with that of the timers of threads other than workers, so that a worker's turn looks only at its own and those, without the lock: another worker's timer, overdue while that worker is held, costs it nothing. A worker's own timer wakes no driver, since its worker turns before parking again; one that a thread other than a worker registered wakes every driver if it is earlier than every other such timer, which every driver parks for, so that whichever is free fires it, whatever other workers' timers are overdue.

use super::Core;
use super::socket::io_error;
use crate::resolver::{Exchange, ResolverNetwork};
use base_kernel_net::{EPHEMERAL_PORTS, SocketId};
use base_kernel_system::{arch, network, time};
use base_scheduler::{Cancellation, OperationResult};
use base_scheduler_native::TaskPlacement;
use std::future::{Future, poll_fn};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Poll, Waker};
use std::time::Duration;

/// Wakers to wake at deadlines, in nanoseconds of the monotonic clock, each with the worker that registered it under exclusive placement, if a worker did; and the earliest of them, `u64::MAX` for none, kept as they change, under the lock, so that a turn with none due, as nearly every turn is, since only DNS's exchanges wait on them, looks without locking or allocating.
pub(super) struct Timers {
    waiting: Mutex<Vec<(u64, Option<usize>, Waker)>>,
    /// Under work stealing, the earliest of them all; under exclusive placement, the earliest that threads other than workers registered.
    earliest: AtomicU64,
    /// Under exclusive placement, each worker's own earliest, which its turns alone fire; empty under work stealing, where no timer records its worker, and every turn fires every timer.
    own: Box<[AtomicU64]>,
}

/// The earliest of `waiting`'s deadlines that `owner` registered, or `u64::MAX`.
fn earliest(waiting: &[(u64, Option<usize>, Waker)], owner: Option<usize>) -> u64 {
    waiting
        .iter()
        .filter(|&&(_, other, _)| other == owner)
        .map(|&(deadline, _, _)| deadline)
        .min()
        .unwrap_or(u64::MAX)
}

impl Timers {
    /// Timers for `workers` workers' drivers, under `placement`.
    pub(super) fn new(workers: usize, placement: TaskPlacement) -> Self {
        let own = match placement {
            TaskPlacement::Exclusive => (0..workers).map(|_| AtomicU64::new(u64::MAX)).collect(),
            _ => Box::default(),
        };
        Self {
            waiting: Mutex::new(Vec::new()),
            earliest: AtomicU64::new(u64::MAX),
            own,
        }
    }

    /// Whether a worker's turn fires only its own worker's timers and those of threads that are not workers, as Native's exclusive placement needs.
    fn exclusive(&self) -> bool {
        !self.own.is_empty()
    }

    /// Keep the earliest deadline that `owner` registered, as `waiting` now holds, where turns look for it: under work stealing, the earliest of all, whatever `owner` is.
    fn publish(&self, waiting: &[(u64, Option<usize>, Waker)], owner: Option<usize>) {
        match owner {
            Some(worker) if self.exclusive() => {
                self.own[worker].store(earliest(waiting, owner), Ordering::Release);
            }
            None if self.exclusive() => {
                self.earliest
                    .store(earliest(waiting, None), Ordering::Release);
            }
            _ => {
                let all = waiting.iter().map(|&(deadline, _, _)| deadline).min();
                self.earliest
                    .store(all.unwrap_or(u64::MAX), Ordering::Release);
            }
        }
    }

    /// Wake `waker` at `deadline`, in place of any earlier registration of the same task. Returns whether the drivers should park again for it, as `Core::wake_drivers` makes them: under work stealing, when it is earlier than every deadline before, the task's own included, so that registering the same deadline again wakes none, and whichever driver is free fires it. Under exclusive placement, a worker's own timer wakes none, since its worker turns, and parks for it, before it parks again; and one that a thread other than a worker registered wakes them when it is earlier than every other such timer, which every driver parks for, whatever other workers' timers are overdue while those workers are held.
    fn wake_at(&self, deadline: u64, waker: &Waker) -> bool {
        // Looked up only where it counts.
        let owner = if self.exclusive() {
            super::worker_of(self)
        } else {
            None
        };
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let first = owner.is_none()
            && waiting
                .iter()
                .filter(|&&(_, other, _)| !self.exclusive() || other.is_none())
                .all(|&(other, _, _)| deadline < other);
        let replaced = waiting
            .iter()
            .position(|(_, _, waiting)| waiting.will_wake(waker))
            .map(|index| waiting.swap_remove(index).1);
        waiting.push((deadline, owner, waker.clone()));
        if let Some(replaced) = replaced
            && replaced != owner
        {
            self.publish(&waiting, replaced);
        }
        self.publish(&waiting, owner);
        first
    }

    /// Forget `waker`'s registration, if it has one.
    fn forget(&self, waker: &Waker) {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(index) = waiting
            .iter()
            .position(|(_, _, waiting)| waiting.will_wake(waker))
        {
            let (_, owner, _) = waiting.swap_remove(index);
            self.publish(&waiting, owner);
        }
    }

    /// The earliest deadline that worker `worker`'s turn fires, as last published.
    fn first(&self, worker: usize) -> u64 {
        let first = self.earliest.load(Ordering::Acquire);
        match self.own.get(worker) {
            Some(own) => first.min(own.load(Ordering::Acquire)),
            None => first,
        }
    }

    /// Wake those due at `now` that worker `worker`'s turn fires, returning whether there were any, and the earliest deadline left that it would fire: at once, without the lock, if none is due. Under exclusive placement, that is its own worker's, and those of threads other than workers; another worker's timer, overdue while that worker is held, neither takes this one's lock nor keeps it from parking.
    pub(super) fn fire(&self, now: u64, worker: usize) -> (bool, Option<u64>) {
        let first = self.first(worker);
        if first > now {
            return (false, (first < u64::MAX).then_some(first));
        }
        let due: Vec<Waker> = {
            let mut waiting = self
                .waiting
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let exclusive = self.exclusive();
            let due = waiting
                .extract_if(.., |&mut (deadline, owner, _)| {
                    deadline <= now && (!exclusive || owner.is_none_or(|owner| owner == worker))
                })
                .map(|(_, _, waker)| waker)
                .collect();
            self.publish(&waiting, None);
            if exclusive {
                self.publish(&waiting, Some(worker));
            }
            due
        };
        let left = self.first(worker);
        let fired = !due.is_empty();
        due.into_iter().for_each(Waker::wake);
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
