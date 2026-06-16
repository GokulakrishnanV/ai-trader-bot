//! `SignalEngine` — pure dislocation detection. No I/O, no real clock, no
//! logging. See blueprint §2.5 and §6 tests 4–7.

use bot_core::clock::Timestamp;
use bot_core::math;
use chrono::TimeDelta;
use rust_decimal::Decimal;

/// A price observed at an instant. The unit vocabulary `SignalEngine` reasons
/// in — the datasource crate's richer `Tick` (pair, pool, etc.) is out of
/// scope for this pure-math unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PricePoint {
    /// Price in any consistent unit (e.g. quote-per-base).
    pub price: Decimal,
    /// UTC instant the price was observed.
    pub ts: Timestamp,
}

/// The input to [`SignalEngine::evaluate`]: the current tick, plus the
/// reference tick to measure deviation against. `reference` is `None` on
/// cold start (no prior tick yet) — the caller (the observer's rolling
/// window), not the engine, owns how `reference` is chosen. `current` and
/// `reference` must be the same instrument/unit (e.g. both quote-per-base
/// for the same pair) — the engine has no way to detect a mismatch, and
/// `pct_change` across two different units would produce a meaningless
/// percentage and could still fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarketSnapshot {
    /// The tick being evaluated.
    pub current: PricePoint,
    /// The baseline tick to compare `current` against, if one exists yet.
    pub reference: Option<PricePoint>,
}

/// A fired dislocation signal. Carries data, not a pre-formatted message —
/// composing the human-readable reason is the notifier's job, not this pure
/// engine's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signal {
    /// Signed percentage change from `reference` to `current`, rounded to 4
    /// decimal places by [`math::pct_change`] (e.g. `5.0000` for a 5% rise,
    /// `-5.0000` for a 5% drop).
    pub magnitude_pct: Decimal,
    /// Elapsed time from `reference.ts` to `current.ts`. Always
    /// non-negative — see [`SignalEngine::evaluate`]'s contract.
    pub elapsed: TimeDelta,
}

/// Pure detection logic: takes market state in, returns an optional signal
/// out. No I/O, no real clock, no logging side effects — see blueprint §2.5.
pub trait SignalEngine: Send + Sync {
    /// Decides whether `snapshot` represents a dislocation worth alerting on.
    ///
    /// # Returns
    /// `Some(Signal)` if the deviation strictly exceeds the configured
    /// threshold (compared against [`math::pct_change`]'s 4-decimal-place
    /// rounded result, not infinite precision) and occurred within `[0,
    /// max_window)` of elapsed time — i.e. `current` at or after
    /// `reference`, and strictly before the window closes. `None` otherwise,
    /// including when: `snapshot.reference` is absent; the deviation cannot
    /// be computed (a zero-priced or overflowing reference); or `current`
    /// predates `reference` (out-of-order delivery, or a backward clock
    /// step — seeing this should be treated as a data-quality problem by the
    /// caller, not a fast move).
    fn evaluate(&self, snapshot: &MarketSnapshot) -> Option<Signal>;
}

/// A [`SignalEngine`] that fires when the absolute percentage move between
/// `reference` and `current` exceeds `threshold_pct`, provided that move
/// happened within `max_window` of non-negative elapsed time. The threshold
/// is strictly-exceeded and the window's upper bound is strictly-exceeded —
/// equal to either does not fire (pinned by tests); a zero or negative
/// elapsed is handled per [`SignalEngine::evaluate`]'s contract.
pub struct ThresholdSignalEngine {
    threshold_pct: Decimal,
    max_window: TimeDelta,
}

impl ThresholdSignalEngine {
    /// Creates an engine that fires on moves exceeding `threshold_pct` within
    /// `max_window`.
    ///
    /// # Arguments
    /// * `threshold_pct` — minimum absolute percentage deviation to fire on
    ///   (e.g. `2` for "more than 2%"). Deviation exactly equal to this does
    ///   not fire.
    /// * `max_window` — maximum elapsed time between `reference` and
    ///   `current` for the move to count. Elapsed time exactly equal to this
    ///   does not fire.
    pub fn new(threshold_pct: Decimal, max_window: TimeDelta) -> Self {
        ThresholdSignalEngine {
            threshold_pct,
            max_window,
        }
    }
}

impl SignalEngine for ThresholdSignalEngine {
    fn evaluate(&self, snapshot: &MarketSnapshot) -> Option<Signal> {
        let reference = snapshot.reference?;
        let magnitude_pct = math::pct_change(reference.price, snapshot.current.price).ok()?;
        let elapsed = snapshot.current.ts - reference.ts;

        if magnitude_pct.abs() > self.threshold_pct
            && elapsed >= TimeDelta::zero()
            && elapsed < self.max_window
        {
            Some(Signal {
                magnitude_pct,
                elapsed,
            })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use bot_core::clock::Timestamp;
    use chrono::{TimeDelta, TimeZone, Utc};
    use rust_decimal_macros::dec;

    use crate::engine::{MarketSnapshot, PricePoint, SignalEngine, ThresholdSignalEngine};

    fn ts(hour: u32, min: u32, sec: u32) -> Timestamp {
        Timestamp::from_utc(Utc.with_ymd_and_hms(2024, 1, 1, hour, min, sec).unwrap())
    }

    fn point(price: rust_decimal::Decimal, hour: u32, min: u32, sec: u32) -> PricePoint {
        PricePoint {
            price,
            ts: ts(hour, min, sec),
        }
    }

    fn engine(
        threshold_pct: rust_decimal::Decimal,
        max_window: TimeDelta,
    ) -> ThresholdSignalEngine {
        ThresholdSignalEngine::new(threshold_pct, max_window)
    }

    /// Test 4: no signal on calm market — deviation within the threshold band.
    #[test]
    fn no_signal_on_calm_market() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(101), 0, 1, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 5: signal on dislocation — deviation exceeds threshold, carries
    /// reason (sign of magnitude) and magnitude.
    #[test]
    fn signal_on_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(105), 0, 1, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(5.0000));
        assert_eq!(signal.elapsed, TimeDelta::seconds(60));
    }

    /// Test 5b: a downward dislocation also fires, with negative magnitude.
    #[test]
    fn signal_on_downward_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(95), 0, 1, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(-5.0000));
    }

    /// Test 6: deviation exactly equal to the threshold does not fire —
    /// strictly-greater fires, equal does not.
    #[test]
    fn threshold_boundary_equal_does_not_fire() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(105), 0, 1, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 6b: a deviation just over the threshold does fire — confirms the
    /// boundary test above isn't vacuously passing because nothing can fire.
    #[test]
    fn threshold_boundary_just_over_fires() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(105.01), 0, 1, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7: time-windowed move. Two ticks 3% apart, clock advanced 60s,
    /// rule ">2% in <120s" — fires.
    #[test]
    fn time_windowed_move_fires_within_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(103), 0, 1, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7b: the same 3% move stretched to 300s does not fire — the
    /// window, not just the threshold, gates the signal.
    #[test]
    fn time_windowed_move_does_not_fire_outside_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(103), 0, 5, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Window boundary: elapsed exactly equal to max_window does not fire —
    /// same strictly-greater-only convention as the threshold boundary.
    #[test]
    fn window_boundary_equal_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(103), 0, 2, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Cold start: no reference tick yet — engine must not panic or fire.
    #[test]
    fn no_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(103), 0, 0, 0),
            reference: None,
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero-baseline reference price: pct_change is undefined — engine must
    /// map the error to `None`, not panic.
    #[test]
    fn zero_baseline_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(103), 0, 1, 0),
            reference: Some(point(dec!(0), 0, 0, 0)),
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Out-of-order tick: `current` predates `reference` (negative elapsed).
    /// Must not fire, even though the deviation exceeds the threshold —
    /// negative elapsed is a data-quality problem, not a fast move.
    #[test]
    fn negative_elapsed_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(100), 0, 0, 0),
            reference: Some(point(dec!(105), 0, 1, 0)),
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero elapsed (same-instant ticks) is the limit of an instantaneous
    /// move and does fire if the threshold is exceeded — `[0, max_window)`
    /// includes zero.
    #[test]
    fn zero_elapsed_fires_if_threshold_exceeded() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketSnapshot {
            current: point(dec!(105), 0, 0, 0),
            reference: Some(point(dec!(100), 0, 0, 0)),
        };
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.elapsed, TimeDelta::zero());
    }
}
