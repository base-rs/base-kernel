// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Values on cache lines of their own.

/// The bytes a value must have to itself so that no other shares its cache line: 128, as Intel's adjacent-line prefetcher fetches 64-byte lines in pairs, which also covers Arm's 64-byte lines.
pub(crate) const LINE: usize = 128;

/// A value on cache lines of its own, `LINE` bytes, so that writes to its neighbors cost its readers no miss, and its writes cost theirs none.
///
/// A static of it must be `#[used]`, which has LLVM treat the whole static as referenced. Otherwise LLVM, which sees only its field accessed, may split the static into that field alone, dropping the padding, and the linker places other statics beside it: `EARLIEST`, which every idle pass loads, was so left on a line with the services' lock.
#[repr(align(128))]
pub(crate) struct Padded<T>(pub(crate) T);

impl<T> core::ops::Deref for Padded<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> core::ops::DerefMut for Padded<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
