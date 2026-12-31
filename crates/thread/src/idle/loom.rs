// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Loom's model of a halting CPU's interrupt, as `crate::sync::model` says.

use crate::idle;
use crate::sync::model::model;
use crate::sync::{AtomicU8, Ordering};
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
