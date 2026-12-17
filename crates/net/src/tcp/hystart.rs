// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! HyStart, as Linux runs it with CUBIC (Ha and Rhee, "Taming the elephants", 2011; `bictcp_hystart_update`): slow start that ends before it overflows a queue, by either of two signs that the window holds the path's bandwidth-delay product.
//!
//! - Delay: each round trip, the least of its first eight samples; once that exceeds the least round trip measured by an eighth of it, between 4 and 16 ms, as RFC 9406 (HyStart++) chooses, a queue is filling.
//! - The ACK train: a round's acknowledgments that keep coming, closely spaced, for longer than half the least round trip. A queue of a round trip's bytes or less fills within one round of slow start, before the next round's samples could show it; this ends slow start a round sooner.
//!
//! Unlike RFC 9406, which turns conservative for five rounds, growing a quarter as fast, before congestion avoidance, slow start ends at once, as on Linux: on a path whose round trip is long, those rounds grow the window several times over into the queue that the delay found. Times are in nanoseconds.

use super::Sequence;

/// The least and most rise in the round trip that ends slow start, and the fraction of the least round trip between them.
const MINIMUM_THRESHOLD: u64 = 4_000_000;
const MAXIMUM_THRESHOLD: u64 = 16_000_000;
const THRESHOLD_DIVISOR: u64 = 8;
/// The samples of each round that its least is taken from.
const SAMPLES: u32 = 8;
/// The most time between acknowledgments that continues a train, as Linux's `hystart_ack_delta_us`.
const TRAIN_SPACING: u64 = 2_000_000;
/// The least window, in segments, at which slow start may end, as Linux's `hystart_low_window`.
pub const LEAST_WINDOW: usize = 16;

/// One connection's HyStart state, through one slow start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HyStart {
    /// The sequence number whose acknowledgment ends the round; none before the first.
    round_end: Option<Sequence>,
    /// The least of the round's first samples, and how many it has taken.
    least: Option<u64>,
    samples: u32,
    /// When the round began, and when the train of acknowledgments since last continued.
    round_start: u64,
    train: u64,
}

impl HyStart {
    /// An acknowledgment of `acknowledgment` at `now` in slow start, with the highest sequence number sent `high`, a round-trip sample if it gave one, the least round trip measured, and whether the window is as large as `LEAST_WINDOW`: whether slow start is over.
    pub fn acknowledged(
        &mut self,
        acknowledgment: Sequence,
        high: Sequence,
        sample: Option<u64>,
        least_round_trip: Option<u64>,
        large: bool,
        now: u64,
    ) -> bool {
        if self.round_end.is_none_or(|end| acknowledgment >= end) {
            *self = Self {
                round_end: Some(high),
                round_start: now,
                train: now,
                ..Self::default()
            };
        }
        if let Some(sample) = sample
            && self.samples < SAMPLES
        {
            self.least = Some(self.least.map_or(sample, |least| least.min(sample)));
            self.samples += 1;
        }
        let Some(least_round_trip) = least_round_trip.filter(|_| large) else {
            return false;
        };
        let mut over = false;
        if now.saturating_sub(self.train) <= TRAIN_SPACING {
            self.train = now;
            over = now - self.round_start > least_round_trip / 2;
        }
        if self.samples >= SAMPLES
            && let Some(least) = self.least
        {
            let threshold =
                (least_round_trip / THRESHOLD_DIVISOR).clamp(MINIMUM_THRESHOLD, MAXIMUM_THRESHOLD);
            over |= least >= least_round_trip + threshold;
        }
        if over {
            *self = Self::default();
        }
        over
    }

    /// A loss or timeout ends slow start: the next begins afresh.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MILLISECOND: u64 = 1_000_000;

    /// A round of `count` acknowledgments 10 ms apart, too far for a train, each with `round_trip`, of what was sent from `start`, which ends the round's sending, with a least round trip of 20 ms: whether each ended slow start, and where the next round starts.
    fn round(
        hystart: &mut HyStart,
        start: u32,
        count: u32,
        round_trip: u64,
    ) -> (alloc::vec::Vec<bool>, u32) {
        let mut over = alloc::vec::Vec::new();
        for index in 0..count {
            over.push(hystart.acknowledged(
                Sequence(start + index),
                Sequence(start + count),
                Some(round_trip),
                Some(20 * MILLISECOND),
                true,
                u64::from(start + index) * 10 * MILLISECOND,
            ));
        }
        (over, start + count)
    }

    #[test]
    fn ends_slow_start_once_the_round_trip_rises() {
        let mut hystart = HyStart::default();
        let (over, next) = round(&mut hystart, 0, 20, 20 * MILLISECOND);
        assert!(!over.contains(&true));
        // Rising by under the threshold, 4 ms at least: still slow start.
        let (over, next) = round(&mut hystart, next, 20, 23 * MILLISECOND);
        assert!(!over.contains(&true));
        // By 4 ms over the least: over, once eight samples have shown it.
        let (over, _) = round(&mut hystart, next, 20, 24 * MILLISECOND);
        assert_eq!(over.iter().position(|&over| over), Some(7));
        // Only a round's first eight samples count: later ones, rising, do not.
        let mut late = HyStart::default();
        let mut now = 0;
        for index in 0..20 {
            now += 10 * MILLISECOND;
            let round_trip = if index < 8 { 20 } else { 40 } * MILLISECOND;
            assert!(!late.acknowledged(
                Sequence(index),
                Sequence(100),
                Some(round_trip),
                Some(20 * MILLISECOND),
                true,
                now
            ));
        }
        // On long round trips, a rise of 16 ms is enough.
        let mut long = HyStart::default();
        for index in 0..8 {
            let over = long.acknowledged(
                Sequence(index),
                Sequence(100),
                Some(416 * MILLISECOND),
                Some(400 * MILLISECOND),
                true,
                u64::from(index) * 10 * MILLISECOND,
            );
            assert_eq!(over, index == 7);
        }
    }

    #[test]
    fn ends_slow_start_on_a_train_longer_than_half_the_round_trip() {
        // Acknowledgments 1 ms apart, a 20 ms round trip: the train ends slow start once longer than 10 ms, at the twelfth.
        let mut hystart = HyStart::default();
        for index in 0..12 {
            let over = hystart.acknowledged(
                Sequence(index),
                Sequence(100),
                None,
                Some(20 * MILLISECOND),
                true,
                (100 + u64::from(index)) * MILLISECOND,
            );
            assert_eq!(over, index == 11);
        }
        // A gap breaks the train for the round; a window too small, or no least round trip, ends nothing.
        for (gap, large, least) in [
            (3, true, Some(20 * MILLISECOND)),
            (1, false, Some(20 * MILLISECOND)),
            (1, true, None),
        ] {
            let mut hystart = HyStart::default();
            let mut now = 0;
            for index in 0..12 {
                now += if index == 5 { gap } else { 1 } * MILLISECOND;
                assert!(!hystart.acknowledged(
                    Sequence(index),
                    Sequence(100),
                    None,
                    least,
                    large,
                    now
                ));
            }
        }
        let mut hystart = HyStart::default();
        round(&mut hystart, 0, 3, 20 * MILLISECOND);
        hystart.reset();
        assert_eq!(hystart, HyStart::default());
    }
}
