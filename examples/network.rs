// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Bring up the network, answer ARP, neighbor discovery and pings, and echo UDP datagrams and TCP connections on port 7, over IPv4 and IPv6, for a while: `network [SECONDS] [reset=SECONDS]` (default 10), resetting the network device the second SECONDS after starting, if given, as a test of its recovery, which gVNIC's alone supports. The sockets are IPv6 ones bound to `[::]:7`, which take IPv4 too, as a dual-stack server's do.
//!
//! Boot with a virtio-net device and an address, for example on the tap device `bktap0` (see the readme):
//!
//! ```bash
//! BASE_KERNEL_TAP=bktap0 BASE_KERNEL_PARAMETERS="ip=10.77.0.2/24" cargo boot --release --example network -- 30
//! ```

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{
        Cancellation, Clock, SocketAccept, SocketBind, SocketClose, SocketDomain, SocketListen,
        SocketOpen, SocketPacketReader, SocketPacketReading, SocketPacketWriter,
        SocketPacketWriting, SocketProtocol, SocketShutdown, SocketStreamReader,
        SocketStreamReading, SocketStreamWriter, SocketStreamWriting, SocketType, Spawn,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse().ok())
        .unwrap_or(10);
    let reset_after: Option<u64> =
        std::env::args().find_map(|argument| argument.strip_prefix("reset=")?.parse().ok());
    let scheduler = Arc::new(base_kernel::scheduler(
        base_kernel::NativeExecutorOptions::default(),
    )?);
    let echoed = Arc::new(AtomicU64::new(0));
    let connections = Arc::new(AtomicU64::new(0));
    let stop = Cancellation::new();
    let never = Cancellation::never();
    let socket = scheduler.block_on(async {
        let socket = scheduler
            .socket_open(
                SocketDomain::Ipv6,
                SocketType::Datagram,
                Some(SocketProtocol::Udp),
                &never,
            )
            .await?;
        scheduler
            .socket_bind(&socket, "[::]:7".parse().unwrap(), &never)
            .await?;
        let listener = scheduler
            .socket_open(SocketDomain::Ipv6, SocketType::Stream, None, &never)
            .await?;
        scheduler
            .socket_bind(&listener, "[::]:7".parse().unwrap(), &never)
            .await?;
        scheduler.socket_listen(&listener, 128, &never).await?;
        std::io::Result::Ok((socket, listener))
    })?;
    let (socket, listener) = socket;
    // Echo each datagram to its sender, until stopped.
    let echo = {
        let (scheduler, echoed, stop) = (scheduler.clone(), echoed.clone(), stop.clone());
        scheduler.clone().spawn(async move {
            let mut reader = scheduler.socket_packet_reader(&socket).expect("reader");
            let mut writer = scheduler.socket_packet_writer(&socket).expect("writer");
            let mut buffer = vec![0; 2048];
            // A datagram not echoed is said, the first, and counted, so that a lost echo's side is known.
            let mut unechoed = 0u64;
            while let Ok(received) = reader.read_into(&mut buffer, &stop).await {
                match writer
                    .write(&buffer[..received.bytes], received.address, &stop)
                    .await
                {
                    Ok(_) => {
                        echoed.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        unechoed += 1;
                        if unechoed == 1 || unechoed.is_power_of_two() {
                            eprintln!(
                                "network: {unechoed} datagrams not echoed, the last to {:?}: {error}",
                                received.address
                            );
                        }
                    }
                }
            }
        })
    }
    .map_err(std::io::Error::other)?;
    // Echo each TCP connection's bytes back until its peer finishes, in a task of its own, whose handle the accepting task keeps: dropping a handle would end its task.
    let accept = {
        let (scheduler, connections, stop) = (scheduler.clone(), connections.clone(), stop.clone());
        scheduler.clone().spawn(async move {
            let mut tasks = Vec::new();
            while let Ok((connection, _)) = scheduler.socket_accept(&listener, &stop).await {
                connections.fetch_add(1, Ordering::Relaxed);
                let scheduler = scheduler.clone();
                let stop = stop.clone();
                let task = scheduler.clone().spawn(async move {
                    let mut reader = scheduler.socket_stream_reader(&connection).expect("reader");
                    let mut writer = scheduler.socket_stream_writer(&connection).expect("writer");
                    let mut buffer = vec![0; 64 * 1024];
                    // Why a connection ended otherwise than by its peer's finishing, said, as a reset it draws would not be.
                    'echo: loop {
                        let received = match reader.read_into(&mut buffer, &stop).await {
                            Ok(received) => received,
                            Err(error) => {
                                // Not when the program is ending, which cancels every reading.
                                if !stop.is_cancelled() {
                                    eprintln!("network: a connection's reading failed: {error}");
                                }
                                break;
                            }
                        };
                        if received == 0 {
                            let _ = scheduler
                                .socket_shutdown(&connection, std::net::Shutdown::Write)
                                .await;
                            break;
                        }
                        let mut sent = 0;
                        while sent < received {
                            match writer.write(&buffer[sent..received], &stop).await {
                                Ok(count) => sent += count,
                                Err(error) => {
                                    if !stop.is_cancelled() {
                                        eprintln!(
                                            "network: a connection's writing failed: {error}"
                                        );
                                    }
                                    break 'echo;
                                }
                            }
                        }
                    }
                    let _ = scheduler.socket_close(connection).await;
                });
                tasks.extend(task);
            }
            for task in tasks {
                let _ = task.await;
            }
        })
    }
    .map_err(std::io::Error::other)?;
    println!(
        "network: answering, and echoing UDP and TCP on port 7, for {seconds} s, with {} workers.",
        scheduler.worker_count()
    );
    // What the network has done, so far: every 30 s, for a run read before it ends, and at the end.
    let report = |when: &str| {
        let (received, forwarded) = base_kernel_system::network::received();
        println!(
            "network: {when}{} frames received, {} handed between shards, {} datagrams echoed, {} connections echoed, {} dropped, {} TCP resets for no connection.",
            received,
            forwarded,
            echoed.load(Ordering::Relaxed),
            connections.load(Ordering::Relaxed),
            (0..base_kernel_system::network::count())
                .map(|shard| base_kernel_system::network::lock(shard).stack_ref().dropped)
                .sum::<u64>(),
            (0..base_kernel_system::network::count())
                .map(|shard| base_kernel_system::network::lock(shard)
                    .stack_ref()
                    .tcp_resets())
                .sum::<u64>(),
        );
        // The shards whose queue pairs have interrupted, so that a device whose interrupts never arrive shows.
        let interrupted: Vec<String> = (0..base_kernel_system::network::count())
            .filter(|&shard| base_kernel_system::network::lock(shard).has_interrupted())
            .map(|shard| shard.to_string())
            .collect();
        println!(
            "network: {when}shards whose queue pairs have interrupted: {}.",
            if interrupted.is_empty() {
                "none".to_string()
            } else {
                interrupted.join(", ")
            }
        );
        // Each shard's queue pair, as its driver counts it, so that one that stalls shows.
        for shard in 0..base_kernel_system::network::count() {
            let statistics = base_kernel_system::network::lock(shard).statistics();
            if let Some(statistics) = statistics {
                println!(
                    "network: {when}shard {shard} sent {}, {} of them bursts, refused {}, completed {}, received {}, dropped {}.",
                    statistics.sent,
                    statistics.bursts,
                    statistics.refused,
                    statistics.completed,
                    statistics.received,
                    statistics.dropped
                );
            }
        }
    };
    // The device reset, as a test, `reset=` seconds after starting; the task's handle kept to the end, as dropping it would end it.
    let resetting = match reset_after {
        Some(after) => {
            let scheduler = scheduler.clone();
            Some(
                scheduler
                    .clone()
                    .spawn(async move {
                        let never = Cancellation::never();
                        if scheduler
                            .sleep(Duration::from_secs(after), &never)
                            .await
                            .is_ok()
                        {
                            match base_kernel_system::network::reset_device("the program asked") {
                                Ok(()) => println!(
                                    "network: the device was reset, {after} s after starting."
                                ),
                                Err(error) => {
                                    println!("network: the device could not be reset: {error}")
                                }
                            }
                        }
                    })
                    .map_err(std::io::Error::other)?,
            )
        }
        None => None,
    };
    scheduler.block_on(async {
        let mut elapsed = 0;
        while elapsed < seconds {
            let step = (seconds - elapsed).min(30);
            scheduler
                .sleep(Duration::from_secs(step), &never)
                .await
                .expect("sleep");
            elapsed += step;
            if elapsed < seconds {
                report(&format!("after {elapsed} s, "));
            }
        }
        stop.cancel();
        let _ = echo.await;
        let _ = accept.await;
    });
    report("");
    drop(resetting);
    scheduler.block_on(scheduler.shutdown());
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit; it runs on our kernel.");
}
