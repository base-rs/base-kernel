// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Milestone 2's checks: threads on every CPU, blocking and waking across CPUs, timed waits, and thread lifetimes. Exits with status 1 if a check fails.
//!
//! The target aborts on panic, so a panic in any thread ends the program, as it does under Hermit.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// The hardware ID of the CPU running the caller: its x2APIC ID, or its MPIDR's affinity fields.
#[cfg(target_os = "hermit")]
fn hardware_id() -> u32 {
    base_kernel_system::arch::hardware_id()
}

/// On the host, where the example only builds, every thread is placed on the one CPU it knows of.
#[cfg(not(target_os = "hermit"))]
fn hardware_id() -> u32 {
    0
}

/// Stacks for the checks that run several threads for each CPU at once, which need little of theirs: at std's default of 1 MiB, the four sleepers per CPU alone would take the whole of `run.sh`'s default 512 MiB at 128 CPUs, as stacks are mapped as they are created.
const SMALL_STACK: usize = 128 << 10;

/// `thread::spawn` with a `SMALL_STACK`.
fn spawn_small<T: Send + 'static>(
    function: impl FnOnce() -> T + Send + 'static,
) -> thread::JoinHandle<T> {
    thread::Builder::new()
        .stack_size(SMALL_STACK)
        .spawn(function)
        .unwrap()
}

/// A futex wait keeps an unpark meant for something else, as a network shard's owner's driver waker or interrupt leaves it: the thread unparked, as they do it, then waiting on a futex, until its deadline, or until another thread wakes it, must return only at its deadline or after the wake, and still find the token as it next parks, which, with no deadline of its own, returns only for it, so that a token lost hangs the example until its boot's timeout, with no bound on the time here.
#[cfg(target_os = "hermit")]
fn unpark_kept() -> bool {
    use base_kernel_system::thread::{current, futex, scheduler};
    use base_kernel_system::time::monotonic_nanoseconds;
    use std::sync::atomic::{AtomicU32, AtomicU64};
    const MILLISECOND: u64 = 1_000_000;
    let word = Arc::new(AtomicU32::new(0));
    // When this thread last tried to wake the waiter, the try that woke it being the last.
    let sent = Arc::new(AtomicU64::new(u64::MAX));
    // Waiting until the deadline, or for a wake from this thread, `wake`, after 20 ms: the futex's result, how long it waited, when it returned, and how long the park after it took.
    let wait = |wake: bool| {
        let waiting = word.clone();
        let waiter = spawn_small(move || {
            scheduler::unpark(&current());
            let start = monotonic_nanoseconds();
            // SAFETY: An aligned word that outlives the wait.
            let result = unsafe {
                futex::wait(
                    waiting.as_ptr(),
                    0,
                    (!wake).then_some(start + 20 * MILLISECOND),
                )
            };
            let returned = monotonic_nanoseconds();
            scheduler::park(None);
            (
                result,
                returned - start,
                returned,
                monotonic_nanoseconds() - returned,
            )
        });
        // Until it wakes the waiter, or for 2 s, as a waiter whose wait returned early is no longer there to wake.
        if wake {
            thread::sleep(Duration::from_millis(20));
            let start = Instant::now();
            loop {
                sent.store(monotonic_nanoseconds(), Ordering::SeqCst);
                if futex::wake(word.as_ptr(), 1) != 0 || start.elapsed() >= Duration::from_secs(2) {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        waiter.join().unwrap()
    };
    let (timed_out, timed_out_waited, _, timed_out_parked) = wait(false);
    let (woken, _, woken_returned, woken_parked) = wait(true);
    let woken_after = woken_returned.checked_sub(sent.load(Ordering::SeqCst));
    check(
        "futex wait keeps an unpark",
        timed_out < 0
            && timed_out_waited >= 20 * MILLISECOND
            && woken == 0
            && woken_after.is_some(),
        format!(
            "timed out with {timed_out} after {} µs, then parked {} µs; woken with {woken} {}, then parked {} µs",
            timed_out_waited / 1000,
            timed_out_parked / 1000,
            woken_after.map_or("before the wake was sent".to_string(), |after| format!(
                "{} µs after the wake was sent",
                after / 1000
            )),
            woken_parked / 1000
        ),
    )
}

/// A park sees everything written before each unpark, even one that finds the thread notified already. In each round this thread is notified, and then another CPU sets a flag and unparks it again, at about the moment that it takes the first notification. If it takes that one without seeing the flag, the second must end its next park, which, with no deadline, returns only for it, so that a lost notification hangs the example until its boot's timeout, with no bound on the time here, as in `unpark_kept`.
#[cfg(target_os = "hermit")]
fn unparks_seen(cpus: usize) -> bool {
    use base_kernel_system::thread::{current, scheduler};
    const ROUNDS: usize = 100_000;
    if cpus == 1 {
        // The two threads would take turns.
        return true;
    }
    // Threads are placed on the CPUs in turn, so the one after one that is placed here is on another.
    while spawn_small(hardware_id).join().unwrap() != hardware_id() {}
    let here = hardware_id();
    let (round, flag) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let parker = current();
    let there = thread::scope(|scope| {
        let (placed, there) = mpsc::channel();
        let (round, flag, parker) = (&round, &flag, &parker);
        scope.spawn(move || {
            let there = hardware_id();
            placed.send(there).unwrap();
            // On this CPU, its spinning would keep the parker from running: none of the rounds are run.
            if there == here {
                return;
            }
            for number in 1..=ROUNDS {
                while round.load(Ordering::Acquire) < number {
                    std::hint::spin_loop();
                }
                flag.store(number, Ordering::Relaxed);
                scheduler::unpark(parker);
            }
        });
        // Received blocking, so that the other thread runs, wherever it is.
        let there = there.recv().unwrap();
        if there != here {
            for number in 1..=ROUNDS {
                scheduler::unpark(parker);
                round.store(number, Ordering::Release);
                // From no delay to more than the other CPU takes to see the round.
                for _ in 0..number % 64 {
                    std::hint::spin_loop();
                }
                while flag.load(Ordering::Relaxed) < number {
                    scheduler::park(None);
                }
            }
        }
        there
    });
    check(
        "a park sees every unpark",
        there != here,
        if there == here {
            format!(
                "the unparker was placed on this CPU, of hardware ID {here}, rather than another"
            )
        } else {
            format!("{ROUNDS} rounds, from hardware ID {there} to {here}")
        },
    )
}

fn check(name: &str, passed: bool, detail: String) -> bool {
    println!("{} {name}: {detail}", if passed { "ok  " } else { "FAIL" });
    passed
}

fn main() {
    let cpus = thread::available_parallelism().unwrap().get();
    let mut passed = true;
    println!("{cpus} CPUs");

    // Threads on every CPU creating threads at once, the case that crashes Hermit's unlocked page-table updates: first, while no stack's slot is free for reuse, so that the first threads map their stacks' pages on every CPU at once.
    let creators = cpus * 2;
    let per_creator = 200;
    let start = Instant::now();
    let total: usize = (0..creators)
        .map(|_| {
            spawn_small(move || {
                (0..per_creator)
                    .map(|index| spawn_small(move || index).join().unwrap())
                    .sum::<usize>()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .sum();
    passed &= check(
        "concurrent creation",
        total == creators * per_creator * (per_creator - 1) / 2,
        format!(
            "{} threads created by {creators} threads at once in {:?}",
            creators * per_creator,
            start.elapsed()
        ),
    );

    // Placement: one thread per CPU, each reporting where it ran.
    let places: BTreeSet<u32> = (0..cpus)
        .map(|_| thread::spawn(hardware_id))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    passed &= check(
        "placement",
        places.len() == cpus,
        format!("threads ran on {} distinct CPUs", places.len()),
    );

    // A contended mutex: futex waits and wake-ups across CPUs.
    let threads = cpus * 2;
    let increments = 50_000;
    let counter = Arc::new(Mutex::new(0usize));
    let start = Instant::now();
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let counter = counter.clone();
            spawn_small(move || {
                for _ in 0..increments {
                    *counter.lock().unwrap() += 1;
                }
            })
        })
        .collect();
    handles
        .into_iter()
        .for_each(|handle| handle.join().unwrap());
    let total = *counter.lock().unwrap();
    passed &= check(
        "mutex",
        total == threads * increments,
        format!(
            "{total} increments from {threads} threads in {:?}",
            start.elapsed()
        ),
    );

    // A channel between two threads: every message blocks and wakes.
    let (requests, receiver) = mpsc::channel::<u64>();
    let (replies, replies_receiver) = mpsc::channel::<u64>();
    let echo = thread::spawn(move || {
        for value in receiver {
            replies.send(value + 1).unwrap();
        }
    });
    let round_trips = 20_000;
    let start = Instant::now();
    let mut correct = true;
    for value in 0..round_trips {
        requests.send(value).unwrap();
        correct &= replies_receiver.recv().unwrap() == value + 1;
    }
    let elapsed = start.elapsed();
    drop(requests);
    echo.join().unwrap();
    passed &= check(
        "channel",
        correct,
        format!(
            "{round_trips} round trips, {:?} each",
            elapsed / round_trips as u32
        ),
    );

    // A condition variable's timeout, with nothing to wake it.
    let pair = (Mutex::new(false), Condvar::new());
    let start = Instant::now();
    let (_guard, result) = pair
        .1
        .wait_timeout(pair.0.lock().unwrap(), Duration::from_millis(15))
        .unwrap();
    let waited = start.elapsed();
    passed &= check(
        "condvar timeout",
        // Never early; how late depends on the host, so it is reported rather than checked.
        result.timed_out() && waited >= Duration::from_millis(15),
        format!("timed out after {waited:?} (15 ms requested)"),
    );

    // A condition variable notified from another thread.
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let notifier = {
        let pair = pair.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(5));
            *pair.0.lock().unwrap() = true;
            pair.1.notify_one();
        })
    };
    let start = Instant::now();
    let (ready, result) = pair
        .1
        .wait_timeout_while(pair.0.lock().unwrap(), Duration::from_secs(5), |ready| {
            !*ready
        })
        .unwrap();
    let ready = *ready;
    notifier.join().unwrap();
    passed &= check(
        "condvar notify",
        ready && !result.timed_out(),
        format!("woken after {:?} (notified at 5 ms)", start.elapsed()),
    );

    // Sleeping gives up the CPU: each sleeper waits, sleeping, until every sleeper has arrived, which the several sleepers sharing each CPU could not do if a sleeping thread kept its CPU. A regression hangs rather than failing a time bound.
    let sleepers = cpus * 4;
    let arrived = Arc::new(AtomicUsize::new(0));
    let start = Instant::now();
    let handles: Vec<_> = (0..sleepers)
        .map(|_| {
            let arrived = arrived.clone();
            spawn_small(move || {
                arrived.fetch_add(1, Ordering::SeqCst);
                while arrived.load(Ordering::SeqCst) < sleepers {
                    thread::sleep(Duration::from_millis(1));
                }
            })
        })
        .collect();
    handles
        .into_iter()
        .for_each(|handle| handle.join().unwrap());
    passed &= check(
        "sleeps",
        arrived.load(Ordering::SeqCst) == sleepers,
        format!(
            "{sleepers} sleeping threads waited for each other, in {:?}",
            start.elapsed()
        ),
    );

    // A barrier across every CPU, used repeatedly.
    let barrier = Arc::new(Barrier::new(cpus));
    let leaders = Arc::new(AtomicUsize::new(0));
    let rounds = 1_000;
    let start = Instant::now();
    let handles: Vec<_> = (0..cpus)
        .map(|_| {
            let (barrier, leaders) = (barrier.clone(), leaders.clone());
            thread::spawn(move || {
                for _ in 0..rounds {
                    if barrier.wait().is_leader() {
                        leaders.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })
        })
        .collect();
    handles
        .into_iter()
        .for_each(|handle| handle.join().unwrap());
    let leaders = leaders.load(Ordering::Relaxed);
    passed &= check(
        "barrier",
        leaders == rounds,
        format!(
            "{rounds} rounds across {cpus} threads in {:?}",
            start.elapsed()
        ),
    );

    // Each thread has its own thread-locals.
    thread_local!(static VALUE: Cell<usize> = const { Cell::new(0) });
    VALUE.set(1000);
    let values: Vec<usize> = (0..cpus)
        .map(|index| {
            thread::spawn(move || {
                VALUE.set(VALUE.get() + index);
                VALUE.get()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    passed &= check(
        "thread-locals",
        values == (0..cpus).collect::<Vec<_>>() && VALUE.get() == 1000,
        format!("{values:?}"),
    );

    // Many short threads, so stacks and thread-locals are reused.
    let count = 2_000;
    let start = Instant::now();
    let sum: usize = (0..count)
        .map(|index| thread::spawn(move || index).join().unwrap())
        .sum();
    let elapsed = start.elapsed();
    passed &= check(
        "lifetimes",
        sum == count * (count - 1) / 2,
        format!(
            "{count} threads spawned and joined, {:?} each",
            elapsed / count as u32
        ),
    );

    // A recursion deeper than the default 1 MiB stack allows runs on a requested 8 MiB stack.
    fn depth(level: u64) -> u64 {
        let padding = std::hint::black_box([level; 64]);
        if level == 0 {
            0
        } else {
            1 + depth(level - 1) + padding[63] - level
        }
    }
    let deep = thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| depth(3_000))
        .unwrap()
        .join()
        .unwrap();
    passed &= check(
        "large stack",
        deep == 3_000,
        format!("recursed {deep} levels"),
    );

    #[cfg(target_os = "hermit")]
    {
        passed &= unpark_kept();
        passed &= unparks_seen(cpus);
    }

    println!(
        "{}",
        if passed {
            "all checks passed"
        } else {
            "some checks FAILED"
        }
    );
    std::process::exit(if passed { 0 } else { 1 });
}
