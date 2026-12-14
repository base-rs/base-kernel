// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Bring up the network shard and answer ARP and ping for a while: `network [SECONDS]` (default 10).
//!
//! Boot with a virtio-net device and an address, for example on the tap device `bktap0` (see the readme):
//!
//! ```bash
//! BASE_KERNEL_TAP=bktap0 BASE_KERNEL_PARAMETERS="ip=10.77.0.2/24" cargo boot --release --example network -- 30
//! ```

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{Cancellation, Clock};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse().ok())
        .unwrap_or(10);
    let scheduler = base_kernel::scheduler(base_kernel::NativeExecutorOptions::default())?;
    println!(
        "network: answering for {seconds} s with {} workers.",
        scheduler.worker_count()
    );
    scheduler.block_on(async {
        scheduler
            .sleep(Duration::from_secs(seconds), &Cancellation::never())
            .await
            .expect("sleep");
    });
    println!(
        "network: {} frames received, {} answered, {} dropped.",
        base_kernel_system::shard::RECEIVED.load(Ordering::Relaxed),
        base_kernel_system::shard::ANSWERED.load(Ordering::Relaxed),
        base_kernel_system::shard::DROPPED.load(Ordering::Relaxed),
    );
    scheduler.block_on(scheduler.shutdown());
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit; it runs on our kernel.");
}
