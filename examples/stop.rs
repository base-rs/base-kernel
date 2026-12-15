// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Stop gracefully: wait for `SIGTERM`, which the machine's power button raises, or `SIGINT`, which Ctrl-C on the serial console raises, then shut the scheduler down and exit with the signal's number, so that `test.sh` can tell which arrived.

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{Cancellation, Clock, Signals};
    use std::time::Duration;

    let scheduler = base_kernel::scheduler(base_kernel::NativeExecutorOptions::default())?;
    // The signal cancels the program's work, and says which it was.
    let stop = Cancellation::new();
    let _cancelling = scheduler.signal_subscribe(&[2, 15], stop.clone())?;
    let (sender, received) = std::sync::mpsc::channel();
    let _recording = scheduler.signal_subscribe(&[2, 15], sender)?;
    println!("stop: waiting for a signal");
    scheduler.block_on(async {
        // Work, here a long sleep, ends when the signal cancels it.
        let slept = scheduler.sleep(Duration::from_secs(3600), &stop).await;
        assert!(slept.is_err(), "the signal cancels the sleep");
        scheduler.shutdown().await;
    });
    let signal = received
        .recv()
        .expect("the signal that cancelled the sleep");
    println!("stop: received signal {signal}; stopping");
    std::process::exit(signal);
}

#[cfg(not(target_os = "hermit"))]
fn main() {}
