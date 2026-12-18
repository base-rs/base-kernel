// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! What the selector offers resolvers (`ResolverNetwork`): the kernel's clock and random numbers, the interface's configuration, and exchanges of datagrams with DNS servers, which wait on the selector's timers.
//!
//! The timers are the selector's own, since Native's belong to its executor: wakers to wake at deadlines, which each driver's turn fires when they are due, and parks no later than the earliest of. A timer earlier than every other wakes a driver, so that it parks again for it.

use super::Core;
use super::socket::io_error;
use crate::resolver::{Exchange, ResolverNetwork};
use base_kernel_net::SocketId;
use base_kernel_system::{arch, network, time};
use base_scheduler::{Cancellation, OperationResult};
use std::future::{Future, poll_fn};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Poll, Waker};
use std::time::Duration;

/// Wakers to wake at deadlines, in nanoseconds of the monotonic clock.
#[derive(Default)]
pub(super) struct Timers {
    waiting: Mutex<Vec<(u64, Waker)>>,
}

impl Timers {
    /// Wake `waker` at `deadline`, in place of any earlier registration of the same task. Returns whether this is now the earliest deadline, so that a driver should park again for it.
    fn wake_at(&self, deadline: u64, waker: &Waker) -> bool {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        waiting.retain(|(_, waiting)| !waiting.will_wake(waker));
        let earliest = waiting.iter().all(|&(other, _)| deadline < other);
        waiting.push((deadline, waker.clone()));
        earliest
    }

    /// Forget `waker`'s registration, if it has one.
    fn forget(&self, waker: &Waker) {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        waiting.retain(|(_, waiting)| !waiting.will_wake(waker));
    }

    /// Wake those due at `now`, returning whether there were any, and the earliest deadline left.
    pub(super) fn fire(&self, now: u64) -> (bool, Option<u64>) {
        let due: Vec<Waker> = {
            let mut waiting = self
                .waiting
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let (due, left) = waiting
                .drain(..)
                .partition(|&(deadline, _)| deadline <= now);
            *waiting = left;
            due.into_iter().map(|(_, waker)| waker).collect()
        };
        let fired = !due.is_empty();
        due.into_iter().for_each(Waker::wake);
        let waiting = self
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        (fired, waiting.iter().map(|&(deadline, _)| deadline).min())
    }
}

/// The kernel's network, as resolvers see it through `core`.
pub(super) struct KernelNetwork<'a> {
    pub(super) core: &'a Core,
}

/// A UDP socket in shard `network::UDP`, closed when dropped.
struct Socket(SocketId);

impl Drop for Socket {
    fn drop(&mut self) {
        let mut wakers = network::with(network::UDP, |shard| {
            shard.stack().close_udp(self.0).unwrap_or_default()
        });
        network::wake(&mut wakers);
    }
}

impl KernelNetwork<'_> {
    /// Send `query` from `socket` to `server`, waiting while the transmit queue is full.
    async fn send(&self, socket: &Socket, server: SocketAddr, query: &[u8]) -> io::Result<()> {
        let mut wakers = Vec::new();
        poll_fn(|context| {
            self.core.check_open()?;
            let mut shard = network::lock(network::UDP);
            match shard.send_udp(socket.0, server, &[query], false, &mut wakers) {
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

    async fn exchange(
        &self,
        server: SocketAddr,
        queries: &[Vec<u8>],
        wanted: usize,
        timeout: Duration,
        cancellation: &Cancellation,
    ) -> OperationResult<Vec<Vec<u8>>> {
        self.core.check_open()?;
        let socket = Socket(network::with(network::UDP, |shard| {
            shard.stack().open_udp()
        }));
        // IPv6's wildcard, which reaches servers of either family, on a random ephemeral port (RFC 5452).
        network::with(network::UDP, |shard| {
            shard
                .stack()
                .bind_udp(socket.0, SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0))
        })
        .map_err(io_error)?;
        for query in queries {
            self.send(&socket, server, query).await?;
        }
        let deadline = time::monotonic_nanoseconds()
            .saturating_add(u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX));
        let watched = !cancellation.is_never();
        let mut cancelled = pin!(cancellation.cancelled());
        let mut received = Vec::new();
        let mut registered: Option<Waker> = None;
        let result = poll_fn(|context| {
            if let Err(error) = self.core.check_open() {
                return Poll::Ready(Err(error.into()));
            }
            // Take what has come; then, if more is wanted, wait for the next datagram.
            let gathered = network::with(network::UDP, |shard| {
                let stack = shard.stack();
                loop {
                    match stack.take_received(socket.0) {
                        Ok(Some(datagram)) if datagram.source == server => {
                            received.push(datagram.payload);
                        }
                        // From elsewhere: not an answer.
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(error) => return Err(io_error(error)),
                    }
                }
                if received.len() >= wanted {
                    return Ok(true);
                }
                // A datagram that came since is taken by the next poll.
                if stack
                    .poll_receive(socket.0, context.waker())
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
                self.core.wake_a_driver();
            }
            registered = Some(context.waker().clone());
            if watched
                && cancelled.as_mut().poll(context).is_ready()
                && let Err(error) = cancellation.check()
            {
                return Poll::Ready(Err(error.into()));
            }
            Poll::Pending
        })
        .await;
        if let Some(waker) = registered {
            self.core.timers.forget(&waker);
            network::with(network::UDP, |shard| {
                shard.stack().forget_waiter(socket.0, &waker)
            });
        }
        result.map(|()| received)
    }
}

impl ResolverNetwork for KernelNetwork<'_> {
    fn now(&self) -> u64 {
        time::monotonic_nanoseconds()
    }

    fn random(&self) -> u64 {
        arch::rdrand().unwrap_or_else(|| time::monotonic_nanoseconds().rotate_left(29))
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
        wanted: usize,
        timeout: Duration,
        cancellation: &'a Cancellation,
    ) -> Exchange<'a> {
        Box::pin(self.exchange(server, queries, wanted, timeout, cancellation))
    }
}
