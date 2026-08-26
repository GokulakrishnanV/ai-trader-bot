//! `SignalEngine` — pure dislocation detection. No I/O, no real clock, no
//! logging. See blueprint §2.5 and §6 tests 4–7.

use bot_core::clock::Timestamp;
use bot_core::math;
use bot_core::market::{Pair, TradeRecommendation};
use chrono::TimeDelta;
use rust_decimal::Decimal;

use bot_core::market::{MarketWindow, PricePoint};
use ndarray::{Array, Array2};
use std::sync::Arc;

/// A fired dislocation signal. Carries data, not a pre-formatted message —
/// composing the human-readable reason is the notifier's job, not this pure
/// engine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    /// The trading pair this signal is for.
    pub pair: Pair,
    /// The current price at the time of the signal.
    pub price: Decimal,
    /// Signed percentage change from `reference` to `current`, rounded to 4
    /// decimal places by [`math::pct_change`] (e.g. `5.0000` for a 5% rise,
    /// `-5.0000` for a 5% drop).
    pub magnitude_pct: Decimal,
    /// Elapsed time from `reference.ts` to `current.ts`. Always
    /// non-negative — see [`SignalEngine::evaluate`]'s contract.
    pub elapsed: TimeDelta,
    /// The recommended action based on the signal logic.
    pub recommendation: TradeRecommendation,
}

/// Pure detection logic: takes market state in, returns an optional signal
/// out. No I/O, no real clock, no logging side effects.
pub trait SignalEngine: Send + Sync {
    /// Takes a sliding window of historical and current ticks, returning
    /// a Signal if one should be fired.
    fn evaluate(&self, window: &MarketWindow) -> Option<Signal>;
}

impl SignalEngine for Box<dyn SignalEngine> {
    fn evaluate(&self, window: &MarketWindow) -> Option<Signal> {
        self.as_ref().evaluate(window)
    }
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
            // Mean-reversion logic: drop = buy, spike = sell
            let recommendation = if magnitude_pct < Decimal::ZERO {
                TradeRecommendation::Buy
            } else {
                TradeRecommendation::Sell
            };

            Some(Signal {
                pair: window.pair.clone(),
                price: window.current.price,
                magnitude_pct,
                elapsed: total_elapsed,
                recommendation,
            })
        } else {
            None
        }
    }
}

// --- Quant Engine Math ---

fn calculate_rsi(prices: &[Decimal], period: usize) -> Option<Decimal> {
    if prices.len() <= period {
        return None;
    }
    
    let mut gains = Decimal::ZERO;
    let mut losses = Decimal::ZERO;
    
    for i in 1..=period {
        let change = prices[i] - prices[i-1];
        if change > Decimal::ZERO {
            gains += change;
        } else {
            losses -= change;
        }
    }
    
    let mut avg_gain = gains / Decimal::from(period);
    let mut avg_loss = losses / Decimal::from(period);
    
    for i in (period + 1)..prices.len() {
        let change = prices[i] - prices[i-1];
        let (gain, loss) = if change > Decimal::ZERO {
            (change, Decimal::ZERO)
        } else {
            (Decimal::ZERO, -change)
        };
        
        avg_gain = (avg_gain * Decimal::from(period - 1) + gain) / Decimal::from(period);
        avg_loss = (avg_loss * Decimal::from(period - 1) + loss) / Decimal::from(period);
    }
    
    if avg_loss == Decimal::ZERO {
        return Some(Decimal::from(100)); // RSI = 100
    }
    
    let rs = avg_gain / avg_loss;
    let rsi = Decimal::from(100) - (Decimal::from(100) / (Decimal::ONE + rs));
    Some(rsi)
}

fn calculate_ema(prices: &[Decimal], period: usize) -> Option<Vec<Decimal>> {
    if prices.len() < period || period == 0 {
        return None;
    }
    
    let mut emas = Vec::with_capacity(prices.len());
    let multiplier = Decimal::from(2) / Decimal::from(period + 1);
    
    // Initial SMA
    let sum: Decimal = prices.iter().take(period).sum();
    let sma = sum / Decimal::from(period);
    
    for _ in 0..period-1 {
        emas.push(Decimal::ZERO);
    }
    emas.push(sma);
    
    for i in period..prices.len() {
        let prev_ema = emas[i-1];
        let ema = (prices[i] - prev_ema) * multiplier + prev_ema;
        emas.push(ema);
    }
    
    Some(emas)
}

fn calculate_macd(prices: &[Decimal], fast_period: usize, slow_period: usize, signal_period: usize) -> Option<(Decimal, Decimal)> {
    let fast_emas = calculate_ema(prices, fast_period)?;
    let slow_emas = calculate_ema(prices, slow_period)?;
    
    let mut macd_line = Vec::with_capacity(prices.len());
    for i in 0..prices.len() {
        if i >= slow_period - 1 {
            macd_line.push(fast_emas[i] - slow_emas[i]);
        } else {
            macd_line.push(Decimal::ZERO);
        }
    }
    
    let valid_macd = &macd_line[(slow_period - 1)..];
    let signal_emas = calculate_ema(valid_macd, signal_period)?;
    
    let current_macd = *macd_line.last()?;
    let current_signal = *signal_emas.last()?;
    
    Some((current_macd, current_signal))
}

pub struct QuantSignalEngine {
    pub rsi_period: usize,
    pub macd_fast: usize,
    pub macd_slow: usize,
    pub macd_signal: usize,
}

impl QuantSignalEngine {
    pub fn new(rsi_period: usize, macd_fast: usize, macd_slow: usize, macd_signal: usize) -> Self {
        Self {
            rsi_period,
            macd_fast,
            macd_slow,
            macd_signal,
        }
    }
}

impl SignalEngine for QuantSignalEngine {
    fn evaluate(&self, window: &MarketWindow) -> Option<Signal> {
        if window.history.is_empty() {
            return None;
        }

        // To calculate meaningful indicators, we need bucketed prices (e.g., 1-minute close prices).
        // Since we have ticks, let's build 1-minute buckets from the history.
        let mut buckets: Vec<Decimal> = Vec::new();
        let mut current_bucket_minute = -1;

        for tick in window.history.iter().chain(std::iter::once(&window.current)) {
            let minute = tick.ts.timestamp() / 60;
            if minute != current_bucket_minute {
                buckets.push(tick.price);
                current_bucket_minute = minute;
            } else {
                // Update the close price of the current bucket
                if let Some(last) = buckets.last_mut() {
                    *last = tick.price;
                }
            }
        }

        // We need enough buckets to calculate MACD (slow_period + signal_period)
        let min_buckets = std::cmp::max(self.rsi_period, self.macd_slow + self.macd_signal);
        if buckets.len() <= min_buckets {
            return None; // Not enough data
        }

        let rsi = calculate_rsi(&buckets, self.rsi_period)?;
        let (macd, macd_signal) = calculate_macd(&buckets, self.macd_fast, self.macd_slow, self.macd_signal)?;

        // Strategy:
        // Buy if RSI < 30 (Oversold) AND MACD > Signal (Bullish crossover momentum)
        // Sell if RSI > 70 (Overbought) AND MACD < Signal (Bearish crossover momentum)

        let is_oversold = rsi < Decimal::from(30);
        let is_overbought = rsi > Decimal::from(70);
        let is_bullish_macd = macd > macd_signal;
        let is_bearish_macd = macd < macd_signal;

        let recommendation = if is_oversold && is_bullish_macd {
            Some(TradeRecommendation::Buy)
        } else if is_overbought && is_bearish_macd {
            Some(TradeRecommendation::Sell)
        } else {
            None
        };

        if let Some(rec) = recommendation {
            let first_tick = window.history.first()?;
            let total_elapsed = window.current.ts - first_tick.ts;
            let magnitude_pct = math::pct_change(first_tick.price, window.current.price).ok()?;
            
            Some(Signal {
                pair: window.pair.clone(),
                price: window.current.price,
                magnitude_pct,
                elapsed: total_elapsed,
                recommendation: rec,
            })
        } else {
            None
        }
    }
}

pub struct AiSignalEngine {
    pub session: std::sync::Mutex<ort::session::Session>,
    pub model_path: std::path::PathBuf,
    pub last_modified: std::sync::Mutex<std::time::SystemTime>,
    pub rsi_period: usize,
    pub macd_fast: usize,
    pub macd_slow: usize,
    pub macd_signal: usize,
}

impl AiSignalEngine {
    pub fn new(model_path: &std::path::Path, rsi_period: usize, macd_fast: usize, macd_slow: usize, macd_signal: usize) -> anyhow::Result<Self> {
        let session = ort::session::Session::builder().map_err(|e| anyhow::anyhow!("builder error: {:?}", e))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3).map_err(|e| anyhow::anyhow!("opt error: {:?}", e))?
            .commit_from_file(model_path).map_err(|e| anyhow::anyhow!("model load error: {:?}", e))?;
            
        let metadata = std::fs::metadata(model_path)?;
        let last_modified = metadata.modified()?;
            
        Ok(Self {
            session: std::sync::Mutex::new(session),
            model_path: model_path.to_path_buf(),
            last_modified: std::sync::Mutex::new(last_modified),
            rsi_period,
            macd_fast,
            macd_slow,
            macd_signal,
        })
    }
}

impl SignalEngine for AiSignalEngine {
    fn evaluate(&self, window: &MarketWindow) -> Option<Signal> {
        // Hot-swapping check
        if let Ok(metadata) = std::fs::metadata(&self.model_path) {
            if let Ok(modified) = metadata.modified() {
                let mut last = self.last_modified.lock().unwrap();
                if modified > *last {
                    tracing::info!("Model file updated! Hot-swapping AI Engine session...");
                    let res: anyhow::Result<ort::session::Session> = (|| {
                        let session = ort::session::Session::builder().map_err(|e| anyhow::anyhow!("builder error: {:?}", e))?
                            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3).map_err(|e| anyhow::anyhow!("opt error: {:?}", e))?
                            .commit_from_file(&self.model_path).map_err(|e| anyhow::anyhow!("load error: {:?}", e))?;
                        Ok(session)
                    })();
                        
                    match res {
                        Ok(new_session) => {
                            let mut session = self.session.lock().unwrap();
                            *session = new_session;
                            *last = modified;
                            tracing::info!("Successfully hot-swapped new model.");
                        },
                        Err(e) => {
                            tracing::error!("Failed to hot-swap model: {:?}", e);
                        }
                    }
                }
            }
        }

        if window.history.is_empty() {
            return None;
        }

        let mut buckets: Vec<Decimal> = Vec::new();
        let mut current_bucket_minute = -1;

        for tick in window.history.iter().chain(std::iter::once(&window.current)) {
            let minute = tick.ts.timestamp() / 60;
            if minute != current_bucket_minute {
                buckets.push(tick.price);
                current_bucket_minute = minute;
            } else {
                if let Some(last) = buckets.last_mut() {
                    *last = tick.price;
                }
            }
        }

        let min_buckets = std::cmp::max(self.rsi_period, self.macd_slow + self.macd_signal);
        if buckets.len() <= min_buckets {
            return None; 
        }

        let rsi = calculate_rsi(&buckets, self.rsi_period)?;
        let (macd, macd_signal) = calculate_macd(&buckets, self.macd_fast, self.macd_slow, self.macd_signal)?;
        let macd_diff = macd - macd_signal;
        
        let price_f32 = window.current.price.try_into().unwrap_or(0.0f32);
        let rsi_f32 = rsi.try_into().unwrap_or(0.0f32);
        let macd_f32 = macd.try_into().unwrap_or(0.0f32);
        let signal_f32 = macd_signal.try_into().unwrap_or(0.0f32);
        let diff_f32 = macd_diff.try_into().unwrap_or(0.0f32);

        // Feature vector matches train.py: ['price', 'rsi', 'macd', 'macd_signal', 'macd_diff']
        let input_array = Array2::from_shape_vec((1, 5), vec![price_f32, rsi_f32, macd_f32, signal_f32, diff_f32]).ok()?;
        
        // Convert to ort tensor.
        let input_tensor = ort::value::Value::from_array(input_array).ok()?;
        // Get input name
        let mut session = self.session.lock().unwrap();
        let input_name = session.inputs()[0].name().to_string();
        
        let inputs = ort::inputs![input_name => input_tensor];
        let outputs = session.run(inputs).ok()?;
        let output_value = &outputs[0];
        
        // RandomForest output is usually [batch_size, num_classes] or just [batch_size] for binary labels.
        // skl2onnx outputs a sequence of labels (output 0) and probabilities (output 1).
        // Let's grab the label tensor (output 0)
        let label = match output_value.try_extract_tensor::<i64>() {
            Ok(t) => {
                let slice = t.1;
                slice[0]
            },
            Err(_) => {
                // Sometimes label is INT64 depending on scikit-learn
                return None;
            }
        };

        let recommendation = if label == 1 {
            Some(TradeRecommendation::Buy)
        } else {
            Some(TradeRecommendation::Sell)
        };

        if let Some(rec) = recommendation {
            let first_tick = window.history.first()?;
            let total_elapsed = window.current.ts - first_tick.ts;
            let magnitude_pct = math::pct_change(first_tick.price, window.current.price).ok()?;
            
            Some(Signal {
                pair: window.pair.clone(),
                price: window.current.price,
                magnitude_pct,
                elapsed: total_elapsed,
                recommendation: rec,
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
    use bot_core::market::{Pair, TradeRecommendation};

    use crate::engine::{SignalEngine, TwapSignalEngine, QuantSignalEngine, calculate_rsi, calculate_macd};
    use bot_core::market::{MarketWindow, PricePoint};

    #[test]
    fn test_calculate_rsi() {
        let prices = vec![
            dec!(44.34), dec!(44.09), dec!(44.15), dec!(43.61), dec!(44.33),
            dec!(44.83), dec!(45.10), dec!(45.42), dec!(45.84), dec!(46.08),
            dec!(45.89), dec!(46.03), dec!(45.61), dec!(46.28), dec!(46.28)
        ];
        
        let rsi = calculate_rsi(&prices, 14).unwrap();
        // roughly ~70 for this sequence
        assert!(rsi > dec!(60) && rsi < dec!(80));
    }

    #[test]
    fn test_calculate_macd() {
        let prices: Vec<rust_decimal::Decimal> = (0..35).map(|i| dec!(100) + rust_decimal::Decimal::from(i)).collect();
        let (macd, signal) = calculate_macd(&prices, 12, 26, 9).unwrap();
        // Just checking it computes without panicking for an uptrend
        assert!(macd != dec!(0));
        assert!(signal != dec!(0));
    }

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

    fn window(current: PricePoint, history: Vec<PricePoint>) -> MarketWindow {
        MarketWindow {
            pair: Pair::new("TEST/USD"),
            current,
            history,
        }
    }

    /// Test 4: no signal on calm market — deviation within the threshold band.
    #[test]
    fn no_signal_on_calm_market() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(101), 0, 1, 0), vec![point(dec!(100), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 5: signal on dislocation — deviation exceeds threshold, carries
    /// reason (sign of magnitude) and magnitude.
    #[test]
    fn signal_on_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(105), 0, 1, 0), vec![point(dec!(100), 0, 0, 0)]);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(5.0000));
        assert_eq!(signal.elapsed, TimeDelta::seconds(60));
        assert_eq!(signal.recommendation, TradeRecommendation::Sell); // Spike means Sell
    }

    /// Test 5b: a downward dislocation also fires, with negative magnitude.
    #[test]
    fn signal_on_downward_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(95), 0, 1, 0), vec![point(dec!(100), 0, 0, 0)]);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(-5.0000));
        assert_eq!(signal.recommendation, TradeRecommendation::Buy); // Drop means Buy
    }

    /// Test 6: deviation exactly equal to the threshold does not fire —
    /// strictly-greater fires, equal does not.
    #[test]
    fn threshold_boundary_equal_does_not_fire() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(105), 0, 1, 0), vec![point(dec!(100), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 6b: a deviation just over the threshold does fire — confirms the
    /// boundary test above isn't vacuously passing because nothing can fire.
    #[test]
    fn threshold_boundary_just_over_fires() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(105.01), 0, 1, 0), vec![point(dec!(100), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7: time-windowed move. Two ticks 3% apart, clock advanced 60s,
    /// rule ">2% in <120s" — fires.
    #[test]
    fn time_windowed_move_fires_within_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(103), 0, 1, 0), vec![point(dec!(100), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7b: the same 3% move stretched to 300s does not fire — the
    /// window, not just the threshold, gates the signal.
    #[test]
    fn time_windowed_move_does_not_fire_outside_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(103), 0, 5, 0), vec![point(dec!(100), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Window boundary: elapsed exactly equal to max_window does not fire —
    /// same strictly-greater-only convention as the threshold boundary.
    #[test]
    fn window_boundary_equal_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(103), 0, 2, 0), vec![point(dec!(100), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Cold start: no reference tick yet — engine must not panic or fire.
    #[test]
    fn no_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(103), 0, 0, 0), vec![]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero-baseline reference price: pct_change is undefined — engine must
    /// map the error to `None`, not panic.
    #[test]
    fn zero_baseline_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(103), 0, 1, 0), vec![point(dec!(0), 0, 0, 0)]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Out-of-order tick: `current` predates `reference` (negative elapsed).
    /// Must not fire, even though the deviation exceeds the threshold —
    /// negative elapsed is a data-quality problem, not a fast move.
    #[test]
    fn negative_elapsed_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(100), 0, 0, 0), vec![point(dec!(105), 0, 1, 0)]);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero elapsed (same-instant ticks) is the limit of an instantaneous
    /// move and does fire if the threshold is exceeded — `[0, max_window)`
    /// includes zero.
    #[test]
    fn zero_elapsed_fires_if_threshold_exceeded() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let snapshot = window(point(dec!(105), 0, 0, 0), vec![point(dec!(100), 0, 0, 0)]);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.elapsed, TimeDelta::zero());
    }
}
