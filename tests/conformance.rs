//! `base-scheduler-conformance` socket suites, run against `HermitSelector` inside a Hermit image.
//!
//! Build without the `virtio-net` feature, so that Hermit uses its loopback device, and boot with `ip=127.0.0.1/8`. Hermit aborts on panic, so run one case per boot; see `conformance.sh`.

#![cfg(all(target_os = "hermit", feature = "hermit"))]

use base_kernel::{HermitSocket, NativeExecutorOptions, Scheduler};
use base_scheduler::{
    Cancellation, SocketAddress, SocketBind, SocketClose, SocketDomain, SocketOpen, SocketProtocol,
    SocketType,
};
use base_scheduler_conformance::socket;

/// A fresh scheduler for each case, with two workers so that routing between drivers is exercised.
fn scheduler() -> Scheduler {
    base_kernel::scheduler(NativeExecutorOptions {
        workers: 2,
        ..Default::default()
    })
    .unwrap()
}

fn run_stream_case(test: impl AsyncFnOnce(&Scheduler, &HermitSocket, &HermitSocket)) {
    let scheduler = scheduler();
    scheduler.block_on(async {
        let (client, server) = socket::stream_pair(&scheduler, SocketDomain::Ipv4).await;
        test(&scheduler, &client, &server).await;
        scheduler.socket_close(client).await.unwrap();
        scheduler.socket_close(server).await.unwrap();
        scheduler.shutdown().await;
    });
}

fn run_datagram_case(test: impl AsyncFnOnce(&Scheduler, &HermitSocket, &HermitSocket)) {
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

mod stream {
    base_scheduler_conformance::socket_tests!(run: super::run_stream_case);
}

mod stream_messages {
    base_scheduler_conformance::socket_message_tests!(run: super::run_stream_case);
}

mod stream_poll {
    base_scheduler_conformance::socket_poll_tests!(run: super::run_stream_case);
}

mod stream_message_poll {
    base_scheduler_conformance::socket_message_poll_tests!(run: super::run_stream_case);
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
