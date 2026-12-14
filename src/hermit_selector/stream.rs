//! Bound stream readers and writers over Hermit sockets.

use super::{HermitSelector, HermitSocket, sys, unsupported};
use base_scheduler::{
    BufferPool, Cancellation, HeapBufferPool, IoBuf, IoBufSequence, IoBufSequenceMut,
    OperationError, OperationResult, SocketRecvFlags, SocketRecvResult, SocketSendFlags,
    SocketStreamReader, SocketStreamReading, SocketStreamWriter, SocketStreamWriting, vectors,
};
use std::{
    io::{self, IoSlice, IoSliceMut},
    marker::PhantomData,
};

/// Transfer through consecutive ranges, one call each, until a short or blocked transfer once some bytes have moved. Leading empty ranges are skipped and at most `MAX_STREAM_VECTORS` are used, as the interface specifies for stream scatter and gather.
fn transfer_each(
    lengths: &[usize],
    mut transfer: impl FnMut(usize) -> io::Result<usize>,
) -> io::Result<usize> {
    let window = vectors::stream_window(lengths.len(), |index| lengths[index]);
    let mut total = 0;
    for index in window {
        let requested = lengths[index];
        if requested == 0 {
            continue;
        }
        match transfer(index) {
            Ok(transferred) => {
                total += transferred;
                if transferred < requested {
                    break;
                }
            }
            Err(_) if total > 0 => break,
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

/// Peek across ranges: one peek fills a contiguous copy, which is then scattered, since repeated peeks would see the same bytes.
fn peek_each(fd: i32, ranges: &mut [&mut [u8]]) -> io::Result<usize> {
    let capacity = ranges.iter().map(|range| range.len()).sum();
    let mut peeked = vec![0; capacity];
    let count = sys::recv(fd, &mut peeked, true)?;
    let mut copied = 0;
    for range in ranges.iter_mut() {
        let length = range.len().min(count - copied);
        range[..length].copy_from_slice(&peeked[copied..copied + length]);
        copied += length;
    }
    Ok(count)
}

/// A stream reader bound to a Hermit selector.
pub struct HermitStreamReader<'scheduler> {
    selector: &'scheduler HermitSelector,
    fd: i32,
    pool: Option<HeapBufferPool>,
    closed: bool,
}

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the handle is closed")
}

impl HermitStreamReader<'_> {
    async fn receive(
        &mut self,
        buffer: &mut [u8],
        peek: bool,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        cancellation.check()?;
        if buffer.is_empty() || self.closed {
            return Ok(0);
        }
        let fd = self.fd;
        self.selector
            .operate(fd, sys::POLLIN, cancellation, || {
                sys::recv(fd, buffer, peek)
            })
            .await
    }
}

impl SocketStreamReader for HermitStreamReader<'_> {
    type Buffer = <HeapBufferPool as BufferPool>::Buffer;

    async fn read(&mut self, cancellation: &Cancellation) -> OperationResult<Option<Self::Buffer>> {
        let pool = match &self.pool {
            Some(pool) => pool.clone(),
            None => {
                let pool = self.selector.default_pool()?;
                self.pool = Some(pool.clone());
                pool
            }
        };
        cancellation.check()?;
        if self.closed {
            return Ok(None);
        }
        loop {
            self.selector.check_open()?;
            let mut buffer = pool.acquire(cancellation).await?;
            match sys::recv(self.fd, buffer.as_mut(), false) {
                Ok(0) => return Ok(None),
                Ok(count) => {
                    buffer.truncate(count);
                    return Ok(Some(buffer));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
            // Return the storage to the pool while idle, so that waiting connections do not hold the shared budget.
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
    ) -> OperationResult<usize> {
        self.receive(buffer, false, cancellation).await
    }

    fn try_read_into(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.closed {
            return Err(closed_error());
        }
        if buffer.is_empty() {
            return Ok(0);
        }
        sys::recv(self.fd, buffer, false)
    }

    async fn read_vectored(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.read_vectored_with_flags(buffers, SocketRecvFlags::default(), cancellation)
            .await
            .map(|result| result.bytes)
    }

    fn try_read_vectored(&mut self, buffers: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        if self.closed {
            return Err(closed_error());
        }
        let fd = self.fd;
        let lengths: Vec<usize> = buffers.iter().map(|buffer| buffer.len()).collect();
        transfer_each(&lengths, |index| sys::recv(fd, &mut buffers[index], false))
    }

    async fn read_vectored_with_flags(
        &mut self,
        buffers: &mut [IoSliceMut<'_>],
        flags: SocketRecvFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<SocketRecvResult> {
        let fd = self.fd;
        let window = vectors::stream_range(buffers);
        let buffers = &mut buffers[window];
        cancellation.check()?;
        let bytes = if self.closed || buffers.iter().all(|buffer| buffer.is_empty()) {
            0
        } else {
            self.selector
                .operate(fd, sys::POLLIN, cancellation, || {
                    if flags.peek {
                        let mut ranges: Vec<&mut [u8]> =
                            buffers.iter_mut().map(|buffer| &mut **buffer).collect();
                        peek_each(fd, &mut ranges)
                    } else {
                        let lengths: Vec<usize> =
                            buffers.iter().map(|buffer| buffer.len()).collect();
                        transfer_each(&lengths, |index| sys::recv(fd, &mut buffers[index], false))
                    }
                })
                .await?
        };
        Ok(SocketRecvResult {
            bytes,
            ..SocketRecvResult::default()
        })
    }

    async fn read_owned_vectored<Buffers: IoBufSequenceMut>(
        &mut self,
        mut buffers: Buffers,
        flags: SocketRecvFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<SocketRecvResult>, Buffers) {
        let fd = self.fd;
        let count = buffers.buffer_count();
        let result = if let Err(cancelled) = cancellation.check() {
            Err(cancelled.into())
        } else if self.closed || (0..count).all(|index| buffers.buffer(index).is_empty()) {
            Ok(0)
        } else {
            let buffers = &mut buffers;
            self.selector
                .operate(fd, sys::POLLIN, cancellation, || {
                    if flags.peek {
                        let capacity = (0..count).map(|index| buffers.buffer(index).len()).sum();
                        let mut peeked = vec![0; capacity];
                        let peeked_count = sys::recv(fd, &mut peeked, true)?;
                        let mut copied = 0;
                        for index in 0..count {
                            let range = buffers.buffer_mut(index);
                            let length = range.len().min(peeked_count - copied);
                            range[..length].copy_from_slice(&peeked[copied..copied + length]);
                            copied += length;
                        }
                        Ok(peeked_count)
                    } else {
                        let lengths: Vec<usize> = (0..count)
                            .map(|index| buffers.buffer(index).len())
                            .collect();
                        transfer_each(&lengths, |index| {
                            sys::recv(fd, buffers.buffer_mut(index), false)
                        })
                    }
                })
                .await
        };
        let result = result.map(|bytes| SocketRecvResult {
            bytes,
            ..SocketRecvResult::default()
        });
        (result, buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        Ok(())
    }
}

/// A stream writer bound to a Hermit selector.
///
/// `submit` writes the whole buffer before it returns, so `flush` has no accepted output to wait for, only an earlier submission's error to report.
pub struct HermitStreamWriter<'scheduler, B> {
    selector: &'scheduler HermitSelector,
    fd: i32,
    error: Option<io::Error>,
    closed: bool,
    _buffer: PhantomData<fn(B)>,
}

impl<B> HermitStreamWriter<'_, B> {
    async fn transmit(
        &mut self,
        buffer: &[u8],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        if self.closed {
            return Err(closed_error().into());
        }
        if let Some(error) = self.error.take() {
            return Err(error.into());
        }
        if buffer.is_empty() {
            cancellation.check()?;
            return Ok(0);
        }
        let fd = self.fd;
        self.selector
            .operate(fd, sys::POLLOUT, cancellation, || sys::send(fd, buffer))
            .await
    }
}

impl<B> HermitStreamWriter<'_, B> {
    async fn transmit_vectored(
        &mut self,
        buffers: &[IoSlice<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        if self.closed {
            return Err(closed_error().into());
        }
        if let Some(error) = self.error.take() {
            return Err(error.into());
        }
        if buffers.iter().all(|buffer| buffer.is_empty()) {
            cancellation.check()?;
            return Ok(0);
        }
        let fd = self.fd;
        self.selector
            .operate(fd, sys::POLLOUT, cancellation, || {
                let lengths: Vec<usize> = buffers.iter().map(|buffer| buffer.len()).collect();
                transfer_each(&lengths, |index| sys::send(fd, &buffers[index]))
            })
            .await
    }
}

impl<B: IoBuf> SocketStreamWriter for HermitStreamWriter<'_, B> {
    type Buffer = B;

    async fn write(
        &mut self,
        buffer: &[u8],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.transmit(buffer, cancellation).await
    }

    async fn write_vectored(
        &mut self,
        buffers: &[IoSlice<'_>],
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        self.transmit_vectored(buffers, cancellation).await
    }

    async fn submit(
        &mut self,
        buffer: B,
        cancellation: &Cancellation,
    ) -> Result<(), (OperationError, B)> {
        if self.closed {
            return Err((closed_error().into(), buffer));
        }
        if let Some(error) = self.error.take() {
            return Err((error.into(), buffer));
        }
        if let Err(cancelled) = cancellation.check() {
            return Err((cancelled.into(), buffer));
        }
        // Accepted output runs to completion or error: a transferred prefix cannot be rolled back, so cancellation governs only admission.
        let never = Cancellation::never();
        let mut written = 0;
        while written < buffer.as_ref().len() {
            match self.transmit(&buffer.as_ref()[written..], &never).await {
                Ok(0) => {
                    self.error = Some(io::ErrorKind::WriteZero.into());
                    break;
                }
                Ok(count) => written += count,
                Err(error) => {
                    self.error = Some(error.into());
                    break;
                }
            }
        }
        Ok(())
    }

    async fn flush(&mut self, cancellation: &Cancellation) -> OperationResult<()> {
        if let Some(error) = self.error.take() {
            return Err(error.into());
        }
        cancellation.check()?;
        Ok(())
    }

    async fn shutdown_write(&mut self, cancellation: &Cancellation) -> OperationResult<()> {
        self.flush(cancellation).await?;
        Ok(sys::shutdown_write(self.fd)?)
    }

    async fn write_vectored_with_flags(
        &mut self,
        buffers: &[IoSlice<'_>],
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> OperationResult<usize> {
        if flags.dont_route {
            return Err(unsupported("`dont_route`"));
        }
        self.transmit_vectored(buffers, cancellation).await
    }

    async fn write_owned_vectored<Buffers: IoBufSequence>(
        &mut self,
        mut buffers: Buffers,
        flags: SocketSendFlags,
        cancellation: &Cancellation,
    ) -> (OperationResult<usize>, Buffers) {
        if flags.dont_route {
            return (Err(unsupported("`dont_route`")), buffers);
        }
        if self.closed {
            return (Err(closed_error().into()), buffers);
        }
        if let Some(error) = self.error.take() {
            return (Err(error.into()), buffers);
        }
        let fd = self.fd;
        let count = buffers.buffer_count();
        let result = if (0..count).all(|index| buffers.buffer(index).is_empty()) {
            cancellation.check().map(|()| 0).map_err(Into::into)
        } else {
            // Sequences are `Send` but need not be `Sync`, so the future holds them exclusively.
            let buffers = &mut buffers;
            self.selector
                .operate(fd, sys::POLLOUT, cancellation, move || {
                    let lengths: Vec<usize> = (0..count)
                        .map(|index| buffers.buffer(index).len())
                        .collect();
                    transfer_each(&lengths, |index| sys::send(fd, buffers.buffer(index)))
                })
                .await
        };
        (result, buffers)
    }

    async fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        Ok(())
    }
}

// The factories name their concrete handles, which `NativeScheduler` forwards through the trait's opaque types.
#[allow(refining_impl_trait)]
impl SocketStreamReading for HermitSelector {
    fn socket_stream_reader<'scheduler>(
        &'scheduler self,
        socket: &HermitSocket,
    ) -> io::Result<HermitStreamReader<'scheduler>> {
        self.check_open()?;
        Ok(HermitStreamReader {
            selector: self,
            fd: socket.fd_for(true)?,
            pool: None,
            closed: false,
        })
    }

    fn socket_stream_reader_with_pool<'scheduler>(
        &'scheduler self,
        socket: &HermitSocket,
        pool: HeapBufferPool,
    ) -> io::Result<HermitStreamReader<'scheduler>> {
        self.check_open()?;
        Ok(HermitStreamReader {
            selector: self,
            fd: socket.fd_for(true)?,
            pool: Some(pool),
            closed: false,
        })
    }
}

#[allow(refining_impl_trait)]
impl SocketStreamWriting for HermitSelector {
    fn socket_stream_writer<'scheduler>(
        &'scheduler self,
        socket: &HermitSocket,
    ) -> io::Result<HermitStreamWriter<'scheduler, <HeapBufferPool as BufferPool>::Buffer>> {
        self.socket_stream_writer_with_buffer(socket)
    }

    fn socket_stream_writer_with_buffer<'scheduler, B: IoBuf>(
        &'scheduler self,
        socket: &HermitSocket,
    ) -> io::Result<HermitStreamWriter<'scheduler, B>> {
        self.check_open()?;
        Ok(HermitStreamWriter {
            selector: self,
            fd: socket.fd_for(true)?,
            error: None,
            closed: false,
            _buffer: PhantomData,
        })
    }
}
