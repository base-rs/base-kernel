// Released under the MIT License.
// Copyright, 2026-2027, by Elijah McPherson.

//! Resetting the device while its shards have exclusive owners.
//!
//! A reset destroys every queue pair, but only a shard's owner can take its queue pair away. So the owners reset the device together:
//!
//! 1. Every owner is notified. When it next polls, it hands in its queue pair and carries on without one. Its connections keep what they have to send.
//! 2. The last owner to hand one in resets the device and sets it up again, which leaves a new queue pair for each owner.
//! 3. Every owner is notified again. When it next polls, it takes its new queue pair, and sends what was kept back.
//!
//! Only the last owner waits for the device, which takes gVNIC about half a second. No owner waits for another. But if one stops polling, the reset never finishes, and no shard has a queue pair.
//!
//! `base_kernel_thread::exchange` decides whose turn does what, and Loom checks it there.

use super::{OWNERS, Owners, RESET, Shard};
use crate::drivers::net;
use crate::kprintln;
use crate::network::{ATTENTION, reset_requested};
use alloc::vec::Vec;
use base_kernel_thread::exchange::Turn;
use core::sync::atomic::Ordering;

impl Owners {
    /// For shard 0's owner: start a reset if the device asks for one.
    pub(super) fn reset_if_requested(&self) {
        // A request that comes during a reset is left until that is over.
        if ATTENTION.load(Ordering::Relaxed)
            && !self.reset.lock().in_progress()
            && reset_requested()
        {
            self.begin_reset("the device asked");
        }
    }

    /// Start a reset, unless one is in progress.
    fn begin_reset(&self, why: &str) {
        let began = self.reset.lock().begin();
        if began {
            kprintln!("base-kernel: network: resetting the device: {why}");
            self.notify_all();
        }
    }

    fn notify_all(&self) {
        for inbox in &self.inboxes {
            inbox.notify(RESET);
        }
    }

    /// For the owner of `shard`, when it finds the signal: take its new queue pair, hand in the one it has, or both. The last owner to hand one in also resets the device. Returns whether the shard got a new queue pair.
    pub(super) fn exchange_queue_pair(&self, shard: &mut Shard) -> bool {
        // The lock is held for the turn alone: the other owners go on polling while the device is reset.
        let Turn { replaced, all } = self.reset.lock().turn(shard.index, &mut shard.device);
        if replaced {
            shard.route_interrupts();
        }
        if let Some(old) = all {
            let new = net::restart(old).unwrap_or_else(|message| {
                kprintln!("base-kernel: network: the device could not be set up again: {message}");
                Vec::new()
            });
            net::set_flow_key(&self.key);
            self.reset.lock().finish(new);
            self.notify_all();
        }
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
