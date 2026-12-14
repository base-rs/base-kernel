// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Stream handles, until TCP arrives: every socket is a datagram socket, so the factories always fail, and the handle type has no values.

use super::KernelSelector;
use super::socket::KernelSocket;
use base_scheduler::{
    BufferPool, Cancellation, HeapBufferPool, IoBuf, IoBufSequence, IoBufSequenceMut,
    OperationError, OperationResult, SocketRecvFlags, SocketRecvResult, SocketSendFlags,
    SocketStreamReader, SocketStreamReading, SocketStreamWriter, SocketStreamWriting,
};
use std::convert::Infallible;
use std::io::{self, IoSlice, IoSliceMut};
use std::marker::PhantomData;

/// A stream handle that cannot exist: no socket is a stream socket yet.
pub struct NoStream<B>(Infallible, PhantomData<fn() -> B>);

type Lease = <HeapBufferPool as BufferPool>::Buffer;

fn not_a_stream() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "stream handles require a stream socket, and base-kernel has no TCP yet",
    )
}

impl SocketStreamReader for NoStream<Lease> {
    type Buffer = Lease;

    async fn read(&mut self, _: &Cancellation) -> OperationResult<Option<Lease>> {
        match self.0 {}
    }

    async fn read_into(&mut self, _: &mut [u8], _: &Cancellation) -> OperationResult<usize> {
        match self.0 {}
    }

    fn try_read_into(&mut self, _: &mut [u8]) -> io::Result<usize> {
        match self.0 {}
    }

    async fn read_vectored(
        &mut self,
        _: &mut [IoSliceMut<'_>],
        _: &Cancellation,
    ) -> OperationResult<usize> {
        match self.0 {}
    }

    async fn read_vectored_with_flags(
        &mut self,
        _: &mut [IoSliceMut<'_>],
        _: SocketRecvFlags,
        _: &Cancellation,
    ) -> OperationResult<SocketRecvResult> {
        match self.0 {}
    }

    async fn read_owned_vectored<Buffers: IoBufSequenceMut>(
        &mut self,
        _: Buffers,
        _: SocketRecvFlags,
        _: &Cancellation,
    ) -> (OperationResult<SocketRecvResult>, Buffers) {
        match self.0 {}
    }

    async fn close(&mut self) -> io::Result<()> {
        match self.0 {}
    }
}

impl<B: IoBuf> SocketStreamWriter for NoStream<B> {
    type Buffer = B;

    async fn write(&mut self, _: &[u8], _: &Cancellation) -> OperationResult<usize> {
        match self.0 {}
    }

    async fn write_vectored(
        &mut self,
        _: &[IoSlice<'_>],
        _: &Cancellation,
    ) -> OperationResult<usize> {
        match self.0 {}
    }

    async fn submit(&mut self, _: B, _: &Cancellation) -> Result<(), (OperationError, B)> {
        match self.0 {}
    }

    async fn flush(&mut self, _: &Cancellation) -> OperationResult<()> {
        match self.0 {}
    }

    async fn write_vectored_with_flags(
        &mut self,
        _: &[IoSlice<'_>],
        _: SocketSendFlags,
        _: &Cancellation,
    ) -> OperationResult<usize> {
        match self.0 {}
    }

    async fn write_owned_vectored<Buffers: IoBufSequence>(
        &mut self,
        _: Buffers,
        _: SocketSendFlags,
        _: &Cancellation,
    ) -> (OperationResult<usize>, Buffers) {
        match self.0 {}
    }

    async fn close(&mut self) -> io::Result<()> {
        match self.0 {}
    }
}

#[allow(refining_impl_trait)]
impl SocketStreamReading for KernelSelector {
    fn socket_stream_reader(&self, _: &KernelSocket) -> io::Result<NoStream<Lease>> {
        Err(not_a_stream())
    }

    fn socket_stream_reader_with_pool(
        &self,
        _: &KernelSocket,
        _: HeapBufferPool,
    ) -> io::Result<NoStream<Lease>> {
        Err(not_a_stream())
    }
}

#[allow(refining_impl_trait)]
impl SocketStreamWriting for KernelSelector {
    fn socket_stream_writer(&self, _: &KernelSocket) -> io::Result<NoStream<Lease>> {
        Err(not_a_stream())
    }

    fn socket_stream_writer_with_buffer<B: IoBuf>(
        &self,
        _: &KernelSocket,
    ) -> io::Result<NoStream<B>> {
        Err(not_a_stream())
    }
}
