// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

use super::*;

#[test]
fn only_the_first_signal_since_they_were_taken_unparks() {
    let signals = AtomicUsize::new(0);
    enter(&signals);
    assert!(!any(&signals));
    assert_eq!(take(&signals), 0);
    assert!(leave(&signals, 1));
    assert!(any(&signals));
    assert!(!leave(&signals, 4));
    assert!(!leave(&signals, 1), "one that is there already");
    enter(&signals);
    assert_eq!(take(&signals), 5);
    assert!(!any(&signals));
    assert_eq!(take(&signals), 0);
    assert!(leave(&signals, 2));
}
