// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Loom's models of park and unpark, and of a selector driver's waker, which relies on them, as `crate::sync::model` says.

use crate::park;
use crate::sync::model::{KERNEL, Protocol, Thread, fails, model};
use crate::sync::{AtomicU8, Ordering};
use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, AtomicUsize};
use loom::thread;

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

/// Park and unpark: a park sees what was written before every unpark, so that no wake is lost.
///
/// The parker has a notification pending from an earlier unpark, as a thread often has, from an interrupt or a futex wait's giving back; it parks until it sees a flag, which an unparker sets, relaxed, before it unparks it, and a second unparker, if `second`, unparks it too, setting nothing. Under #112's fix the park that takes a notification sees the flag set before it; before it, the parker could take the earlier notification, not see the flag, and park again with nothing to wake it. Once all are done, the thread is running or notified, and one take at most succeeds, which only checks the states as the protocol leaves them: three states hold one notification at most whatever the interleaving. Not checked: a park's deadline, and the idle loop's ending of it (`wake_parked`), which the unit tests cover; and the acquiring half of an unpark's orderings, its load and its compare-and-swap's, and a park's compare-and-swap to parked, which Loom's unpark of the parked thread orders for them, as the ready queue's lock does in the kernel (see `crate::sync::model`).
fn unparks_seen(protocol: Protocol, second: bool) {
    model(6, move || {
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
        "park::loom::before_112_a_park_missed_an_unpark_that_found_the_thread_notified",
        || unparks_seen(before_112::BOTH, false),
    );
}

#[test]
fn with_only_112_s_unpark_a_park_missed_it_with_a_second_unparker() {
    fails(
        "park::loom::with_only_112_s_unpark_a_park_missed_it_with_a_second_unparker",
        || unparks_seen(before_112::OLD_PARK, true),
    );
}

/// A selector driver's waker, as `src/selector/mod.rs` has it, which this mirrors and does not follow by itself: the waker sets `woken`, sequentially consistent, and unparks the worker's thread; the worker's turn takes `woken`, parks unless it was set, and clears it after, whatever it was. A task the waker queued, published with a release store, must be seen, the worker turning until it is.
///
/// The worker has a notification pending, from an interrupt or a futex wait's giving back. Before #112, the waker's unpark could find it and write nothing, its acquiring load of the state reading the notification before its stores of the task and `woken` were seen, and the worker's turn take that notification, miss the task, and clear `woken` after the waker set it, parking for good. The worker's look for the task is ordered after the park's acquiring compare-and-swap, which takes the notification, so its clearing store plays no part: the exposure is the waker's load passing its own store of `woken`. The memory model Loom checks, Rust's and C++'s, allows it; on hardware, x86 forbids it, the waker's store being an `xchg`, as does aarch64 without RCpc, where the unpark's `ldar` cannot pass the waker's `stlr`; with RCpc its `ldapr` can, as the kernel is built (base-kernel #112). Not checked: the selector's timers, its network shards, and Native's own queues, which stand here for the task.
fn selector_waker(protocol: Protocol) {
    model(6, move || {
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
        "park::loom::before_112_a_selector_driver_s_waker_could_be_missed",
        || selector_waker(before_112::BOTH),
    );
}
