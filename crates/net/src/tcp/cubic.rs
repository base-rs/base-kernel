// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! CUBIC congestion control (RFC 9438), as Linux uses by default: after a loss, the window falls to 70% of what it was, then grows along a cubic function of the time since, concave as it returns to the window before the loss, `W_max`, and convex as it probes beyond; never more slowly than Reno would (the Reno-friendly region), which on short round trips it mostly does. Windows are in bytes, times in nanoseconds; the arithmetic is in integers, the cubic in microseconds.

/// β_cubic, the multiplicative decrease, as a fraction.
const BETA: (usize, usize) = (7, 10);
/// α_cubic, the Reno-friendly region's additive increase until the window reaches what it was before the last reduction: 3(1 − β) / (1 + β), as a fraction.
const ALPHA: (usize, usize) = (9, 17);
/// C, the cubic's scale, 0.4 segments a second cubed, as a fraction.
const SCALE: (i128, i128) = (2, 5);
/// Microseconds in a second, cubed, at which the cubic is computed.
const MICROSECONDS_CUBED: i128 = 1_000_000_000_000_000_000;
/// The longest time from `K` that the cubic is computed at, in microseconds, about nine hours: beyond, the window would be beyond any other limit, and its cube beyond 128 bits.
const LONGEST: i128 = 1 << 35;
/// The fraction of a byte in which growth is counted, so that the small increases of each acknowledgment add up: 1/1024.
const FRACTION: u32 = 10;

/// One connection's CUBIC state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cubic {
    /// W_max: the window before the last reduction, adjusted for fast convergence.
    maximum: usize,
    /// cwnd_prior: the window before the last reduction, which ends the Reno-friendly region's slower increase.
    prior: usize,
    /// The current period of congestion avoidance, from its first acknowledgment until the next reduction.
    epoch: Option<Epoch>,
    /// When the last acknowledgment in congestion avoidance came.
    last: u64,
    /// Growth towards the cubic's target not yet a whole byte, in `FRACTION`s.
    carry: u128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Epoch {
    /// When the epoch began, moved later by the time the window did not limit sending, so that only the time it did counts.
    start: u64,
    /// K: how long the cubic takes to return to `maximum`, in microseconds.
    return_time: u64,
    /// W_est: the window Reno would have, in `FRACTION`s of a byte.
    estimate: usize,
}

/// ⌊∛`value`⌋, for values below 2^105.
fn cube_root(value: u128) -> u64 {
    let (mut low, mut high) = (0_u64, 1_u64 << 35);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if u128::from(middle).pow(3) <= value {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

impl Cubic {
    /// A loss, with a window of `window` bytes and `flight` in flight: remember the window, and return the slow start threshold, to which the window falls (RFC 9438, section 4.6), at least two segments of `segment` bytes.
    pub fn reduce(&mut self, window: usize, flight: usize, segment: usize) -> usize {
        // Fast convergence (section 4.7): a window that falls short of the last maximum suggests a new flow takes a share, so this one gives some up.
        self.maximum = if window < self.maximum {
            window * (BETA.1 + BETA.0) / (2 * BETA.1)
        } else {
            window
        };
        self.prior = window;
        self.epoch = None;
        (flight * BETA.0 / BETA.1).max(2 * segment)
    }

    /// A retransmission timeout, after `reduce`: the first epoch after it grows from the window it begins with, as from a maximum, K being 0 (section 4.8).
    pub fn timed_out(&mut self) {
        self.maximum = 0;
    }

    /// Sending resumes at `now` with nothing in flight: the time since the last acknowledgment, idle, does not count in the epoch, as on Linux (`CA_EVENT_TX_START`), so that the cubic resumes where it left off.
    pub fn resume(&mut self, now: u64) {
        if let Some(epoch) = &mut self.epoch {
            epoch.start += now.saturating_sub(self.last);
        }
        self.last = now;
    }

    /// The window in congestion avoidance after an acknowledgment of `acknowledged` bytes at `now`, from `window`, with segments of `segment` bytes and a smoothed round trip of `round_trip` nanoseconds (section 4.2 to 4.4). The window grows only if `limited`, if it limited what was sent; while it does not, time does not count (section 5.8).
    pub fn grow(
        &mut self,
        window: usize,
        acknowledged: usize,
        segment: usize,
        round_trip: u64,
        now: u64,
        limited: bool,
    ) -> usize {
        let since = now.saturating_sub(self.last);
        self.last = now;
        if !limited {
            if let Some(epoch) = &mut self.epoch {
                epoch.start += since;
            }
            return window;
        }
        let maximum = &mut self.maximum;
        let epoch = self.epoch.get_or_insert_with(|| {
            // The epoch begins with this window: the cubic returns from it to the maximum in K, or, from beyond it, probes from here.
            let return_time = if window < *maximum {
                let deficit = (*maximum - window).min(1 << 40) as u128;
                cube_root(
                    deficit * SCALE.1 as u128 * MICROSECONDS_CUBED as u128
                        / (SCALE.0 as u128 * segment as u128),
                )
            } else {
                *maximum = window;
                0
            };
            Epoch {
                start: now,
                return_time,
                estimate: window << FRACTION,
            }
        });
        let (numerator, denominator) = if epoch.estimate >> FRACTION >= self.prior {
            (1, 1)
        } else {
            ALPHA
        };
        epoch.estimate +=
            ((acknowledged * segment * numerator) << FRACTION) / (denominator * window);
        let epoch = *epoch;
        let elapsed = now.saturating_sub(epoch.start);
        let estimate = epoch.estimate >> FRACTION;
        if self.window_at(elapsed, epoch.return_time, segment) < estimate {
            // The Reno-friendly region (section 4.3).
            return window.max(estimate);
        }
        // Towards the cubic's window a round trip from now, by at most half the window a round trip (section 4.4 and 4.5).
        let target = self
            .window_at(elapsed + round_trip, epoch.return_time, segment)
            .clamp(window, window + window / 2);
        let growth = ((target - window) as u128 * acknowledged as u128) << FRACTION;
        let growth = growth / window as u128 + self.carry;
        self.carry = growth & ((1 << FRACTION) - 1);
        window + (growth >> FRACTION) as usize
    }

    /// W_cubic: the cubic's window `elapsed` nanoseconds into the epoch.
    fn window_at(&self, elapsed: u64, return_time: u64, segment: usize) -> usize {
        let time = (i128::from(elapsed / 1_000) - i128::from(return_time)).clamp(-LONGEST, LONGEST);
        let change =
            time.pow(3) / 1_000_000_000_000 * SCALE.0 * segment as i128 / (SCALE.1 * 1_000_000);
        (self.maximum as i128 + change).max(0) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEGMENT: usize = 1448;
    const MILLISECOND: u64 = 1_000_000;
    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn finds_cube_roots() {
        assert_eq!(cube_root(0), 0);
        assert_eq!(cube_root(26), 2);
        assert_eq!(cube_root(27), 3);
        assert_eq!(cube_root(1_000_000_000_000), 10_000);
        assert_eq!(cube_root((1 << 105) - 1), (1 << 35) - 1);
    }

    #[test]
    fn reduces_to_seven_tenths_and_converges_fast() {
        let mut cubic = Cubic::default();
        assert_eq!(
            cubic.reduce(100 * SEGMENT, 100 * SEGMENT, SEGMENT),
            70 * SEGMENT
        );
        assert_eq!(cubic.maximum, 100 * SEGMENT);
        // A loss below the last maximum: it is taken lower still, to 85% of this window.
        cubic.reduce(80 * SEGMENT, 80 * SEGMENT, SEGMENT);
        assert_eq!(cubic.maximum, 68 * SEGMENT);
        assert_eq!(cubic.prior, 80 * SEGMENT);
        assert_eq!(
            cubic.reduce(SEGMENT, SEGMENT, SEGMENT),
            2 * SEGMENT,
            "two segments at least"
        );
    }

    #[test]
    fn returns_to_the_last_maximum_in_k_and_probes_beyond() {
        // On a long round trip, where the cubic outgrows Reno.
        let round_trip = 100 * MILLISECOND;
        let mut cubic = Cubic::default();
        let mut window = cubic.reduce(1000 * SEGMENT, 1000 * SEGMENT, SEGMENT);
        // K = ∛(300 / 0.4) seconds, about 9.09.
        let mut now = SECOND;
        window = cubic.grow(window, SEGMENT, SEGMENT, round_trip, now, true);
        let epoch = cubic.epoch.unwrap();
        assert_eq!(epoch.return_time / 10_000, 908);
        assert_eq!(
            cubic.window_at(0, epoch.return_time, SEGMENT) / SEGMENT,
            700
        );
        assert_eq!(
            cubic.window_at(epoch.return_time * 1_000, epoch.return_time, SEGMENT),
            1000 * SEGMENT
        );
        // A window's acknowledgments each round trip, until well past K.
        let mut samples = alloc::vec::Vec::new();
        while now < 15 * SECOND {
            let segments = window / SEGMENT;
            for _ in 0..segments {
                window = cubic.grow(window, SEGMENT, SEGMENT, round_trip, now, true);
            }
            now += round_trip;
            samples.push((now, window / SEGMENT));
        }
        let at = |time: u64| samples.iter().find(|&&(when, _)| when >= time).unwrap().1;
        // Concave, fast then slow, to the old maximum near K; then convex beyond it.
        let early = at(4 * SECOND) - at(2 * SECOND);
        let late = at(8 * SECOND) - at(6 * SECOND);
        assert!(early > late, "{early} {late}");
        let returned = at(9 * SECOND);
        assert!((980..=1010).contains(&returned), "{returned}");
        // Convex beyond it, growing faster as it goes, a little behind the cubic, 0.4 × (15 − 9.09)³ or about 82 segments beyond at 15 s, since each acknowledgment closes only its share of the gap to the target.
        let (nine, twelve, fifteen) = (at(9 * SECOND), at(12 * SECOND), at(15 * SECOND));
        assert!(
            fifteen - twelve > 2 * (twelve - nine),
            "{nine} {twelve} {fifteen}"
        );
        assert!((1030..=1085).contains(&fifteen), "{fifteen}");
    }

    #[test]
    fn grows_from_the_window_it_begins_with_after_a_timeout() {
        let mut cubic = Cubic::default();
        cubic.reduce(1000 * SEGMENT, 1000 * SEGMENT, SEGMENT);
        cubic.timed_out();
        // Slow start, after the timeout, reaches 300 segments: the cubic starts there, convex, rather than climbing back towards 1,000.
        let window = cubic.grow(300 * SEGMENT, SEGMENT, SEGMENT, 0, SECOND, true);
        let epoch = cubic.epoch.unwrap();
        assert_eq!(epoch.return_time, 0);
        assert_eq!(cubic.maximum, 300 * SEGMENT);
        assert!(window - 300 * SEGMENT < SEGMENT);
    }

    #[test]
    fn grows_as_reno_at_least_on_short_round_trips() {
        // A round trip of a millisecond: the cubic would take seconds, Reno's estimate a segment every round trip or two.
        let round_trip = MILLISECOND;
        let mut cubic = Cubic::default();
        let mut window = cubic.reduce(100 * SEGMENT, 100 * SEGMENT, SEGMENT);
        let mut now = 0;
        for _ in 0..100 {
            for _ in 0..window / SEGMENT {
                window = cubic.grow(window, SEGMENT, SEGMENT, round_trip, now, true);
            }
            now += round_trip;
        }
        // 9/17 of a segment a round trip for the 57 it takes to reach the old window, then one for the other 43: about 143.
        let segments = window / SEGMENT;
        assert!((140..=144).contains(&segments), "{segments}");
    }

    #[test]
    fn neither_grows_nor_counts_time_while_the_window_does_not_limit() {
        let round_trip = 100 * MILLISECOND;
        let mut cubic = Cubic::default();
        let window = cubic.reduce(1000 * SEGMENT, 1000 * SEGMENT, SEGMENT);
        let grown = cubic.grow(window, SEGMENT, SEGMENT, round_trip, SECOND, true);
        assert!(grown > window);
        let start = cubic.epoch.unwrap().start;
        // An hour of acknowledgments that the window did not limit: no growth, and the epoch moves with them.
        assert_eq!(
            cubic.grow(grown, SEGMENT, SEGMENT, round_trip, 3_601 * SECOND, false),
            grown
        );
        assert_eq!(cubic.epoch.unwrap().start, start + 3_600 * SECOND);
        let next = cubic.grow(
            grown,
            SEGMENT,
            SEGMENT,
            round_trip,
            3_601 * SECOND + 1,
            true,
        );
        let growth = next - grown;
        assert!(growth < SEGMENT, "{growth}");
        // Nor, resuming after an idle hour with nothing in flight, does the hour.
        let start = cubic.epoch.unwrap().start;
        cubic.resume(7_201 * SECOND + 1);
        assert_eq!(cubic.epoch.unwrap().start, start + 3_600 * SECOND);
        assert_eq!(cubic.last, 7_201 * SECOND + 1);
        // Before any epoch, nothing moves.
        let mut idle = Cubic::default();
        idle.resume(SECOND);
        assert_eq!(idle.epoch, None);
        assert_eq!(
            idle.grow(window, SEGMENT, SEGMENT, round_trip, SECOND, false),
            window
        );
        assert_eq!(idle.epoch, None);
        // Far beyond K, the cubic is bounded rather than overflowing, and growth by half the window a round trip.
        let far = cubic.grow(next, SEGMENT, SEGMENT, round_trip, 1 << 62, true);
        assert!(far <= next + next / 2);
        assert_eq!(
            cubic.window_at(u64::MAX, 0, SEGMENT),
            (cubic.maximum as i128
                + LONGEST.pow(3) / 1_000_000_000_000 * 2 * SEGMENT as i128 / 5_000_000)
                as usize
        );
        assert_eq!(
            cubic.window_at(0, 1 << 40, SEGMENT),
            0,
            "never below nothing"
        );
    }
}
