//! Billable-time rounding.
//!
//! Rounding is applied to a session's *actual* duration and the result is stored
//! separately; the actual duration is never modified.

use crate::{MINUTE, Millis};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundingMode {
    /// Round to the nearest increment; exact halves round up (e.g. 7m30s → 15m
    /// with a 15-minute increment, 7m29.999s → 0m).
    Nearest,
    /// Always round up to the next increment (common "minimum billing unit").
    Up,
    /// Always round down.
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundingPolicy {
    /// Increment in milliseconds. `0` disables rounding.
    pub increment_ms: Millis,
    pub mode: RoundingMode,
}

impl Default for RoundingPolicy {
    fn default() -> Self {
        Self { increment_ms: 15 * MINUTE, mode: RoundingMode::Nearest }
    }
}

impl RoundingPolicy {
    pub fn minutes(minutes: i64, mode: RoundingMode) -> Self {
        Self { increment_ms: minutes * MINUTE, mode }
    }

    /// Whether every started increment is charged in full.
    pub fn rounds_up(&self) -> bool {
        self.mode == RoundingMode::Up && self.increment_ms > 0
    }

    /// Rounds a non-negative duration. Negative input is treated as zero.
    pub fn apply(&self, actual_ms: Millis) -> Millis {
        let actual = actual_ms.max(0);
        let inc = self.increment_ms;
        if inc <= 0 {
            return actual;
        }
        let whole = actual / inc;
        let rem = actual % inc;
        let units = match self.mode {
            RoundingMode::Down => whole,
            RoundingMode::Up => whole + i64::from(rem > 0),
            // `rem * 2 >= inc` avoids floating point and defines the exact
            // half-way point as rounding up. `rem < inc`, so no overflow.
            RoundingMode::Nearest => whole + i64::from(rem >= inc - rem),
        };
        units.saturating_mul(inc)
    }
}

/// Moves a start timestamp to the nearest `increment_ms` boundary of the
/// local clock (`offset_ms` = local UTC offset), so submitted entries line up
/// on e.g. :00/:15/:30/:45. Exact halves go to the later boundary.
/// `increment_ms <= 0` returns `ts` unchanged.
pub fn align_start(ts: Millis, increment_ms: Millis, offset_ms: Millis) -> Millis {
    if increment_ms <= 0 {
        return ts;
    }
    let local = ts + offset_ms;
    let rem = local.rem_euclid(increment_ms);
    let floor = local - rem;
    let aligned = if rem >= increment_ms - rem { floor + increment_ms } else { floor };
    aligned - offset_ms
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HOUR, SECOND};

    #[test]
    fn align_start_to_local_quarter_hours() {
        let t = 1_796_306_400_000; // a UTC :00 boundary
        let q = 15 * MINUTE;
        assert_eq!(align_start(t + 7 * MINUTE, q, 0), t);
        assert_eq!(align_start(t + 7 * MINUTE + 30 * SECOND, q, 0), t + q);
        assert_eq!(align_start(t + 52 * MINUTE, q, 0), t + 45 * MINUTE);
        assert_eq!(align_start(t + 3 * MINUTE, 0, 0), t + 3 * MINUTE);
        // Nepal (+5:45): local :00 is UTC :15, so a 30-min grid shifts.
        let np = (5 * 60 + 45) * MINUTE;
        assert_eq!(align_start(t + 20 * MINUTE, 30 * MINUTE, np), t + 15 * MINUTE);
        // Before the epoch still rounds sensibly.
        assert_eq!(align_start(-MINUTE, q, 0), 0);
    }

    const NEAREST_15: RoundingPolicy =
        RoundingPolicy { increment_ms: 15 * MINUTE, mode: RoundingMode::Nearest };

    #[test]
    fn default_is_nearest_15_minutes() {
        assert_eq!(RoundingPolicy::default(), NEAREST_15);
    }

    #[test]
    fn nearest_boundaries() {
        let r = |ms| NEAREST_15.apply(ms);
        assert_eq!(r(0), 0);
        assert_eq!(r(1), 0);
        assert_eq!(r(7 * MINUTE + 30 * SECOND - 1), 0, "just below half rounds down");
        assert_eq!(r(7 * MINUTE + 30 * SECOND), 15 * MINUTE, "exact half rounds up");
        assert_eq!(r(15 * MINUTE), 15 * MINUTE);
        assert_eq!(r(22 * MINUTE + 29 * SECOND), 15 * MINUTE);
        assert_eq!(r(22 * MINUTE + 30 * SECOND), 30 * MINUTE);
        assert_eq!(r(HOUR + 7 * MINUTE), HOUR);
        assert_eq!(r(HOUR + 8 * MINUTE), HOUR + 15 * MINUTE);
        assert_eq!(r(8 * HOUR), 8 * HOUR);
    }

    #[test]
    fn up_and_down() {
        let up = RoundingPolicy::minutes(15, RoundingMode::Up);
        let down = RoundingPolicy::minutes(15, RoundingMode::Down);
        assert_eq!(up.apply(1), 15 * MINUTE);
        assert_eq!(up.apply(15 * MINUTE), 15 * MINUTE);
        assert_eq!(up.apply(15 * MINUTE + 1), 30 * MINUTE);
        assert_eq!(down.apply(29 * MINUTE + 59 * SECOND), 15 * MINUTE);
    }

    #[test]
    fn other_increments_and_disabled() {
        let six = RoundingPolicy::minutes(6, RoundingMode::Nearest);
        assert_eq!(six.apply(9 * MINUTE), 12 * MINUTE);
        assert_eq!(RoundingPolicy::minutes(1, RoundingMode::Nearest).apply(29 * SECOND), 0);
        assert_eq!(RoundingPolicy::minutes(0, RoundingMode::Nearest).apply(1234), 1234);
    }

    #[test]
    fn negative_is_zero_and_huge_does_not_overflow() {
        assert_eq!(NEAREST_15.apply(-5 * MINUTE), 0);
        assert!(NEAREST_15.apply(i64::MAX) > 0);
    }
}
