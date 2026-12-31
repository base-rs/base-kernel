// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use core::cell::RefCell;
use std::vec::Vec;

#[test]
fn a_wait_parks_until_it_ends_and_then_gives_the_unpark_back() {
    let events = RefCell::new(Vec::new());
    let mut looks = 0;
    let result = wait(
        || events.borrow_mut().push("park"),
        || {
            events.borrow_mut().push("look");
            looks += 1;
            (looks == 3).then_some(7)
        },
        || events.borrow_mut().push("give back"),
    );
    assert_eq!(result, 7);
    assert_eq!(
        events.into_inner(),
        ["park", "look", "park", "look", "park", "look", "give back"]
    );
}
