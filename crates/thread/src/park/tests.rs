// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use crate::tests::{InterferedWord, value};
use core::sync::atomic::AtomicU8;

/// Each transition, on a word made by `word`.
fn transitions<W: AtomicState>(word: impl Fn(u8) -> W) {
    // An unpark notifies a running thread, and another leaves it one notification, which one park takes.
    let state = word(RUNNING);
    assert!(!unpark(&state));
    assert_eq!(value(&state), NOTIFIED);
    assert!(!unpark(&state));
    assert_eq!(value(&state), NOTIFIED);
    assert!(take_notification(&state));
    assert_eq!(value(&state), RUNNING);
    assert!(!take_notification(&state));
    assert_eq!(value(&state), RUNNING);
    // Not notified, a park marks the thread parked, and an unpark ends the park, for the caller to make the thread ready.
    assert!(try_park(&state));
    assert_eq!(value(&state), PARKED);
    assert!(unpark(&state));
    assert_eq!(value(&state), RUNNING);
    // Notified in between, a park takes the notification rather than park.
    let state = word(NOTIFIED);
    assert!(!try_park(&state));
    assert_eq!(value(&state), RUNNING);
    // The idle loop ends a park, and only a park.
    let state = word(PARKED);
    assert!(wake_parked(&state));
    assert_eq!(value(&state), RUNNING);
    assert!(!wake_parked(&state));
    assert_eq!(value(&state), RUNNING);
    let state = word(NOTIFIED);
    assert!(!wake_parked(&state));
    assert_eq!(value(&state), NOTIFIED);
}

#[test]
fn each_transition_on_the_kernel_s_word() {
    transitions(AtomicU8::new);
}

#[test]
fn each_transition_on_a_word_no_other_thread_writes() {
    transitions(InterferedWord::new);
}

#[test]
fn an_unpark_tries_again_when_the_thread_parks_meanwhile() {
    // The thread parks between the unpark's load, which finds it running, and its compare-and-swap, which then fails: the unpark ends the park instead.
    let state = InterferedWord::new(RUNNING);
    state.interfere(PARKED);
    assert!(unpark(&state));
    assert_eq!(value(&state), RUNNING);
}
