// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `base-scheduler-conformance` datagram, stream and address resolution suites, run against `KernelSelector` in a base-kernel image over loopback, over IPv4 and over IPv6, `KernelSelector`'s own cases, and its timers under exclusive placement.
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
        worker_count: 2,
        ..Default::default()
    })
    .unwrap()
}

fn run_datagram_case(test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket)) {
    run_datagram_case_in(SocketDomain::Ipv4, test);
}

fn run_datagram_case6(test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket)) {
    run_datagram_case_in(SocketDomain::Ipv6, test);
}

/// A fresh pair of datagram sockets of `domain`, bound to its loopback address.
fn run_datagram_case_in(
    domain: SocketDomain,
    test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket),
) {
    let scheduler = scheduler();
    let never = Cancellation::never();
    let local: SocketAddress = match domain {
        SocketDomain::Ipv4 => "127.0.0.1:0",
        SocketDomain::Ipv6 => "[::1]:0",
    }
    .parse()
    .unwrap();
    scheduler.block_on(async {
        let open = || {
            scheduler.socket_open(
                domain,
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

mod datagram6 {
    base_scheduler_conformance::socket_datagram_tests!(run: super::run_datagram_case6);
}

mod datagram_poll6 {
    base_scheduler_conformance::socket_datagram_poll_tests!(run: super::run_datagram_case6);
}

mod packet_handles6 {
    base_scheduler_conformance::socket_packet_io_tests!(run: super::run_datagram_case6);
}

/// A fresh connected pair over loopback: the client, and the server's accepted socket.
fn run_stream_case(test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket)) {
    run_stream_case_in(SocketDomain::Ipv4, test);
}

fn run_stream_case6(test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket)) {
    run_stream_case_in(SocketDomain::Ipv6, test);
}

fn run_stream_case_in(
    domain: SocketDomain,
    test: impl AsyncFnOnce(&Scheduler, &KernelSocket, &KernelSocket),
) {
    let scheduler = scheduler();
    scheduler.block_on(async {
        let (client, server) =
            base_scheduler_conformance::socket::stream_pair(&scheduler, domain).await;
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

mod stream6 {
    base_scheduler_conformance::socket_tests!(run: super::run_stream_case6);
}

mod stream_poll6 {
    base_scheduler_conformance::socket_poll_tests!(run: super::run_stream_case6);
}

mod stream_messages6 {
    base_scheduler_conformance::socket_message_tests!(run: super::run_stream_case6);
}

mod stream_message_poll6 {
    base_scheduler_conformance::socket_message_poll_tests!(run: super::run_stream_case6);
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

/// Name resolution through a resolver plugged into the selector: a table that records what reaches it, behind which the selector's own validation, services and expansion run.
mod resolution {
    use base_kernel::{Literals, NameResolver, ResolverContext, Scheduler};
    use base_scheduler::{
        AddressHints, AddressInfo, AddressResolveError, AddressResolveErrorKind, Cancellation,
        SocketProtocol, SocketType,
    };
    use base_scheduler_conformance::AddressResolutionFixture;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    const NAME: &str = "conformance.test";
    const FAILURE: &str = "failure.test";

    #[derive(Default)]
    struct Record {
        hints: Mutex<Option<AddressHints>>,
        lookups: AtomicUsize,
    }

    /// Answers `NAME` with a duplicate and both families, fails `FAILURE`, and hands the rest to `Literals`, recording every lookup.
    struct Table(Arc<Record>);

    impl NameResolver for Table {
        async fn resolve(
            &self,
            context: &ResolverContext<'_>,
            name: Option<&str>,
            hints: AddressHints,
            cancellation: &Cancellation,
        ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
            *self.0.hints.lock().unwrap() = Some(hints);
            self.0.lookups.fetch_add(1, Ordering::SeqCst);
            match name {
                Some(NAME) => Ok(Some(
                    ["10.0.0.1:0", "[fd00::2]:0", "10.0.0.1:0"]
                        .map(|address| address.parse().unwrap())
                        .to_vec(),
                )),
                Some(FAILURE) => Err(AddressResolveError {
                    kind: AddressResolveErrorKind::TemporaryFailure,
                    code: Some(42),
                    message: "table failure".into(),
                    system_error: None,
                }),
                _ => Literals.resolve(context, name, hints, cancellation).await,
            }
        }
    }

    struct Fixture {
        scheduler: Scheduler<Table>,
        record: Arc<Record>,
        expected: Vec<AddressInfo>,
    }

    impl AddressResolutionFixture for Fixture {
        type Scheduler = Scheduler<Table>;

        fn scheduler(&self) -> &Scheduler<Table> {
            &self.scheduler
        }

        fn name(&self) -> &str {
            NAME
        }

        fn service_name(&self) -> &str {
            "http"
        }

        fn expected(&self) -> &[AddressInfo] {
            &self.expected
        }

        fn failure_name(&self) -> &str {
            FAILURE
        }

        fn assert_error(&self, error: &AddressResolveError) {
            assert_eq!(error.kind, AddressResolveErrorKind::TemporaryFailure);
            assert_eq!(error.code, Some(42));
            assert_eq!(error.message, "table failure");
            assert!(error.system_error.is_none());
        }

        fn assert_hints(&self, hints: AddressHints) {
            assert_eq!(*self.record.hints.lock().unwrap(), Some(hints));
        }

        fn lookups(&self) -> usize {
            self.record.lookups.load(Ordering::SeqCst)
        }
    }

    fn run_case(test: impl AsyncFnOnce(&Fixture)) {
        let record = Arc::new(Record::default());
        let scheduler = base_kernel::scheduler_with_resolver(
            base_kernel::NativeExecutorOptions {
                worker_count: 2,
                ..Default::default()
            },
            Table(record.clone()),
        )
        .unwrap();
        // Each address, for each transport, in the table's order.
        let expected = ["10.0.0.1", "fd00::2", "10.0.0.1"]
            .into_iter()
            .flat_map(|address| {
                let address = std::net::SocketAddr::new(address.parse().unwrap(), 80);
                [
                    (SocketType::Stream, SocketProtocol::Tcp),
                    (SocketType::Datagram, SocketProtocol::Udp),
                ]
                .map(|(socket_type, protocol)| AddressInfo {
                    address,
                    socket_type,
                    protocol: Some(protocol),
                })
            })
            .collect();
        let fixture = Fixture {
            scheduler,
            record,
            expected,
        };
        fixture.scheduler.block_on(async {
            test(&fixture).await;
            fixture.scheduler.shutdown().await;
        });
    }

    mod generated {
        base_scheduler_conformance::address_resolution_tests!(run: super::run_case);
    }

    mod ipv4 {
        base_scheduler_conformance::address_resolution_ip_tests!(run: super::run_case, domain: base_scheduler::SocketDomain::Ipv4);
    }

    mod ipv6 {
        base_scheduler_conformance::address_resolution_ip_tests!(run: super::run_case, domain: base_scheduler::SocketDomain::Ipv6);
    }
}

/// Signals, raised as the power button and Ctrl-C raise them, with a subscription held throughout, so that none raised with no other subscriber stops the machine.
mod signals {
    use base_kernel::{KernelSignalSubscription, NativeExecutorOptions, Scheduler};
    use base_scheduler::{Notify, Signals};
    use base_scheduler_conformance::SignalsFixture;
    use std::sync::Arc;

    struct Ignore;

    impl Notify<i32> for Ignore {
        fn notify(&self, _: i32) {}
    }

    struct Fixture {
        scheduler: Arc<Scheduler>,
        _held: KernelSignalSubscription,
    }

    impl SignalsFixture for Fixture {
        type Signal = i32;
        type Scheduler = Scheduler;

        fn scheduler(&self) -> &Arc<Scheduler> {
            &self.scheduler
        }

        fn signals(&self) -> [i32; 2] {
            [2, 15]
        }

        fn invalid_signal(&self) -> i32 {
            9
        }

        /// Delivered before `raise` returns.
        async fn emit(&self, signal: i32) {
            base_kernel::raise(signal).unwrap();
        }
    }

    fn run_case(test: impl AsyncFnOnce(&Fixture)) {
        let scheduler = Arc::new(
            base_kernel::scheduler(NativeExecutorOptions {
                worker_count: 2,
                ..Default::default()
            })
            .unwrap(),
        );
        let held = scheduler.signal_subscribe(&[2, 15], Ignore).unwrap();
        let fixture = Fixture {
            scheduler,
            _held: held,
        };
        fixture.scheduler.block_on(async {
            test(&fixture).await;
            fixture.scheduler.shutdown().await;
        });
    }

    mod generated {
        base_scheduler_conformance::signals_tests!(run: super::run_case);
    }

    mod dispatch {
        base_scheduler_conformance::signals_dispatch_tests!(run: super::run_case);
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
        base_kernel_system::network::lock(base_kernel_system::network::UDP)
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

    /// An IPv6 socket bound to `[::]` serves IPv4 peers too, naming them by IPv4-mapped addresses, as a dual-stack socket on Linux does; an IPv4 socket sees them as they are.
    #[test]
    fn dual_stack_sockets_map_ipv4_peers() {
        use base_scheduler::{
            SocketAccept, SocketConnect, SocketListen, SocketLocalAddress, SocketPacketWriter,
            SocketPacketWriting, SocketPeerAddress,
        };
        use std::net::{Ipv4Addr, SocketAddrV6};
        let mapped = |address: SocketAddress| match address {
            SocketAddress::V4(address) => SocketAddress::V6(SocketAddrV6::new(
                address.ip().to_ipv6_mapped(),
                address.port(),
                0,
                0,
            )),
            address => address,
        };
        let scheduler = scheduler();
        let never = Cancellation::never();
        scheduler.block_on(async {
            // TCP: an IPv6 listener accepts an IPv4 client.
            let listener = scheduler
                .socket_open(SocketDomain::Ipv6, SocketType::Stream, None, &never)
                .await
                .unwrap();
            scheduler
                .socket_bind(&listener, "[::]:0".parse().unwrap(), &never)
                .await
                .unwrap();
            scheduler.socket_listen(&listener, 4, &never).await.unwrap();
            let SocketAddress::V6(listening) = scheduler.socket_local_address(&listener).unwrap()
            else {
                panic!("an IPv6 socket's address is IPv6");
            };
            let client = scheduler
                .socket_open(SocketDomain::Ipv4, SocketType::Stream, None, &never)
                .await
                .unwrap();
            let server_address = SocketAddress::V4(std::net::SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                listening.port(),
            ));
            scheduler
                .socket_connect(&client, server_address, &never)
                .await
                .unwrap();
            let (server, peer) = scheduler.socket_accept(&listener, &never).await.unwrap();
            let client_address = scheduler.socket_local_address(&client).unwrap();
            assert!(client_address.is_ipv4());
            assert_eq!(peer, mapped(client_address));
            assert_eq!(
                scheduler.socket_peer_address(&server).unwrap(),
                mapped(client_address)
            );
            assert_eq!(
                scheduler.socket_local_address(&server).unwrap(),
                mapped(server_address)
            );
            assert_eq!(
                scheduler.socket_peer_address(&client).unwrap(),
                server_address
            );
            // UDP: an IPv6 socket hears an IPv4 one, and answers it at the mapped address.
            let six = scheduler
                .socket_open(SocketDomain::Ipv6, SocketType::Datagram, None, &never)
                .await
                .unwrap();
            scheduler
                .socket_bind(&six, "[::]:0".parse().unwrap(), &never)
                .await
                .unwrap();
            let four = scheduler
                .socket_open(SocketDomain::Ipv4, SocketType::Datagram, None, &never)
                .await
                .unwrap();
            let SocketAddress::V6(hearing) = scheduler.socket_local_address(&six).unwrap() else {
                panic!("an IPv6 socket's address is IPv6");
            };
            let to_six = SocketAddress::V4(std::net::SocketAddrV4::new(
                Ipv4Addr::LOCALHOST,
                hearing.port(),
            ));
            let mut writer = scheduler.socket_packet_writer(&four).unwrap();
            writer.write(b"four", Some(to_six), &never).await.unwrap();
            // Sending bound it, to IPv4's wildcard, not IPv6's.
            let from_four = scheduler.socket_local_address(&four).unwrap();
            assert!(from_four.is_ipv4());
            let mut reader = scheduler.socket_packet_reader(&six).unwrap();
            let mut buffer = [0; 8];
            let received = reader.read_into(&mut buffer, &never).await.unwrap();
            assert_eq!(&buffer[..received.bytes], b"four");
            let sender = received.address.unwrap();
            assert_eq!(
                sender,
                mapped(SocketAddress::V4(std::net::SocketAddrV4::new(
                    Ipv4Addr::LOCALHOST,
                    from_four.port()
                )))
            );
            let mut answering = scheduler.socket_packet_writer(&six).unwrap();
            answering.write(b"six", Some(sender), &never).await.unwrap();
            let mut hearing = scheduler.socket_packet_reader(&four).unwrap();
            let received = hearing.read_into(&mut buffer, &never).await.unwrap();
            assert_eq!(&buffer[..received.bytes], b"six");
            assert_eq!(received.address, Some(to_six));
            for socket in [listener, client, server, six, four] {
                scheduler.socket_close(socket).await.unwrap();
            }
            scheduler.shutdown().await;
        });
    }

    /// Addresses of the other family are refused, rather than taken for something else.
    #[test]
    fn refuses_addresses_of_the_other_family() {
        use base_scheduler::SocketConnect;
        let scheduler = scheduler();
        let never = Cancellation::never();
        scheduler.block_on(async {
            for (domain, kind, address) in [
                (SocketDomain::Ipv4, SocketType::Datagram, "[::1]:7"),
                (SocketDomain::Ipv6, SocketType::Datagram, "127.0.0.1:7"),
                (SocketDomain::Ipv4, SocketType::Stream, "[::1]:7"),
            ] {
                let socket = scheduler
                    .socket_open(domain, kind, None, &never)
                    .await
                    .unwrap();
                let error = scheduler
                    .socket_bind(&socket, address.parse().unwrap(), &never)
                    .await
                    .unwrap_err();
                assert_eq!(
                    std::io::Error::from(error).kind(),
                    std::io::ErrorKind::InvalidInput,
                    "{address}"
                );
                if kind == SocketType::Stream {
                    let error = scheduler
                        .socket_connect(&socket, address.parse().unwrap(), &never)
                        .await
                        .unwrap_err();
                    assert_eq!(
                        std::io::Error::from(error).kind(),
                        std::io::ErrorKind::InvalidInput
                    );
                }
                scheduler.socket_close(socket).await.unwrap();
            }
            scheduler.shutdown().await;
        });
    }

    /// A TCP socket bound to a port moves to that port's shard, with the handles made before, and a listener takes the connections that arrive in every shard until it closes in all of them.
    #[test]
    fn binds_ports_in_their_shards_and_listens_in_every_shard() {
        use base_scheduler::{
            SocketAccept, SocketConnect, SocketListen, SocketLocalAddress, SocketStreamReader,
            SocketStreamReading, SocketStreamWriter, SocketStreamWriting,
        };
        use std::net::{Ipv4Addr, SocketAddrV4};
        let scheduler = scheduler();
        let never = Cancellation::never();
        let shards = base_kernel_system::network::count();
        // A port in `shard`, from those above `start`.
        let port = |start: u16, shard: usize| {
            let port = (start..)
                .find(|port| usize::from(*port) % shards == shard)
                .unwrap();
            SocketAddress::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        };
        scheduler.block_on(async {
            let open =
                || scheduler.socket_open(SocketDomain::Ipv4, SocketType::Stream, None, &never);
            let listener = open().await.unwrap();
            scheduler
                .socket_bind(&listener, "127.0.0.1:0".parse().unwrap(), &never)
                .await
                .unwrap();
            scheduler
                .socket_listen(&listener, 16, &never)
                .await
                .unwrap();
            let address = scheduler.socket_local_address(&listener).unwrap();
            let mut clients = Vec::new();
            for shard in 0..shards {
                let client = open().await.unwrap();
                let mut writer = scheduler.socket_stream_writer(&client).unwrap();
                scheduler
                    .socket_bind(&client, port(41_000, shard), &never)
                    .await
                    .unwrap();
                assert_eq!(client.tcp().unwrap().0, shard, "bound in its port's shard");
                scheduler
                    .socket_connect(&client, address, &never)
                    .await
                    .unwrap();
                assert_eq!(writer.write(&[shard as u8], &never).await.unwrap(), 1);
                clients.push(client);
            }
            let mut accepted = Vec::new();
            for _ in 0..shards {
                let (server, _) = scheduler.socket_accept(&listener, &never).await.unwrap();
                let mut reader = scheduler.socket_stream_reader(&server).unwrap();
                let mut shard = [0];
                assert_eq!(reader.read_into(&mut shard, &never).await.unwrap(), 1);
                assert_eq!(
                    server.tcp().unwrap().0,
                    usize::from(shard[0]),
                    "accepted in the shard the connection started in"
                );
                accepted.push(shard[0]);
                scheduler.socket_close(server).await.unwrap();
            }
            accepted.sort_unstable();
            assert_eq!(accepted, (0..shards as u8).collect::<Vec<_>>());
            scheduler.socket_close(listener).await.unwrap();
            for shard in 0..shards {
                let client = open().await.unwrap();
                scheduler
                    .socket_bind(&client, port(42_000, shard), &never)
                    .await
                    .unwrap();
                let refused = scheduler.socket_connect(&client, address, &never).await;
                assert_eq!(
                    refused.map_err(|error| std::io::Error::from(error).kind()),
                    Err(std::io::ErrorKind::ConnectionRefused),
                    "closed in shard {shard} too"
                );
                scheduler.socket_close(client).await.unwrap();
            }
            for client in clients {
                scheduler.socket_close(client).await.unwrap();
            }
            scheduler.shutdown().await;
        });
    }

    /// TCP options read back as set; move with a socket that binding sends to another shard; reach a listener's copies in every shard, whether set before `listen` or after; and are taken by the connections they accept.
    #[test]
    fn options_follow_sockets_to_their_shards_and_connections() {
        use base_scheduler::{
            OperationError, SocketAccept, SocketConnect, SocketGetOption, SocketKeepalive,
            SocketListen, SocketLocalAddress, SocketSetOption, TcpNoDelay,
        };
        use std::net::{Ipv4Addr, SocketAddrV4};
        let scheduler = scheduler();
        let never = Cancellation::never();
        let cancelled = Cancellation::new();
        cancelled.cancel();
        let shards = base_kernel_system::network::count();
        let port = |start: u16, shard: usize| {
            let port = (start..)
                .find(|port| usize::from(*port) % shards == shard)
                .unwrap();
            SocketAddress::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        };
        scheduler.block_on(async {
            let open =
                || scheduler.socket_open(SocketDomain::Ipv4, SocketType::Stream, None, &never);
            let get = async |socket: &KernelSocket| {
                (
                    scheduler
                        .socket_get_option(socket, SocketKeepalive, &never)
                        .await
                        .unwrap(),
                    scheduler
                        .socket_get_option(socket, TcpNoDelay, &never)
                        .await
                        .unwrap(),
                )
            };
            let listener = open().await.unwrap();
            assert_eq!(get(&listener).await, (false, false));
            scheduler
                .socket_set_option(&listener, SocketKeepalive, true, &never)
                .await
                .unwrap();
            assert_eq!(get(&listener).await, (true, false));
            scheduler
                .socket_bind(&listener, "127.0.0.1:0".parse().unwrap(), &never)
                .await
                .unwrap();
            scheduler
                .socket_listen(&listener, 16, &never)
                .await
                .unwrap();
            scheduler
                .socket_set_option(&listener, TcpNoDelay, true, &never)
                .await
                .unwrap();
            let address = scheduler.socket_local_address(&listener).unwrap();
            for shard in 0..shards {
                // Set before binding, in whichever shard the socket opened in, then bound in `shard`'s.
                let client = open().await.unwrap();
                scheduler
                    .socket_set_option(&client, SocketKeepalive, true, &never)
                    .await
                    .unwrap();
                scheduler
                    .socket_bind(&client, port(42_000, shard), &never)
                    .await
                    .unwrap();
                assert_eq!(client.tcp().unwrap().0, shard);
                assert_eq!(get(&client).await, (true, false));
                scheduler
                    .socket_connect(&client, address, &never)
                    .await
                    .unwrap();
                let (server, _) = scheduler.socket_accept(&listener, &never).await.unwrap();
                assert_eq!(
                    server.tcp().unwrap().0,
                    shard,
                    "accepted in the client's shard"
                );
                assert_eq!(get(&server).await, (true, true), "taken from the listener");
                scheduler
                    .socket_set_option(&server, SocketKeepalive, false, &never)
                    .await
                    .unwrap();
                assert_eq!(get(&server).await, (false, true));
                scheduler.socket_close(server).await.unwrap();
                scheduler.socket_close(client).await.unwrap();
            }
            // Cancelled before they start, they do nothing; and a datagram socket has no TCP options.
            assert!(matches!(
                scheduler
                    .socket_set_option(&listener, SocketKeepalive, false, &cancelled)
                    .await,
                Err(OperationError::Cancelled(_))
            ));
            assert!(matches!(
                scheduler
                    .socket_get_option(&listener, SocketKeepalive, &cancelled)
                    .await,
                Err(OperationError::Cancelled(_))
            ));
            assert_eq!(get(&listener).await, (true, true));
            let datagram = bound_socket(&scheduler).await;
            assert!(
                scheduler
                    .socket_get_option(&datagram, SocketKeepalive, &never)
                    .await
                    .is_err()
            );
            scheduler.socket_close(datagram).await.unwrap();
            scheduler.socket_close(listener).await.unwrap();
            scheduler.shutdown().await;
        });
    }
}

/// Exclusive placement's selector timers: a task that waits on one, as a resolver's exchange does, is woken by its own worker's turn, and so stays on that worker, though the other workers' turns come after it is due while that worker is held; and a timer of the root future's fires, though a held worker's is overdue.
mod placement {
    use super::*;
    use base_kernel::{NameResolver, ResolverContext, TaskPlacement};
    use base_kernel_system::time::monotonic_nanoseconds;
    use base_scheduler::{
        AddressHints, AddressResolution, AddressResolveError, AddressService, SocketLocalAddress,
        SocketProtocol,
    };
    use std::future::poll_fn;
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    const WORKERS: usize = 4;
    /// The name whose lookup says when its exchange began, once it first waits.
    const PROBE: &str = "probe.test";

    /// A round's server, which never answers, its exchanges' timeout, and where the probe says when its exchange began.
    type Round = (SocketAddr, Duration, mpsc::Sender<u64>);

    /// Resolves every name, after waiting out an exchange with the round's server, on the selector's timers.
    struct Silent(Arc<Mutex<Option<Round>>>);

    impl NameResolver for Silent {
        async fn resolve(
            &self,
            context: &ResolverContext<'_>,
            name: Option<&str>,
            _: AddressHints,
            cancellation: &Cancellation,
        ) -> Result<Option<Vec<SocketAddr>>, AddressResolveError> {
            let (server, timeout, began) = self.0.lock().unwrap().clone().unwrap();
            let network = context.network().unwrap();
            let queries = [vec![0]];
            // No later than the exchange computes its deadline from.
            let start = monotonic_nanoseconds();
            let mut exchange = network.exchange(server, &queries, &|_| 0, timeout, cancellation);
            let mut first = true;
            let gathered = poll_fn(|context| {
                let polled = exchange.as_mut().poll(context);
                if std::mem::take(&mut first) && polled.is_pending() && name == Some(PROBE) {
                    began.send(start).unwrap();
                }
                polled
            })
            .await
            .unwrap();
            assert!(gathered.is_empty(), "the server never answers");
            Ok(Some(vec!["127.0.0.1:0".parse().unwrap()]))
        }
    }

    /// Fail at once if the kernel parameters override the exclusive placement these cases ask for, which they would otherwise fail under for want of it, misleadingly.
    fn require_exclusive() {
        let placement = base_kernel_system::parameters()
            .filter_map(|word| word.strip_prefix(b"placement="))
            .last();
        if let Some(value) = placement
            && value != b"exclusive"
        {
            panic!(
                "this case needs exclusive placement; placement={} overrides it",
                String::from_utf8_lossy(value)
            );
        }
    }

    /// A scheduler of `WORKERS` workers under exclusive placement, resolving through `Silent` with `round`.
    fn exclusive(round: &Arc<Mutex<Option<Round>>>) -> Arc<Scheduler<Silent>> {
        require_exclusive();
        Arc::new(
            base_kernel::scheduler_with_resolver(
                NativeExecutorOptions {
                    worker_count: WORKERS,
                    placement: TaskPlacement::Exclusive,
                    ..Default::default()
                },
                Silent(round.clone()),
            )
            .unwrap(),
        )
    }

    /// A datagram socket on loopback that never answers, as the rounds' server, and its address.
    async fn silent_server(
        scheduler: &Scheduler<Silent>,
    ) -> (base_kernel::KernelSocket, SocketAddr) {
        let never = Cancellation::never();
        let server = scheduler
            .socket_open(
                SocketDomain::Ipv4,
                SocketType::Datagram,
                Some(SocketProtocol::Udp),
                &never,
            )
            .await
            .unwrap();
        scheduler
            .socket_bind(&server, "127.0.0.1:0".parse().unwrap(), &never)
            .await
            .unwrap();
        let address = scheduler.socket_local_address(&server).unwrap();
        (server, address)
    }

    /// Resolve `name`, through `Silent`, on the calling task.
    async fn resolve(scheduler: &Scheduler<Silent>, name: &str) {
        scheduler
            .address_resolve(
                Some(name),
                AddressService::Port(0),
                AddressHints::default(),
                &Cancellation::never(),
            )
            .await
            .unwrap();
    }

    /// For each worker: a probe spawned on it waits on a selector timer, and the worker is held, from before the probe's deadline, until every other worker has fired a timer of its own that is due no earlier. A turn that fired any of those, firing every timer due, would have fired the probe's, and moved it to the worker that turned; a turn of its own worker's alone fires it. A round whose hold began only after the probe's deadline shows nothing, and is run again with twice the timeout.
    #[test]
    fn selector_timers_wake_tasks_on_their_own_workers() {
        let round = Arc::new(Mutex::new(None));
        let scheduler = exclusive(&round);
        scheduler.block_on(async {
            let (server, address) = silent_server(&scheduler).await;
            for worker in 0..WORKERS {
                let mut timeout = Duration::from_millis(20);
                loop {
                    let (began_sender, began) = mpsc::channel();
                    *round.lock().unwrap() = Some((address, timeout, began_sender));
                    let probe = {
                        let scheduler = scheduler.clone();
                        scheduler.clone().spawn_on_worker(worker, async move {
                            resolve(&scheduler, PROBE).await;
                            scheduler.current_worker()
                        })
                    }
                    .unwrap();
                    // Blocking the root's thread, which is no worker.
                    let deadline = began.recv().unwrap() + timeout.as_nanos() as u64;
                    let (done_sender, done) = mpsc::channel();
                    // Blocks its worker's thread, so that the worker turns no more until it returns.
                    let hold = scheduler
                        .spawn_on_worker(worker, async move {
                            let held = monotonic_nanoseconds() < deadline;
                            for _ in 1..WORKERS {
                                done.recv().unwrap();
                            }
                            held
                        })
                        .unwrap();
                    // Begun after the probe's exchange, so due no earlier.
                    let others: Vec<_> = (0..WORKERS)
                        .filter(|&other| other != worker)
                        .map(|other| {
                            let scheduler = scheduler.clone();
                            let done = done_sender.clone();
                            scheduler
                                .clone()
                                .spawn_on_worker(other, async move {
                                    resolve(&scheduler, "other.test").await;
                                    done.send(()).unwrap();
                                })
                                .unwrap()
                        })
                        .collect();
                    for other in others {
                        other.await.unwrap();
                    }
                    let held = hold.await.unwrap();
                    assert_eq!(
                        probe.await.unwrap(),
                        Some(worker),
                        "the probe's timer moved it from worker {worker}"
                    );
                    if held {
                        break;
                    }
                    timeout *= 2;
                }
            }
            scheduler.socket_close(server).await.unwrap();
            scheduler.shutdown().await;
        });
    }

    /// A worker is held, from before its probe's timer is due, until the root future, which no worker runs, has looked a name up, waiting out its exchange on a selector timer of its own, registered once the probe's is overdue and the other drivers have parked again: they must fire the root's, though the probe's, which none of them fires, is earlier. Were the root's timer left waiting behind the probe's, the worker would be held for good, and the case would never finish. A round whose hold began only after the probe's deadline shows nothing, and is run again with twice the timeout.
    #[test]
    fn a_root_future_s_timer_fires_while_a_held_worker_s_timer_is_overdue() {
        let round = Arc::new(Mutex::new(None));
        let scheduler = exclusive(&round);
        scheduler.block_on(async {
            let (server, address) = silent_server(&scheduler).await;
            let worker = 1;
            let mut timeout = Duration::from_millis(20);
            loop {
                let (began_sender, began) = mpsc::channel();
                *round.lock().unwrap() = Some((address, timeout, began_sender));
                let probe = {
                    let scheduler = scheduler.clone();
                    scheduler.clone().spawn_on_worker(worker, async move {
                        resolve(&scheduler, PROBE).await;
                        scheduler.current_worker()
                    })
                }
                .unwrap();
                // Blocking the root's thread, which is no worker.
                let deadline = began.recv().unwrap() + timeout.as_nanos() as u64;
                let (started_sender, started) = mpsc::channel();
                let (release, released) = mpsc::channel::<()>();
                // Blocks its worker's thread, so that the worker turns no more until the root releases it.
                let hold = scheduler
                    .spawn_on_worker(worker, async move {
                        started_sender
                            .send(monotonic_nanoseconds() < deadline)
                            .unwrap();
                        released.recv().unwrap();
                    })
                    .unwrap();
                let held = started.recv().unwrap();
                if held {
                    // Past the probe's deadline, by enough that the other drivers have woken for it, found it not theirs, and parked again.
                    while monotonic_nanoseconds() < deadline + 50_000_000 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    resolve(&scheduler, "root.test").await;
                }
                release.send(()).unwrap();
                hold.await.unwrap();
                assert_eq!(probe.await.unwrap(), Some(worker));
                if held {
                    break;
                }
                timeout *= 2;
            }
            scheduler.socket_close(server).await.unwrap();
            scheduler.shutdown().await;
        });
    }
}
