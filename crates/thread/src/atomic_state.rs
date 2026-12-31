// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use core::sync::atomic::Ordering;

/// The atomic byte a protocol's state lives in: core's `AtomicU8`, as the kernel's threads and CPUs keep theirs, or Loom's under `cfg(loom)`, for its model checks; or a test's own, which can make a compare-and-swap fail, as another CPU's write would. Each method is the atomic's own, inlined.
pub trait AtomicState {
    fn load(&self, order: Ordering) -> u8;
    fn store(&self, value: u8, order: Ordering);
    fn swap(&self, value: u8, order: Ordering) -> u8;
    fn compare_exchange(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8>;
    fn compare_exchange_weak(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8>;
}

#[cfg(not(loom))]
use core::sync::atomic::AtomicU8;
#[cfg(loom)]
use loom::sync::atomic::AtomicU8;

impl AtomicState for AtomicU8 {
    #[inline(always)]
    fn load(&self, order: Ordering) -> u8 {
        AtomicU8::load(self, order)
    }

    #[inline(always)]
    fn store(&self, value: u8, order: Ordering) {
        AtomicU8::store(self, value, order);
    }

    #[inline(always)]
    fn swap(&self, value: u8, order: Ordering) -> u8 {
        AtomicU8::swap(self, value, order)
    }

    #[inline(always)]
    fn compare_exchange(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8> {
        AtomicU8::compare_exchange(self, current, new, success, failure)
    }

    #[inline(always)]
    fn compare_exchange_weak(
        &self,
        current: u8,
        new: u8,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u8, u8> {
        AtomicU8::compare_exchange_weak(self, current, new, success, failure)
    }
}
