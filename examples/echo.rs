//! A TCP echo server: each connection's task returns what it reads until the peer ends its output.

#[cfg(all(target_os = "hermit", feature = "hermit"))]
fn main() -> std::io::Result<()> {
    use base_scheduler::{
        Cancellation, SocketAccept, SocketBind, SocketClose, SocketDomain, SocketListen,
        SocketLocalAddress, SocketOpen, SocketStreamReader, SocketStreamReading,
        SocketStreamWriter, SocketStreamWriting, SocketType, Spawn,
    };
    use std::{future::Future, pin::Pin, sync::Arc, task::Context};

    const PORT: u16 = 9975;

    let scheduler = Arc::new(base_kernel::scheduler(
        base_kernel::NativeExecutorOptions::default(),
    )?);
    let never = Cancellation::never();

    scheduler.block_on(async {
        let listener = scheduler
            .socket_open(SocketDomain::Ipv4, SocketType::Stream, None, &never)
            .await?;
        scheduler
            .socket_bind(&listener, ([0, 0, 0, 0], PORT).into(), &never)
            .await?;
        // Hermit pre-creates one listening smoltcp socket per backlog slot, and resets connections beyond them.
        scheduler.socket_listen(&listener, 128, &never).await?;
        println!(
            "echo: listening on {} with {} workers.",
            scheduler.socket_local_address(&listener)?,
            scheduler.worker_count()
        );

        // Dropping a task handle destroys its task, so connections are retained until they finish.
        let mut connections: Vec<Pin<Box<dyn Future<Output = _> + Send>>> = Vec::new();
        loop {
            let (socket, peer) = scheduler.socket_accept(&listener, &never).await?;
            println!("echo: accepted {peer}.");

            let task_scheduler = scheduler.clone();
            let task = scheduler
                .spawn(async move {
                    let scheduler = &*task_scheduler;
                    let never = Cancellation::never();
                    let mut reader = scheduler.socket_stream_reader(&socket)?;
                    let mut writer = scheduler.socket_stream_writer(&socket)?;
                    let mut total = 0;
                    while let Some(chunk) = reader.read(&never).await? {
                        total += chunk.as_ref().len();
                        writer
                            .submit(chunk, &never)
                            .await
                            .map_err(|(error, _)| error)?;
                    }
                    writer.shutdown_write(&never).await?;
                    reader.close().await?;
                    writer.close().await?;
                    drop((reader, writer));
                    scheduler.socket_close(socket).await?;
                    println!("echo: {peer} closed after {total} bytes.");
                    Ok::<_, std::io::Error>(())
                })
                .map_err(std::io::Error::other)?;

            let mut context = Context::from_waker(std::task::Waker::noop());
            connections.retain_mut(|task| task.as_mut().poll(&mut context).is_pending());
            connections.push(Box::pin(task));
        }
        #[allow(unreachable_code)]
        Ok::<_, std::io::Error>(())
    })
}

#[cfg(not(all(target_os = "hermit", feature = "hermit")))]
fn main() {
    eprintln!(
        "Build this example for x86_64-unknown-hermit with the `hermit` feature: it uses Hermit's sockets."
    );
}
