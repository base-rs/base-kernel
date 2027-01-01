// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

//! Signals for a thread that runs an event loop, as bits of one word. Other threads leave them, each after storing what its signal is about, and the loop takes them all at once.
//!
//! Only the first signal since the loop last took them has to unpark its thread ([`leave`]), because a loop that has signals to take has yet to look at what they are about. So the loop takes the signals first ([`take`]), and then looks; and with nothing to do, it looks for signals once more ([`any`]) before it parks.

use crate::sync::{AtomicUsize, Ordering};

/// Leave `signal`, after storing what it is about. Returns whether the caller has to unpark the loop's thread.
#[inline(always)]
pub fn leave(signals: &AtomicUsize, signal: usize) -> bool {
    signals.fetch_or(signal, Ordering::AcqRel) == 0
}

/// Take every signal. Nearly every call finds none, and then writes nothing that other CPUs read.
#[inline(always)]
pub fn take(signals: &AtomicUsize) -> usize {
    match signals.load(Ordering::Acquire) {
        0 => 0,
        _ => signals.swap(0, Ordering::AcqRel),
    }
}

/// Whether there is a signal to take.
#[inline(always)]
pub fn any(signals: &AtomicUsize) -> bool {
    signals.load(Ordering::Acquire) != 0
}

/// For a thread that has just stored where others find it to unpark it, before it first takes signals.
///
/// Another thread leaves a signal and then looks for the thread to unpark. This is the reverse, so either the other finds the thread, or the thread's first [`take`] finds the signal. It writes the word, though it changes nothing, because a read could miss a signal that was left already.
#[inline(always)]
pub fn enter(signals: &AtomicUsize) {
    signals.fetch_or(0, Ordering::AcqRel);
}

// `exchange::loom` uses its inbox.
#[cfg(all(test, loom))]
pub(crate) mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
