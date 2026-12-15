// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Signals for the program: `SIGTERM` when the machine's power button is pressed, `SIGINT` for Ctrl-C on the serial console, and either from `raise`.
//!
//! A signal that something watches (`watch`) is queued for the thread that waits for signals (`wait`), which hands them to the program, and which also takes the default action for one that nothing watches by the time it arrives (`default_action`). A signal that nothing watches when it is raised takes the default action at once: the machine stops, with status 0, as an orchestrator's or a terminal's request to stop is a clean one. Raising may happen in an interrupt handler, so it only records the signal and unparks the waiter.

use crate::thread::{self, Thread, scheduler};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use spin::Mutex;

pub const SIGINT: i32 = 2;
pub const SIGTERM: i32 = 15;

/// The signals supported, by their bit in `PENDING`.
const SIGNALS: [i32; 2] = [SIGINT, SIGTERM];

/// How many watch each signal, and those raised and not yet waited for.
static WATCHERS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static PENDING: AtomicU32 = AtomicU32::new(0);
/// The thread waiting for signals, if any.
static WAITER: Mutex<Option<Arc<Thread>>> = Mutex::new(None);

fn bit(signal: i32) -> Option<usize> {
    SIGNALS.iter().position(|&known| known == signal)
}

/// Whether the kernel raises `signal`.
pub fn is_supported(signal: i32) -> bool {
    bit(signal).is_some()
}

/// Raise `signal`: queue it for the waiter if something watches it, or else stop the machine. Returns `false` for a signal the kernel does not support.
pub fn raise(signal: i32) -> bool {
    let Some(bit) = bit(signal) else {
        return false;
    };
    if WATCHERS[bit].load(Ordering::Acquire) == 0 {
        default_action(signal);
    }
    PENDING.fetch_or(1 << bit, Ordering::AcqRel);
    if let Some(waiter) = WAITER.lock().as_ref() {
        scheduler::unpark(waiter);
    }
    true
}

/// What a signal that nothing handles does: stop the machine, with status 0.
pub fn default_action(signal: i32) -> ! {
    crate::kprintln!("base-kernel: signal {signal}, which the program does not handle: stopping");
    crate::exit::exit(0)
}

/// Interest in a signal, which keeps it from taking its default action when raised while held.
pub struct Watch(usize);

/// Watch `signal`, if the kernel supports it.
pub fn watch(signal: i32) -> Option<Watch> {
    let bit = bit(signal)?;
    WATCHERS[bit].fetch_add(1, Ordering::AcqRel);
    Some(Watch(bit))
}

impl Drop for Watch {
    fn drop(&mut self) {
        WATCHERS[self.0].fetch_sub(1, Ordering::AcqRel);
    }
}

/// Wait until signals are raised, and return them, each once however often it was raised. One thread waits at a time.
pub fn wait() -> impl Iterator<Item = i32> {
    let pending = loop {
        let pending = PENDING.swap(0, Ordering::AcqRel);
        if pending != 0 {
            break pending;
        }
        *WAITER.lock() = Some(thread::current());
        // A signal raised before the registration is seen here; one raised after it unparks.
        let pending = PENDING.swap(0, Ordering::AcqRel);
        if pending != 0 {
            break pending;
        }
        scheduler::park(None);
    };
    SIGNALS
        .into_iter()
        .enumerate()
        .filter(move |&(bit, _)| pending & 1 << bit != 0)
        .map(|(_, signal)| signal)
}
