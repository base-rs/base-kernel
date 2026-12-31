// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Loom's model checks of the protocols by which threads block and are woken: every interleaving of a few threads, and every value the memory model lets each load see, within `LOOM_MAX_PREEMPTIONS` if it is set. Run with `RUSTFLAGS="--cfg loom"`, under which the crate's functions work on Loom's atomics.
//!
//! A thread is modeled as the kernel's scheduler sees it: its state word, on which the crate's functions run as the kernel's `park` and `unpark` run them, and Loom's own thread, whose park stands for switching to the idle loop and whose unpark for being made ready and run again: a parked thread blocks in Loom's park until an unpark that ended its park makes it ready. A wake lost leaves a thread blocked for good, which Loom reports as a deadlock, failing the check. What the kernel does around the protocols, its queues, timers and interrupts, is modeled as each check says, and not otherwise checked.

#![cfg(loom)]

use base_kernel_thread::{futex, idle, park};
use loom::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;
use std::process::Command;

/// Require that `model` fails, finding a deadlock: a lost wake. Loom aborts the process when a model fails, as unwinding drops its objects outside it, so the model runs in a process of its own, this test alone, which this one starts with `EXPECTED_FAILURE` set.
fn fails(test: &str, model: impl FnOnce()) {
    if std::env::var_os(EXPECTED_FAILURE).is_some() {
        return model();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(EXPECTED_FAILURE, "1")
        .env("RUST_BACKTRACE", "0")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{test} passed:\n{stderr}");
    assert!(
        stderr.contains("deadlock;"),
        "{test} failed otherwise:\n{stderr}"
    );
}

const EXPECTED_FAILURE: &str = "BASE_KERNEL_THREAD_EXPECTED_FAILURE";

/// How a model's threads unpark and mark themselves parked: the kernel's, or, to show that the checks find the lost wake it fixed, the logic before base-kernel #112.
#[derive(Clone, Copy)]
struct Protocol {
    unpark: fn(&AtomicU8) -> bool,
    try_park: fn(&AtomicU8) -> bool,
}

const KERNEL: Protocol = Protocol {
    unpark: park::unpark,
    try_park: park::try_park,
};

/// The logic before base-kernel #112, kept only to show that the checks below fail against it: an unpark that found the thread notified returned without writing, and a park whose compare-and-swap to parked failed stored running without reading.
mod before_112 {
    use super::*;

    pub(super) fn unpark(state: &AtomicU8) -> bool {
        let mut current = state.load(Ordering::Acquire);
        loop {
            let next = match current {
                park::NOTIFIED => return false,
                park::RUNNING => park::NOTIFIED,
                _ => park::RUNNING,
            };
            match state.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(park::PARKED) => return true,
                Ok(_) => return false,
                Err(actual) => current = actual,
            }
        }
    }

    pub(super) fn try_park(state: &AtomicU8) -> bool {
        match state.compare_exchange(
            park::RUNNING,
            park::PARKED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => true,
            Err(_) => {
                state.store(park::RUNNING, Ordering::Release);
                false
            }
        }
    }

    pub(super) const BOTH: Protocol = Protocol { unpark, try_park };
    /// With #112's unpark, but the old park: each half alone still loses a wake.
    pub(super) const OLD_PARK: Protocol = Protocol {
        unpark: park::unpark,
        try_park,
    };
}

/// A thread, as the kernel's scheduler sees it, with Loom's thread to block and make ready.
struct Thread {
    state: AtomicU8,
    handle: thread::Thread,
    protocol: Protocol,
}

impl Thread {
    /// The calling thread, in `state`.
    fn current(state: u8, protocol: Protocol) -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(state),
            handle: thread::current(),
            protocol,
        })
    }

    /// The kernel's `park`, without a deadline, by the calling thread, which this must be.
    fn park(&self) {
        if park::take_notification(&self.state) {
            return;
        }
        if (self.protocol.try_park)(&self.state) {
            // Switched to the idle loop, until an unpark makes it ready and the loop runs it.
            thread::park();
        }
    }

    /// The kernel's `unpark`.
    fn unpark(&self) {
        if (self.protocol.unpark)(&self.state) {
            self.handle.unpark();
        }
    }
}

/// Park and unpark: a park sees what was written before every unpark, so that no wake is lost, and a thread holds one notification at most.
///
/// The parker has a notification pending from an earlier unpark, as a thread often has, from an interrupt or a futex wait's giving back; it parks until it sees a flag, which an unparker sets, relaxed, before it unparks it, and a second unparker, if `second`, unparks it too, setting nothing. Under #112's fix the park that takes a notification sees the flag set before it; before it, the parker could take the earlier notification, not see the flag, and park again with nothing to wake it. Once all are done, the thread is running or notified, and one park at most takes a notification. Not checked: a park's deadline, and the idle loop's ending of it (`wake_parked`), which the unit tests cover.
fn unparks_seen(protocol: Protocol, second: bool) {
    loom::model(move || {
        let parker = Thread::current(park::NOTIFIED, protocol);
        let flag = Arc::new(AtomicUsize::new(0));
        let unparker = {
            let (parker, flag) = (parker.clone(), flag.clone());
            thread::spawn(move || {
                flag.store(1, Ordering::Relaxed);
                parker.unpark();
            })
        };
        let other = second.then(|| {
            let parker = parker.clone();
            thread::spawn(move || parker.unpark())
        });
        while flag.load(Ordering::Relaxed) == 0 {
            parker.park();
        }
        unparker.join().unwrap();
        if let Some(other) = other {
            other.join().unwrap();
        }
        let state = parker.state.load(Ordering::Relaxed);
        assert!(state == park::RUNNING || state == park::NOTIFIED);
        if park::take_notification(&parker.state) {
            assert!(!park::take_notification(&parker.state));
        }
    });
}

#[test]
fn a_park_sees_an_unpark_that_finds_the_thread_notified() {
    unparks_seen(KERNEL, false);
}

#[test]
fn a_park_sees_it_with_a_second_unparker() {
    unparks_seen(KERNEL, true);
}

#[test]
fn before_112_a_park_missed_an_unpark_that_found_the_thread_notified() {
    fails(
        "before_112_a_park_missed_an_unpark_that_found_the_thread_notified",
        || unparks_seen(before_112::BOTH, false),
    );
}

#[test]
fn with_only_112_s_unpark_a_park_missed_it_with_a_second_unparker() {
    fails(
        "with_only_112_s_unpark_a_park_missed_it_with_a_second_unparker",
        || unparks_seen(before_112::OLD_PARK, true),
    );
}

/// A futex wait gives back the unpark it may have taken (base-kernel #110), so that a park the thread meant to make after it, for a wake it had looked for before, still returns.
///
/// The waiter looks for an interrupt's flag, finds none, and so means to park for it; first it waits on a futex, as taking a contended lock would, listing itself under the bucket's lock if the futex's word is still 0. An interrupt sets the flag and unparks it; another thread sets the word and wakes the futex, taking the waiter off the list and unparking it. The wait parks, with the kernel's `futex::wait`, until it is off the list, then gives an unpark back; the waiter then parks, which must return: the interrupt's unpark came after it looked, but the wait's first park may have taken it, the thread still listed. If `give_back` is false, the wait gives nothing back, as before #110, and that park sleeps for good. Not checked: the futex's deadline, its table of buckets, and waking more than one waiter.
fn futex_gives_back(give_back: bool) {
    loom::model(move || {
        let waiter = Thread::current(park::RUNNING, KERNEL);
        let interrupted = Arc::new(AtomicBool::new(false));
        let word = Arc::new(AtomicU64::new(0));
        let listed = Arc::new(Mutex::new(false));
        let interrupt = {
            let (waiter, interrupted) = (waiter.clone(), interrupted.clone());
            thread::spawn(move || {
                interrupted.store(true, Ordering::Relaxed);
                waiter.unpark();
            })
        };
        let waker = {
            let (waiter, word, listed) = (waiter.clone(), word.clone(), listed.clone());
            thread::spawn(move || {
                word.store(1, Ordering::SeqCst);
                let woke = core::mem::replace(&mut *listed.lock().unwrap(), false);
                if woke {
                    waiter.unpark();
                }
            })
        };
        let seen = interrupted.load(Ordering::Relaxed);
        let waits = {
            let mut listed = listed.lock().unwrap();
            let waits = word.load(Ordering::SeqCst) == 0;
            *listed = waits;
            waits
        };
        if waits {
            futex::wait(
                || waiter.park(),
                || (!*listed.lock().unwrap()).then_some(()),
                || {
                    if give_back {
                        waiter.unpark();
                    }
                },
            );
        }
        if !seen {
            waiter.park();
        }
        interrupt.join().unwrap();
        waker.join().unwrap();
    });
}

#[test]
fn a_futex_wait_gives_back_an_unpark_it_took() {
    futex_gives_back(true);
}

#[test]
fn before_110_a_futex_wait_swallowed_another_s_unpark() {
    fails("before_110_a_futex_wait_swallowed_another_s_unpark", || {
        futex_gives_back(false)
    });
}

/// Giving a CPU work: a thread made ready on a CPU whose idle loop is about to halt interrupts it, so that it runs the thread rather than halt until another interrupt.
///
/// The idle loop, as the kernel's: under its ready queue's lock, it takes a thread, or finds none and says how it will wait (`idle::announce`), polling first, then halting; it reads its count of threads made ready under the lock too. Polling is one look at the count, as a poll whose time ran out: polling the whole while would end it sooner. Halting is Loom's park, which an interrupt ends, Loom's unpark, kept pending if it comes first, as an interrupt sent before the halt ends it at once. Another CPU makes a thread ready, under the lock, counting it, and interrupts the CPU if it found it halting (`idle::needs_interrupt`). The loop must run the thread. Not checked: waiting in MWAIT, whose monitor Loom cannot model, the timer that ends a halt for a timed wait, and the idle loop's services.
#[test]
fn a_cpu_about_to_halt_is_interrupted_for_a_thread_made_ready() {
    loom::model(|| {
        let cpu = thread::current();
        let ready = Arc::new(Mutex::new(0usize));
        let enqueued = Arc::new(AtomicU64::new(0));
        let state = Arc::new(AtomicU8::new(idle::BUSY));
        let giver = {
            let (ready, enqueued, state) = (ready.clone(), enqueued.clone(), state.clone());
            thread::spawn(move || {
                let halted = {
                    let mut ready = ready.lock().unwrap();
                    *ready += 1;
                    enqueued.fetch_add(1, Ordering::Release);
                    idle::needs_interrupt(&*state)
                };
                if halted {
                    cpu.unpark();
                }
            })
        };
        let mut polled = false;
        loop {
            let (next, count) = {
                let mut ready = ready.lock().unwrap();
                let next = *ready > 0;
                if next {
                    *ready -= 1;
                } else {
                    idle::announce(&*state, polled, false);
                }
                (next, enqueued.load(Ordering::Acquire))
            };
            if next {
                break;
            }
            if !polled {
                polled = enqueued.load(Ordering::Acquire) == count;
            } else {
                thread::park();
                polled = false;
            }
            state.store(idle::BUSY, Ordering::SeqCst);
        }
        giver.join().unwrap();
    });
}

/// A selector driver's waker, as `src/selector/mod.rs` has it, which this mirrors and does not follow by itself: the waker sets `woken`, sequentially consistent, and unparks the worker's thread; the worker's turn takes `woken`, parks unless it was set, and clears it after, whatever it was. A task the waker queued, published with a release store, must be seen, the worker turning until it is.
///
/// The worker has a notification pending, from an interrupt or a futex wait's giving back. Before #112, the waker's unpark could find it and write nothing, and the worker's turn take it and clear `woken` after the waker set it: nothing then ordered the task's store before the worker's look for it, which could miss it and park for good. The memory model Loom checks, Rust's and C++'s, allows that; on hardware, x86 forbids it, as does aarch64 when the look is `ldar`, which the worker's sequentially consistent clearing store orders, but not when it is RCpc's `ldapr`, which the store does not. Not checked: the selector's timers, its network shards, and Native's own queues, which stand here for the task.
fn selector_waker(protocol: Protocol) {
    loom::model(move || {
        let worker = Thread::current(park::NOTIFIED, protocol);
        let woken = Arc::new(AtomicBool::new(false));
        let task = Arc::new(AtomicBool::new(false));
        let waker = {
            let (worker, woken, task) = (worker.clone(), woken.clone(), task.clone());
            thread::spawn(move || {
                task.store(true, Ordering::Release);
                woken.store(true, Ordering::SeqCst);
                worker.unpark();
            })
        };
        while !task.load(Ordering::Acquire) {
            if !woken.swap(false, Ordering::SeqCst) {
                worker.park();
                woken.store(false, Ordering::SeqCst);
            }
        }
        waker.join().unwrap();
    });
}

#[test]
fn a_selector_driver_s_waker_wakes_its_worker() {
    selector_waker(KERNEL);
}

#[test]
fn before_112_a_selector_driver_s_waker_could_be_missed() {
    fails(
        "before_112_a_selector_driver_s_waker_could_be_missed",
        || selector_waker(before_112::BOTH),
    );
}
