// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Check that Native's stall rescue reaches a worker stuck on any CPU: a task on each CPU in turn registers a timer on its own worker, then spins, never returning from its poll, until the timer's waker runs. While its worker is stuck in that poll, only stall rescue, from another CPU, can fire the timer: the example ends only if every stall is rescued, and otherwise spins until `test.sh` gives up on it.

#[cfg(target_os = "hermit")]
fn main() -> std::io::Result<()> {
    use base_scheduler::{Cancellation, Clock, Spawn};
    use std::collections::BTreeSet;
    use std::future::Future;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Wake, Waker};
    use std::time::Duration;

    /// A waker that only records that it ran.
    struct Fired(AtomicBool);
    impl Wake for Fired {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let scheduler = Arc::new(base_kernel::scheduler(
        base_kernel::NativeExecutorOptions::default(),
    )?);
    let workers = scheduler.worker_count();
    println!("rescue: {workers} native workers.");
    let mut rescued = BTreeSet::new();
    // One stall at a time, so that other CPUs are idle to rescue it. Tasks are placed on the workers in turn, so successive stalls are on successive workers, unless an idle worker takes a task before it runs: then a later one looks again.
    while rescued.len() < workers {
        let owned = Arc::clone(&scheduler);
        let task = scheduler
            .spawn(async move {
                let fired = Arc::new(Fired(AtomicBool::new(false)));
                let waker = Waker::from(Arc::clone(&fired));
                // Polled here, the sleep registers its timer on this task's worker.
                let never = Cancellation::never();
                let mut sleep = std::pin::pin!(owned.sleep(Duration::from_millis(1), &never));
                assert!(
                    sleep
                        .as_mut()
                        .poll(&mut Context::from_waker(&waker))
                        .is_pending()
                );
                while !fired.0.load(Ordering::SeqCst) {
                    std::hint::spin_loop();
                }
                // The hardware ID of the CPU whose worker was stuck.
                base_kernel_system::arch::hardware_id()
            })
            .expect("spawn");
        if rescued.insert(scheduler.block_on(task).expect("task")) {
            println!("rescue: stalls on {} CPUs rescued.", rescued.len());
        }
    }
    scheduler.block_on(scheduler.shutdown());
    println!("rescue: shut down.");
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit.");
}
