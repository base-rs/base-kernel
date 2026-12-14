// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `base-scheduler-conformance` datagram and stream suites, run against `KernelSelector` in a base-kernel image over loopback, and `KernelSelector`'s own cases.
//!
//! The target aborts on panic, so each case boots on its own; see `conformance.sh`.

#![cfg(target_os = "hermit")]

use base_kernel::{KernelSocket, NativeExecutorOptions, Scheduler};
use base_scheduler::{
    Cancellation, SocketAddress, SocketBind, SocketClose, SocketDomain, SocketOpen, SocketProtocol,
    SocketType,
};

/// A fresh scheduler for each case, with two workers, so that operations and wake-ups cross between them.
fn scheduler() -> Scheduler {
    base_kernel::scheduler(NativeExecutorOptions {
        workers: 2,
        ..Default::default()
    })
    .unwrap()
}

fn run_datagram_case(test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket)) {
    let scheduler = scheduler();
    let never = Cancellation::never();
    let local: SocketAddress = "127.0.0.1:0".parse().unwrap();
    scheduler.block_on(async {
        let open = || {
            scheduler.socket_open(
                SocketDomain::Ipv4,
                SocketType::Datagram,
                Some(SocketProtocol::Udp),
                &never,
            )
        };
        let sender = open().await.unwrap();
        let receiver = open().await.unwrap();
        scheduler.socket_bind(&sender, local, &never).await.unwrap();
        scheduler
            .socket_bind(&receiver, local, &never)
            .await
            .unwrap();
        test(&scheduler, &sender, &receiver).await;
        scheduler.socket_close(sender).await.unwrap();
        scheduler.socket_close(receiver).await.unwrap();
        scheduler.shutdown().await;
    });
}

mod datagram {
    base_scheduler_conformance::socket_datagram_tests!(run: super::run_datagram_case);
}

mod datagram_poll {
    base_scheduler_conformance::socket_datagram_poll_tests!(run: super::run_datagram_case);
}

mod packet_handles {
    base_scheduler_conformance::socket_packet_io_tests!(run: super::run_datagram_case);
}

/// A fresh connected pair over loopback: the client, and the server's accepted socket.
fn run_stream_case(test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket)) {
    let scheduler = scheduler();
    scheduler.block_on(async {
        let (client, server) =
            base_scheduler_conformance::socket::stream_pair(&scheduler, SocketDomain::Ipv4).await;
        test(&scheduler, &client, &server).await;
        scheduler.socket_close(client).await.unwrap();
        scheduler.socket_close(server).await.unwrap();
        scheduler.shutdown().await;
    });
}

/// A case that makes its own sockets.
fn run_scheduler_case(test: impl AsyncFnOnce(&Scheduler)) {
    let scheduler = scheduler();
    scheduler.block_on(async {
        test(&scheduler).await;
        scheduler.shutdown().await;
    });
}

mod stream {
    base_scheduler_conformance::socket_tests!(run: super::run_stream_case);
}

mod stream_poll {
    base_scheduler_conformance::socket_poll_tests!(run: super::run_stream_case);
}

mod stream_messages {
    base_scheduler_conformance::socket_message_tests!(run: super::run_stream_case);
}

mod stream_message_poll {
    base_scheduler_conformance::socket_message_poll_tests!(run: super::run_stream_case);
}

/// The stream helpers that Native and the readiness selector run outside the generated suites.
mod stream_helpers {
    use super::*;
    use base_scheduler_conformance::{
        socket, socket_receiving, socket_resources, socket_stream_writing,
    };

    #[test]
    fn pooled_receiver() {
        run_stream_case(async |scheduler, sender, socket| {
            socket_receiving::demand_driven(scheduler, sender, socket).await;
            socket_receiving::stream(scheduler, sender, socket).await;
        });
    }

    #[test]
    fn pooled_end_of_stream() {
        run_scheduler_case(async |scheduler| socket_receiving::stream_eof(scheduler).await);
    }

    #[test]
    fn try_read() {
        run_scheduler_case(async |scheduler| socket_receiving::stream_try_read(scheduler).await);
    }

    #[test]
    fn try_read_vectored_spans_ranges() {
        run_scheduler_case(async |scheduler| {
            socket_receiving::stream_try_read_vectored_spans_ranges(scheduler).await
        });
    }

    #[test]
    fn aggregate_helpers() {
        run_stream_case(async |scheduler, sender, receiver| {
            socket::stream(scheduler, sender, receiver).await
        });
        run_stream_case(async |scheduler, sender, receiver| {
            base_scheduler_conformance::socket_messages::stream(scheduler, sender, receiver).await
        });
    }

    #[test]
    fn failed_writes_return_the_original_buffer() {
        run_scheduler_case(async |scheduler| {
            let socket = scheduler
                .socket_open(
                    SocketDomain::Ipv4,
                    SocketType::Stream,
                    None,
                    &Cancellation::never(),
                )
                .await
                .unwrap();
            assert!(
                base_scheduler::SocketStreamReading::socket_stream_reader(scheduler, &socket)
                    .is_ok()
            );
            socket::write_error(scheduler, &socket).await;
            scheduler.socket_close(socket).await.unwrap();
        });
    }

    #[test]
    fn handles_reuse_storage() {
        run_stream_case(async |scheduler, sender, receiver| {
            socket_resources::stream(scheduler, sender, receiver).await
        });
    }

    #[test]
    fn ordering() {
        run_stream_case(socket_stream_writing::ordering);
    }

    #[test]
    fn independent_progress() {
        run_stream_case(socket_stream_writing::independent_progress);
    }

    #[test]
    fn overlapped_read_write() {
        run_stream_case(socket_stream_writing::overlapped_read_write);
    }

    #[test]
    fn abandoned_admission() {
        run_stream_case(socket_stream_writing::abandoned_admission);
    }

    #[test]
    fn close_pending() {
        run_stream_case(async |scheduler, sender, _| {
            socket_stream_writing::close_pending(scheduler, sender).await
        });
    }

    #[test]
    fn shutdown_write() {
        run_stream_case(socket_stream_writing::shutdown_write);
    }

    #[test]
    fn shutdown_write_awaits_output() {
        run_stream_case(socket_stream_writing::shutdown_write_awaits_output);
    }

    #[test]
    fn bound_io() {
        run_stream_case(socket_stream_writing::bound_io);
    }

    #[test]
    fn long_gathers() {
        run_stream_case(socket_stream_writing::long_gathers);
    }

    #[test]
    fn long_scatters() {
        run_stream_case(socket_stream_writing::long_scatters);
    }
}

/// `KernelSelector`'s own behavior beyond the shared suites.
mod selector {
    use super::*;
    use base_scheduler::{SocketPacketReader, SocketPacketReading};
    use base_scheduler_native::Selector;
    use futures_lite::future::poll_once;
    use std::pin::pin;

    fn waiters(socket: &KernelSocket) -> usize {
        base_kernel_system::network::lock()
            .stack()
            .waiters(socket.udp().unwrap())
            .unwrap()
    }

    async fn bound_socket(scheduler: &Scheduler) -> KernelSocket {
        let never = Cancellation::never();
        let socket = scheduler
            .socket_open(SocketDomain::Ipv4, SocketType::Datagram, None, &never)
            .await
            .unwrap();
        scheduler
            .socket_bind(&socket, "127.0.0.1:0".parse().unwrap(), &never)
            .await
            .unwrap();
        socket
    }

    /// A read waiting when the selector closes ends with an error, rather than waiting forever.
    #[test]
    fn closing_ends_pending_reads() {
        let scheduler = scheduler();
        scheduler.block_on(async {
            let socket = bound_socket(&scheduler).await;
            let never = Cancellation::never();
            let mut reader = scheduler.socket_packet_reader(&socket).unwrap();
            let mut buffer = [0; 8];
            let mut read = pin!(reader.read_into(&mut buffer, &never));
            assert!(poll_once(read.as_mut()).await.is_none());
            scheduler.selector().close();
            assert!(read.await.is_err());
        });
    }

    /// Cancelled and abandoned reads forget the wakers they registered.
    #[test]
    fn abandoned_reads_leave_no_waiters() {
        let scheduler = scheduler();
        scheduler.block_on(async {
            let socket = bound_socket(&scheduler).await;
            let mut reader = scheduler.socket_packet_reader(&socket).unwrap();
            let mut buffer = [0; 8];
            let cancellation = Cancellation::new();
            {
                let mut read = pin!(reader.read_into(&mut buffer, &cancellation));
                assert!(poll_once(read.as_mut()).await.is_none());
                assert_eq!(waiters(&socket), 1);
                cancellation.cancel();
                assert!(read.await.is_err());
            }
            assert_eq!(waiters(&socket), 0, "after cancellation");
            {
                let never = Cancellation::never();
                let mut read = pin!(reader.read_into(&mut buffer, &never));
                assert!(poll_once(read.as_mut()).await.is_none());
                assert_eq!(waiters(&socket), 1);
            }
            assert_eq!(waiters(&socket), 0, "after being dropped");
            scheduler.socket_close(socket).await.unwrap();
            scheduler.shutdown().await;
        });
    }
}
