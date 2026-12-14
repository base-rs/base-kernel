// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `base-scheduler-conformance` datagram suites, run against `KernelSelector` in a base-kernel image over loopback.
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
