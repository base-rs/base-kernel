// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

//! Loom's model of an exchange, as `crate::sync::model` says: event loops that each own a piece of a device, signalled and parked as the kernel's are, while the device is reset.

use crate::exchange::{Exchange, Turn};
use crate::signals;
use crate::signals::loom::Inbox;
use crate::sync::Ordering;
use crate::sync::model::model;
use loom::sync::atomic::AtomicUsize;
use loom::sync::{Arc, Mutex};
use loom::thread;
use std::vec::Vec;

const OWNERS: usize = 2;

/// A queue pair, by the number of the reset that made it.
struct Pair(usize);

struct Shards {
    inboxes: Vec<Inbox>,
    exchange: Mutex<Exchange<Pair>>,
    /// The number of the device's last reset: it uses the memory of the pairs of that number, and of no other.
    device: AtomicUsize,
}

impl Shards {
    fn notify_all(&self) {
        for inbox in &self.inboxes {
            inbox.notify(1);
        }
    }

    /// An owner's event loop, until it has a pair made by the last of `resets` resets. The first owner begins each of them as soon as the one before is over, as the device asks that owner to.
    fn run(&self, owner: usize, resets: usize) {
        let inbox = &self.inboxes[owner];
        inbox.enter(signals::enter);
        let mut pair = Some(Pair(0));
        let mut begun = 0;
        loop {
            if let Some(Pair(number)) = &pair {
                // It uses its pair, so the device must not have been reset since it made that.
                assert_eq!(*number, self.device.load(Ordering::SeqCst), "a stale pair");
                if *number == resets {
                    return;
                }
            }
            if owner == 0 && begun < resets {
                let began = self.exchange.lock().unwrap().begin();
                if began {
                    begun += 1;
                    self.notify_all();
                }
            }
            if signals::take(&inbox.signals) == 0 {
                inbox.wait();
                continue;
            }
            let Turn { all, .. } = self.exchange.lock().unwrap().turn(owner, &mut pair);
            let Some(all) = all else { continue };
            // Every pair of the device is here, so nothing else uses its memory, and it is reset.
            let number = self.device.load(Ordering::SeqCst);
            assert_eq!(all.len(), OWNERS, "a pair was lost");
            assert!(all.iter().all(|pair| pair.0 == number));
            self.device.store(number + 1, Ordering::SeqCst);
            let new = (0..OWNERS).map(|_| Pair(number + 1));
            self.exchange.lock().unwrap().finish(new);
            self.notify_all();
        }
    }
}

/// Every owner gets a pair of the last reset, and the device is never reset while one still has a pair. An owner that is not woken for its turn, or for its new pair, parks for good, which Loom reports.
fn resets(resets: usize, preemptions: usize) {
    model(preemptions, move || {
        let shards = Arc::new(Shards {
            inboxes: (0..OWNERS).map(|_| Inbox::new()).collect(),
            exchange: Mutex::new(Exchange::new(OWNERS)),
            device: AtomicUsize::new(0),
        });
        let other = {
            let shards = shards.clone();
            thread::spawn(move || shards.run(1, resets))
        };
        shards.run(0, resets);
        other.join().unwrap();
    });
}

#[test]
fn a_reset_replaces_every_pair() {
    resets(1, 8);
}

/// The second begins while an owner may not have taken its pair from the first, and while signals from the first are still to come.
#[test]
fn a_reset_right_after_another_replaces_every_pair() {
    resets(2, 4);
}
