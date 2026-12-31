// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Loom's model of a halting CPU's interrupt, as `crate::sync::model` says.

use crate::idle;
use crate::sync::model::{fails, model};
use crate::sync::{AtomicBool, AtomicU8, Ordering};
use loom::sync::atomic::AtomicU64;
use loom::sync::{Arc, Mutex};
use loom::thread;

/// Giving a CPU work: a thread made ready on a CPU whose idle loop is about to halt interrupts it, so that it runs the thread rather than halt until another interrupt.
///
/// The idle loop, as the kernel's: under its ready queue's lock, it takes a thread, or finds none and says how it will wait (`idle::announce`), polling first, then halting; it reads its count of threads made ready under the lock too. Polling is one look at the count, as a poll whose time ran out: polling the whole while would end it sooner. Halting is Loom's park, which an interrupt ends, Loom's unpark, kept pending if it comes first, as an interrupt sent before the halt ends it at once. Another CPU makes a thread ready, under the lock, counting it, and interrupts the CPU if it found it halting (`idle::needs_interrupt`). The loop must run the thread. Not checked: waiting in MWAIT, whose monitor Loom cannot model, the timer that ends a halt for a timed wait, and the idle loop's services; and the idle state's sequentially consistent ordering, which the lock orders here whatever it is, as it does in the kernel (see `crate::sync::model`).
#[test]
fn a_cpu_about_to_halt_is_interrupted_for_a_thread_made_ready() {
    model(6, || {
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

/// How a CPU's idle loop about to halt looks at a request: the kernel's (`idle::asked_before_halting`), or, to show that the check finds the request lost, as before it, a relaxed load, the one each use of the cache makes.
type Looked = fn(&AtomicBool) -> bool;

/// Asking a CPU's idle loop for something, as a CPU that found the heap exhausted asks the others for their free blocks: a CPU about to halt sees the request, or is interrupted for it.
///
/// The asker flags the request (`idle::ask`), counts it as a thread made ready, so that a poll ends, and interrupts the CPU if it finds it halting (`idle::needs_interrupt`), without the ready queue's lock. The idle loop, as the kernel's, a thread of its own, so that an interrupt it did not need, still pending as it stops, goes with it, as a CPU's pending interrupt is harmless, rather than being taken by a join: at the top of each pass it looks at the flag, relaxed; then, under its lock, says how it will wait and reads its count; polling is one look at the count, as in `a_cpu_about_to_halt_is_interrupted_for_a_thread_made_ready`; about to halt, it looks at the flag again (`looked`), then halts, Loom's park, which the interrupt ends. The loop must see the request. This checks the protocol's shape, where each load and store sits, and that the load at the top of each pass may be relaxed, with fences standing in for the flag's and idle state's sequentially consistent order (`idle::ask`): it would still pass with those accesses relaxed, or acquiring and releasing, so the kernel's correctness rests on their being sequentially consistent, and on the instructions they compile to, as `idle::ask` says, not on this model. Not checked: waiting in MWAIT, whose monitor Loom cannot model, the timer that ends a halt, and what the request asks for.
fn request_seen(looked: Looked) {
    model(6, move || {
        let asked = Arc::new(AtomicBool::new(false));
        let enqueued = Arc::new(AtomicU64::new(0));
        let state = Arc::new(AtomicU8::new(idle::BUSY));
        let cpu = {
            let (asked, enqueued, state) = (asked.clone(), enqueued.clone(), state.clone());
            thread::spawn(move || {
                let lock = Mutex::new(());
                let mut polled = false;
                while !asked.load(Ordering::Relaxed) {
                    let count = {
                        let _queue = lock.lock().unwrap();
                        idle::announce(&*state, polled, false);
                        enqueued.load(Ordering::Acquire)
                    };
                    if !polled {
                        polled = enqueued.load(Ordering::Acquire) == count;
                    } else {
                        if looked(&asked) {
                            break;
                        }
                        thread::park();
                        polled = false;
                    }
                    state.store(idle::BUSY, Ordering::SeqCst);
                }
            })
        };
        idle::ask(&asked);
        enqueued.fetch_add(1, Ordering::Release);
        if idle::needs_interrupt(&*state) {
            cpu.thread().unpark();
        }
        cpu.join().unwrap();
    });
}

#[test]
fn a_cpu_about_to_halt_sees_a_request_or_is_interrupted_for_it() {
    request_seen(idle::asked_before_halting);
}

#[test]
fn before_the_halting_load_a_cpu_could_halt_without_seeing_a_request() {
    fails(
        "idle::loom::before_the_halting_load_a_cpu_could_halt_without_seeing_a_request",
        || request_seen(|asked| asked.load(Ordering::Relaxed)),
    );
}
