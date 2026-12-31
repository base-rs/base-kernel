// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Loom's model of a futex wait's giving back of an unpark, as `crate::sync::model` says.

use crate::sync::Ordering;
use crate::sync::model::{KERNEL, Thread, fails, model};
use crate::{futex, park};
use loom::sync::atomic::{AtomicBool, AtomicU64};
use loom::sync::{Arc, Mutex};
use loom::thread;

/// A futex wait gives back the unpark it may have taken (base-kernel #110), so that a park the thread meant to make after it, for a wake it had looked for before, still returns.
///
/// The waiter looks for an interrupt's flag, finds none, and so means to park for it; first it waits on a futex, as taking a contended lock would, listing itself under the bucket's lock if the futex's word is still 0. An interrupt sets the flag and unparks it; another thread sets the word and wakes the futex, taking the waiter off the list and unparking it. The wait parks, with the kernel's `futex::wait`, until it is off the list, then gives an unpark back; the waiter then parks, which must return: the interrupt's unpark came after it looked, but the wait's first park may have taken it, the thread still listed. If `give_back` is false, the wait gives nothing back, as before #110, and that park sleeps for good. Not checked: the futex's deadline, its table of buckets, and waking more than one waiter; nor the orderings the kernel's locks provide (see `crate::sync::model`).
fn futex_gives_back(give_back: bool) {
    model(6, move || {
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
    fails(
        "futex::loom::before_110_a_futex_wait_swallowed_another_s_unpark",
        || futex_gives_back(false),
    );
}
