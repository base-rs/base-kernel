// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.

//! Resetting the device while its shards have exclusive owners.
//!
//! A reset destroys every queue pair, but only a shard's owner can take its queue pair away. So the owners reset the device together:
//!
//! 1. Every owner is notified. When it next polls, it hands in its queue pair and carries on without one. Its connections keep what they have to send.
//! 2. The last owner to hand one in resets the device and sets it up again, which leaves a new queue pair for each owner.
//! 3. Every owner is notified again. When it next polls, it takes its new queue pair, and sends what was kept back.
//!
//! Only the last owner waits for the device, which takes gVNIC about half a second. No owner waits for another. But if one stops polling, the reset never finishes, and no shard has a queue pair.

use super::{OWNERS, Owners, RESET, Shard};
use crate::drivers::net::{self, QueuePair};
use crate::kprintln;
use crate::network::{ATTENTION, reset_requested};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

/// Where a shard's queue pair is.
enum Place {
    /// With its owner.
    Owner,
    /// Handed in: `None` once it has been taken to reset the device, or if the owner had none.
    HandedIn(Option<QueuePair>),
    /// Replaced by a new one, which the owner has not taken yet: `None` if the device could not be set up again.
    Replaced(Option<QueuePair>),
}

/// A reset's progress. What an owner does depends on this alone, and not on how often it is notified, because a late signal from one reset can arrive during the next.
pub(super) struct Reset {
    in_progress: bool,
    /// How many owners have yet to hand in their queue pair.
    remaining: usize,
    places: Vec<Place>,
}

impl Reset {
    pub fn new(shards: usize) -> Self {
        Self {
            in_progress: false,
            remaining: 0,
            places: (0..shards).map(|_| Place::Owner).collect(),
        }
    }
}

impl Owners {
    /// For shard 0's owner: start a reset if the device asks for one.
    pub(super) fn reset_if_requested(&self) {
        // A request that comes during a reset is left until that is over.
        if ATTENTION.load(Ordering::Relaxed) && !self.reset.lock().in_progress && reset_requested()
        {
            self.begin_reset("the device asked");
        }
    }

    /// Start a reset, unless one is in progress.
    fn begin_reset(&self, why: &str) {
        let mut reset = self.reset.lock();
        if reset.in_progress {
            return;
        }
        reset.in_progress = true;
        reset.remaining = self.inboxes.len();
        drop(reset);
        kprintln!("base-kernel: network: resetting the device: {why}");
        self.notify_all();
    }

    fn notify_all(&self) {
        for inbox in &self.inboxes {
            inbox.notify(RESET);
        }
    }

    /// For the owner of `shard`, when it finds the signal: take its new queue pair, hand in the one it has, or both. The last owner to hand one in also resets the device. Returns whether the shard got a new queue pair.
    pub(super) fn exchange_queue_pair(&self, shard: &mut Shard) -> bool {
        let mut reset = self.reset.lock();
        let place = &mut reset.places[shard.index];
        // Take the new queue pair first. If the next reset has already begun, handing one in would otherwise overwrite it, while the device still uses its memory.
        let mut replaced = false;
        if let Place::Replaced(pair) = place {
            if let Some(pair) = pair.take() {
                shard.replace_queue_pair(pair);
                replaced = true;
            }
            *place = Place::Owner;
        }
        if !reset.in_progress || !matches!(reset.places[shard.index], Place::Owner) {
            return replaced;
        }
        reset.places[shard.index] = Place::HandedIn(shard.device.take());
        reset.remaining -= 1;
        if reset.remaining > 0 {
            return replaced;
        }
        let old = reset.places.iter_mut().filter_map(|place| match place {
            Place::HandedIn(pair) => pair.take(),
            _ => None,
        });
        let old = old.collect();
        // The other owners go on polling while the device is reset.
        drop(reset);
        let mut new = net::restart(old)
            .unwrap_or_else(|message| {
                kprintln!("base-kernel: network: the device could not be set up again: {message}");
                Vec::new()
            })
            .into_iter();
        net::set_flow_key(&self.key);
        let mut reset = self.reset.lock();
        for place in &mut reset.places {
            *place = Place::Replaced(new.next());
        }
        reset.in_progress = false;
        drop(reset);
        self.notify_all();
        replaced
    }
}

/// Start resetting the device, for example because it seems to have failed. This returns at once, and the owners reset the device as they poll. `Counters::resets` tells an owner when its shard has a new queue pair.
///
/// Connections survive. Packets that were in the device's queues are lost, and TCP sends them again. Nothing more happens if a reset is already in progress.
///
/// Fails if the shards have no exclusive owners, or if the device is not gVNIC, the only one that can be reset. If it cannot be set up again, the console says why, and the shards have no device until a later reset succeeds.
pub fn reset_device(why: &str) -> Result<(), &'static str> {
    let owners = OWNERS.get().ok_or("the shards have no exclusive owners")?;
    if !net::resettable() {
        return Err("the network device cannot be reset");
    }
    owners.begin_reset(why);
    Ok(())
}
