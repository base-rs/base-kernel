// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! A thread's park and unpark, with the semantics of `std::thread::park`: one token, which an `unpark` gives and the next `park` takes, returning at once, and the `park` that takes it sees everything written before the `unpark` that gave it.
//!
//! A thread's state is `RUNNING`, `PARKED` or `NOTIFIED`. The kernel's `park` takes a notification ([`take_notification`]); or, not notified, and its timed wait queued, marks the thread parked ([`try_park`]) and switches to its CPU's idle loop, unless an `unpark` came in between. The kernel's `unpark` notifies the thread, or ends its park ([`unpark`]), making it ready on its CPU; and its idle loop ends a park whose deadline has passed, or whose thread runs a service, the same way ([`wake_parked`]).

use crate::AtomicState;
use crate::sync::Ordering;

/// Running, or ready to run.
pub const RUNNING: u8 = 0;
/// Blocked in `park`, until an `unpark`.
pub const PARKED: u8 = 1;
/// Running, with an `unpark` that the next `park` consumes.
pub const NOTIFIED: u8 = 2;

/// End the thread's park, or make its next park return at once. Returns whether it was parked, so that the caller makes it ready to run.
///
/// The park that takes the notification sees everything written before the unpark, as with `std::thread::park`. So this writes the state even when the thread is already notified, by an earlier unpark: without the write, the park could take that one's notification, not see what was written before this one, and leave the thread to park again with nothing to wake it.
#[inline(always)]
pub fn unpark(state: &impl AtomicState) -> bool {
    let mut current = state.load(Ordering::Acquire);
    loop {
        let next = match current {
            PARKED => RUNNING,
            _ => NOTIFIED,
        };
        match state.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(PARKED) => return true,
            Ok(_) => return false,
            Err(actual) => current = actual,
        }
    }
}

/// Take the running thread's notification, if it has one, so that its park returns at once. Returns whether it had one.
#[inline(always)]
pub fn take_notification(state: &impl AtomicState) -> bool {
    state
        .compare_exchange(NOTIFIED, RUNNING, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
}

/// Mark the running thread parked, so that it may switch away, unless an unpark has come since it last took a notification. Returns whether it is parked; if not, the notification is taken.
#[inline(always)]
pub fn try_park(state: &impl AtomicState) -> bool {
    match state.compare_exchange(RUNNING, PARKED, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => true,
        // An unpark arrived in between, and others may have followed it. This reads the last one's write, to see everything written before it.
        Err(_) => {
            state.swap(RUNNING, Ordering::Acquire);
            false
        }
    }
}

/// End the thread's park, if it is parked, other than by unpark: as its deadline passes, or as it is claimed to run a service. Returns whether it was parked, so that the caller makes it ready to run.
#[inline(always)]
pub fn wake_parked(state: &impl AtomicState) -> bool {
    state
        .compare_exchange(PARKED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

#[cfg(all(test, loom))]
mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
