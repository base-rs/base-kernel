// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Stream handles over the kernel's TCP connections.
//!
//! Reads wait for data, its end, or an error, then copy what is there. Borrowed writes copy what fits into the connection's send buffer, after any owned output; owned output (`submit`) is handed to the socket, which copies it as room appears, without the writer, and releases it when it is copied, or takes a long one whole, without copying it, and releases it once its bytes are acknowledged. Closing a writer abandons the owned output not yet copied.

use super::socket::{Attempt, KernelSocket, Place, Waiting, io_error, wait_for, wait_with};
use super::{Core, KernelSelector, NameResolver};
use base_kernel_net::{Error, tcp};
use base_kernel_system::network;
use base_scheduler::{
    Cancellation, HeapBufferPool, IoBuf, IoBufSequence, IoBufSequenceMut, OperationError,
    OperationResult, OwnedBuffer, SocketReceiveFlags, SocketReceiveResult, SocketSendFlags,
    SocketStreamReader, SocketStreamReading, SocketStreamWriter, SocketStreamWriting,
};
use std::any::Any;
use std::io::{self, IoSlice, IoSliceMut};
use std::marker::PhantomData;
use std::sync::Arc;

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the handle is closed")
}

/// Read from the connection into `buffers` in turn, without waiting.
fn read_now(place: &Place, buffers: &mut [&mut [u8]], peek: bool) -> Result<usize, Error> {
    let (shard, id) = place.get();
    network::with(shard, |network| {
        network.transmit(|stack, now, sink| stack.tcp_read(id, buffers, peek, now, sink))
    })
}

/// A stream reader bound to the kernel selector.
pub struct KernelStreamReader<'scheduler> {
    selector: &'scheduler Core,
    place: Arc<Place>,
    pool: Option<HeapBufferPool>,
    closed: bool,
    /// Its wait for its next read, kept between reads (`Waiting::keeping`), made by its first.
    waiting: Option<Waiting>,
}

impl KernelStreamReader<'_> {
    /// Wait until the connection has data, its end, or an error, then read into `buffers` in turn. Storage of no length reads nothing, at once.
    async fn receive(
        &mut self,
        buffers: &mut [&mut [u8]],
        peek: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        cancellation.check()?;
        self.selector.check_open()?;
        if self.closed {
            return Err(closed_error().into());
        }
        if buffers.iter().all(|buffer| buffer.is_empty()) {
            return Ok(0);
        }
        let place = &self.place;
        let waiting = self
            .waiting
            .get_or_insert_with(|| Waiting::keeping(place.get()));
        wait_with(
            self.selector,
            place,
            cancellation,
            waiting,
            |network, id| match network
                .transmit(|stack, now, sink| stack.tcp_read(id, buffers, peek, now, sink))
            {
                // Data read, and none left: the next read is likely to wait, so it registers now.
                Ok(count)
                    if count > 0 && !peek && network.stack().tcp_readable(id) == Ok(false) =>
                {
                    Attempt::DoneKeeping(Ok(count))
                }
                Ok(count) => Attempt::Done(Ok(count)),
                Err(Error::WouldBlock) => Attempt::Readable,
                Err(error) => Attempt::Done(Err(io_error(error).into())),
            },
        )
        .await
    }

    /// Read into a temporary buffer of the ranges' total length, then copy it into the ranges that `scatter` lends one at a time.
    async fn receive_scattered(
        &mut self,
        capacity: usize,
        peek: bool,
        cancellation: &Cancellation,
        mut scatter: impl FnMut(&[u8]),
    ) -> OperationResult<usize> {
        let mut bytes = vec![0; capacity];
        let count = self
            .receive(&mut [&mut bytes[..]], peek, cancellation)
            .await?;
        scatter(&bytes[..count]);
        Ok(count)
    }
}

fn stream_result(bytes: usize) -> SocketReceiveResult {
    SocketReceiveResult {
        bytes,
        ..SocketReceiveResult::default()
    }
}

impl SocketStreamReader for KernelStreamReader<'_> {
    /// Wait for data before taking a buffer from the pool, so that a waiting reader holds none.
    async fn read(&mut self, cancellation: &Cancellation) -> OperationResult<Option<OwnedBuffer>> {
        cancellation.check()?;
        self.selector.check_open()?;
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
            wait_for(
                self.selector,
                &self.place,
                cancellation,
                |network, id| match network.stack().tcp_readable(id) {
                    Ok(true) => Attempt::Done(Ok(())),
                    Ok(false) => Attempt::Readable,
                    Err(error) => Attempt::Done(Err(io_error(error).into())),
                },
            )
            .await?;
            let mut buffer = match pool.try_acquire() {
                Some(buffer) => buffer,
                None => pool.acquire(cancellation).await?,
            };
            match read_now(&self.place, &mut [buffer.as_mut()], false) {
                Ok(0) => return Ok(None),
                Ok(count) => {
                    buffer.truncate(count);
                    return Ok(Some(buffer));
                }
                // Another reader took the data meanwhile.
                Err(Error::WouldBlock) => continue,
                Err(error) => return Err(io_error(error).into()),
            }
        }
    }

    async fn read_into(
        &mut self,
        buffer: &mut [u8],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.receive(&mut [buffer], false, cancellation).await
    }

    fn try_read_into(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.try_read_vectored(&mut [IoSliceMut::new(buffer)])
    }

    fn try_read_vectored(&mut self, buffers: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        if self.closed {
            return Err(closed_error());
        }
        let mut ranges: Vec<&mut [u8]> = buffers.iter_mut().map(|buffer| &mut **buffer).collect();
        if ranges.iter().all(|range| range.is_empty()) {
            return Ok(0);
        }
        read_now(&self.place, &mut ranges, false).map_err(io_error)
    }

    async fn read_vectored(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        let mut ranges: Vec<&mut [u8]> = buffers.iter_mut().map(|buffer| &mut **buffer).collect();
        self.receive(&mut ranges, false, cancellation).await
    }

    async fn read_vectored_with_flags(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        flags: SocketReceiveFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<SocketReceiveResult> {
        let mut ranges: Vec<&mut [u8]> = buffers.iter_mut().map(|buffer| &mut **buffer).collect();
        let bytes = self.receive(&mut ranges, flags.peek, cancellation).await?;
        Ok(stream_result(bytes))
    }

    async fn read_owned_vectored<Buffers: IoBufSequenceMut>(
        &mut self,
        mut buffers: Buffers,
        flags: SocketReceiveFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<SocketReceiveResult>, Buffers) {
        let count = buffers.buffer_count();
        let capacity = (0..count).map(|index| buffers.buffer(index).len()).sum();
        // The sequence lends each range through its own mutable borrow, so the data is copied into them one at a time.
        let received = self
            .receive_scattered(capacity, flags.peek, cancellation, |mut bytes| {
                for index in 0..count {
                    let range = buffers.buffer_mut(index);
                    let copied = range.len().min(bytes.len());
                    range[..copied].copy_from_slice(&bytes[..copied]);
                    bytes = &bytes[copied..];
                }
            })
            .await;
        (received.map(stream_result), buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        // Its kept wait, if any, forgotten.
        self.waiting = None;
        Ok(())
    }
}

/// A stream writer bound to the kernel selector, whose owned output is `B`.
pub struct KernelStreamWriter<'scheduler, B> {
    selector: &'scheduler Core,
    place: Arc<Place>,
    closed: bool,
    _buffer: PhantomData<fn() -> B>,
}

impl<B> KernelStreamWriter<'_, B> {
    /// Write what fits of the concatenation of `pieces`, after the owned output before it, waiting for room.
    async fn send(
        &mut self,
        pieces: &[&[u8]],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        cancellation.check()?;
        self.selector.check_open()?;
        if self.closed {
            return Err(closed_error().into());
        }
        if pieces.iter().all(|piece| piece.is_empty()) {
            return Ok(0);
        }
        wait_for(
            self.selector,
            &self.place,
            cancellation,
            |network, id| match network
                .transmit(|stack, now, sink| stack.tcp_write(id, pieces, now, sink))
            {
                Ok(count) => Attempt::Done(Ok(count)),
                Err(Error::WouldBlock) => Attempt::Writable,
                Err(error) => Attempt::Done(Err(io_error(error).into())),
            },
        )
        .await
    }

    fn pieces<'a>(buffers: &'a [IoSlice<'_>]) -> Vec<&'a [u8]> {
        buffers
            .iter()
            .map(|buffer| &**buffer)
            .filter(|piece| !piece.is_empty())
            .collect()
    }
}

impl<B: IoBuf> SocketStreamWriter for KernelStreamWriter<'_, B> {
    type Buffer = B;

    async fn write(
        &mut self,
        buffer: &[u8],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.send(&[buffer], cancellation).await
    }

    async fn write_vectored(
        &mut self,
        buffers: &[IoSlice<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.send(&Self::pieces(buffers), cancellation).await
    }

    /// Hand `buffer` to the socket, which sends it after the output before it, without this writer, and releases it once it is copied, or, for a long one taken whole, once it is acknowledged. A socket that cannot send refuses it, returning it.
    async fn submit(
        &mut self,
        buffer: B,
        cancellation: &Cancellation,
    ) -> Result<(), (OperationError, B)> {
        if let Err(error) = cancellation.check() {
            return Err((error.into(), buffer));
        }
        if let Err(error) = self.selector.check_open() {
            return Err((error.into(), buffer));
        }
        if self.closed {
            return Err((closed_error().into(), buffer));
        }
        let (shard, id) = self.place.get();
        let submitted = network::with(shard, |network| {
            network.transmit(|stack, now, sink| stack.tcp_submit(id, Box::new(buffer), now, sink))
        });
        submitted.map_err(|(error, owner)| {
            let owner: Box<dyn Any> = owner;
            let buffer = owner
                .downcast::<B>()
                .expect("the stack returns the owner it was given");
            (io_error(error).into(), *buffer)
        })
    }

    async fn flush(&mut self, cancellation: &Cancellation) -> OperationResult<()> {
        cancellation.check()?;
        self.selector.check_open()?;
        if self.closed {
            return Err(closed_error().into());
        }
        wait_for(
            self.selector,
            &self.place,
            cancellation,
            |network, id| match network.stack().tcp_flushed(id) {
                Ok(true) => Attempt::Done(Ok(())),
                Ok(false) => Attempt::Writable,
                Err(error) => Attempt::Done(Err(io_error(error).into())),
            },
        )
        .await
    }

    /// Shut down the socket's sending once the owned output before it has been copied.
    async fn shutdown_write(&mut self, cancellation: &Cancellation) -> OperationResult<()> {
        cancellation.check()?;
        self.selector.check_open()?;
        if self.closed {
            return Err(closed_error().into());
        }
        wait_for(
            self.selector,
            &self.place,
            cancellation,
            |network, id| match network.transmit(|stack, now, sink| {
                stack.tcp_shutdown(id, tcp::Shutdown::Write, now, sink)
            }) {
                Err(Error::WouldBlock) => Attempt::Writable,
                result => Attempt::Done(result.map_err(|error| io_error(error).into())),
            },
        )
        .await
    }

    async fn write_vectored_with_flags(
        &mut self,
        buffers: &[IoSlice<'_>],
        _: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.write_vectored(buffers, cancellation).await
    }

    async fn write_owned_vectored<Buffers: IoBufSequence>(
        &mut self,
        buffers: Buffers,
        _: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<usize>, Buffers) {
        // Sequences are `Send` but need not be `Sync`, so no borrow of one may be held while waiting for room; the ranges are gathered into one payload instead.
        let payload: Vec<u8> = (0..buffers.buffer_count())
            .flat_map(|index| buffers.buffer(index).iter().copied())
            .collect();
        let result = self.send(&[&payload], cancellation).await;
        (result, buffers)
    }

    /// Stop writing, abandoning the owned output not yet copied.
    async fn close(&mut self) -> io::Result<()> {
        if !self.closed {
            self.closed = true;
            let (shard, id) = self.place.get();
            // A socket closed meanwhile has no output left to abandon.
            let _ = network::with(shard, |network| network.stack().tcp_cancel_submissions(id));
        }
        Ok(())
    }
}

#[allow(refining_impl_trait)]
impl<R: NameResolver> SocketStreamReading for KernelSelector<R> {
    fn socket_stream_reader<'scheduler>(
        &'scheduler self,
        socket: &KernelSocket,
    ) -> io::Result<KernelStreamReader<'scheduler>> {
        self.core.check_open()?;
        Ok(KernelStreamReader {
            selector: &self.core,
            place: socket.require_tcp()?.clone(),
            pool: None,
            closed: false,
            waiting: None,
        })
    }

    fn socket_stream_reader_with_pool<'scheduler>(
        &'scheduler self,
        socket: &KernelSocket,
        pool: HeapBufferPool,
    ) -> io::Result<KernelStreamReader<'scheduler>> {
        self.core.check_open()?;
        Ok(KernelStreamReader {
            selector: &self.core,
            place: socket.require_tcp()?.clone(),
            pool: Some(pool),
            closed: false,
            waiting: None,
        })
    }
}

#[allow(refining_impl_trait)]
impl<R: NameResolver> SocketStreamWriting for KernelSelector<R> {
    fn socket_stream_writer<'scheduler>(
        &'scheduler self,
        socket: &KernelSocket,
    ) -> io::Result<KernelStreamWriter<'scheduler, OwnedBuffer>> {
        self.socket_stream_writer_with_buffer::<OwnedBuffer>(socket)
    }

    fn socket_stream_writer_with_buffer<'scheduler, B: IoBuf>(
        &'scheduler self,
        socket: &KernelSocket,
    ) -> io::Result<KernelStreamWriter<'scheduler, B>> {
        self.core.check_open()?;
        Ok(KernelStreamWriter {
            selector: &self.core,
            place: socket.require_tcp()?.clone(),
            closed: false,
            _buffer: PhantomData,
        })
    }
}
