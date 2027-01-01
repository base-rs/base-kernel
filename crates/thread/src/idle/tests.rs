// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

use super::answered as answered_;
use super::*;
use crate::tests::{InterferedWord, value};
use core::sync::atomic::{AtomicU8, AtomicU64};

/// Each state announced, and which needs an interrupt, on a word made by `word`.
fn states<W: AtomicState>(word: impl Fn(u8) -> W) {
    let idle = word(BUSY);
    assert!(!needs_interrupt(&idle));
    for (polled, mwait, state) in [
        (false, false, POLLING),
        (false, true, POLLING),
        (true, false, HALTED),
        (true, true, WAITING),
    ] {
        announce(&idle, polled, mwait);
        assert_eq!(value(&idle), state);
        assert_eq!(needs_interrupt(&idle), state == HALTED);
    }
}

#[test]
fn each_state_on_the_kernel_s_word() {
    states(AtomicU8::new);
}

#[test]
fn each_state_on_a_word_no_other_thread_writes() {
    states(InterferedWord::new);
}

#[test]
fn a_request_between_waits_is_seen_taken_and_answered() {
    let (request, requests, answered) = (AtomicU8::new(0), AtomicU64::new(0), AtomicU64::new(0));
    assert!(!asked(&request));
    let number = number(&requests);
    assert_eq!(number, 1);
    assert!(!ask(&request), "not in a wait");
    assert!(asked(&request));
    assert!(!answered_(&answered, number));
    take(&request);
    assert!(!asked(&request));
    assert_eq!(answer(&requests, &answered, || 7), 7);
    assert!(answered_(&answered, number));
    assert!(!answered_(&answered, number + 1));
}

#[test]
fn a_request_before_a_wait_keeps_it_from_beginning() {
    let request = AtomicU8::new(0);
    ask(&request);
    assert!(!begin_wait(&request));
    take(&request);
    assert!(begin_wait(&request));
    assert!(!end_wait(&request), "not asked in the wait");
    assert!(!asked(&request));
}

#[test]
fn a_request_in_a_wait_is_told_so_and_taken_as_it_ends() {
    let request = AtomicU8::new(0);
    assert!(begin_wait(&request));
    assert!(ask(&request), "in a wait");
    assert!(ask(&request), "in a wait, asked again");
    assert!(end_wait(&request));
    assert!(!asked(&request));
    assert!(!ask(&request), "the wait ended");
}
