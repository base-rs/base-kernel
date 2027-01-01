// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

//! Loom's models of an event loop's signals, as `crate::sync::model` says: of a loop that parks, and of one that starts, while other threads leave it signals.

use crate::park;
use crate::signals;
use crate::sync::model::{KERNEL, Thread, fails, model};
use crate::sync::{AtomicUsize, Ordering};
use loom::sync::Arc;
use loom::sync::atomic::AtomicBool;
use loom::thread;
use std::sync::OnceLock;

/// What other threads use of an event loop, as the kernel's inbox for a shard's owner.
pub(crate) struct Inbox {
    pub(crate) signals: AtomicUsize,
    /// Whether `owner` is set, as the kernel's `Once` keeps it: `owner` is not Loom's, which would not see it read too soon.
    entered: AtomicBool,
    owner: OnceLock<Arc<Thread>>,
}

impl Inbox {
    pub(crate) fn new() -> Self {
        Self {
            signals: AtomicUsize::new(0),
            entered: AtomicBool::new(false),
            owner: OnceLock::new(),
        }
    }

    /// Leave the loop a signal, as `Inbox::notify` does.
    pub(crate) fn notify(&self, signal: usize) {
        if signals::leave(&self.signals, signal) && self.entered.load(Ordering::Acquire) {
            self.owner.get().unwrap().unpark();
        }
    }

    /// Make the calling thread the loop's, as `Assignment::enter` does, calling `enter` in the end.
    pub(crate) fn enter(&self, enter: fn(&AtomicUsize)) {
        let _ = self.owner.set(Thread::current(park::RUNNING, KERNEL));
        self.entered.store(true, Ordering::Release);
        enter(&self.signals);
    }

    /// Park the loop's thread, which this must be, unless it has a signal, as `ExclusiveShard::poll` and then `scheduler::park` do.
    pub(crate) fn wait(&self) {
        if !signals::any(&self.signals) {
            self.owner.get().unwrap().park();
        }
    }
}

/// Two threads each store something and leave a signal, while the loop starts, takes signals and parks. It sees both, or it parks for good, which Loom reports.
///
/// What they store is relaxed, so that only the signals' order shows it to the loop.
fn sees_what_each_signal_is_about(enter: fn(&AtomicUsize)) {
    model(4, move || {
        let inbox = Arc::new(Inbox::new());
        let stored = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let senders = [0, 1].map(|index| {
            let (inbox, stored) = (inbox.clone(), stored.clone());
            thread::spawn(move || {
                stored[index].store(1, Ordering::Relaxed);
                inbox.notify(1 << index);
            })
        });
        inbox.enter(enter);
        let mut seen = 0;
        while seen != 0b11 {
            let signals = signals::take(&inbox.signals);
            for index in 0..2 {
                if signals & 1 << index != 0 {
                    assert_eq!(stored[index].load(Ordering::Relaxed), 1);
                    assert_eq!(seen & 1 << index, 0, "a signal was taken twice");
                    seen |= 1 << index;
                }
            }
            if signals == 0 {
                inbox.wait();
            }
        }
        for sender in senders {
            sender.join().unwrap();
        }
    });
}

#[test]
fn a_loop_sees_what_each_signal_is_about() {
    sees_what_each_signal_is_about(signals::enter);
}

/// A loop that only reads the signals once others can find it, as its first `take` does, can miss one left just before: its sender did not find the thread either.
#[test]
fn a_loop_that_enters_without_writing_misses_a_signal() {
    fails(
        "signals::loom::a_loop_that_enters_without_writing_misses_a_signal",
        || sees_what_each_signal_is_about(|_| ()),
    );
}
