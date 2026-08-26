//! `SignalEngine` — pure dislocation detection. No I/O, no real clock, no
//! logging. See blueprint §2.5 and §6 tests 4–7.

use bot_core::clock::Timestamp;
use bot_core::math;
use chrono::TimeDelta;
use rust_decimal::Decimal;

use bot_core::market::{MarketWindow, PricePoint};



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
/// out. No I/O, no real clock, no logging side effects.
pub trait SignalEngine: Send + Sync {
    /// Decides whether `window` represents a dislocation worth alerting on.
    fn evaluate(&self, window: &MarketWindow) -> Option<Signal>;
}

/// A [`SignalEngine`] that fires when the absolute percentage move between
/// `reference` and `current` exceeds `threshold_pct`, provided that move
/// happened within `max_window` of non-negative elapsed time. The threshold
/// is strictly-exceeded and the window's upper bound is strictly-exceeded —
/// equal to either does not fire (pinned by tests); a zero or negative
/// elapsed is handled per [`SignalEngine::evaluate`]'s contract.
pub struct TwapSignalEngine {
    threshold_pct: Decimal,
    max_window: TimeDelta,
}

impl TwapSignalEngine {
    pub fn new(threshold_pct: Decimal, max_window: TimeDelta) -> Self {
        TwapSignalEngine {
            threshold_pct,
            max_window,
        }
    }
}

impl SignalEngine for TwapSignalEngine {
    fn evaluate(&self, window: &MarketWindow) -> Option<Signal> {
        if window.history.is_empty() {
            return None;
        }

        let first = window.history.first()?;
        let total_elapsed = window.current.ts - first.ts;
        if total_elapsed < TimeDelta::zero() || total_elapsed >= self.max_window {
            return None;
        }

        // Calculate TWAP
        let mut sum_price_time = Decimal::ZERO;
        let mut prev_tick = first;

        for tick in window.history.iter().skip(1).chain(std::iter::once(&window.current)) {
            let duration = (tick.ts - prev_tick.ts).num_seconds();
            if duration > 0 {
                sum_price_time += prev_tick.price * Decimal::from(duration);
            }
            prev_tick = tick;
        }

        let total_seconds = total_elapsed.num_seconds();
        let twap = if total_seconds == 0 {
            let sum: Decimal = window.history.iter().chain(std::iter::once(&window.current)).map(|t| t.price).sum();
            let count = Decimal::from(window.history.len() + 1);
            sum / count
        } else {
            sum_price_time / Decimal::from(total_seconds)
        };

        let magnitude_pct = math::pct_change(twap, window.current.price).ok()?;

        if magnitude_pct.abs() > self.threshold_pct {
            Some(Signal {
                magnitude_pct,
                elapsed: total_elapsed,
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

    use crate::engine::{SignalEngine, TwapSignalEngine};
    use bot_core::market::{MarketWindow, PricePoint};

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
    ) -> TwapSignalEngine {
        TwapSignalEngine::new(threshold_pct, max_window)
    }

    /// Test 4: no signal on calm market — deviation within the threshold band.
    #[test]
    fn no_signal_on_calm_market() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(101), 0, 1, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 5: signal on dislocation — deviation exceeds threshold, carries
    /// reason (sign of magnitude) and magnitude.
    #[test]
    fn signal_on_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(105), 0, 1, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(5.0000));
        assert_eq!(signal.elapsed, TimeDelta::seconds(60));
    }

    /// Test 5b: a downward dislocation also fires, with negative magnitude.
    #[test]
    fn signal_on_downward_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(95), 0, 1, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(-5.0000));
    }

    /// Test 6: deviation exactly equal to the threshold does not fire —
    /// strictly-greater fires, equal does not.
    #[test]
    fn threshold_boundary_equal_does_not_fire() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(105), 0, 1, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 6b: a deviation just over the threshold does fire — confirms the
    /// boundary test above isn't vacuously passing because nothing can fire.
    #[test]
    fn threshold_boundary_just_over_fires() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(105.01), 0, 1, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7: time-windowed move. Two ticks 3% apart, clock advanced 60s,
    /// rule ">2% in <120s" — fires.
    #[test]
    fn time_windowed_move_fires_within_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(103), 0, 1, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7b: the same 3% move stretched to 300s does not fire — the
    /// window, not just the threshold, gates the signal.
    #[test]
    fn time_windowed_move_does_not_fire_outside_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(103), 0, 5, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Window boundary: elapsed exactly equal to max_window does not fire —
    /// same strictly-greater-only convention as the threshold boundary.
    #[test]
    fn window_boundary_equal_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(103), 0, 2, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Cold start: no reference tick yet — engine must not panic or fire.
    #[test]
    fn no_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(103), 0, 0, 0),
            history: vec![],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero-baseline reference price: pct_change is undefined — engine must
    /// map the error to `None`, not panic.
    #[test]
    fn zero_baseline_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(103), 0, 1, 0),
            history: vec![point(dec!(0), 0, 0, 0)],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Out-of-order tick: `current` predates `reference` (negative elapsed).
    /// Must not fire, even though the deviation exceeds the threshold —
    /// negative elapsed is a data-quality problem, not a fast move.
    #[test]
    fn negative_elapsed_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(100), 0, 0, 0),
            history: vec![point(dec!(105), 0, 1, 0)],
        };
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero elapsed (same-instant ticks) is the limit of an instantaneous
    /// move and does fire if the threshold is exceeded — `[0, max_window)`
    /// includes zero.
    #[test]
    fn zero_elapsed_fires_if_threshold_exceeded() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = MarketWindow {
            current: point(dec!(105), 0, 0, 0),
            history: vec![point(dec!(100), 0, 0, 0)],
        };
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.elapsed, TimeDelta::zero());
    }
}
