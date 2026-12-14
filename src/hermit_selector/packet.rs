//! Bound packet readers and writers over Hermit datagram sockets.
//!
//! Hermit's `recvfrom` discards the part of a datagram that does not fit and does not report it, so readers receive into a scratch buffer large enough for any UDP datagram, then copy into the caller's storage and report truncation. Writers gather vectored packets into one contiguous datagram. Both copies are stage-one costs, which a selector owning the network device removes.

use super::{HermitSelector, HermitSocket, sys, unsupported};
use base_scheduler::{
    BufferPool, Cancellation, HeapBufferPool, IoBuf, IoBufSequence, IoBufSequenceMut,
    OperationResult, OwnedSocketRecvMessage, SocketAddress, SocketPacketReader,
    SocketPacketReading, SocketPacketWriter, SocketPacketWriting, SocketRecvFlags,
    SocketRecvResult, SocketSendFlags,
};
use std::io::{self, IoSlice, IoSliceMut};

/// Larger than any UDP payload, so that a receive into it is never truncated.
const SCRATCH_SIZE: usize = 64 * 1024;

/// Copy `source` into consecutive ranges, returning the bytes copied.
fn scatter<'a>(source: &[u8], ranges: impl Iterator<Item = &'a mut [u8]>) -> usize {
    let mut copied = 0;
    for range in ranges {
        if copied == source.len() {
            break;
        }
        let count = range.len().min(source.len() - copied);
        range[..count].copy_from_slice(&source[copied..copied + count]);
        copied += count;
    }
    copied
}

/// A packet reader bound to a Hermit selector.
pub struct HermitPacketReader<'scheduler> {
    selector: &'scheduler HermitSelector,
    fd: i32,
    pool: Option<HeapBufferPool>,
    scratch: Vec<u8>,
    closed: bool,
}

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the handle is closed")
}

impl HermitPacketReader<'_> {
    /// Receive one whole datagram into the scratch buffer, returning its length and source.
    async fn receive(
        &mut self,
        peek: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<(usize, Option<SocketAddress>)> {
        if self.closed {
            cancellation.check()?;
            return Err(closed_error().into());
        }
        if self.scratch.is_empty() {
            self.scratch = vec![0; SCRATCH_SIZE];
        }
        let fd = self.fd;
        let scratch = &mut self.scratch;
        self.selector
            .operate(fd, sys::POLLIN, cancellation, || {
                sys::recv_from(fd, scratch, peek)
            })
            .await
    }

    async fn receive_into<'a>(
        &mut self,
        ranges: impl Iterator<Item = &'a mut [u8]>,
        capacity: usize,
        peek: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<SocketRecvResult> {
        let (length, address) = self.receive(peek, cancellation).await?;
        let bytes = scatter(&self.scratch[..length], ranges);
        Ok(SocketRecvResult {
            bytes,
            address,
            truncated: length > capacity,
            ..SocketRecvResult::default()
        })
    }
}

impl SocketPacketReader for HermitPacketReader<'_> {
    type Message = OwnedSocketRecvMessage<<HeapBufferPool as BufferPool>::Buffer>;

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
        if self.scratch.is_empty() {
            self.scratch = vec![0; SCRATCH_SIZE];
        }
        loop {
            self.selector.check_open()?;
            // Storage is acquired before a datagram is consumed, so that waiting for it stays cancellable and loses nothing.
            let mut buffer = pool.acquire(cancellation).await?;
            match sys::recv_from(self.fd, &mut self.scratch, false) {
                Ok((length, address)) => {
                    let capacity = buffer.as_mut().len();
                    let bytes = length.min(capacity);
                    buffer.as_mut()[..bytes].copy_from_slice(&self.scratch[..bytes]);
                    buffer.truncate(bytes);
                    let result = SocketRecvResult {
                        bytes,
                        address,
                        truncated: length > capacity,
                        ..SocketRecvResult::default()
                    };
                    return Ok(Some(OwnedSocketRecvMessage::new(result, buffer)));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
            // Return the storage to the pool while idle, so that waiting readers do not hold the shared budget.
            drop(buffer);
            self.selector
                .wait(self.fd, sys::POLLIN, cancellation)
                .await?;
        }
    }

    async fn read_into(
        &mut self,
        buffer: &mut [u8],
        cancellation: &Cancellation,
    ) -> OperationResult<SocketRecvResult> {
        let capacity = buffer.len();
        self.receive_into(std::iter::once(buffer), capacity, false, cancellation)
            .await
    }

    async fn read_vectored(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<SocketRecvResult> {
        self.read_vectored_with_flags(buffers, SocketRecvFlags::default(), cancellation)
            .await
    }

    async fn read_vectored_with_flags(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        flags: SocketRecvFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<SocketRecvResult> {
        let capacity = buffers.iter().map(|buffer| buffer.len()).sum();
        self.receive_into(
            buffers.iter_mut().map(|buffer| &mut **buffer),
            capacity,
            flags.peek,
            cancellation,
        )
        .await
    }

    async fn read_owned_vectored<Buffers: IoBufSequenceMut>(
        &mut self,
        mut buffers: Buffers,
        flags: SocketRecvFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<SocketRecvResult>, Buffers) {
        let result = async {
            let (length, address) = self.receive(flags.peek, cancellation).await?;
            let count = buffers.buffer_count();
            let capacity = (0..count).map(|index| buffers.buffer(index).len()).sum();
            let mut bytes = 0;
            for index in 0..count {
                let range = buffers.buffer_mut(index);
                let copied = range.len().min(length.min(capacity) - bytes);
                range[..copied].copy_from_slice(&self.scratch[bytes..bytes + copied]);
                bytes += copied;
            }
            Ok(SocketRecvResult {
                bytes,
                address,
                truncated: length > capacity,
                ..SocketRecvResult::default()
            })
        }
        .await;
        (result, buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        Ok(())
    }
}

/// A packet writer bound to a Hermit selector.
pub struct HermitPacketWriter<'scheduler> {
    selector: &'scheduler HermitSelector,
    fd: i32,
    closed: bool,
}

impl HermitPacketWriter<'_> {
    async fn transmit(
        &mut self,
        packet: &[u8],
        address: Option<SocketAddress>,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        if self.closed {
            cancellation.check()?;
            return Err(closed_error().into());
        }
        let fd = self.fd;
        self.selector
            .operate(fd, sys::POLLOUT, cancellation, || match address {
                Some(address) => sys::send_to(fd, packet, address),
                None => sys::send(fd, packet),
            })
            .await
    }
}

/// One contiguous packet from its ranges, copied only when there is more than one nonempty range.
fn gather<'a>(mut ranges: impl Iterator<Item = &'a [u8]>) -> std::borrow::Cow<'a, [u8]> {
    let mut nonempty = ranges.by_ref().filter(|range| !range.is_empty());
    let Some(first) = nonempty.next() else {
        return std::borrow::Cow::Borrowed(&[]);
    };
    match nonempty.next() {
        None => std::borrow::Cow::Borrowed(first),
        Some(second) => {
            let mut packet = Vec::with_capacity(first.len() + second.len());
            packet.extend_from_slice(first);
            packet.extend_from_slice(second);
            nonempty.for_each(|range| packet.extend_from_slice(range));
            std::borrow::Cow::Owned(packet)
        }
    }
}

impl SocketPacketWriter for HermitPacketWriter<'_> {
    async fn write(
        &mut self,
        buffer: &[u8],
        address: Option<SocketAddress>,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.transmit(buffer, address, cancellation).await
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
        let result = self.transmit(buffer.as_ref(), address, cancellation).await;
        (result, buffer)
    }

    async fn write_vectored_with_flags(
        &mut self,
        buffers: &[IoSlice<'_>],
        address: Option<SocketAddress>,
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        if flags.dont_route {
            return Err(unsupported("`dont_route`"));
        }
        let packet = gather(buffers.iter().map(|buffer| &**buffer));
        self.transmit(&packet, address, cancellation).await
    }

    async fn write_owned_vectored<Buffers: IoBufSequence>(
        &mut self,
        buffers: Buffers,
        address: Option<SocketAddress>,
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<usize>, Buffers) {
        if flags.dont_route {
            return (Err(unsupported("`dont_route`")), buffers);
        }
        let result = {
            // Sequences are `Send` but need not be `Sync`, so no borrow of them is held across the send.
            let packet =
                gather((0..buffers.buffer_count()).map(|index| buffers.buffer(index))).into_owned();
            self.transmit(&packet, address, cancellation).await
        };
        (result, buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        Ok(())
    }
}

#[allow(refining_impl_trait)]
impl SocketPacketReading for HermitSelector {
    fn socket_packet_reader<'scheduler>(
        &'scheduler self,
        socket: &HermitSocket,
    ) -> io::Result<HermitPacketReader<'scheduler>> {
        self.check_open()?;
        Ok(HermitPacketReader {
            selector: self,
            fd: socket.fd_for(false)?,
            pool: None,
            scratch: Vec::new(),
            closed: false,
        })
    }

    fn socket_packet_reader_with_pool<'scheduler>(
        &'scheduler self,
        socket: &HermitSocket,
        pool: HeapBufferPool,
    ) -> io::Result<HermitPacketReader<'scheduler>> {
        self.check_open()?;
        Ok(HermitPacketReader {
            selector: self,
            fd: socket.fd_for(false)?,
            pool: Some(pool),
            scratch: Vec::new(),
            closed: false,
        })
    }
}

#[allow(refining_impl_trait)]
impl SocketPacketWriting for HermitSelector {
    fn socket_packet_writer<'scheduler>(
        &'scheduler self,
        socket: &HermitSocket,
    ) -> io::Result<HermitPacketWriter<'scheduler>> {
        self.check_open()?;
        Ok(HermitPacketWriter {
            selector: self,
            fd: socket.fd_for(false)?,
            closed: false,
        })
    }
}
