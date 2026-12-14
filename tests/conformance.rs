// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `base-scheduler-conformance` datagram suites, run against `KernelSelector` in a base-kernel image over loopback, and `KernelSelector`'s own cases.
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
            .waiters(socket.id())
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
