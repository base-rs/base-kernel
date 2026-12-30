// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Sockets: opening, binding, listening, connecting, accepting, addresses, shutting down and closing, over the kernel's network shards.
//!
//! UDP sockets live in shard `network::UDP`. A TCP socket opens in the running CPU's shard, and moves, while unbound, to shard `p % n` when bound to port `p` of `n` shards, so that every binding of a port is in one shard; binding, listening or connecting settles it where it is. A listener listens in every shard, as the same address, since the device chooses which shard a connection's first segment reaches; `accept` takes from the running CPU's shard first. Handles look up where their socket is at each operation.

use super::{Core, KernelSelector, NameResolver};
use base_kernel_net::{SocketId, tcp};
use base_kernel_system::network;
use base_scheduler::{
    BufferPoolOptions, BufferPooling, Cancellation, HeapBufferPool, OperationResult, SocketAccept,
    SocketAddress, SocketBind, SocketClose, SocketConnect, SocketDomain, SocketGetOption,
    SocketKeepalive, SocketListen, SocketLocalAddress, SocketOpen, SocketOperation,
    SocketPeerAddress, SocketProtocol, SocketSetOption, SocketShutdown, SocketType, TcpNoDelay,
};
use std::future::poll_fn;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV6};
use std::ops::ControlFlow;
use std::pin::pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Poll, Waker};

/// A socket in the kernel's network, closed when dropped: closing a TCP connection lets it finish on its own.
pub struct KernelSocket {
    kind: Kind,
    /// Whether it was opened as an IPv6 socket, which also reaches IPv4 peers, by IPv4-mapped addresses (`::ffff:a.b.c.d`), as a dual-stack socket on Linux does.
    ipv6: bool,
}

enum Kind {
    Udp(SocketId),
    Tcp(Arc<Place>),
}

/// A TCP socket's shard and identity there.
pub(crate) type Located = (usize, tcp::SocketId);

/// Where a TCP socket is, shared with its handles.
pub(crate) struct Place {
    /// Where the socket is once bound, listening or connected, after which it never moves.
    settled: OnceLock<Located>,
    /// Where it is until then, and afterwards the same as `settled`. Binding takes this lock throughout, so that binds do not race; take it holding no shard's lock.
    unsettled: Mutex<Located>,
    /// A listener's copies in the other shards.
    replicas: Mutex<Vec<Located>>,
}

impl Place {
    fn new(located: Located) -> Self {
        Self {
            settled: OnceLock::new(),
            unsettled: Mutex::new(located),
            replicas: Mutex::new(Vec::new()),
        }
    }

    fn settled(located: Located) -> Self {
        let place = Self::new(located);
        let _ = place.settled.set(located);
        place
    }

    /// Where the socket is now.
    pub(crate) fn get(&self) -> Located {
        match self.settled.get() {
            Some(&located) => located,
            None => *self
                .unsettled
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        }
    }

    /// Run `operation`, which settles the socket where it is if it succeeds, after moving the socket to shard `shard` if it is unsettled elsewhere.
    fn settle<T>(
        &self,
        shard: Option<usize>,
        operation: impl FnOnce(Located) -> Result<T, base_kernel_net::Error>,
    ) -> Result<T, base_kernel_net::Error> {
        if let Some(&located) = self.settled.get() {
            return operation(located);
        }
        let mut unsettled = self
            .unsettled
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(&located) = self.settled.get() {
            drop(unsettled);
            return operation(located);
        }
        let (from, id) = *unsettled;
        if let Some(to) = shard
            && to != from
        {
            // Nothing waits on an unbound, unconnected socket, so it moves by being opened again there, with its options.
            let settings = network::with(from, |shard| shard.stack().tcp_settings(id))?;
            network::with(from, |shard| {
                shard.transmit(|stack, now, sink| stack.tcp_close(id, now, sink))
            })?;
            let moved = network::with(to, |shard| {
                shard.transmit(|stack, now, sink| {
                    let moved = stack.tcp_open();
                    stack
                        .tcp_set_settings(moved, settings, now, sink)
                        .map(|()| moved)
                })
            })?;
            *unsettled = (to, moved);
        }
        let result = operation(*unsettled);
        if result.is_ok() {
            let _ = self.settled.set(*unsettled);
        }
        result
    }

    /// The listener's copies, its own first.
    fn listeners(&self) -> Vec<Located> {
        let mut listeners = vec![self.get()];
        listeners.extend(
            self.replicas
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .iter(),
        );
        listeners
    }
}

impl KernelSocket {
    /// The socket's identity among shard `network::UDP`'s UDP sockets, if it is one.
    pub fn udp(&self) -> Option<SocketId> {
        match &self.kind {
            Kind::Udp(id) => Some(*id),
            Kind::Tcp(_) => None,
        }
    }

    /// The TCP socket's shard and identity there, if it is one.
    pub fn tcp(&self) -> Option<Located> {
        self.place().map(|place| place.get())
    }

    fn place(&self) -> Option<&Arc<Place>> {
        match &self.kind {
            Kind::Tcp(place) => Some(place),
            Kind::Udp(_) => None,
        }
    }

    pub(crate) fn require_udp(&self) -> io::Result<SocketId> {
        self.udp().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "a datagram socket is required")
        })
    }

    /// `address`, given for this socket, as the stack takes it (see `inward`).
    pub(crate) fn inward(&self, address: SocketAddress) -> io::Result<SocketAddr> {
        inward(self.ipv6, address)
    }

    /// `address`, from the stack, as this socket reports it (see `outward`).
    pub(crate) fn outward(&self, address: SocketAddr) -> SocketAddress {
        outward(self.ipv6, address)
    }

    /// Whether the socket was opened as an IPv6 socket.
    pub(crate) fn is_ipv6(&self) -> bool {
        self.ipv6
    }

    /// The wildcard address of the socket's family, at port zero.
    pub(crate) fn unspecified(&self) -> SocketAddr {
        unspecified(self.ipv6)
    }

    pub(crate) fn require_tcp(&self) -> io::Result<&Arc<Place>> {
        self.place().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "a stream socket is required")
        })
    }
}

/// Close TCP socket `id` in shard `shard`.
fn close_tcp((shard, id): Located) {
    network::with(shard, |network| {
        let _ = network.transmit(|stack, now, sink| stack.tcp_close(id, now, sink));
    });
}

impl Drop for KernelSocket {
    fn drop(&mut self) {
        match &self.kind {
            Kind::Udp(id) => {
                let mut wakers = network::with(network::UDP, |network| {
                    network.stack().close_udp(*id).unwrap_or_default()
                });
                network::wake(&mut wakers);
            }
            Kind::Tcp(place) => place.listeners().into_iter().for_each(close_tcp),
        }
    }
}

/// The I/O error for a network stack error.
pub(crate) fn io_error(error: base_kernel_net::Error) -> io::Error {
    use base_kernel_net::Error;
    let kind = match error {
        Error::AddressInUse | Error::PortsExhausted => io::ErrorKind::AddrInUse,
        Error::AddressNotAvailable => io::ErrorKind::AddrNotAvailable,
        Error::QueueFull | Error::WouldBlock => io::ErrorKind::WouldBlock,
        Error::Unreachable => io::ErrorKind::NetworkUnreachable,
        Error::MessageTooLong
        | Error::InvalidSocket
        | Error::InvalidDestination
        | Error::DestinationRequired
        | Error::AlreadyConnected => io::ErrorKind::InvalidInput,
        Error::ConnectionRefused => io::ErrorKind::ConnectionRefused,
        Error::ConnectionReset => io::ErrorKind::ConnectionReset,
        Error::TimedOut => io::ErrorKind::TimedOut,
        // A read shutdown, which receives report as `closed` rather than as an error.
        Error::NotConnected | Error::ReadShutDown => io::ErrorKind::NotConnected,
        Error::BrokenPipe => io::ErrorKind::BrokenPipe,
    };
    io::Error::new(kind, error)
}

/// The error for IPv4 in an image built without it.
fn left_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "IPv4 is left out of this image (the `ipv4` feature)",
    )
}

pub(crate) fn unsupported(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} is not supported by base-kernel yet"),
    )
}

/// `address`, given for a socket of IPv6 if `ipv6`, or else IPv4, as the stack takes it: of the socket's family, with an IPv4-mapped address given to an IPv6 socket as the IPv4 address it maps.
pub(crate) fn inward(ipv6: bool, address: SocketAddress) -> io::Result<SocketAddr> {
    match (address, ipv6) {
        (SocketAddress::V4(address), false) => Ok(address.into()),
        (SocketAddress::V6(address), true) => match address.ip().to_ipv4_mapped() {
            // IPv4's peers, which an image without IPv4 cannot reach.
            Some(_) if !base_kernel_net::IPV4 => Err(left_out()),
            Some(ip) => Ok(SocketAddr::new(ip.into(), address.port())),
            None => Ok(SocketAddr::new((*address.ip()).into(), address.port())),
        },
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the address is not of the socket's family",
        )),
    }
}

/// `address`, from the stack, as a socket of IPv6 if `ipv6`, or else IPv4, reports it: an IPv4 address to an IPv6 socket as IPv4-mapped.
pub(crate) fn outward(ipv6: bool, address: SocketAddr) -> SocketAddress {
    match (address, ipv6) {
        (SocketAddr::V4(address), true) => SocketAddress::V6(SocketAddrV6::new(
            address.ip().to_ipv6_mapped(),
            address.port(),
            0,
            0,
        )),
        // Only IPv6's wildcard binding could reach an IPv4 socket, which is bound to IPv4's before the stack would bind it so.
        (SocketAddr::V6(address), false) => SocketAddress::V4(std::net::SocketAddrV4::new(
            Ipv4Addr::UNSPECIFIED,
            address.port(),
        )),
        (address, _) => address,
    }
}

/// The wildcard address of IPv6 if `ipv6`, or else IPv4, at port zero.
pub(crate) fn unspecified(ipv6: bool) -> SocketAddr {
    let ip: IpAddr = if ipv6 {
        Ipv6Addr::UNSPECIFIED.into()
    } else {
        Ipv4Addr::UNSPECIFIED.into()
    };
    SocketAddr::new(ip, 0)
}

/// A pending TCP operation's wait on a socket, by its registration (`tcp::Registration`), which it keeps through polls, and forgets if the operation is dropped before it completes, so that abandoned and cancelled operations leave nothing behind: its own wait alone, neither its task's others nor, as a waker's address may be another's by then, any other task's.
///
/// A reader's, made by `keeping`, outlives its reads instead: a read that empties the socket registers for the next in the same hold of the stack (`Attempt::DoneKeeping`), and the reader forgets it when it is dropped, so that a read abandoned between leaves its registration to be woken once, harmlessly, or taken by the next.
pub(crate) struct Waiting {
    located: Located,
    registration: Option<tcp::Registration>,
    /// For a reader's: the socket's reader epoch, once read, and, while its registration is a reader's, the epoch as it was then and the waker it registered.
    keeping: Option<Keeping>,
}

/// What a reader's `Waiting` keeps beside its registration.
#[derive(Default)]
struct Keeping {
    /// The socket's reader epoch, fetched by the first registration as a reader there.
    epoch: Option<Arc<AtomicU32>>,
    /// While its registration is a reader's: the epoch as it registered, and its waker.
    registered: Option<Registered>,
}

/// A reader's registration as it was made: the socket's reader epoch then, and the identity of the waker it registered (`identity`).
struct Registered {
    epoch: u32,
    waker: (usize, usize),
}

/// What identifies a waker's task, as `Waker::will_wake` compares them, without cloning it. It is the polling waker's, which the socket cloned, or kept if it would wake the same task (`register`): so it identifies the task only while the clone the socket holds keeps the task alive, as Native's wakers do, every path that drops that clone advancing the epoch or forgetting the registration. An executor whose clones identify otherwise than the wakers they were cloned from only loses the shortcut, as a poll by another identity takes the stack.
fn identity(waker: &Waker) -> (usize, usize) {
    (
        waker.data() as usize,
        std::ptr::from_ref(waker.vtable()) as usize,
    )
}

impl Waiting {
    pub(crate) fn new(located: Located) -> Self {
        Self {
            located,
            registration: None,
            keeping: None,
        }
    }

    /// A reader's, which it keeps between its reads.
    pub(crate) fn keeping(located: Located) -> Self {
        Self {
            keeping: Some(Keeping::default()),
            ..Self::new(located)
        }
    }

    /// The registration the operation waits by on the socket at `located`, to wait by again, if it has one there.
    pub(crate) fn at(&self, located: Located) -> Option<tcp::Registration> {
        self.registration.filter(|_| self.located == located)
    }

    /// Whether the operation, polled by `waker`, may wait on without the stack: it is a reader's, registered as a reader on the socket at `located`, for the same task, and the socket's readers have not been taken since, to be woken or dropped, so that its registration is still there to wake it. If the epoch advances after it is read here, the registration's waker is being woken, and the operation is polled again.
    pub(crate) fn unchanged(&self, located: Located, waker: &Waker) -> bool {
        match &self.keeping {
            Some(Keeping {
                epoch: Some(epoch),
                registered: Some(registered),
            }) => {
                self.located == located
                    && registered.waker == identity(waker)
                    && epoch.load(Ordering::Acquire) == registered.epoch
            }
            _ => false,
        }
    }

    /// Record that the operation waits by `registration` on the socket at `located`, forgetting any wait elsewhere first, from before the socket moved.
    pub(crate) fn set(&mut self, located: Located, registration: tcp::Registration) {
        if self.located != located {
            self.forget();
            self.located = located;
            if let Some(keeping) = &mut self.keeping {
                *keeping = Keeping::default();
            }
        }
        self.registration = Some(registration);
    }

    pub(crate) fn clear(&mut self) {
        self.registration = None;
        if let Some(keeping) = &mut self.keeping {
            keeping.registered = None;
        }
    }

    fn forget(&mut self) {
        if let Some(keeping) = &mut self.keeping {
            keeping.registered = None;
        }
        if let Some(registration) = self.registration.take() {
            let (shard, id) = self.located;
            network::with(shard, |network| {
                network.stack().tcp_forget_waiter(id, registration);
            });
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.forget();
    }
}

/// What a TCP operation attempt found.
pub(crate) enum Attempt<T> {
    Done(OperationResult<T>),
    /// Done, and the socket is not readable: for a reader's `Waiting`, register for its next read now, in the same hold of the stack, rather than in another as that read begins.
    DoneKeeping(OperationResult<T>),
    /// Wait for the socket to become readable.
    Readable,
    /// Wait for it to become writable, flushed, or connected.
    Writable,
}

/// Run `attempt` on the socket's locked shard until it is done, registering with the socket and waiting whenever it is not, as long as the selector stays open and `cancellation` does not fire.
pub(crate) async fn wait_for<T>(
    selector: &Core,
    place: &Place,
    cancellation: &Cancellation,
    attempt: impl FnMut(&mut network::Shard, tcp::SocketId) -> Attempt<T>,
) -> OperationResult<T> {
    let mut waiting = Waiting::new(place.get());
    wait_with(selector, place, cancellation, &mut waiting, attempt).await
}

/// As `wait_for`, by `waiting`, which may be a reader's that it keeps between reads (`Waiting::keeping`): then, while its registration is unchanged, a poll waits on without taking the stack.
pub(crate) async fn wait_with<T>(
    selector: &Core,
    place: &Place,
    cancellation: &Cancellation,
    waiting: &mut Waiting,
    mut attempt: impl FnMut(&mut network::Shard, tcp::SocketId) -> Attempt<T>,
) -> OperationResult<T> {
    let watched = !cancellation.is_never();
    let mut cancelled = pin!(cancellation.cancelled());
    poll_fn(|context| {
        if let Err(error) = selector.check_open() {
            return Poll::Ready(Err(error.into()));
        }
        let located @ (shard, id) = place.get();
        if !waiting.unchanged(located, context.waker()) {
            let previous = waiting.at(located);
            let keeps = waiting.keeping.is_some();
            // Borrowed, not cloned, so that a poll costs no count of the epoch's references: the epoch of the socket where it is now, not of where it was before it moved.
            let epoch = waiting
                .keeping
                .as_ref()
                .filter(|_| waiting.located == located)
                .and_then(|keeping| keeping.epoch.as_ref());
            let outcome = network::with(shard, |network| {
                let outcome = attempt(network, id);
                let stack = network.stack();
                let (registered, reading, done) = match outcome {
                    Attempt::DoneKeeping(result) if keeps => (
                        stack.tcp_wait_readable(id, context.waker(), previous),
                        true,
                        Some(result),
                    ),
                    Attempt::Done(result) | Attempt::DoneKeeping(result) => {
                        // Its wait, if not yet woken, goes with it, so that the socket keeps no waker for it.
                        if let Some(registration) = previous {
                            stack.tcp_forget_waiter(id, registration);
                        }
                        return Err(result);
                    }
                    Attempt::Readable => (
                        stack.tcp_wait_readable(id, context.waker(), previous),
                        true,
                        None,
                    ),
                    Attempt::Writable => (
                        stack.tcp_wait_writable(id, context.waker(), previous),
                        false,
                        None,
                    ),
                };
                let registration = match registered {
                    Ok(registration) => registration,
                    // A read that is done stands, whether or not the next could register.
                    Err(error) => return Err(done.unwrap_or_else(|| Err(io_error(error).into()))),
                };
                // `close` marks the selector closed before waking waiters under the lock: look again while holding it, so that a close since the check above is not missed.
                if let Err(error) = selector.check_open() {
                    stack.tcp_forget_waiter(id, registration);
                    return Err(done.unwrap_or_else(|| Err(error.into())));
                }
                // A reader's: the epoch, as its registration leaves it, read while holding the stack, which alone advances it; the epoch itself fetched only the first time.
                let seen = match (keeps && reading, epoch) {
                    (false, _) => None,
                    (true, Some(epoch)) => Some((None, epoch.load(Ordering::Relaxed))),
                    (true, None) => stack.tcp_reader_epoch(id).ok().map(|epoch| {
                        let seen = epoch.load(Ordering::Relaxed);
                        (Some(epoch), seen)
                    }),
                };
                Ok((registration, seen, done))
            });
            match outcome {
                Ok((registration, seen, done)) => {
                    waiting.set(located, registration);
                    if let Some(keeping) = &mut waiting.keeping {
                        keeping.registered = None;
                        if let Some((fetched, seen)) = seen {
                            if fetched.is_some() {
                                keeping.epoch = fetched;
                            }
                            keeping.registered = Some(Registered {
                                epoch: seen,
                                waker: identity(context.waker()),
                            });
                        }
                    }
                    if let Some(result) = done {
                        return Poll::Ready(result);
                    }
                }
                Err(result) => {
                    waiting.clear();
                    return Poll::Ready(result);
                }
            }
        }
        if watched
            && cancelled.as_mut().poll(context).is_ready()
            && let Err(error) = cancellation.check()
        {
            return Poll::Ready(Err(error.into()));
        }
        Poll::Pending
    })
    .await
}

impl<R: NameResolver> SocketOperation for KernelSelector<R> {
    type Socket = KernelSocket;
}

impl<R: NameResolver> BufferPooling for KernelSelector<R> {
    type Pool = HeapBufferPool;

    fn buffer_pool(&self, options: BufferPoolOptions) -> io::Result<HeapBufferPool> {
        HeapBufferPool::with_options(options)
    }
}

impl<R: NameResolver> SocketOpen for KernelSelector<R> {
    async fn socket_open(
        &self,
        domain: SocketDomain,
        kind: SocketType,
        protocol: Option<SocketProtocol>,
        cancellation: &Cancellation,
    ) -> OperationResult<KernelSocket> {
        cancellation.check()?;
        self.core.check_open()?;
        let ipv6 = match domain {
            SocketDomain::Ipv4 if !base_kernel_net::IPV4 => {
                return Err(left_out().into());
            }
            SocketDomain::Ipv4 => false,
            SocketDomain::Ipv6 => true,
        };
        let kind = match (kind, protocol) {
            (SocketType::Datagram, None | Some(SocketProtocol::Udp)) => {
                Kind::Udp(network::with(network::UDP, |network| {
                    network.stack().open_udp()
                }))
            }
            (SocketType::Stream, None | Some(SocketProtocol::Tcp)) => {
                let shard = network::home();
                let id = network::with(shard, |network| network.stack().tcp_open());
                Kind::Tcp(Arc::new(Place::new((shard, id))))
            }
            _ => return Err(unsupported("this kind of socket").into()),
        };
        Ok(KernelSocket { kind, ipv6 })
    }
}

impl<R: NameResolver> SocketBind for KernelSelector<R> {
    async fn socket_bind(
        &self,
        socket: &KernelSocket,
        address: SocketAddress,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.core.check_open()?;
        let address = socket.inward(address)?;
        match &socket.kind {
            Kind::Udp(id) => network::with(network::UDP, |network| {
                network.stack().bind_udp(*id, address)
            })
            .map(drop),
            Kind::Tcp(place) => {
                // Every binding of a port is in one shard; an ephemeral port is chosen from those of the socket's shard.
                let shard = match address.port() {
                    0 => None,
                    port => Some(usize::from(port) % network::count()),
                };
                place.settle(shard, |(shard, id)| {
                    network::with(shard, |network| network.stack().tcp_bind(id, address)).map(drop)
                })
            }
        }
        .map_err(io_error)?;
        Ok(())
    }
}

impl<R: NameResolver> SocketLocalAddress for KernelSelector<R> {
    /// The bound address, or the unspecified address and port zero for an unbound socket, as POSIX reports; for a connected datagram socket bound to a wildcard, the source address taken at connect, as Linux reports (`Stack::connect_udp`).
    fn socket_local_address(&self, socket: &KernelSocket) -> io::Result<SocketAddress> {
        let local = match &socket.kind {
            Kind::Udp(id) => {
                network::with(network::UDP, |network| network.stack().local_address(*id))
            }
            Kind::Tcp(place) => {
                let (shard, id) = place.get();
                network::with(shard, |network| network.stack().tcp_local_address(id))
            }
        }
        .map_err(io_error)?;
        Ok(socket.outward(local.unwrap_or(socket.unspecified())))
    }
}

impl<R: NameResolver> SocketPeerAddress for KernelSelector<R> {
    fn socket_peer_address(&self, socket: &KernelSocket) -> io::Result<SocketAddress> {
        let peer = match &socket.kind {
            Kind::Udp(id) => network::with(network::UDP, |network| {
                network.stack().udp_peer_address(*id)
            })
            .and_then(|peer| peer.ok_or(base_kernel_net::Error::NotConnected)),
            Kind::Tcp(place) => {
                let (shard, id) = place.get();
                network::with(shard, |network| network.stack().tcp_peer_address(id))
            }
        }
        .map_err(io_error)?;
        Ok(socket.outward(peer))
    }
}

impl<R: NameResolver> SocketListen for KernelSelector<R> {
    /// Listen in the socket's shard, and as the same address in every other, where connections may arrive too. The socket is bound first if it is not, as listening would, and its copies are bound before any copy listens, so that a failure leaves none listening.
    async fn socket_listen(
        &self,
        socket: &KernelSocket,
        backlog: i32,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.core.check_open()?;
        let place = socket.require_tcp()?;
        let backlog = usize::try_from(backlog).unwrap_or(0);
        let (home, id, local, settings) = place
            .settle(None, |(shard, id)| {
                network::with(shard, |network| {
                    let stack = network.stack();
                    let local = match stack.tcp_local_address(id)? {
                        Some(local) => local,
                        None => stack.tcp_bind(id, socket.unspecified())?,
                    };
                    Ok((shard, id, local, stack.tcp_settings(id)?))
                })
            })
            .map_err(io_error)?;
        let mut replicas = place
            .replicas
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let fresh = replicas.is_empty();
        if fresh {
            for shard in (0..network::count()).filter(|&shard| shard != home) {
                let replica = network::with(shard, |network| {
                    network.transmit(|stack, now, sink| {
                        let replica = stack.tcp_open();
                        let bound = stack
                            .tcp_set_settings(replica, settings, now, sink)
                            .and_then(|()| stack.tcp_bind(replica, local));
                        match bound {
                            Ok(_) => Ok(replica),
                            Err(error) => {
                                let _ = stack.tcp_close(replica, now, sink);
                                Err(error)
                            }
                        }
                    })
                });
                match replica {
                    Ok(replica) => replicas.push((shard, replica)),
                    // Every binding of a port is in one shard, so other shards have the address free; but should one not, no copy listens.
                    Err(error) => {
                        replicas.drain(..).for_each(close_tcp);
                        return Err(io_error(error).into());
                    }
                }
            }
        }
        let listened = core::iter::once((home, id))
            .chain(replicas.iter().copied())
            .try_for_each(|(shard, id)| {
                network::with(shard, |network| network.stack().tcp_listen(id, backlog))
            });
        if let Err(error) = listened {
            // Only a socket that cannot listen, such as a connected one, fails, and before any copy listens.
            if fresh {
                replicas.drain(..).for_each(close_tcp);
            }
            return Err(io_error(error).into());
        }
        Ok(())
    }
}

impl<R: NameResolver> SocketAccept for KernelSelector<R> {
    /// Take a connection from the listener's copy in the running CPU's shard, or else from any other, waiting on all of them for one.
    async fn socket_accept(
        &self,
        socket: &KernelSocket,
        cancellation: &Cancellation,
    ) -> OperationResult<(KernelSocket, SocketAddress)> {
        cancellation.check()?;
        self.core.check_open()?;
        let place = socket.require_tcp()?;
        let mut listeners = place.listeners();
        let home = network::home();
        if let Some(first) = listeners.iter().position(|&(shard, _)| shard == home) {
            listeners.rotate_left(first);
        }
        let watched = !cancellation.is_never();
        let mut cancelled = pin!(cancellation.cancelled());
        let mut waiting: Vec<Waiting> = listeners.iter().copied().map(Waiting::new).collect();
        poll_fn(|context| {
            if let Err(error) = self.core.check_open() {
                return Poll::Ready(Err(error.into()));
            }
            for (&(shard, id), waiting) in listeners.iter().zip(&mut waiting) {
                let previous = waiting.at((shard, id));
                let accepted = network::with(shard, |network| {
                    let stack = network.stack();
                    match stack.tcp_accept(id) {
                        Err(base_kernel_net::Error::WouldBlock) => {}
                        accepted => {
                            // Its wait, if not yet woken, goes with it, under the lock already held.
                            if let Some(registration) = previous {
                                stack.tcp_forget_waiter(id, registration);
                            }
                            return ControlFlow::Break(accepted);
                        }
                    }
                    match stack.tcp_wait_readable(id, context.waker(), previous) {
                        Ok(registration) => ControlFlow::Continue(registration),
                        Err(error) => ControlFlow::Break(Err(error)),
                    }
                });
                match accepted {
                    ControlFlow::Break(Ok((accepted, peer))) => {
                        waiting.clear();
                        return Poll::Ready(Ok((
                            KernelSocket {
                                kind: Kind::Tcp(Arc::new(Place::settled((shard, accepted)))),
                                ipv6: socket.ipv6,
                            },
                            socket.outward(peer),
                        )));
                    }
                    ControlFlow::Break(Err(error)) => {
                        return Poll::Ready(Err(io_error(error).into()));
                    }
                    ControlFlow::Continue(registration) => waiting.set((shard, id), registration),
                }
            }
            // `close` marks the selector closed before waking waiters: look again now that every copy holds the waker, so that a close since the check above is not missed.
            if let Err(error) = self.core.check_open() {
                return Poll::Ready(Err(error.into()));
            }
            if watched
                && cancelled.as_mut().poll(context).is_ready()
                && let Err(error) = cancellation.check()
            {
                return Poll::Ready(Err(error.into()));
            }
            Poll::Pending
        })
        .await
    }
}

impl<R: NameResolver> SocketConnect for KernelSelector<R> {
    /// For TCP, start the handshake, then wait for it to finish. A connect abandoned or cancelled after it started is not undone: the connection goes on being made.
    ///
    /// For UDP, set the socket's peer at once (`Stack::connect_udp`), binding an unbound socket to its family's wildcard first: it then receives only the peer's datagrams, writes without a destination go there, and it may be shut down. A socket bound to a wildcard takes the address it sends to the peer from as its local address, as on Linux. It may connect again, to another peer, but not disconnect: the API has no `AF_UNSPEC` to connect to.
    async fn socket_connect(
        &self,
        socket: &KernelSocket,
        address: SocketAddress,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.core.check_open()?;
        let address = socket.inward(address)?;
        let place = match &socket.kind {
            Kind::Udp(id) => {
                return Ok(network::with(network::UDP, |network| {
                    let stack = network.stack();
                    if stack.local_address(*id)?.is_none() {
                        stack.bind_udp(*id, socket.unspecified())?;
                    }
                    stack.connect_udp(*id, address)
                })
                .map_err(io_error)?);
            }
            Kind::Tcp(place) => place,
        };
        place
            .settle(None, |(shard, id)| {
                network::with(shard, |network| {
                    network.transmit(|stack, now, sink| stack.tcp_connect(id, address, now, sink))
                })
            })
            .map_err(io_error)?;
        wait_for(&self.core, place, cancellation, |network, id| match network
            .stack()
            .tcp_connected(id)
        {
            Ok(true) => Attempt::Done(Ok(())),
            Ok(false) => Attempt::Writable,
            Err(error) => Attempt::Done(Err(io_error(error).into())),
        })
        .await
    }
}

/// The stack's shutdown for the standard library's.
fn direction(how: Shutdown) -> tcp::Shutdown {
    match how {
        Shutdown::Read => tcp::Shutdown::Read,
        Shutdown::Write => tcp::Shutdown::Write,
        Shutdown::Both => tcp::Shutdown::Both,
    }
}

impl<R: NameResolver> SocketShutdown for KernelSelector<R> {
    /// Shut down a TCP socket after the owned output already handed over, waiting for it to be copied for sending.
    ///
    /// Shut down a connected UDP socket at once: after a read shutdown, a read that finds nothing queued completes closed, as do reads then waiting, and datagrams arriving afterwards, and refusals, are dropped; after a write shutdown, writes fail with `BrokenPipe` (see `base_kernel_net`'s UDP sockets). An unconnected one fails with `NotConnected`, as on Linux, though Linux shuts it down too.
    async fn socket_shutdown(&self, socket: &KernelSocket, how: Shutdown) -> io::Result<()> {
        self.core.check_open()?;
        let how = direction(how);
        let place = match &socket.kind {
            Kind::Udp(id) => {
                let mut wakers = network::with(network::UDP, |network| {
                    network.stack().shutdown_udp(*id, how)
                })
                .map_err(io_error)?;
                network::wake(&mut wakers);
                return Ok(());
            }
            Kind::Tcp(place) => place,
        };
        let result = wait_for(
            &self.core,
            place,
            &Cancellation::never(),
            |network, id| match network
                .transmit(|stack, now, sink| stack.tcp_shutdown(id, how, now, sink))
            {
                Err(base_kernel_net::Error::WouldBlock) => Attempt::Writable,
                result => Attempt::Done(result.map_err(|error| io_error(error).into())),
            },
        )
        .await;
        result.map_err(io::Error::from)
    }

    async fn socket_shutdown_submit(&self, socket: &KernelSocket, how: Shutdown) -> io::Result<()> {
        self.socket_shutdown(socket, how).await
    }
}

impl<R: NameResolver> KernelSelector<R> {
    /// Change a TCP socket's options, and those of a listener's copies, whose connections take them.
    fn configure(
        &self,
        socket: &KernelSocket,
        cancellation: &Cancellation,
        change: impl Fn(&mut tcp::Settings),
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.core.check_open()?;
        let place = socket.require_tcp()?;
        for (shard, id) in place.listeners() {
            network::with(shard, |network| {
                network.transmit(|stack, now, sink| {
                    let mut settings = stack.tcp_settings(id)?;
                    change(&mut settings);
                    stack.tcp_set_settings(id, settings, now, sink)
                })
            })
            .map_err(io_error)?;
        }
        Ok(())
    }

    /// A TCP socket's options.
    fn settings(
        &self,
        socket: &KernelSocket,
        cancellation: &Cancellation,
    ) -> OperationResult<tcp::Settings> {
        cancellation.check()?;
        self.core.check_open()?;
        let (shard, id) = socket.require_tcp()?.get();
        Ok(network::with(shard, |network| network.stack().tcp_settings(id)).map_err(io_error)?)
    }
}

impl<R: NameResolver> SocketSetOption<TcpNoDelay> for KernelSelector<R> {
    async fn socket_set_option(
        &self,
        socket: &KernelSocket,
        _: TcpNoDelay,
        value: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        self.configure(socket, cancellation, |settings| settings.nodelay = value)
    }
}

impl<R: NameResolver> SocketGetOption<TcpNoDelay> for KernelSelector<R> {
    async fn socket_get_option(
        &self,
        socket: &KernelSocket,
        _: TcpNoDelay,
        cancellation: &Cancellation,
    ) -> OperationResult<bool> {
        Ok(self.settings(socket, cancellation)?.nodelay)
    }
}

impl<R: NameResolver> SocketSetOption<SocketKeepalive> for KernelSelector<R> {
    /// Keep-alive with Linux's default timing: probes after two hours idle, every 75 seconds, nine before giving up (`base_kernel_net::tcp::connection::KEEPALIVE_TIME` and the others).
    async fn socket_set_option(
        &self,
        socket: &KernelSocket,
        _: SocketKeepalive,
        value: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        self.configure(socket, cancellation, |settings| settings.keepalive = value)
    }
}

impl<R: NameResolver> SocketGetOption<SocketKeepalive> for KernelSelector<R> {
    async fn socket_get_option(
        &self,
        socket: &KernelSocket,
        _: SocketKeepalive,
        cancellation: &Cancellation,
    ) -> OperationResult<bool> {
        Ok(self.settings(socket, cancellation)?.keepalive)
    }
}

impl<R: NameResolver> SocketClose for KernelSelector<R> {
    async fn socket_close(&self, socket: KernelSocket) -> io::Result<()> {
        drop(socket);
        Ok(())
    }

    async fn socket_close_submit(&self, socket: KernelSocket) -> io::Result<()> {
        drop(socket);
        Ok(())
    }
}
