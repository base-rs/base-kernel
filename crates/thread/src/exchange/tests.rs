// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

use super::*;
use std::vec;

/// Let `owner` take its turn, and return what it came to.
fn turn(
    exchange: &mut Exchange<u32>,
    pieces: &mut [Option<u32>],
    owner: usize,
) -> (bool, Option<Vec<u32>>) {
    let Turn { replaced, all } = exchange.turn(owner, &mut pieces[owner]);
    (replaced, all)
}

#[test]
fn replaces_every_piece_once_each_is_given_up() {
    let mut exchange = Exchange::new(3);
    let mut pieces = [Some(1), Some(2), Some(3)];
    // A signal without an exchange changes nothing.
    assert_eq!(turn(&mut exchange, &mut pieces, 1), (false, None));
    assert_eq!(pieces, [Some(1), Some(2), Some(3)]);
    assert!(exchange.begin());
    assert!(exchange.in_progress());
    assert!(!exchange.begin(), "one at a time");
    assert_eq!(turn(&mut exchange, &mut pieces, 1), (false, None));
    // A second signal finds the piece given up already, and does not count it again.
    assert_eq!(turn(&mut exchange, &mut pieces, 1), (false, None));
    assert_eq!(turn(&mut exchange, &mut pieces, 0), (false, None));
    assert_eq!(pieces, [None, None, Some(3)]);
    assert_eq!(
        turn(&mut exchange, &mut pieces, 2),
        (false, Some(vec![2, 1, 3]))
    );
    // Until it finishes, a signal finds nothing to take.
    assert_eq!(turn(&mut exchange, &mut pieces, 0), (false, None));
    exchange.finish([4, 5, 6]);
    assert!(!exchange.in_progress());
    for owner in 0..3 {
        assert_eq!(turn(&mut exchange, &mut pieces, owner), (true, None));
    }
    assert_eq!(pieces, [Some(4), Some(5), Some(6)]);
}

#[test]
fn loses_no_new_piece_to_the_next_exchange() {
    let mut exchange = Exchange::new(2);
    let mut pieces = [Some(1), Some(2)];
    assert!(exchange.begin());
    let _ = turn(&mut exchange, &mut pieces, 0);
    assert_eq!(
        turn(&mut exchange, &mut pieces, 1),
        (false, Some(vec![1, 2]))
    );
    exchange.finish([3, 4]);
    // The next one begins before either owner has taken its new piece, which it takes and gives up in one turn.
    assert!(exchange.begin());
    assert_eq!(turn(&mut exchange, &mut pieces, 0), (true, None));
    assert_eq!(pieces, [None, None]);
    assert_eq!(
        turn(&mut exchange, &mut pieces, 1),
        (true, Some(vec![3, 4]))
    );
    exchange.finish([5, 6]);
    for owner in 0..2 {
        assert_eq!(turn(&mut exchange, &mut pieces, owner), (true, None));
    }
    assert_eq!(pieces, [Some(5), Some(6)]);
}

#[test]
fn goes_on_without_pieces_and_replaces_them_later() {
    let mut exchange = Exchange::new(2);
    let mut pieces = [Some(1), Some(2)];
    assert!(exchange.begin());
    let _ = turn(&mut exchange, &mut pieces, 0);
    let _ = turn(&mut exchange, &mut pieces, 1);
    // They could not be replaced.
    exchange.finish([]);
    for owner in 0..2 {
        assert_eq!(turn(&mut exchange, &mut pieces, owner), (false, None));
    }
    assert_eq!(pieces, [None, None]);
    assert!(exchange.begin());
    assert_eq!(turn(&mut exchange, &mut pieces, 1), (false, None));
    assert_eq!(turn(&mut exchange, &mut pieces, 0), (false, Some(vec![])));
    exchange.finish([3]);
    assert_eq!(turn(&mut exchange, &mut pieces, 0), (true, None));
    assert_eq!(turn(&mut exchange, &mut pieces, 1), (false, None));
    assert_eq!(pieces, [Some(3), None]);
}
