//! Model inputs for [`crate::engine::AiSignalEngine`], defined once here and
//! used both to export training data and to run the live model, so training
//! and live inference cannot compute features differently.
//!
//! Every feature is scale-free (a ratio or a bounded index), so a model
//! trained at one price level still applies at another.

use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use crate::engine::{calculate_macd, calculate_rsi};

/// Closed 1-minute bars each feature vector is computed from. The window is
/// fixed because RSI and MACD depend on where their smoothing starts.
pub const AI_LOOKBACK_BARS: usize = 64;

/// Column names, in [`ai_features`] order; the training export writes these.
pub const AI_FEATURE_NAMES: [&str; 7] = [
    "ret_1",
    "ret_5",
    "ret_15",
    "ret_30",
    "volatility_30",
    "rsi_14",
    "macd_hist_pct",
];

/// Computes the model's input vector from the latest closed bars.
///
/// # Arguments
/// * `closes` — closed 1-minute bar closes, oldest first; only the last
///   [`AI_LOOKBACK_BARS`] are used.
///
/// # Returns
/// `[ret_1, ret_5, ret_15, ret_30, volatility_30, rsi_14, macd_hist_pct]`:
/// * `ret_k` — fractional return over the last `k` bars (`0.01` = +1%);
/// * `volatility_30` — population standard deviation of the last 30 one-bar returns;
/// * `rsi_14` — 14-bar RSI scaled to `[0, 1]`;
/// * `macd_hist_pct` — MACD(12, 26, 9) histogram as a fraction of the last close.
///
/// `None` if fewer than [`AI_LOOKBACK_BARS`] closes are given or any close is not positive.
pub fn ai_features(closes: &[Decimal]) -> Option<[f64; 7]> {
    let window = closes.get(closes.len().checked_sub(AI_LOOKBACK_BARS)?..)?;
    if window.iter().any(|c| *c <= Decimal::ZERO) {
        return None;
    }
    let last = *window.last()?;
    let ret = |bars: usize| last / window[window.len() - 1 - bars] - Decimal::ONE;

    let one_bar: Vec<Decimal> = window[window.len() - 31..]
        .windows(2)
        .map(|w| w[1] / w[0] - Decimal::ONE)
        .collect();
    let n = Decimal::from(one_bar.len());
    let mean = one_bar.iter().sum::<Decimal>() / n;
    let variance = one_bar
        .iter()
        .map(|r| (r - mean) * (r - mean))
        .sum::<Decimal>()
        / n;

    let rsi = calculate_rsi(window, 14)? / Decimal::ONE_HUNDRED;
    let (macd, signal) = calculate_macd(window, 12, 26, 9)?;

    Some([
        ret(1).to_f64()?,
        ret(5).to_f64()?,
        ret(15).to_f64()?,
        ret(30).to_f64()?,
        variance.to_f64()?.sqrt(),
        rsi.to_f64()?,
        ((macd - signal) / last).to_f64()?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn close_to(actual: f64, expected: f64) -> bool {
        (actual - expected).abs() < 1e-12
    }

    #[test]
    fn too_few_bars_yield_none() {
        assert_eq!(ai_features(&vec![dec!(100); AI_LOOKBACK_BARS - 1]), None);
    }

    #[test]
    fn non_positive_prices_yield_none() {
        let mut closes = vec![dec!(100); AI_LOOKBACK_BARS];
        closes[10] = dec!(0);
        assert_eq!(ai_features(&closes), None);
    }

    #[test]
    fn flat_market_has_no_returns_no_volatility_and_neutral_rsi() {
        assert_eq!(
            ai_features(&vec![dec!(100); AI_LOOKBACK_BARS]),
            Some([0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0])
        );
    }

    #[test]
    fn returns_are_measured_from_the_last_close() {
        // 100, 101, ..., 163: the last close is 163.
        let closes: Vec<Decimal> = (100..164).map(Decimal::from).collect();
        let f = ai_features(&closes).unwrap();
        assert!(close_to(f[0], 163.0 / 162.0 - 1.0), "ret_1 {}", f[0]);
        assert!(close_to(f[1], 163.0 / 158.0 - 1.0), "ret_5 {}", f[1]);
        assert!(close_to(f[2], 163.0 / 148.0 - 1.0), "ret_15 {}", f[2]);
        assert!(close_to(f[3], 163.0 / 133.0 - 1.0), "ret_30 {}", f[3]);
        assert!(f[4] > 0.0, "a rising line still has varying % returns");
        assert_eq!(f[5], 1.0, "only gains means RSI 100");
    }

    #[test]
    fn accelerating_rise_has_positive_macd_histogram() {
        let closes: Vec<Decimal> = (0..AI_LOOKBACK_BARS as i64)
            .map(|i| dec!(100) + Decimal::from(i * i) / dec!(10))
            .collect();
        let f = ai_features(&closes).unwrap();
        assert!(
            f[6] > 0.0,
            "histogram {} should be positive while momentum grows",
            f[6]
        );
    }

    #[test]
    fn bars_older_than_the_lookback_do_not_matter() {
        let recent: Vec<Decimal> = (0..AI_LOOKBACK_BARS as i64)
            .map(|i| dec!(2000) + Decimal::from(i % 7))
            .collect();
        let mut longer = vec![dec!(1), dec!(5000), dec!(3)];
        longer.extend(&recent);
        let expected = ai_features(&recent);
        assert!(expected.is_some());
        assert_eq!(ai_features(&longer), expected);
    }
}
