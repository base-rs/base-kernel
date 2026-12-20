// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `KernelSelector` in an image built without IPv4 (`--no-default-features --features all-platforms`): IPv4's sockets and IPv4-mapped addresses are refused as unsupported, and IPv6 works over loopback. In an image with IPv4, this target is empty; `test.sh` boots it without.

#![cfg(all(target_os = "hermit", not(feature = "ipv4")))]

use base_kernel::NativeExecutorOptions;
use base_scheduler::{
    Cancellation, SocketClose, SocketDomain, SocketOpen, SocketPacketReader, SocketPacketReading,
    SocketPacketWriter, SocketPacketWriting, SocketType,
};
use base_scheduler::{SocketBind, SocketConnect, SocketLocalAddress};
use std::io::ErrorKind;

#[test]
fn refuses_ipv4_and_serves_ipv6() {
    let scheduler = base_kernel::scheduler(NativeExecutorOptions::default()).unwrap();
    let never = Cancellation::never();
    scheduler.block_on(async {
        // No IPv4 socket of either kind.
        for kind in [SocketType::Stream, SocketType::Datagram] {
            let error = scheduler
                .socket_open(SocketDomain::Ipv4, kind, None, &never)
                .await
                .err()
                .expect("an IPv4 socket");
            assert_eq!(std::io::Error::from(error).kind(), ErrorKind::Unsupported);
        }
        // An IPv6 socket reaches no IPv4 peer by its mapped address.
        let socket = scheduler
            .socket_open(SocketDomain::Ipv6, SocketType::Datagram, None, &never)
            .await
            .unwrap();
        scheduler
            .socket_bind(&socket, "[::1]:0".parse().unwrap(), &never)
            .await
            .unwrap();
        let mut writer = scheduler.socket_packet_writer(&socket).unwrap();
        let mapped = "[::ffff:127.0.0.1]:7".parse().unwrap();
        let error = writer.write(b"x", Some(mapped), &never).await.unwrap_err();
        assert_eq!(std::io::Error::from(error).kind(), ErrorKind::Unsupported);
        let stream = scheduler
            .socket_open(SocketDomain::Ipv6, SocketType::Stream, None, &never)
            .await
            .unwrap();
        let error = scheduler
            .socket_connect(&stream, mapped, &never)
            .await
            .unwrap_err();
        assert_eq!(std::io::Error::from(error).kind(), ErrorKind::Unsupported);
        // But IPv6 over loopback works: a datagram to itself.
        let itself = scheduler.socket_local_address(&socket).unwrap();
        writer.write(b"six", Some(itself), &never).await.unwrap();
        let mut reader = scheduler.socket_packet_reader(&socket).unwrap();
        let mut buffer = [0; 8];
        let received = reader.read_into(&mut buffer, &never).await.unwrap();
        assert_eq!(&buffer[..received.bytes], b"six");
        assert_eq!(received.address, Some(itself));
        scheduler.socket_close(stream).await.unwrap();
        scheduler.socket_close(socket).await.unwrap();
        scheduler.shutdown().await;
    });
}
