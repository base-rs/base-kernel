// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use crate::tests::{InterferedWord, value};
use core::sync::atomic::{AtomicBool, AtomicU8};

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
fn a_request_is_seen_once_asked() {
    let asked = AtomicBool::new(false);
    assert!(!asked_before_halting(&asked));
    ask(&asked);
    assert!(asked_before_halting(&asked));
}
