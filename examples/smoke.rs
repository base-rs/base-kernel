//! Check that Native's executor, timers and shutdown run on Hermit.

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{Cancellation, Clock, Spawn};
    use std::time::Duration;

    let scheduler = base_kernel::scheduler(base_kernel::NativeExecutorOptions::default())?;
    println!("smoke: {} native workers.", scheduler.worker_count());

    let started = scheduler.now();
    let task = scheduler
        .spawn(async { (1..=10u64).sum::<u64>() })
        .expect("spawn");
    let sum = scheduler.block_on(async {
        scheduler
            .sleep(Duration::from_millis(20), &Cancellation::never())
            .await
            .expect("sleep");
        task.await.expect("task")
    });
    println!(
        "smoke: task returned {sum} after {:?}.",
        scheduler.now() - started
    );

    scheduler.block_on(scheduler.shutdown());
    println!("smoke: shut down.");
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit.");
}
