//! A readiness selector over Hermit's sockets, for `NativeScheduler`.
//!
//! This is the stage-one selector: sockets are Hermit's own, so data is copied through smoltcp's socket buffers. Its operations make the nonblocking call first and, on `WouldBlock`, wait for readiness through the driver that owns the descriptor.

mod driver;
mod packet;
mod stream;
mod sys;

pub use driver::{HermitDriver, HermitWorker};
pub use packet::{HermitPacketReader, HermitPacketWriter};
pub use stream::{HermitStreamReader, HermitStreamWriter};

use base_scheduler::{
    BufferPoolOptions, BufferPooling, Cancellation, HeapBufferPool, OperationError,
    OperationResult, SocketAccept, SocketAddress, SocketBind, SocketClose, SocketConnect,
    SocketDomain, SocketListen, SocketLocalAddress, SocketOpen, SocketOperation, SocketPeerAddress,
    SocketProtocol, SocketSetOption, SocketShutdown, SocketType, TcpNoDelay,
};
use base_scheduler_native::Selector;
use driver::{DriverShared, Readiness};
use std::{
    future::{Future, poll_fn},
    io,
    net::Shutdown,
    pin::pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::Poll,
};

fn unsupported(operation: &str) -> OperationError {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{operation} is not supported by the Hermit selector yet"),
    )
    .into()
}

/// Ports for binding to port zero. Hermit binds port zero literally, so the selector assigns them, below the range from 49152 where Hermit assigns ports to outgoing connections.
const EPHEMERAL_PORTS: std::ops::RangeInclusive<u16> = 32768..=49151;

/// Buffers in the default pool that owned stream reads share, and their size.
const DEFAULT_POOL_BUFFERS: usize = 256;
const DEFAULT_POOL_BUFFER_SIZE: usize = 16 * 1024;

struct Shared {
    closed: Arc<AtomicBool>,
    drivers: Vec<Arc<DriverShared>>,
    next_port: AtomicUsize,
    default_pool: OnceLock<HeapBufferPool>,
}

/// Socket I/O for `NativeScheduler` on Hermit, with one readiness driver per worker.
pub struct HermitSelector {
    shared: Arc<Shared>,
}

impl HermitSelector {
    /// Create a selector and one driver for each of `workers` Native workers, for `NativeScheduler::with_drivers`.
    pub fn with_workers(workers: usize) -> io::Result<(Self, Vec<HermitDriver>)> {
        if workers == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "at least one worker is required",
            ));
        }
        sys::start_closers()?;
        let closed = Arc::new(AtomicBool::new(false));
        let drivers = (0..workers)
            .map(|_| DriverShared::new(closed.clone()))
            .collect::<io::Result<Vec<_>>>()?;
        let shared = Arc::new(Shared {
            closed,
            drivers: drivers.clone(),
            next_port: AtomicUsize::new(0),
            default_pool: OnceLock::new(),
        });
        let drivers = drivers
            .into_iter()
            .map(|shared| HermitDriver { shared })
            .collect();
        Ok((Self { shared }, drivers))
    }

    pub(crate) fn check_open(&self) -> io::Result<()> {
        if self.shared.closed.load(Ordering::Acquire) {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the Hermit selector is closed",
            ))
        } else {
            Ok(())
        }
    }

    /// The driver that waits for `fd`.
    ///
    /// Every wait for a descriptor goes to one driver, chosen by the descriptor. Hermit's sockets keep a single waker for each direction, so concurrent `poll` calls for the same socket from different threads replace each other's wakers, and one would never be woken.
    fn driver(&self, fd: i32) -> Arc<DriverShared> {
        let index = fd.unsigned_abs() as usize % self.shared.drivers.len();
        self.shared.drivers[index].clone()
    }

    /// The shared pool for owned reads, allocated on first use.
    fn default_pool(&self) -> io::Result<HeapBufferPool> {
        if let Some(pool) = self.shared.default_pool.get() {
            return Ok(pool.clone());
        }
        let pool = HeapBufferPool::new(DEFAULT_POOL_BUFFERS, DEFAULT_POOL_BUFFER_SIZE)?;
        Ok(self.shared.default_pool.get_or_init(|| pool).clone())
    }

    /// Wait until `fd` reports one of `events`, or `cancellation` is requested.
    async fn wait(&self, fd: i32, events: i16, cancellation: &Cancellation) -> OperationResult<()> {
        let readiness = Readiness::new(self.driver(fd), fd, events);
        if cancellation.is_never() {
            return Ok(readiness.await?);
        }
        let mut readiness = pin!(readiness);
        let mut cancelled = pin!(cancellation.cancelled());
        poll_fn(|context| {
            if let Poll::Ready(result) = readiness.as_mut().poll(context) {
                return Poll::Ready(result.map_err(Into::into));
            }
            if cancelled.as_mut().poll(context).is_ready() {
                return Poll::Ready(cancellation.check().map_err(Into::into));
            }
            Poll::Pending
        })
        .await
    }

    /// Attempt a nonblocking operation, waiting for `events` after each `WouldBlock`. Each attempt runs synchronously within a poll, so borrowed buffers are only accessed while the caller polls.
    async fn operate<T>(
        &self,
        fd: i32,
        events: i16,
        cancellation: &Cancellation,
        mut attempt: impl FnMut() -> io::Result<T>,
    ) -> OperationResult<T> {
        cancellation.check()?;
        loop {
            self.check_open()?;
            match attempt() {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => return Ok(result?),
            }
            self.wait(fd, events, cancellation).await?;
        }
    }
}

impl Selector for HermitSelector {
    fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        for driver in &self.shared.drivers {
            driver.close();
        }
    }

    fn shutdown(&self) -> impl Future<Output = ()> + Send {
        // Operations retain no storage beyond their own futures, so closing retires everything.
        self.close();
        async {}
    }
}

/// A Hermit socket descriptor, closed on drop.
pub struct HermitSocket {
    fd: i32,
    /// Whether this is a stream socket, which stream handles require and packet handles reject.
    stream: bool,
}

impl HermitSocket {
    /// The descriptor, if the socket is of the kind a handle factory requires.
    fn fd_for(&self, stream: bool) -> io::Result<i32> {
        if self.stream == stream {
            Ok(self.fd)
        } else if stream {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "stream handles require a stream socket",
            ))
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "packet handles reject stream sockets",
            ))
        }
    }
}

impl HermitSocket {
    fn into_fd(self) -> i32 {
        let fd = self.fd;
        std::mem::forget(self);
        fd
    }
}

impl Drop for HermitSocket {
    fn drop(&mut self) {
        sys::close_in_background(self.fd);
    }
}

impl SocketOperation for HermitSelector {
    type Socket = HermitSocket;
}

impl BufferPooling for HermitSelector {
    type Pool = HeapBufferPool;

    fn buffer_pool(&self, options: BufferPoolOptions) -> io::Result<HeapBufferPool> {
        HeapBufferPool::with_options(options)
    }
}

impl SocketOpen for HermitSelector {
    async fn socket_open(
        &self,
        domain: SocketDomain,
        kind: SocketType,
        protocol: Option<SocketProtocol>,
        cancellation: &Cancellation,
    ) -> OperationResult<HermitSocket> {
        cancellation.check()?;
        self.check_open()?;
        let domain = match domain {
            SocketDomain::Ipv4 => sys::AF_INET,
            SocketDomain::Ipv6 => sys::AF_INET6,
        };
        let kind = match kind {
            SocketType::Stream => sys::SOCK_STREAM,
            SocketType::Datagram => sys::SOCK_DGRAM,
            SocketType::Raw | SocketType::Other(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Hermit supports stream and datagram sockets",
                )
                .into());
            }
        };
        let protocol = match protocol {
            None => 0,
            Some(SocketProtocol::Tcp) => sys::IPPROTO_TCP,
            Some(SocketProtocol::Udp) => sys::IPPROTO_UDP,
            Some(SocketProtocol::Other(protocol)) => protocol,
        };
        Ok(HermitSocket {
            fd: sys::socket(domain, kind, protocol)?,
            stream: kind == sys::SOCK_STREAM,
        })
    }
}

impl SocketBind for HermitSelector {
    async fn socket_bind(
        &self,
        socket: &HermitSocket,
        address: SocketAddress,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        let mut address = address;
        if address.port() == 0 {
            let offset =
                self.shared.next_port.fetch_add(1, Ordering::Relaxed) % EPHEMERAL_PORTS.len();
            address.set_port(EPHEMERAL_PORTS.start() + offset as u16);
        }
        Ok(sys::bind(socket.fd, address)?)
    }
}

impl SocketConnect for HermitSelector {
    async fn socket_connect(
        &self,
        socket: &HermitSocket,
        address: SocketAddress,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        // Hermit completes the handshake within this call, briefly blocking the worker.
        Ok(sys::connect(socket.fd, address)?)
    }
}

impl SocketPeerAddress for HermitSelector {
    fn socket_peer_address(&self, socket: &HermitSocket) -> io::Result<SocketAddress> {
        sys::peer_address(socket.fd)
    }
}

impl SocketShutdown for HermitSelector {
    async fn socket_shutdown(&self, socket: &HermitSocket, how: Shutdown) -> io::Result<()> {
        sys::shutdown(socket.fd, how)
    }

    async fn socket_shutdown_submit(&self, socket: &HermitSocket, how: Shutdown) -> io::Result<()> {
        sys::shutdown(socket.fd, how)
    }
}

impl SocketListen for HermitSelector {
    async fn socket_listen(
        &self,
        socket: &HermitSocket,
        backlog: i32,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        Ok(sys::listen(socket.fd, backlog)?)
    }
}

impl SocketAccept for HermitSelector {
    async fn socket_accept(
        &self,
        socket: &HermitSocket,
        cancellation: &Cancellation,
    ) -> OperationResult<(HermitSocket, SocketAddress)> {
        let fd = socket.fd;
        let (accepted, address) = self
            .operate(fd, sys::POLLIN, cancellation, || sys::accept(fd))
            .await?;
        Ok((
            HermitSocket {
                fd: accepted,
                stream: true,
            },
            address,
        ))
    }
}

impl SocketLocalAddress for HermitSelector {
    fn socket_local_address(&self, socket: &HermitSocket) -> io::Result<SocketAddress> {
        sys::local_address(socket.fd)
    }
}

/// Closing releases the descriptor; Hermit finishes a TCP connection's close on a background thread, as POSIX systems do in the kernel. See `sys::close_in_background`.
impl SocketClose for HermitSelector {
    async fn socket_close(&self, socket: HermitSocket) -> io::Result<()> {
        sys::close_in_background(socket.into_fd());
        Ok(())
    }

    async fn socket_close_submit(&self, socket: HermitSocket) -> io::Result<()> {
        sys::close_in_background(socket.into_fd());
        Ok(())
    }
}

impl SocketSetOption<TcpNoDelay> for HermitSelector {
    async fn socket_set_option(
        &self,
        socket: &HermitSocket,
        _option: TcpNoDelay,
        value: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<()> {
        cancellation.check()?;
        self.check_open()?;
        Ok(sys::set_tcp_no_delay(socket.fd_for(true)?, value)?)
    }
}
