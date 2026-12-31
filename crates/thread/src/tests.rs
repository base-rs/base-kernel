// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use crate::AtomicState;
use core::cell::Cell;
use core::sync::atomic::{AtomicU8, Ordering};

/// A state word whose next weak compare-and-swap, once told to, finds another value written first, as another CPU's write between a load and the compare-and-swap would leave it.
pub(crate) struct InterferedWord {
    word: AtomicU8,
    interference: Cell<Option<u8>>,
}

impl InterferedWord {
    pub(crate) fn new(value: u8) -> Self {
        Self {
            word: AtomicU8::new(value),
            interference: Cell::new(None),
        }
    }

    /// Write `value` just before the next weak compare-and-swap.
    pub(crate) fn interfere(&self, value: u8) {
        self.interference.set(Some(value));
    }
}

impl AtomicState for InterferedWord {
    fn load(&self, order: Ordering) -> u8 {
        self.word.load(order)
    }

    fn store(&self, value: u8, order: Ordering) {
        self.word.store(value, order);
    }

    fn swap(&self, value: u8, order: Ordering) -> u8 {
        self.word.swap(value, order)
    }

    fn compare_exchange(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8> {
        self.word.compare_exchange(current, new, success, failure)
    }

    fn compare_exchange_weak(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8> {
        if let Some(value) = self.interference.take() {
            self.word.store(value, Ordering::Relaxed);
        }
        self.word
            .compare_exchange_weak(current, new, success, failure)
    }
}

/// The word's value now.
pub(crate) fn value(word: &impl AtomicState) -> u8 {
    word.load(Ordering::Relaxed)
}
