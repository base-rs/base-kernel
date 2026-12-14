// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Sockets: opening, binding, addresses and closing, over the kernel's network stack.

use super::KernelSelector;
use base_kernel_net::SocketId;
use base_kernel_system::network;
use base_scheduler::{
    BufferPoolOptions, BufferPooling, Cancellation, HeapBufferPool, OperationResult, SocketAddress,
    SocketBind, SocketClose, SocketDomain, SocketLocalAddress, SocketOpen, SocketOperation,
    SocketProtocol, SocketType,
};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};

/// A UDP socket in the kernel's stack, closed when dropped.
pub struct KernelSocket {
    pub(crate) id: SocketId,
}

impl KernelSocket {
    /// The socket's identity in the kernel's network stack.
    pub fn id(&self) -> SocketId {
        self.id
    }
}

impl Drop for KernelSocket {
    fn drop(&mut self) {
        let mut wakers = network::lock()
            .stack()
            .close_udp(self.id)
            .unwrap_or_default();
        network::wake(&mut wakers);
    }
}

/// The I/O error for a network stack error.
pub(crate) fn io_error(error: base_kernel_net::Error) -> io::Error {
    use base_kernel_net::Error;
    let kind = match error {
        Error::AddressInUse | Error::PortsExhausted => io::ErrorKind::AddrInUse,
        Error::AddressNotAvailable => io::ErrorKind::AddrNotAvailable,
        Error::QueueFull => io::ErrorKind::WouldBlock,
        Error::Unreachable => io::ErrorKind::NetworkUnreachable,
        Error::MessageTooLong | Error::InvalidSocket | Error::InvalidDestination => {
            io::ErrorKind::InvalidInput
        }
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
        match (domain, kind, protocol) {
            (SocketDomain::Ipv4, SocketType::Datagram, None | Some(SocketProtocol::Udp)) => {
                Ok(KernelSocket {
                    id: network::lock().stack().open_udp(),
                })
            }
            (SocketDomain::Ipv6, _, _) => Err(unsupported("IPv6").into()),
            (_, SocketType::Stream, _) => Err(unsupported("TCP").into()),
            _ => Err(unsupported("this kind of socket").into()),
        }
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
        network::lock()
            .stack()
            .bind_udp(socket.id, address)
            .map_err(io_error)?;
        Ok(())
    }
}

impl SocketLocalAddress for KernelSelector {
    /// The bound address, or the unspecified address and port zero for an unbound socket, as POSIX reports.
    fn socket_local_address(&self, socket: &KernelSocket) -> io::Result<SocketAddress> {
        let local = network::lock()
            .stack()
            .local_address(socket.id)
            .map_err(io_error)?;
        Ok(SocketAddress::V4(
            local.unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        ))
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
