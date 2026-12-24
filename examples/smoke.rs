// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Check that Native's executor, timers and shutdown run, with tasks on every CPU.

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

    // Tasks that each occupy a worker for a millisecond spread across the workers, and so across the CPUs.
    let tasks: Vec<_> = (0..scheduler.worker_count() * 8)
        .map(|_| {
            scheduler
                .spawn(async {
                    let start = std::time::Instant::now();
                    while start.elapsed() < Duration::from_millis(1) {
                        std::hint::spin_loop();
                    }
                    // The hardware ID of the CPU running this task: its x2APIC ID, or its MPIDR's affinity fields.
                    base_kernel_system::arch::hardware_id()
                })
                .expect("spawn")
        })
        .collect();
    let cpus: std::collections::BTreeSet<u32> = scheduler.block_on(async {
        let mut cpus = std::collections::BTreeSet::new();
        for task in tasks {
            cpus.insert(task.await.expect("task"));
        }
        cpus
    });
    println!("smoke: tasks ran on {} CPUs.", cpus.len());

    scheduler.block_on(scheduler.shutdown());
    println!("smoke: shut down.");
    Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit.");
}
