// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Bring up the network, answer ARP and ping, and echo UDP datagrams on port 7, for a while: `network [SECONDS]` (default 10).
//!
//! Boot with a virtio-net device and an address, for example on the tap device `bktap0` (see the readme):
//!
//! ```bash
//! BASE_KERNEL_TAP=bktap0 BASE_KERNEL_PARAMETERS="ip=10.77.0.2/24" cargo boot --release --example network -- 30
//! ```

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{
        Cancellation, Clock, SocketBind, SocketDomain, SocketOpen, SocketPacketReader,
        SocketPacketReading, SocketPacketWriter, SocketPacketWriting, SocketProtocol, SocketType,
        Spawn,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse().ok())
        .unwrap_or(10);
    let scheduler = Arc::new(base_kernel::scheduler(
        base_kernel::NativeExecutorOptions::default(),
    )?);
    let echoed = Arc::new(AtomicU64::new(0));
    let stop = Cancellation::new();
    let never = Cancellation::never();
    let socket = scheduler.block_on(async {
        let socket = scheduler
            .socket_open(
                SocketDomain::Ipv4,
                SocketType::Datagram,
                Some(SocketProtocol::Udp),
                &never,
            )
            .await?;
        scheduler
            .socket_bind(&socket, "0.0.0.0:7".parse().unwrap(), &never)
            .await?;
        std::io::Result::Ok(socket)
    })?;
    // Echo each datagram to its sender, until stopped.
    let echo = {
        let (scheduler, echoed, stop) = (scheduler.clone(), echoed.clone(), stop.clone());
        scheduler.clone().spawn(async move {
            let mut reader = scheduler.socket_packet_reader(&socket).expect("reader");
            let mut writer = scheduler.socket_packet_writer(&socket).expect("writer");
            let mut buffer = vec![0; 2048];
            while let Ok(received) = reader.read_into(&mut buffer, &stop).await {
                if writer
                    .write(&buffer[..received.bytes], received.address, &stop)
                    .await
                    .is_ok()
                {
                    echoed.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    }
    .map_err(std::io::Error::other)?;
    println!(
        "network: answering and echoing UDP on port 7 for {seconds} s, with {} workers.",
        scheduler.worker_count()
    );
    scheduler.block_on(async {
        scheduler
            .sleep(Duration::from_secs(seconds), &never)
            .await
            .expect("sleep");
        stop.cancel();
        let _ = echo.await;
    });
    println!(
        "network: {} frames received, {} datagrams echoed, {} dropped.",
        base_kernel_system::network::RECEIVED.load(Ordering::Relaxed),
        echoed.load(Ordering::Relaxed),
        base_kernel_system::network::lock().stack().dropped,
    );
    scheduler.block_on(scheduler.shutdown());
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit; it runs on our kernel.");
}
