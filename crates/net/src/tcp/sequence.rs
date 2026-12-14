// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Sequence numbers, which wrap at 2^32 and compare within half that range (RFC 9293, section 3.4).

use core::cmp::Ordering;
use core::ops::{Add, Sub};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sequence(pub u32);

impl Sequence {
    /// Whether `self` is in `[start, end)`, the half-open range that wraps.
    pub fn within(self, start: Self, end: Self) -> bool {
        self.0.wrapping_sub(start.0) < end.0.wrapping_sub(start.0)
    }
}

impl PartialOrd for Sequence {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Ordered by the signed distance between the numbers, so that the order holds across wrapping for numbers less than 2^31 apart, as every comparison within a window is.
impl Ord for Sequence {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.0.wrapping_sub(other.0) as i32).cmp(&0)
    }
}

impl Add<u32> for Sequence {
    type Output = Self;

    fn add(self, count: u32) -> Self {
        Self(self.0.wrapping_add(count))
    }
}

impl Sub for Sequence {
    type Output = u32;

    /// The distance from `other` forward to `self`.
    fn sub(self, other: Self) -> u32 {
        self.0.wrapping_sub(other.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_across_wrapping() {
        let near_end = Sequence(u32::MAX - 1);
        let wrapped = near_end + 5;
        assert_eq!(wrapped, Sequence(3));
        assert!(near_end < wrapped);
        assert!(wrapped > near_end);
        assert_eq!(wrapped - near_end, 5);
        assert_eq!(near_end.partial_cmp(&near_end), Some(Ordering::Equal));
        assert_eq!(wrapped.max(near_end), wrapped);
    }

    #[test]
    fn tells_membership_of_wrapping_ranges() {
        let start = Sequence(u32::MAX - 1);
        let end = start + 4;
        assert!(start.within(start, end));
        assert!(Sequence(1).within(start, end));
        assert!(!end.within(start, end));
        assert!(!Sequence(u32::MAX - 2).within(start, end));
        assert!(!start.within(start, start), "an empty range holds nothing");
    }
}
