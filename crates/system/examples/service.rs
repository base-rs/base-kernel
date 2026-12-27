// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Check that a service is called on an idle CPU while the CPU that called it last is busy. A thread is parked on each CPU. A call, unless one of them is busy already, unparks the one on its own CPU, which that CPU runs as soon as the call returns: it spins there until the service is called again at its next deadline, and then, the service having asked to wait until woken, until it is called again once the thread has woken it. The other CPUs, idle while the call ran, which is longer than they poll, halt with no deadline of the service's to wait for: unless the CPU that ran the call hands the watch for the next deadline on before it runs the thread, nothing wakes them, and the example spins until `test.sh` gives up on it.

#[cfg(target_os = "hermit")]
fn main() {
    use base_kernel_system::thread::service::{self, Handle, Next};
    use base_kernel_system::{arch, time};
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, mpsc};
    use std::thread::Thread;

    let cpus = std::thread::available_parallelism().unwrap().get();
    assert!(cpus >= 2, "a service waits while every CPU is busy");
    let rounds = cpus * 4;
    let calls = Arc::new(AtomicUsize::new(0));
    // The hardware ID of the CPU whose thread spins, so that another CPU is left for the calls, and a thread's spurious return from `park` is told from its turn.
    let active = Arc::new(AtomicU32::new(u32::MAX));
    // Whether the next call is at the deadline while a thread spins, after which the service waits until woken.
    let armed = Arc::new(AtomicBool::new(false));
    // The count of calls as the call that unparked the spinning thread made it.
    let start = Arc::new(AtomicUsize::new(0));
    // Each CPU's thread, by the CPU's hardware ID, and the service's handle, for the threads to wake it by.
    let threads: Arc<OnceLock<Vec<(u32, Thread)>>> = Arc::new(OnceLock::new());
    let handle: Arc<OnceLock<Handle>> = Arc::new(OnceLock::new());
    let (done, finished) = mpsc::channel::<()>();
    let (placed, places) = mpsc::channel::<Option<(u32, Thread)>>();
    // Threads are placed on the CPUs in turn: one that lands on a CPU that has one already returns at once.
    let taken = Arc::new(Mutex::new(Vec::new()));
    let mut list = Vec::new();
    while list.len() < cpus {
        let (calls, active, start, handle, done, placed, taken) = (
            Arc::clone(&calls),
            Arc::clone(&active),
            Arc::clone(&start),
            Arc::clone(&handle),
            done.clone(),
            placed.clone(),
            Arc::clone(&taken),
        );
        std::thread::spawn(move || {
            let cpu = arch::hardware_id();
            {
                let mut taken = taken.lock().unwrap();
                if taken.contains(&cpu) {
                    placed.send(None).unwrap();
                    return;
                }
                taken.push(cpu);
            }
            placed.send(Some((cpu, std::thread::current()))).unwrap();
            loop {
                std::thread::park();
                if active.load(Ordering::SeqCst) != cpu {
                    continue;
                }
                let start = start.load(Ordering::SeqCst);
                for (wake, after) in [(false, start), (true, start + 1)] {
                    if wake {
                        handle.get().unwrap().wake();
                    }
                    while calls.load(Ordering::SeqCst) <= after {
                        std::hint::spin_loop();
                    }
                }
                active.store(u32::MAX, Ordering::SeqCst);
                if done.send(()).is_err() {
                    return;
                }
            }
        });
        if let Some(place) = places.recv().unwrap() {
            list.push(place);
        }
    }
    threads.set(list).unwrap_or_else(|_| unreachable!());

    let started = {
        let (calls, active, armed, start, threads) = (
            Arc::clone(&calls),
            Arc::clone(&active),
            Arc::clone(&armed),
            Arc::clone(&start),
            Arc::clone(&threads),
        );
        service::start(move || {
            // Longer than an idle CPU polls before it halts, so that the other CPUs halt while it runs.
            let end = time::monotonic_nanoseconds() + 200_000;
            while time::monotonic_nanoseconds() < end {
                std::hint::spin_loop();
            }
            let count = calls.fetch_add(1, Ordering::SeqCst) + 1;
            // At the deadline, while a thread spins: only that thread's wake brings the next call.
            if armed.swap(false, Ordering::SeqCst) {
                return Next::Woken;
            }
            let cpu = arch::hardware_id();
            if active
                .compare_exchange(u32::MAX, cpu, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                armed.store(true, Ordering::SeqCst);
                start.store(count, Ordering::SeqCst);
                let threads = threads.get().unwrap();
                let (_, thread) = threads.iter().find(|(place, _)| *place == cpu).unwrap();
                thread.unpark();
            }
            Next::At(time::monotonic_nanoseconds() + 1_000_000)
        })
        .expect("service threads")
    };
    handle.set(started).unwrap_or_else(|_| unreachable!());
    for _ in 0..rounds {
        finished.recv().unwrap();
    }
    println!(
        "service: called {rounds} times on another CPU while the CPU of its last call ran a thread, at its deadline and when woken."
    );
}

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Build this example for x86_64-unknown-hermit.");
}
