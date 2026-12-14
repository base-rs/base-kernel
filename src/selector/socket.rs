// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Sockets: opening, binding, listening, connecting, accepting, addresses, shutting down and closing, over the kernel's network stack.

use super::KernelSelector;
use base_kernel_net::{SocketId, tcp};
use base_kernel_system::network;
use base_scheduler::{
    BufferPoolOptions, BufferPooling, Cancellation, HeapBufferPool, OperationResult, SocketAccept,
    SocketAddress, SocketBind, SocketClose, SocketConnect, SocketDomain, SocketGetOption,
    SocketListen, SocketLocalAddress, SocketOpen, SocketOperation, SocketPeerAddress,
    SocketProtocol, SocketSetOption, SocketShutdown, SocketType, TcpNoDelay,
};
use std::future::poll_fn;
use std::io;
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4};
use std::pin::pin;
use std::task::{Poll, Waker};

/// A socket in the kernel's stack, closed when dropped: closing a TCP connection lets it finish on its own.
pub struct KernelSocket {
    kind: Kind,
}

#[derive(Clone, Copy)]
enum Kind {
    Udp(SocketId),
    Tcp(tcp::SocketId),
}

impl KernelSocket {
    /// The socket's identity among the stack's UDP sockets, if it is one.
    pub fn udp(&self) -> Option<SocketId> {
        match self.kind {
            Kind::Udp(id) => Some(id),
            Kind::Tcp(_) => None,
        }
    }

    /// The socket's identity among the stack's TCP sockets, if it is one.
    pub fn tcp(&self) -> Option<tcp::SocketId> {
        match self.kind {
            Kind::Tcp(id) => Some(id),
            Kind::Udp(_) => None,
        }
    }

    pub(crate) fn require_udp(&self) -> io::Result<SocketId> {
        self.udp().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "a datagram socket is required")
        })
    }

    pub(crate) fn require_tcp(&self) -> io::Result<tcp::SocketId> {
        self.tcp().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "a stream socket is required")
        })
    }
}

impl Drop for KernelSocket {
    fn drop(&mut self) {
        match self.kind {
            Kind::Udp(id) => {
                let mut wakers =
                    network::with(|network| network.stack().close_udp(id).unwrap_or_default());
                network::wake(&mut wakers);
            }
            Kind::Tcp(id) => network::with(|network| {
                let _ = network.transmit(|stack, now, sink| stack.tcp_close(id, now, sink));
            }),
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
        | Error::AlreadyConnected => io::ErrorKind::InvalidInput,
        Error::ConnectionRefused => io::ErrorKind::ConnectionRefused,
        Error::ConnectionReset => io::ErrorKind::ConnectionReset,
        Error::TimedOut => io::ErrorKind::TimedOut,
        Error::NotConnected => io::ErrorKind::NotConnected,
        Error::BrokenPipe => io::ErrorKind::BrokenPipe,
    };
    io::Error::new(kind, error)
}

pub(crate) fn unsupported(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{what} is not supported by base-kernel yet"),
    )
}

/// An IPv4 socket address; the stack has no IPv6 yet.
pub(crate) fn ipv4(address: SocketAddress) -> io::Result<SocketAddrV4> {
    match address {
        SocketAddress::V4(address) => Ok(address),
        SocketAddress::V6(_) => Err(unsupported("IPv6")),
    }
}

/// The waker a pending TCP operation registered with its socket, forgotten if the operation is dropped before it completes, so that abandoned and cancelled operations leave nothing behind.
pub(crate) struct Waiting {
    id: tcp::SocketId,
    waker: Option<Waker>,
}

impl Waiting {
    pub(crate) fn new(id: tcp::SocketId) -> Self {
        Self { id, waker: None }
    }

    pub(crate) fn set(&mut self, waker: &Waker) {
        self.waker = Some(waker.clone());
    }

    pub(crate) fn clear(&mut self) {
        self.waker = None;
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(waker) = self.waker.take() {
            network::with(|network| network.stack().tcp_forget_waiter(self.id, &waker));
        }
    }
}

/// What a TCP operation attempt found.
pub(crate) enum Attempt<T> {
    Done(OperationResult<T>),
    /// Wait for the socket to become readable.
    Readable,
    /// Wait for it to become writable, flushed, or connected.
    Writable,
}

/// Run `attempt` on the locked network until it is done, registering with the socket and waiting whenever it is not, as long as the selector stays open and `cancellation` does not fire.
pub(crate) async fn wait_for<T>(
    selector: &KernelSelector,
    id: tcp::SocketId,
    cancellation: &Cancellation,
    mut attempt: impl FnMut(&mut network::Network) -> Attempt<T>,
) -> OperationResult<T> {
    let watched = !cancellation.is_never();
    let mut cancelled = pin!(cancellation.cancelled());
    let mut waiting = Waiting::new(id);
    poll_fn(|context| {
        if let Err(error) = selector.check_open() {
            return Poll::Ready(Err(error.into()));
        }
        let outcome = network::with(|network| {
            let outcome = attempt(network);
            let registered = match outcome {
                Attempt::Done(_) => return Some(outcome),
                Attempt::Readable => network.stack().tcp_wait_readable(id, context.waker()),
                Attempt::Writable => network.stack().tcp_wait_writable(id, context.waker()),
            };
            if let Err(error) = registered {
                return Some(Attempt::Done(Err(io_error(error).into())));
            }
            // `close` marks the selector closed before waking waiters under the lock: look again while holding it, so that a close since the check above is not missed.
            if let Err(error) = selector.check_open() {
                network.stack().tcp_forget_waiter(id, context.waker());
                return Some(Attempt::Done(Err(error.into())));
            }
            waiting.set(context.waker());
            None
        });
        if let Some(Attempt::Done(result)) = outcome {
            waiting.clear();
            return Poll::Ready(result);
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

impl SocketOperation for KernelSelector {
    type Socket = KernelSocket;
}

impl BufferPooling for KernelSelector {
    type Pool = HeapBufferPool;

    fn buffer_pool(&self, options: BufferPoolOptions) -> io::Result<HeapBufferPool> {
        HeapBufferPool::with_options(options)
    }
}

impl SocketOpen for KernelSelector {
    async fn socket_open(
        &self,
        domain: SocketDomain,
        kind: SocketType,
        protocol: Option<SocketProtocol>,
        cancellation: &Cancellation,
    ) -> OperationResult<KernelSocket> {
        cancellation.check()?;
        self.check_open()?;
        let kind = match (domain, kind, protocol) {
            (SocketDomain::Ipv4, SocketType::Datagram, None | Some(SocketProtocol::Udp)) => {
                Kind::Udp(network::with(|network| network.stack().open_udp()))
            }
            (SocketDomain::Ipv4, SocketType::Stream, None | Some(SocketProtocol::Tcp)) => {
                Kind::Tcp(network::with(|network| network.stack().tcp_open()))
            }
            (SocketDomain::Ipv6, _, _) => return Err(unsupported("IPv6").into()),
            _ => return Err(unsupported("this kind of socket").into()),
        };
        Ok(KernelSocket { kind })
    }
}

impl SocketBind for KernelSelector {
    async fn socket_bind(
        &self,
        socket: &KernelSocket,
        address: SocketAddress,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        let address = ipv4(address)?;
        network::with(|network| match socket.kind {
            Kind::Udp(id) => network.stack().bind_udp(id, address),
            Kind::Tcp(id) => network.stack().tcp_bind(id, address),
        })
        .map_err(io_error)?;
        Ok(())
    }
}

impl SocketLocalAddress for KernelSelector {
    /// The bound address, or the unspecified address and port zero for an unbound socket, as POSIX reports.
    fn socket_local_address(&self, socket: &KernelSocket) -> io::Result<SocketAddress> {
        let local = network::with(|network| match socket.kind {
            Kind::Udp(id) => network.stack().local_address(id),
            Kind::Tcp(id) => network.stack().tcp_local_address(id),
        })
        .map_err(io_error)?;
        Ok(SocketAddress::V4(
            local.unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        ))
    }
}

impl SocketPeerAddress for KernelSelector {
    fn socket_peer_address(&self, socket: &KernelSocket) -> io::Result<SocketAddress> {
        let id = socket
            .tcp()
            .ok_or_else(|| io_error(base_kernel_net::Error::NotConnected))?;
        let peer =
            network::with(|network| network.stack().tcp_peer_address(id)).map_err(io_error)?;
        Ok(SocketAddress::V4(peer))
    }
}

impl SocketListen for KernelSelector {
    async fn socket_listen(
        &self,
        socket: &KernelSocket,
        backlog: i32,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        let id = socket.require_tcp()?;
        let backlog = usize::try_from(backlog).unwrap_or(0);
        network::with(|network| network.stack().tcp_listen(id, backlog)).map_err(io_error)?;
        Ok(())
    }
}

impl SocketAccept for KernelSelector {
    async fn socket_accept(
        &self,
        socket: &KernelSocket,
        cancellation: &Cancellation,
    ) -> OperationResult<(KernelSocket, SocketAddress)> {
        cancellation.check()?;
        self.check_open()?;
        let id = socket.require_tcp()?;
        wait_for(self, id, cancellation, |network| {
            match network.stack().tcp_accept(id) {
                Ok((accepted, peer)) => Attempt::Done(Ok((
                    KernelSocket {
                        kind: Kind::Tcp(accepted),
                    },
                    SocketAddress::V4(peer),
                ))),
                Err(base_kernel_net::Error::WouldBlock) => Attempt::Readable,
                Err(error) => Attempt::Done(Err(io_error(error).into())),
            }
        })
        .await
    }
}

impl SocketConnect for KernelSelector {
    /// Start the handshake, then wait for it to finish. A connect abandoned or cancelled after it started is not undone: the connection goes on being made.
    async fn socket_connect(
        &self,
        socket: &KernelSocket,
        address: SocketAddress,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        let id = socket.require_tcp()?;
        let address = ipv4(address)?;
        network::with(|network| {
            network.transmit(|stack, now, sink| stack.tcp_connect(id, address, now, sink))
        })
        .map_err(io_error)?;
        wait_for(self, id, cancellation, |network| {
            match network.stack().tcp_connected(id) {
                Ok(true) => Attempt::Done(Ok(())),
                Ok(false) => Attempt::Writable,
                Err(error) => Attempt::Done(Err(io_error(error).into())),
            }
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

impl SocketShutdown for KernelSelector {
    /// Shut down after the owned output already handed over, waiting for it to be copied for sending.
    async fn socket_shutdown(&self, socket: &KernelSocket, how: Shutdown) -> io::Result<()> {
        self.check_open()?;
        let id = socket
            .tcp()
            .ok_or_else(|| io_error(base_kernel_net::Error::NotConnected))?;
        let how = direction(how);
        let result = wait_for(self, id, &Cancellation::never(), |network| {
            match network.transmit(|stack, now, sink| stack.tcp_shutdown(id, how, now, sink)) {
                Err(base_kernel_net::Error::WouldBlock) => Attempt::Writable,
                result => Attempt::Done(result.map_err(|error| io_error(error).into())),
            }
        })
        .await;
        result.map_err(io::Error::from)
    }

    async fn socket_shutdown_submit(&self, socket: &KernelSocket, how: Shutdown) -> io::Result<()> {
        self.socket_shutdown(socket, how).await
    }
}

impl SocketSetOption<TcpNoDelay> for KernelSelector {
    async fn socket_set_option(
        &self,
        socket: &KernelSocket,
        _: TcpNoDelay,
        value: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        let id = socket.require_tcp()?;
        network::with(|network| {
            network.transmit(|stack, now, sink| stack.tcp_set_nodelay(id, value, now, sink))
        })
        .map_err(io_error)?;
        Ok(())
    }
}

impl SocketGetOption<TcpNoDelay> for KernelSelector {
    async fn socket_get_option(
        &self,
        socket: &KernelSocket,
        _: TcpNoDelay,
        cancellation: &Cancellation,
    ) -> OperationResult<bool> {
        cancellation.check()?;
        self.check_open()?;
        let id = socket.require_tcp()?;
        Ok(network::with(|network| network.stack().tcp_nodelay(id)).map_err(io_error)?)
    }
}

impl SocketClose for KernelSelector {
    async fn socket_close(&self, socket: KernelSocket) -> io::Result<()> {
        drop(socket);
        Ok(())
    }

    async fn socket_close_submit(&self, socket: KernelSocket) -> io::Result<()> {
        drop(socket);
        Ok(())
    }
}
