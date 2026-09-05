//! `SignalEngine` — pure dislocation detection. No I/O, no real clock, no
//! logging. See blueprint §2.5 and §6 tests 4–7.

use bot_core::clock::Timestamp;
use bot_core::math;
use bot_core::market::{Pair, TradeRecommendation};
use chrono::TimeDelta;
use rust_decimal::Decimal;

use bot_core::market::{MarketWindow, PricePoint};
use ndarray::Array2;

/// Typed errors that can occur during signal engine initialization or operation.
#[derive(Debug, thiserror::Error)]
pub enum SignalError {
    #[error("Failed to initialize ONNX session: {0}")]
    SessionInit(String),
    #[error("I/O error loading model: {0}")]
    Io(#[from] std::io::Error),
}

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
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal>;
}

impl SignalEngine for Box<dyn SignalEngine> {
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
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
    /// Creates a new [`TwapSignalEngine`].
    ///
    /// # Arguments
    /// * `threshold_pct` — The percentage dislocation threshold (e.g. `2.0` for 2%).
    /// * `max_window` — The maximum time window allowed for the price move.
    ///
    /// # Returns
    /// An instantiated [`TwapSignalEngine`].
    pub fn new(threshold_pct: Decimal, max_window: TimeDelta) -> Self {
        TwapSignalEngine {
            threshold_pct,
            max_window,
        }
    }
}

impl SignalEngine for TwapSignalEngine {
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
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

/// Extracts 1-minute close price buckets from history and current price points,
/// forward-filling any missing minutes with the previous bucket's closing price.
/// Gap filling is capped at 120 minutes to prevent unbounded memory allocation.
pub fn extract_minute_buckets(history: &[PricePoint], current: &PricePoint) -> Vec<Decimal> {
    let mut buckets: Vec<Decimal> = Vec::new();
    let mut current_bucket_minute: Option<i64> = None;

    for tick in history.iter().chain(std::iter::once(current)) {
        let minute = tick.ts.timestamp() / 60;
        match current_bucket_minute {
            None => {
                buckets.push(tick.price);
                current_bucket_minute = Some(minute);
            }
            Some(prev_minute) => {
                if minute > prev_minute {
                    let last_close = *buckets.last().unwrap_or(&tick.price);
                    let gap_fill = std::cmp::min(minute - prev_minute - 1, 120);
                    for _ in 0..gap_fill {
                        buckets.push(last_close);
                    }
                    buckets.push(tick.price);
                    current_bucket_minute = Some(minute);
                } else if minute == prev_minute {
                    if let Some(last) = buckets.last_mut() {
                        *last = tick.price;
                    }
                }
            }
        }
    }

    buckets
}

fn calculate_rsi(prices: &[Decimal], period: usize) -> Option<Decimal> {
    if period == 0 || prices.len() <= period {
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
        if avg_gain == Decimal::ZERO {
            return Some(Decimal::from(50)); // Flat market: neutral RSI
        }
        return Some(Decimal::from(100)); // All gains, no losses: RSI = 100
    }
    
    let rs = match avg_gain.checked_div(avg_loss) {
        Some(val) => val,
        None => return Some(Decimal::from(100)), // Overflows imply overwhelming gains
    };
    let denom = Decimal::ONE.checked_add(rs)?;
    let term = Decimal::from(100).checked_div(denom)?;
    let rsi = Decimal::from(100).checked_sub(term)?;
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

/// Quantitative technical analysis signal engine computing RSI and MACD crossovers.
/// Evaluates momentum and mean-reversion over 1-minute bucketed candle closes.
#[derive(Debug, Clone, Copy)]
pub struct QuantSignalEngine {
    /// RSI calculation lookback period in 1-minute bars (e.g. 14).
    pub rsi_period: usize,
    /// Fast EMA period for MACD calculation in 1-minute bars (e.g. 12).
    pub macd_fast: usize,
    /// Slow EMA period for MACD calculation in 1-minute bars (e.g. 26).
    pub macd_slow: usize,
    /// Signal EMA smoothing period for MACD in 1-minute bars (e.g. 9).
    pub macd_signal: usize,
}

impl QuantSignalEngine {
    /// Creates a new [`QuantSignalEngine`].
    ///
    /// # Arguments
    /// * `rsi_period` — RSI calculation lookback period (number of 1-minute bars).
    /// * `macd_fast` — Fast EMA period for MACD.
    /// * `macd_slow` — Slow EMA period for MACD.
    /// * `macd_signal` — Signal line EMA period for MACD.
    ///
    /// # Returns
    /// An instantiated [`QuantSignalEngine`].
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
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
        if window.history.is_empty() {
            return None;
        }

        let buckets = extract_minute_buckets(window.history, &window.current);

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

/// Pure helper mapping probability or discrete label to trade recommendation.
///
/// # Arguments
/// * `prob_up` — Model output probability of upward price movement (class 1), if available.
/// * `discrete_label` — Discrete class prediction label (1 for Buy, 0 for Sell), if probabilities are absent.
///
/// # Returns
/// `Some(TradeRecommendation)` if confidence threshold is met or discrete label is unambiguous; otherwise `None`.
pub fn classify_recommendation(
    prob_up: Option<f32>,
    discrete_label: Option<i64>,
) -> Option<TradeRecommendation> {
    match prob_up {
        Some(p) => {
            if p >= 0.60 {
                Some(TradeRecommendation::Buy)
            } else if p <= 0.40 {
                Some(TradeRecommendation::Sell)
            } else {
                None // Neutral / Hold: confidence threshold not reached
            }
        }
        None => match discrete_label {
            Some(1) => Some(TradeRecommendation::Buy),
            Some(0) => Some(TradeRecommendation::Sell),
            _ => None,
        },
    }
}

/// Machine learning signal engine running in-memory ONNX Random Forest model inference.
/// Computes features `[price, rsi, macd, macd_signal, macd_diff]` and maps class probabilities
/// to trade recommendations using calibrated confidence thresholds.
pub struct AiSignalEngine {
    /// In-memory ONNX Runtime session protected by mutex for non-blocking multi-thread access.
    pub session: std::sync::Mutex<ort::session::Session>,
    /// Path to the ONNX model file on disk.
    pub model_path: std::path::PathBuf,
    /// RSI lookback period in 1-minute bars.
    pub rsi_period: usize,
    /// MACD fast EMA period in 1-minute bars.
    pub macd_fast: usize,
    /// MACD slow EMA period in 1-minute bars.
    pub macd_slow: usize,
    /// MACD signal EMA period in 1-minute bars.
    pub macd_signal: usize,
}

impl AiSignalEngine {
    /// Initializes an [`AiSignalEngine`] by loading and optimizing an ONNX model from disk.
    ///
    /// # Arguments
    /// * `model_path` — Filesystem path to the exported `.onnx` model file.
    /// * `rsi_period` — Lookback period for technical RSI feature computation (1-minute bars).
    /// * `macd_fast` — Fast EMA period for technical MACD feature computation.
    /// * `macd_slow` — Slow EMA period for technical MACD feature computation.
    /// * `macd_signal` — Signal smoothing EMA period for technical MACD feature computation.
    ///
    /// # Returns
    /// An initialized [`AiSignalEngine`] ready for in-memory inference.
    ///
    /// # Errors
    /// Returns [`SignalError::SessionInit`] if ONNX session compilation or model loading fails.
    /// Returns [`SignalError::Io`] if reading the model file from disk fails.
    pub fn new(
        model_path: &std::path::Path,
        rsi_period: usize,
        macd_fast: usize,
        macd_slow: usize,
        macd_signal: usize,
    ) -> Result<Self, SignalError> {
        let session = ort::session::Session::builder()
            .map_err(|e| SignalError::SessionInit(format!("builder error: {e:?}")))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|e| SignalError::SessionInit(format!("opt error: {e:?}")))?
            .commit_from_file(model_path)
            .map_err(|e| SignalError::SessionInit(format!("model load error: {e:?}")))?;

        Ok(Self {
            session: std::sync::Mutex::new(session),
            model_path: model_path.to_path_buf(),
            rsi_period,
            macd_fast,
            macd_slow,
            macd_signal,
        })
    }
}

impl SignalEngine for AiSignalEngine {
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
        if window.history.is_empty() {
            return None;
        }

        let buckets = extract_minute_buckets(window.history, &window.current);

        let min_buckets = std::cmp::max(self.rsi_period, self.macd_slow + self.macd_signal);
        if buckets.len() <= min_buckets {
            return None; 
        }

        let rsi = calculate_rsi(&buckets, self.rsi_period)?;
        let (macd, macd_signal) = calculate_macd(&buckets, self.macd_fast, self.macd_slow, self.macd_signal)?;
        let macd_diff = macd - macd_signal;
        
        let price_f32: f32 = window.current.price.try_into().ok()?;
        let rsi_f32: f32 = rsi.try_into().ok()?;
        let macd_f32: f32 = macd.try_into().ok()?;
        let signal_f32: f32 = macd_signal.try_into().ok()?;
        let diff_f32: f32 = macd_diff.try_into().ok()?;

        // Feature vector matches train.py: ['price', 'rsi', 'macd', 'macd_signal', 'macd_diff']
        let input_array = match Array2::from_shape_vec((1, 5), vec![price_f32, rsi_f32, macd_f32, signal_f32, diff_f32]) {
            Ok(arr) => arr,
            Err(e) => {
                tracing::error!("Failed to construct feature array: {:?}", e);
                return None;
            }
        };
        
        // Convert to ort tensor.
        let input_tensor = match ort::value::Value::from_array(input_array) {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("Failed to convert feature array to ONNX tensor: {:?}", e);
                return None;
            }
        };

        let mut session = match self.session.lock() {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("Failed to acquire lock on ONNX session: {:?}", e);
                return None;
            }
        };

        let input_name = match session.inputs().first() {
            Some(i) => i.name().to_string(),
            None => {
                tracing::error!("ONNX model has no input tensors defined");
                return None;
            }
        };
        
        let inputs = ort::inputs![input_name => input_tensor];
        let outputs = match session.run(inputs) {
            Ok(out) => out,
            Err(e) => {
                tracing::error!("ONNX model execution failed: {:?}", e);
                return None;
            }
        };
        
        // Probability thresholding:
        // Attempt to extract probability slice from outputs[1] if present.
        let prob_up: Option<f32> = if outputs.len() > 1 {
            outputs.get(1).and_then(|out| {
                out.try_extract_tensor::<f32>().ok().and_then(|tensor| {
                    tensor.1.get(1).copied()
                })
            })
        } else {
            None
        };

        let discrete_label = if prob_up.is_none() {
            outputs.first().and_then(|output_value| {
                output_value.try_extract_tensor::<i64>().ok().and_then(|t| t.1.first().copied())
            })
        } else {
            None
        };

        let recommendation = classify_recommendation(prob_up, discrete_label);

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
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;
    use bot_core::market::{Pair, TradeRecommendation};

    use crate::engine::{
        calculate_macd, calculate_rsi, extract_minute_buckets, QuantSignalEngine, SignalEngine,
        TwapSignalEngine,
    };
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
    fn test_calculate_rsi_flat_market_returns_50() {
        let prices = vec![dec!(100); 20];
        let rsi = calculate_rsi(&prices, 14).expect("RSI should compute for flat market");
        assert_eq!(rsi, dec!(50));
    }

    #[test]
    fn test_calculate_rsi_all_gains_returns_100() {
        let prices: Vec<Decimal> = (0..20).map(|i| dec!(100) + Decimal::from(i)).collect();
        let rsi = calculate_rsi(&prices, 14).expect("RSI should compute for all-gains market");
        assert_eq!(rsi, dec!(100));
    }

    #[test]
    fn test_calculate_rsi_all_losses_returns_0() {
        let prices: Vec<Decimal> = (0..20).map(|i| dec!(200) - Decimal::from(i)).collect();
        let rsi = calculate_rsi(&prices, 14).expect("RSI should compute for all-losses market");
        assert_eq!(rsi, dec!(0));
    }

    #[test]
    fn test_calculate_macd() {
        let prices: Vec<Decimal> = (0..35).map(|i| dec!(100) + Decimal::from(i)).collect();
        let (macd, signal) = calculate_macd(&prices, 12, 26, 9).unwrap();
        assert!(macd != dec!(0));
        assert!(signal != dec!(0));
    }

    #[test]
    fn test_extract_minute_buckets_forward_filling() {
        let p1 = point(dec!(100), 0, 0, 0); // min 0: 100
        let p2 = point(dec!(102), 0, 0, 30); // min 0: 102
        let p3 = point(dec!(105), 0, 3, 0); // min 3: 105 (gaps: min 1 and 2 filled with 102)
        
        let history = [p1, p2];
        let buckets = extract_minute_buckets(&history, &p3);
        assert_eq!(buckets, vec![dec!(102), dec!(102), dec!(102), dec!(105)]);
    }

    fn ts(hour: u32, min: u32, sec: u32) -> Timestamp {
        Timestamp::from_utc(Utc.with_ymd_and_hms(2024, 1, 1, hour, min, sec).unwrap())
    }

    fn point(price: Decimal, hour: u32, min: u32, sec: u32) -> PricePoint {
        PricePoint {
            price,
            ts: ts(hour, min, sec),
        }
    }

    fn engine(
        threshold_pct: Decimal,
        max_window: TimeDelta,
    ) -> TwapSignalEngine {
        TwapSignalEngine::new(threshold_pct, max_window)
    }

    fn window<'a>(current: PricePoint, history: &'a [PricePoint]) -> MarketWindow<'a> {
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
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(101), 0, 1, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 5: signal on dislocation — deviation exceeds threshold, carries
    /// reason (sign of magnitude) and magnitude.
    #[test]
    fn signal_on_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(105), 0, 1, 0), &hist);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(5.0000));
        assert_eq!(signal.elapsed, TimeDelta::seconds(60));
        assert_eq!(signal.recommendation, TradeRecommendation::Sell);
    }

    /// Test 5b: a downward dislocation also fires, with negative magnitude.
    #[test]
    fn signal_on_downward_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(95), 0, 1, 0), &hist);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.magnitude_pct, dec!(-5.0000));
        assert_eq!(signal.recommendation, TradeRecommendation::Buy);
    }

    /// Test 6: deviation exactly equal to the threshold does not fire —
    /// strictly-greater fires, equal does not.
    #[test]
    fn threshold_boundary_equal_does_not_fire() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(105), 0, 1, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Test 6b: a deviation just over the threshold does fire — confirms the
    /// boundary test above isn't vacuously passing because nothing can fire.
    #[test]
    fn threshold_boundary_just_over_fires() {
        let e = engine(dec!(5), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(105.01), 0, 1, 0), &hist);
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7: time-windowed move. Two ticks 3% apart, clock advanced 60s,
    /// rule ">2% in <120s" — fires.
    #[test]
    fn time_windowed_move_fires_within_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(103), 0, 1, 0), &hist);
        assert!(e.evaluate(&snapshot).is_some());
    }

    /// Test 7b: the same 3% move stretched to 300s does not fire — the
    /// window, not just the threshold, gates the signal.
    #[test]
    fn time_windowed_move_does_not_fire_outside_window() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(103), 0, 5, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Window boundary: elapsed exactly equal to max_window does not fire —
    /// same strictly-greater-only convention as the threshold boundary.
    #[test]
    fn window_boundary_equal_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(103), 0, 2, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Cold start: no reference tick yet — engine must not panic or fire.
    #[test]
    fn no_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [];
        let snapshot = window(point(dec!(103), 0, 0, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero-baseline reference price: pct_change is undefined — engine must
    /// map the error to `None`, not panic.
    #[test]
    fn zero_baseline_reference_yields_no_signal() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(0), 0, 0, 0)];
        let snapshot = window(point(dec!(103), 0, 1, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Out-of-order tick: `current` predates `reference` (negative elapsed).
    /// Must not fire, even though the deviation exceeds the threshold —
    /// negative elapsed is a data-quality problem, not a fast move.
    #[test]
    fn negative_elapsed_does_not_fire() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(105), 0, 1, 0)];
        let snapshot = window(point(dec!(100), 0, 0, 0), &hist);
        assert!(e.evaluate(&snapshot).is_none());
    }

    /// Zero elapsed (same-instant ticks) is the limit of an instantaneous
    /// move and does fire if the threshold is exceeded — `[0, max_window)`
    /// includes zero.
    #[test]
    fn zero_elapsed_fires_if_threshold_exceeded() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(105), 0, 0, 0), &hist);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert_eq!(signal.elapsed, TimeDelta::zero());
    }

    #[test]
    fn test_calculate_rsi_period_zero_does_not_panic() {
        let prices = vec![dec!(100), dec!(105)];
        assert_eq!(calculate_rsi(&prices, 0), None);
    }
}
