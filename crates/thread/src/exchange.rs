// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

//! Replacing what each of several threads owns, all of it at once, though only its owner can give each piece up: as resetting a network device destroys every queue pair, and each is used by one thread, without a lock.
//!
//! 1. A thread begins the exchange ([`Exchange::begin`]), and signals every owner.
//! 2. Each owner takes its turn when it finds the signal ([`Exchange::turn`]): it gives up its piece, and carries on without one. The last owner to do so gets all the pieces.
//! 3. That owner replaces them, while the others carry on. It leaves a new piece for each owner ([`Exchange::finish`]), and signals every owner again.
//! 4. Each owner takes its turn again, and takes its new piece.
//!
//! No owner waits for another. But if one takes no turn, the exchange never finishes, and the others have no piece.
//!
//! An [`Exchange`] is kept under a lock, which is held for one call at a time. What an owner does in its turn depends on the exchange alone, and not on how often it is signalled, because a late signal from one exchange can arrive during the next.

use alloc::vec::Vec;

/// Where an owner's piece is.
enum Place<T> {
    /// With its owner, if it has one.
    Owner,
    /// Given up, if the owner had one.
    GivenUp,
    /// Replaced by a new one, which the owner has not taken yet: `None` if there was none for it.
    Replaced(Option<T>),
}

/// The progress of an exchange of pieces, each a `T`.
pub struct Exchange<T> {
    in_progress: bool,
    /// How many owners have yet to give up their piece.
    remaining: usize,
    places: Vec<Place<T>>,
    /// The pieces that have been given up, until the last owner takes them to replace.
    given_up: Vec<T>,
}

/// What an owner's turn came to.
#[must_use]
pub struct Turn<T> {
    /// Whether the owner got a new piece. If the next exchange has already begun, it gave that one up again in the same turn.
    pub replaced: bool,
    /// Every piece that was given up, if this owner was the last: to replace, without the lock, and then to [`finish`](Exchange::finish) with.
    pub all: Option<Vec<T>>,
}

impl<T> Exchange<T> {
    /// For `owners` owners, each with a piece of its own, or none.
    pub fn new(owners: usize) -> Self {
        Self {
            in_progress: false,
            remaining: 0,
            places: (0..owners).map(|_| Place::Owner).collect(),
            given_up: Vec::new(),
        }
    }

    /// Whether an exchange has begun and not finished.
    pub fn in_progress(&self) -> bool {
        self.in_progress
    }

    /// Begin an exchange, unless one is in progress. Returns whether it began, and the caller then signals every owner.
    pub fn begin(&mut self) -> bool {
        if self.in_progress {
            return false;
        }
        self.in_progress = true;
        self.remaining = self.places.len();
        true
    }

    /// For `owner`, which keeps its piece in `piece`, when it finds the signal: take its new piece, give up the one it has, or both.
    pub fn turn(&mut self, owner: usize, piece: &mut Option<T>) -> Turn<T> {
        let place = &mut self.places[owner];
        // Take the new piece first. If the next exchange has already begun, giving one up would otherwise overwrite it.
        let mut replaced = false;
        if let Place::Replaced(new) = place {
            if let Some(new) = new.take() {
                debug_assert!(piece.is_none(), "an owner kept a piece it was to give up");
                *piece = Some(new);
                replaced = true;
            }
            *place = Place::Owner;
        }
        if !self.in_progress || !matches!(place, Place::Owner) {
            return Turn {
                replaced,
                all: None,
            };
        }
        *place = Place::GivenUp;
        self.given_up.extend(piece.take());
        self.remaining -= 1;
        let all = (self.remaining == 0).then(|| core::mem::take(&mut self.given_up));
        Turn { replaced, all }
    }

    /// For the owner whose turn came to every piece: leave each owner one of the `new` ones, in order, or none if there are too few. The caller then signals every owner, itself too.
    pub fn finish(&mut self, new: impl IntoIterator<Item = T>) {
        let mut new = new.into_iter();
        for place in &mut self.places {
            *place = Place::Replaced(new.next());
        }
        self.in_progress = false;
    }
}

#[cfg(all(test, loom))]
mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
