// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Packet readers and writers over the kernel's UDP sockets.
//!
//! A receive registers its task's waker with the socket while the socket's queue is empty, and copies from the queued datagram once one arrives, consuming it unless peeking; an owned read waits for a datagram before it takes a buffer from its pool, so an idle reader holds none. Once the socket's reads are shut down, a receive that finds the queue empty completes closed, and one on a connected socket whose peer's port refused a datagram fails with `ConnectionRefused` (see `base_kernel_net`'s UDP sockets). A send completes at once: the stack queues the frame on the device, or delivers to a socket on this host; without a destination, it goes to the socket's peer.

use super::socket::{KernelSocket, inward, io_error, outward, unspecified};
use super::{Core, KernelSelector, NameResolver};
use base_kernel_net::{Datagram, SocketId};
use base_kernel_system::network;
use base_scheduler::{
    Cancellation, HeapBufferPool, IoBuf, IoBufSequence, IoBufSequenceMut, OperationResult,
    OwnedBuffer, OwnedSocketReceiveMessage, SocketAddress, SocketPacketReader, SocketPacketReading,
    SocketPacketWriter, SocketPacketWriting, SocketReceiveFlags, SocketReceiveResult,
    SocketSendFlags,
};
use std::future::{Future, poll_fn};
use std::io::{self, IoSlice, IoSliceMut};
use std::pin::pin;
use std::task::Poll;

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the handle is closed")
}

/// Copy `source` into consecutive ranges, returning the bytes copied.
fn scatter<'a>(source: &[u8], ranges: impl Iterator<Item = &'a mut [u8]>) -> usize {
    let mut copied = 0;
    for range in ranges {
        let count = range.len().min(source.len() - copied);
        range[..count].copy_from_slice(&source[copied..copied + count]);
        copied += count;
    }
    copied
}

/// The result of a receive once the socket's reads are shut down: zero bytes, `closed`, and nothing else.
fn shut_down() -> SocketReceiveResult {
    SocketReceiveResult {
        closed: true,
        ..SocketReceiveResult::default()
    }
}

/// The result of receiving `datagram` into `bytes` of `capacity`.
fn result(datagram: &Datagram, bytes: usize, capacity: usize, ipv6: bool) -> SocketReceiveResult {
    SocketReceiveResult {
        bytes,
        address: Some(outward(ipv6, datagram.source)),
        truncated: datagram.payload.len() > capacity,
        ..SocketReceiveResult::default()
    }
}

/// The waker a pending receive registered with its socket, forgotten if the receive is dropped before it completes, so that abandoned and cancelled reads leave nothing behind.
struct WaitingReceive {
    id: SocketId,
    waker: Option<std::task::Waker>,
}

impl Drop for WaitingReceive {
    fn drop(&mut self) {
        if let Some(waker) = self.waker.take() {
            network::lock(network::UDP)
                .stack()
                .forget_waiter(self.id, &waker);
        }
    }
}

/// A packet reader bound to the kernel selector.
pub struct KernelPacketReader<'scheduler> {
    selector: &'scheduler Core,
    id: SocketId,
    /// Whether the socket is an IPv6 one, to which senders' addresses are reported as such.
    ipv6: bool,
    pool: Option<HeapBufferPool>,
    closed: bool,
}

impl KernelPacketReader<'_> {
    /// Wait for the socket's next datagram, then return what `take` makes of it, consuming the datagram if `take` says to; or `None` once the socket's reads are shut down and nothing queued is left.
    async fn receive<T>(
        &mut self,
        cancellation: &Cancellation,
        mut take: impl FnMut(&Datagram) -> (T, bool),
    ) -> OperationResult<Option<T>> {
        cancellation.check()?;
        if self.closed {
            return Err(closed_error().into());
        }
        let selector = self.selector;
        let id = self.id;
        let watched = !cancellation.is_never();
        let mut cancelled = pin!(cancellation.cancelled());
        let mut waiting = WaitingReceive { id, waker: None };
        poll_fn(|context| {
            // Closing the selector wakes pending receives, which end here.
            if let Err(error) = selector.check_open() {
                return Poll::Ready(Err(error.into()));
            }
            {
                let mut network = network::lock(network::UDP);
                let stack = network.stack();
                match stack.poll_receive(id, context.waker()) {
                    Ok(Some(datagram)) => {
                        let (value, consume) = take(datagram);
                        if consume {
                            let _ = stack.take_received(id);
                        }
                        waiting.waker = None;
                        return Poll::Ready(Ok(Some(value)));
                    }
                    Ok(None) => {
                        // `close` marks the selector closed before taking the lock to wake waiting receives: a close that came after the check above, but before this registration, took the waiters without this one, so look again while holding the lock.
                        if let Err(error) = selector.check_open() {
                            stack.forget_waiter(id, context.waker());
                            return Poll::Ready(Err(error.into()));
                        }
                        waiting.waker = Some(context.waker().clone());
                    }
                    Err(base_kernel_net::Error::ReadShutDown) => {
                        waiting.waker = None;
                        return Poll::Ready(Ok(None));
                    }
                    Err(error) => {
                        waiting.waker = None;
                        return Poll::Ready(Err(io_error(error).into()));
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
}

impl SocketPacketReader for KernelPacketReader<'_> {
    type Message = OwnedSocketReceiveMessage<OwnedBuffer>;

    async fn read(
        &mut self,
        cancellation: &Cancellation,
    ) -> OperationResult<Option<Self::Message>> {
        cancellation.check()?;
        if self.closed {
            return Ok(None);
        }
        let pool = match &self.pool {
            Some(pool) => pool.clone(),
            None => {
                let pool = self.selector.default_pool()?;
                self.pool = Some(pool.clone());
                pool
            }
        };
        loop {
            // Wait for a datagram first, so that a waiting reader holds no buffer from the shared pool.
            if self.receive(cancellation, |_| ((), false)).await?.is_none() {
                return Ok(None);
            }
            let mut buffer = match pool.try_acquire() {
                Some(buffer) => buffer,
                None => pool.acquire(cancellation).await?,
            };
            let taken = network::lock(network::UDP)
                .stack()
                .take_received(self.id)
                .map_err(io_error)?;
            // Another reader of the socket may have taken the datagram meanwhile.
            let Some(datagram) = taken else { continue };
            let capacity = buffer.as_mut().len();
            let bytes = datagram.payload.len().min(capacity);
            buffer.as_mut()[..bytes].copy_from_slice(&datagram.payload[..bytes]);
            buffer.truncate(bytes);
            return Ok(Some(OwnedSocketReceiveMessage::new(
                result(&datagram, bytes, capacity, self.ipv6),
                buffer,
            )));
        }
    }

    async fn read_into(
        &mut self,
        buffer: &mut [u8],
        cancellation: &Cancellation,
    ) -> OperationResult<SocketReceiveResult> {
        let capacity = buffer.len();
        let ipv6 = self.ipv6;
        let received = self.receive(cancellation, |datagram| {
            let bytes = scatter(&datagram.payload, std::iter::once(&mut *buffer));
            (result(datagram, bytes, capacity, ipv6), true)
        });
        Ok(received.await?.unwrap_or_else(shut_down))
    }

    async fn read_vectored(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<SocketReceiveResult> {
        self.read_vectored_with_flags(buffers, SocketReceiveFlags::default(), cancellation)
            .await
    }

    async fn read_vectored_with_flags(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        flags: SocketReceiveFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<SocketReceiveResult> {
        let capacity = buffers.iter().map(|buffer| buffer.len()).sum();
        let ipv6 = self.ipv6;
        let received = self.receive(cancellation, |datagram| {
            let bytes = scatter(
                &datagram.payload,
                buffers.iter_mut().map(|buffer| &mut **buffer),
            );
            (result(datagram, bytes, capacity, ipv6), !flags.peek)
        });
        Ok(received.await?.unwrap_or_else(shut_down))
    }

    async fn read_owned_vectored<Buffers: IoBufSequenceMut>(
        &mut self,
        mut buffers: Buffers,
        flags: SocketReceiveFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<SocketReceiveResult>, Buffers) {
        let count = buffers.buffer_count();
        let capacity = (0..count).map(|index| buffers.buffer(index).len()).sum();
        let ipv6 = self.ipv6;
        let received = self
            .receive(cancellation, |datagram| {
                // One range at a time: the sequence lends each range through its own mutable borrow.
                let mut bytes = 0;
                for index in 0..count {
                    let range = buffers.buffer_mut(index);
                    let copied = range.len().min(datagram.payload.len() - bytes);
                    range[..copied].copy_from_slice(&datagram.payload[bytes..bytes + copied]);
                    bytes += copied;
                }
                (result(datagram, bytes, capacity, ipv6), !flags.peek)
            })
            .await
            .map(|received| received.unwrap_or_else(shut_down));
        (received, buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        Ok(())
    }
}

/// A packet writer bound to the kernel selector.
pub struct KernelPacketWriter<'scheduler> {
    selector: &'scheduler Core,
    id: SocketId,
    /// Whether the socket is an IPv6 one, which takes IPv6 addresses, IPv4-mapped for IPv4 peers.
    ipv6: bool,
    closed: bool,
}

impl KernelPacketWriter<'_> {
    /// Send the pieces that `pieces` gives as one datagram to `address`, or else to the socket's peer, waiting for room while the device's transmit queue is full.
    async fn transmit<'a>(
        &mut self,
        pieces: impl Fn() -> Vec<&'a [u8]>,
        address: Option<SocketAddress>,
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        cancellation.check()?;
        if self.closed {
            return Err(closed_error().into());
        }
        let destination = match address {
            Some(address) => inward(self.ipv6, address)?,
            None => network::with(network::UDP, |network| {
                network.stack().udp_peer_address(self.id)
            })
            .map_err(io_error)?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a destination address is required for a socket that is not connected",
                )
            })?,
        };
        let ipv6 = self.ipv6;
        let selector = self.selector;
        let id = self.id;
        let watched = !cancellation.is_never();
        let mut cancelled = pin!(cancellation.cancelled());
        let mut wakers = Vec::new();
        poll_fn(|context| {
            if let Err(error) = selector.check_open() {
                return Poll::Ready(Err(error.into()));
            }
            let mut network = network::lock(network::UDP);
            // An unbound IPv4 socket is bound to IPv4's wildcard, not to IPv6's, which the stack would choose, reaching both.
            if !ipv6
                && let Ok(None) = network.stack().local_address(id)
                && let Err(error) = network.stack().bind_udp(id, unspecified(false))
            {
                return Poll::Ready(Err(io_error(error).into()));
            }
            match network.send_udp(id, destination, &pieces(), flags.dont_route, &mut wakers) {
                Err(base_kernel_net::Error::QueueFull) => {
                    if network.wait_for_transmit(context.waker()) {
                        context.waker().wake_by_ref();
                    }
                }
                sent => {
                    drop(network);
                    network::wake(&mut wakers);
                    return Poll::Ready(sent.map_err(|error| io_error(error).into()));
                }
            }
            drop(network);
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

impl SocketPacketWriter for KernelPacketWriter<'_> {
    async fn write(
        &mut self,
        buffer: &[u8],
        address: Option<SocketAddress>,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.transmit(
            || vec![buffer],
            address,
            SocketSendFlags::default(),
            cancellation,
        )
        .await
    }

    async fn write_vectored(
        &mut self,
        buffers: &[IoSlice<'_>],
        address: Option<SocketAddress>,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.write_vectored_with_flags(buffers, address, SocketSendFlags::default(), cancellation)
            .await
    }

    async fn write_owned<B: IoBuf>(
        &mut self,
        buffer: B,
        address: Option<SocketAddress>,
        cancellation: &Cancellation,
    ) -> (OperationResult<usize>, B) {
        // Only the bytes are borrowed while waiting for room: the buffer is `Send` but need not be `Sync`.
        let bytes: &[u8] = buffer.as_ref();
        let result = self
            .transmit(
                || vec![bytes],
                address,
                SocketSendFlags::default(),
                cancellation,
            )
            .await;
        (result, buffer)
    }

    async fn write_vectored_with_flags(
        &mut self,
        buffers: &[IoSlice<'_>],
        address: Option<SocketAddress>,
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.transmit(
            || buffers.iter().map(|buffer| &**buffer).collect(),
            address,
            flags,
            cancellation,
        )
        .await
    }

    async fn write_owned_vectored<Buffers: IoBufSequence>(
        &mut self,
        buffers: Buffers,
        address: Option<SocketAddress>,
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<usize>, Buffers) {
        // Sequences are `Send` but need not be `Sync`, so no borrow of one may be held while waiting for room; the ranges are gathered into one payload instead. This copy goes when owned sends pass their buffers to the device (see the architecture's zero-copy contracts).
        let payload: Vec<u8> = (0..buffers.buffer_count())
            .flat_map(|index| buffers.buffer(index).iter().copied())
            .collect();
        let result = self
            .transmit(|| vec![payload.as_slice()], address, flags, cancellation)
            .await;
        (result, buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        Ok(())
    }
}

#[allow(refining_impl_trait)]
impl<R: NameResolver> SocketPacketReading for KernelSelector<R> {
    fn socket_packet_reader<'scheduler>(
        &'scheduler self,
        socket: &KernelSocket,
    ) -> io::Result<KernelPacketReader<'scheduler>> {
        self.core.check_open()?;
        Ok(KernelPacketReader {
            selector: &self.core,
            id: socket.require_udp()?,
            ipv6: socket.is_ipv6(),
            pool: None,
            closed: false,
        })
    }

    fn socket_packet_reader_with_pool<'scheduler>(
        &'scheduler self,
        socket: &KernelSocket,
        pool: HeapBufferPool,
    ) -> io::Result<KernelPacketReader<'scheduler>> {
        self.core.check_open()?;
        Ok(KernelPacketReader {
            selector: &self.core,
            id: socket.require_udp()?,
            ipv6: socket.is_ipv6(),
            pool: Some(pool),
            closed: false,
        })
    }
}

#[allow(refining_impl_trait)]
impl<R: NameResolver> SocketPacketWriting for KernelSelector<R> {
    fn socket_packet_writer<'scheduler>(
        &'scheduler self,
        socket: &KernelSocket,
    ) -> io::Result<KernelPacketWriter<'scheduler>> {
        self.core.check_open()?;
        Ok(KernelPacketWriter {
            selector: &self.core,
            id: socket.require_udp()?,
            ipv6: socket.is_ipv6(),
            closed: false,
        })
    }
}
