//! `SignalEngine` — pure dislocation detection. No I/O, no real clock, no
//! logging. See blueprint §2.5 and §6 tests 4–7.

use bot_core::market::{Pair, TradeRecommendation};
use bot_core::math;
use chrono::TimeDelta;
use rust_decimal::Decimal;

use bot_core::market::{MarketWindow, PricePoint};
use ndarray::Array2;

use crate::features::{AI_FEATURE_NAMES, AI_LOOKBACK_BARS, ai_features};

/// Typed errors that can occur during signal engine initialization or operation.
#[derive(Debug, thiserror::Error)]
pub enum SignalError {
    #[error("Failed to initialize ONNX session: {0}")]
    SessionInit(String),
    #[error("I/O error loading model: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid engine parameter: {0}")]
    InvalidParameter(String),
}

/// A fired trading signal. Carries data, not a pre-formatted message —
/// composing the human-readable explanation is the notifier's job, not this
/// pure engine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    /// The trading pair this signal is for.
    pub pair: Pair,
    /// Price at the time of the signal, in quote-per-base units (e.g. USDC per WETH).
    pub price: Decimal,
    /// The recommended action.
    pub recommendation: TradeRecommendation,
    /// Why the engine fired: the indicator values that met its rule.
    pub reason: SignalReason,
}

/// The engine-specific evidence behind a [`Signal`], so an alert can say
/// *why* it fired rather than just *that* it fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalReason {
    /// [`TwapSignalEngine`]: price deviated from its time-weighted average.
    TwapDeviation {
        /// Time-weighted average price over the window, quote-per-base.
        twap: Decimal,
        /// Signed % deviation of the current price from `twap`, 4 dp
        /// (e.g. `-5.0000` = 5% below average).
        deviation_pct: Decimal,
        /// Time spanned by the averaged window (oldest tick to current).
        span: TimeDelta,
    },
    /// [`QuantSignalEngine`]: RSI extreme confirmed by MACD momentum, on the
    /// bar that just closed.
    Momentum {
        /// RSI of 1-minute closes, dimensionless in `[0, 100]`.
        rsi: Decimal,
        /// MACD line minus its signal line, in quote-per-base price units;
        /// positive = upward momentum.
        macd_histogram: Decimal,
        /// The RSI band that was crossed: the oversold level for a Buy, the
        /// overbought level for a Sell.
        rsi_threshold: u32,
    },
    /// [`TrendSignalEngine`]: the closed bar crossed its simple moving average.
    TrendCross {
        /// Simple moving average of the last closes, quote-per-base.
        average: Decimal,
        /// Time covered by the averaged bars (bar count × bar length).
        span: TimeDelta,
    },
    /// [`AiSignalEngine`]: the model's forecast on the bar that just closed.
    Model {
        /// Model probability that price is higher at the forecast horizon, in
        /// `[0, 1]`; `None` if the model exports only a class label.
        prob_up: Option<Decimal>,
    },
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

        for tick in window
            .history
            .iter()
            .skip(1)
            .chain(std::iter::once(&window.current))
        {
            let duration = (tick.ts - prev_tick.ts).num_seconds();
            if duration > 0 {
                sum_price_time += prev_tick.price * Decimal::from(duration);
            }
            prev_tick = tick;
        }

        let total_seconds = total_elapsed.num_seconds();
        let twap = if total_seconds == 0 {
            let sum: Decimal = window
                .history
                .iter()
                .chain(std::iter::once(&window.current))
                .map(|t| t.price)
                .sum();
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
                recommendation,
                reason: SignalReason::TwapDeviation {
                    twap,
                    deviation_pct: magnitude_pct,
                    span: total_elapsed,
                },
            })
        } else {
            None
        }
    }
}

// --- Quant Engine Math ---

/// Most empty bars forward-filled across one gap, bounding allocation when the feed stalls.
const MAX_GAP_FILL_BARS: i64 = 120;

/// Groups ticks into fixed-length bars and returns each bar's close,
/// forward-filling empty bars with the previous close (at most
/// [`MAX_GAP_FILL_BARS`] per gap).
///
/// # Arguments
/// * `history`, `current` — ticks in chronological order; `current` is newest.
/// * `bar_secs` — bar length in seconds (e.g. `60` for 1-minute bars); must be positive.
///   Bars align to the Unix epoch, so 60-minute bars are clock hours in UTC.
///
/// # Returns
/// Closing prices (quote-per-base), oldest first; the last may still be forming.
pub fn extract_bar_closes(
    history: &[PricePoint],
    current: &PricePoint,
    bar_secs: i64,
) -> Vec<Decimal> {
    let mut closes: Vec<Decimal> = Vec::new();
    let mut open_bar: Option<i64> = None;
    for tick in history.iter().chain(std::iter::once(current)) {
        let bar = tick.ts.timestamp().div_euclid(bar_secs);
        match open_bar {
            Some(prev) if bar == prev => {
                if let Some(last) = closes.last_mut() {
                    *last = tick.price;
                }
            }
            Some(prev) if bar > prev => {
                let last_close = *closes.last().unwrap_or(&tick.price);
                for _ in 0..(bar - prev - 1).min(MAX_GAP_FILL_BARS) {
                    closes.push(last_close);
                }
                closes.push(tick.price);
                open_bar = Some(bar);
            }
            // Out-of-order tick from an earlier bar: it cannot change a closed bar.
            Some(_) => {}
            None => {
                closes.push(tick.price);
                open_bar = Some(bar);
            }
        }
    }
    closes
}

/// Returns the closes of every completed bar, but only on the tick that opens
/// a new bar; `None` while the current bar is still forming.
///
/// Indicators are evaluated on closed bars only: a forming bar's close changes
/// with every tick, so a rule evaluated mid-bar flickers on and off and fires
/// repeatedly for one market move.
///
/// # Arguments
/// * `history` — prior ticks in chronological order.
/// * `current` — the newest tick.
/// * `bar_secs` — bar length in seconds; must be positive.
///
/// # Returns
/// Closing prices (quote-per-base) of the closed bars, oldest first, with
/// empty bars forward-filled as in [`extract_bar_closes`].
pub fn closed_bars_at_bar_open(
    history: &[PricePoint],
    current: &PricePoint,
    bar_secs: i64,
) -> Option<Vec<Decimal>> {
    let last = history.last()?;
    if current.ts.timestamp().div_euclid(bar_secs) <= last.ts.timestamp().div_euclid(bar_secs) {
        return None;
    }
    let mut closes = extract_bar_closes(history, current, bar_secs);
    // The final bar is the one `current` just opened; it has not closed yet.
    closes.pop();
    Some(closes)
}

/// Fires only when `condition` holds on the latest closed bar but did not
/// hold (with the same recommendation) on the bar before it.
///
/// This turns a level ("RSI is below 30") into an event ("RSI just crossed
/// below 30"), so one market setup produces one alert and one order instead
/// of one per bar for as long as it lasts.
///
/// # Arguments
/// * `closes` — closed-bar closing prices, oldest first.
/// * `condition` — the strategy rule, evaluated on a prefix of `closes`.
///
/// # Returns
/// The rule's output for the latest bar if it is a new recommendation.
pub fn fire_on_transition<T>(
    closes: &[Decimal],
    condition: impl Fn(&[Decimal]) -> Option<(TradeRecommendation, T)>,
) -> Option<(TradeRecommendation, T)> {
    let (_, previous) = closes.split_last()?;
    let (recommendation, evidence) = condition(closes)?;
    let previous_recommendation = if previous.is_empty() {
        None
    } else {
        condition(previous).map(|(rec, _)| rec)
    };
    (previous_recommendation != Some(recommendation)).then_some((recommendation, evidence))
}

pub(crate) fn calculate_rsi(prices: &[Decimal], period: usize) -> Option<Decimal> {
    if period == 0 || prices.len() <= period {
        return None;
    }

    let mut gains = Decimal::ZERO;
    let mut losses = Decimal::ZERO;

    for i in 1..=period {
        let change = prices[i] - prices[i - 1];
        if change > Decimal::ZERO {
            gains += change;
        } else {
            losses -= change;
        }
    }

    let mut avg_gain = gains / Decimal::from(period);
    let mut avg_loss = losses / Decimal::from(period);

    for i in (period + 1)..prices.len() {
        let change = prices[i] - prices[i - 1];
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

    for _ in 0..period - 1 {
        emas.push(Decimal::ZERO);
    }
    emas.push(sma);

    for i in period..prices.len() {
        let prev_ema = emas[i - 1];
        let ema = (prices[i] - prev_ema) * multiplier + prev_ema;
        emas.push(ema);
    }

    Some(emas)
}

pub(crate) fn calculate_macd(
    prices: &[Decimal],
    fast_period: usize,
    slow_period: usize,
    signal_period: usize,
) -> Option<(Decimal, Decimal)> {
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

/// Quantitative technical analysis signal engine computing RSI and MACD crossovers
/// on closed bars of a configurable length (1 minute by default).
#[derive(Debug, Clone, Copy)]
pub struct QuantSignalEngine {
    /// RSI lookback period, in bars (e.g. 14).
    pub rsi_period: usize,
    /// Fast EMA period for MACD, in bars (e.g. 12).
    pub macd_fast: usize,
    /// Slow EMA period for MACD, in bars (e.g. 26).
    pub macd_slow: usize,
    /// Signal-line EMA period for MACD, in bars (e.g. 9).
    pub macd_signal: usize,
    /// Bar length in seconds; a positive whole number of minutes.
    pub bar_secs: i64,
    /// Buy only when RSI is below this level (`0..100`).
    pub rsi_oversold: u32,
    /// Sell only when RSI is above this level (`0..=100`, above `rsi_oversold`).
    pub rsi_overbought: u32,
}

/// Wilder's standard oversold RSI level, the default Buy band.
pub const DEFAULT_RSI_OVERSOLD: u32 = 30;
/// Wilder's standard overbought RSI level, the default Sell band.
pub const DEFAULT_RSI_OVERBOUGHT: u32 = 70;

impl QuantSignalEngine {
    /// Creates an engine on 1-minute bars with the standard 30/70 RSI bands.
    ///
    /// # Arguments
    /// * `rsi_period` — RSI lookback, in bars.
    /// * `macd_fast`, `macd_slow`, `macd_signal` — MACD EMA periods, in bars.
    pub fn new(rsi_period: usize, macd_fast: usize, macd_slow: usize, macd_signal: usize) -> Self {
        Self {
            rsi_period,
            macd_fast,
            macd_slow,
            macd_signal,
            bar_secs: 60,
            rsi_oversold: DEFAULT_RSI_OVERSOLD,
            rsi_overbought: DEFAULT_RSI_OVERBOUGHT,
        }
    }

    /// Evaluates on bars of length `bar` instead of 1 minute. Longer bars
    /// filter noise and trade less often, which matters when each trade costs fees.
    ///
    /// # Errors
    /// [`SignalError::InvalidParameter`] unless `bar` is a positive whole number of minutes.
    pub fn with_bar(mut self, bar: TimeDelta) -> Result<Self, SignalError> {
        let secs = bar.num_seconds();
        if secs <= 0 || secs % 60 != 0 {
            return Err(SignalError::InvalidParameter(format!(
                "bar must be a positive whole number of minutes, got {secs}s"
            )));
        }
        self.bar_secs = secs;
        Ok(self)
    }

    /// Replaces the 30/70 RSI bands.
    ///
    /// # Arguments
    /// * `oversold` — Buy only below this RSI; `overbought` — Sell only above it.
    ///
    /// # Errors
    /// [`SignalError::InvalidParameter`] unless `oversold < overbought <= 100`.
    pub fn with_rsi_bands(mut self, oversold: u32, overbought: u32) -> Result<Self, SignalError> {
        if oversold >= overbought || overbought > 100 {
            return Err(SignalError::InvalidParameter(format!(
                "RSI bands must satisfy oversold < overbought <= 100, got {oversold}/{overbought}"
            )));
        }
        self.rsi_oversold = oversold;
        self.rsi_overbought = overbought;
        Ok(self)
    }

    /// How much tick history the caller's window must hold for this engine to
    /// ever fire: the indicator warm-up bars, plus the previous bar for the
    /// transition check, plus the bar still forming.
    ///
    /// # Returns
    /// A duration (whole bars × bar length).
    pub fn required_history(&self) -> TimeDelta {
        let warmup = std::cmp::max(self.rsi_period, self.macd_slow + self.macd_signal);
        TimeDelta::seconds((warmup as i64 + 2) * self.bar_secs)
    }
}

impl QuantSignalEngine {
    /// The strategy rule on closed bars: Buy when oversold (RSI below
    /// `rsi_oversold`) with upward MACD momentum (histogram > 0); Sell when
    /// overbought (RSI above `rsi_overbought`) with downward momentum (histogram < 0).
    ///
    /// # Returns
    /// The recommendation and its evidence, or `None` if neither setup holds
    /// or there are too few bars to warm up the indicators.
    fn momentum_rule(&self, closes: &[Decimal]) -> Option<(TradeRecommendation, SignalReason)> {
        let min_bars = std::cmp::max(self.rsi_period, self.macd_slow + self.macd_signal);
        if closes.len() <= min_bars {
            return None;
        }
        let rsi = calculate_rsi(closes, self.rsi_period)?;
        let (macd, macd_signal) =
            calculate_macd(closes, self.macd_fast, self.macd_slow, self.macd_signal)?;
        let macd_histogram = macd - macd_signal;

        let (recommendation, rsi_threshold) =
            if rsi < Decimal::from(self.rsi_oversold) && macd_histogram > Decimal::ZERO {
                (TradeRecommendation::Buy, self.rsi_oversold)
            } else if rsi > Decimal::from(self.rsi_overbought) && macd_histogram < Decimal::ZERO {
                (TradeRecommendation::Sell, self.rsi_overbought)
            } else {
                return None;
            };
        Some((
            recommendation,
            SignalReason::Momentum {
                rsi,
                macd_histogram,
                rsi_threshold,
            },
        ))
    }
}

impl SignalEngine for QuantSignalEngine {
    /// Evaluates once per closed bar and fires only when a setup first
    /// appears — see [`closed_bars_at_bar_open`] and [`fire_on_transition`].
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
        let closes = closed_bars_at_bar_open(window.history, &window.current, self.bar_secs)?;
        let (recommendation, reason) = fire_on_transition(&closes, |c| self.momentum_rule(c))?;
        Some(Signal {
            pair: window.pair.clone(),
            price: window.current.price,
            recommendation,
            reason,
        })
    }
}

/// Time-series trend filter: hold the base asset while the closed bar is above
/// its simple moving average, hold quote while it is below.
///
/// One parameter, standard in trend following (e.g. the 50- or 200-day
/// average). Signals fire only when the close crosses the average, so trades
/// are rare and each targets a large move relative to its cost.
#[derive(Debug, Clone, Copy)]
pub struct TrendSignalEngine {
    /// Bars in the moving average (at least 2).
    pub sma_bars: usize,
    /// Bar length in seconds; a positive whole number of minutes.
    pub bar_secs: i64,
}

impl TrendSignalEngine {
    /// Creates a trend filter over `sma_bars` bars of length `bar`.
    ///
    /// # Arguments
    /// * `sma_bars` — bars averaged (e.g. `50`); at least 2.
    /// * `bar` — bar length (e.g. one day); a positive whole number of minutes.
    ///
    /// # Errors
    /// [`SignalError::InvalidParameter`] if either argument is out of range.
    pub fn new(sma_bars: usize, bar: TimeDelta) -> Result<Self, SignalError> {
        if sma_bars < 2 {
            return Err(SignalError::InvalidParameter(format!(
                "moving average needs at least 2 bars, got {sma_bars}"
            )));
        }
        let bar_secs = bar.num_seconds();
        if bar_secs <= 0 || bar_secs % 60 != 0 {
            return Err(SignalError::InvalidParameter(format!(
                "bar must be a positive whole number of minutes, got {bar_secs}s"
            )));
        }
        Ok(Self { sma_bars, bar_secs })
    }

    /// Tick history the caller's window must hold: the averaged bars, plus the
    /// previous bar for the crossing check, plus the bar still forming.
    pub fn required_history(&self) -> TimeDelta {
        TimeDelta::seconds((self.sma_bars as i64 + 2) * self.bar_secs)
    }

    /// Buy while the last close is above its average, Sell while below; no view at equality.
    fn trend_rule(&self, closes: &[Decimal]) -> Option<(TradeRecommendation, SignalReason)> {
        let recent = closes.get(closes.len().checked_sub(self.sma_bars)?..)?;
        let average = recent.iter().sum::<Decimal>() / Decimal::from(self.sma_bars);
        let last = *recent.last()?;
        let recommendation = match last.cmp(&average) {
            std::cmp::Ordering::Greater => TradeRecommendation::Buy,
            std::cmp::Ordering::Less => TradeRecommendation::Sell,
            std::cmp::Ordering::Equal => return None,
        };
        let span = TimeDelta::seconds(self.sma_bars as i64 * self.bar_secs);
        Some((recommendation, SignalReason::TrendCross { average, span }))
    }
}

impl SignalEngine for TrendSignalEngine {
    /// Evaluates once per closed bar and fires only when the close crosses
    /// its average — see [`closed_bars_at_bar_open`] and [`fire_on_transition`].
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
        let closes = closed_bars_at_bar_open(window.history, &window.current, self.bar_secs)?;
        let (recommendation, reason) = fire_on_transition(&closes, |c| self.trend_rule(c))?;
        Some(Signal {
            pair: window.pair.clone(),
            price: window.current.price,
            recommendation,
            reason,
        })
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

/// Machine learning signal engine: runs an ONNX classifier on the
/// [`crate::features::ai_features`] of the latest closed 1-minute bars and maps
/// its up-probability to a recommendation via [`classify_recommendation`].
pub struct AiSignalEngine {
    /// In-memory ONNX Runtime session; the mutex serializes `run`, which needs `&mut`.
    pub session: std::sync::Mutex<ort::session::Session>,
    /// Path to the ONNX model file on disk.
    pub model_path: std::path::PathBuf,
}

impl AiSignalEngine {
    /// Loads and optimizes an ONNX model trained on [`crate::features::AI_FEATURE_NAMES`].
    ///
    /// # Arguments
    /// * `model_path` — the `.onnx` file exported by `ai_engine/train.py`.
    ///
    /// # Errors
    /// [`SignalError::SessionInit`] if the ONNX session cannot be built or the model fails to load.
    pub fn new(model_path: &std::path::Path) -> Result<Self, SignalError> {
        let session = ort::session::Session::builder()
            .map_err(|e| SignalError::SessionInit(format!("builder error: {e:?}")))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|e| SignalError::SessionInit(format!("opt error: {e:?}")))?
            .commit_from_file(model_path)
            .map_err(|e| SignalError::SessionInit(format!("model load error: {e:?}")))?;

        Ok(Self {
            session: std::sync::Mutex::new(session),
            model_path: model_path.to_path_buf(),
        })
    }

    /// Tick history the caller's window must hold: the feature lookback, plus the
    /// previous bar for the transition check, plus the bar still forming.
    ///
    /// # Returns
    /// A duration in whole minutes.
    pub fn required_history(&self) -> TimeDelta {
        TimeDelta::minutes(AI_LOOKBACK_BARS as i64 + 2)
    }

    /// Runs the model on the latest closed bars and maps its output through
    /// [`classify_recommendation`].
    ///
    /// # Returns
    /// The recommendation and the model's up-probability, or `None` if the
    /// model is not confident, inference fails, or there are too few bars.
    fn model_rule(&self, closes: &[Decimal]) -> Option<(TradeRecommendation, SignalReason)> {
        let features = ai_features(closes)?;
        // The exported model takes float32 input.
        let input: Vec<f32> = features.iter().map(|&f| f as f32).collect();
        let input_array = match Array2::from_shape_vec((1, AI_FEATURE_NAMES.len()), input) {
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
            outputs.values().nth(1).and_then(|out| {
                out.try_extract_tensor::<f32>()
                    .ok()
                    .and_then(|tensor| tensor.1.get(1).copied())
            })
        } else {
            None
        };

        let discrete_label = if prob_up.is_none() {
            outputs.values().next().and_then(|output_value| {
                output_value
                    .try_extract_tensor::<i64>()
                    .ok()
                    .and_then(|t| t.1.first().copied())
            })
        } else {
            None
        };

        let recommendation = classify_recommendation(prob_up, discrete_label)?;
        let prob_up = prob_up
            .and_then(|p| Decimal::try_from(p).ok())
            .map(|p| p.round_dp(4));
        Some((recommendation, SignalReason::Model { prob_up }))
    }
}

impl SignalEngine for AiSignalEngine {
    /// Evaluates once per closed 1-minute bar and fires only when the model's
    /// call changes — see [`closed_bars_at_bar_open`] and [`fire_on_transition`].
    fn evaluate(&self, window: &MarketWindow<'_>) -> Option<Signal> {
        // The model was trained on 1-minute bars.
        let closes = closed_bars_at_bar_open(window.history, &window.current, 60)?;
        let (recommendation, reason) = fire_on_transition(&closes, |c| self.model_rule(c))?;
        Some(Signal {
            pair: window.pair.clone(),
            price: window.current.price,
            recommendation,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use bot_core::clock::Timestamp;
    use bot_core::market::{Pair, TradeRecommendation};
    use chrono::{TimeDelta, TimeZone, Utc};
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;

    use crate::engine::{
        QuantSignalEngine, Signal, SignalEngine, SignalReason, TrendSignalEngine, TwapSignalEngine,
        calculate_macd, calculate_rsi, closed_bars_at_bar_open, extract_bar_closes,
        fire_on_transition,
    };
    use bot_core::market::{MarketWindow, PricePoint};

    #[test]
    fn test_calculate_rsi() {
        let prices = vec![
            dec!(44.34),
            dec!(44.09),
            dec!(44.15),
            dec!(43.61),
            dec!(44.33),
            dec!(44.83),
            dec!(45.10),
            dec!(45.42),
            dec!(45.84),
            dec!(46.08),
            dec!(45.89),
            dec!(46.03),
            dec!(45.61),
            dec!(46.28),
            dec!(46.28),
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
        let buckets = extract_bar_closes(&history, &p3, 60);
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

    fn engine(threshold_pct: Decimal, max_window: TimeDelta) -> TwapSignalEngine {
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
        let SignalReason::TwapDeviation {
            deviation_pct,
            span,
            ..
        } = signal.reason
        else {
            panic!("expected a TWAP reason, got {:?}", signal.reason);
        };
        assert_eq!(deviation_pct, dec!(5.0000));
        assert_eq!(span, TimeDelta::seconds(60));
        assert_eq!(signal.recommendation, TradeRecommendation::Sell);
    }

    /// Test 5b: a downward dislocation also fires, with negative magnitude.
    #[test]
    fn signal_on_downward_dislocation() {
        let e = engine(dec!(2), TimeDelta::seconds(120));
        let hist = [point(dec!(100), 0, 0, 0)];
        let snapshot = window(point(dec!(95), 0, 1, 0), &hist);
        let signal = e.evaluate(&snapshot).expect("expected a signal to fire");
        assert!(matches!(
            signal.reason,
            SignalReason::TwapDeviation { deviation_pct, .. } if deviation_pct == dec!(-5.0000)
        ));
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
        assert!(
            matches!(signal.reason, SignalReason::TwapDeviation { span, .. } if span == TimeDelta::zero())
        );
    }

    #[test]
    fn test_calculate_rsi_period_zero_does_not_panic() {
        let prices = vec![dec!(100), dec!(105)];
        assert_eq!(calculate_rsi(&prices, 0), None);
    }

    // ── Bar-close gating and transition firing ──────────────────────────────

    #[test]
    fn closed_bars_is_none_while_the_current_bar_is_still_forming() {
        let hist = [point(dec!(100), 0, 0, 0), point(dec!(101), 0, 1, 10)];
        assert_eq!(
            closed_bars_at_bar_open(&hist, &point(dec!(102), 0, 1, 40), 60),
            None
        );
    }

    #[test]
    fn closed_bars_excludes_the_newly_opened_bar_and_fills_gaps() {
        let hist = [point(dec!(100), 0, 0, 0), point(dec!(101), 0, 0, 50)];
        // Minute 3 opens after a two-minute gap; minutes 1 and 2 closed flat at 101.
        let closes = closed_bars_at_bar_open(&hist, &point(dec!(105), 0, 3, 5), 60);
        assert_eq!(closes, Some(vec![dec!(101), dec!(101), dec!(101)]));
    }

    #[test]
    fn closed_bars_is_none_without_history() {
        assert_eq!(
            closed_bars_at_bar_open(&[], &point(dec!(100), 0, 0, 0), 60),
            None
        );
    }

    /// Fake rule: Buy above 100, Sell below 100 — isolates the transition logic.
    fn above_or_below_100(closes: &[Decimal]) -> Option<(TradeRecommendation, ())> {
        let last = *closes.last()?;
        if last > dec!(100) {
            Some((TradeRecommendation::Buy, ()))
        } else if last < dec!(100) {
            Some((TradeRecommendation::Sell, ()))
        } else {
            None
        }
    }

    #[test]
    fn transition_fires_when_condition_first_becomes_true() {
        let fired = fire_on_transition(&[dec!(100), dec!(101)], above_or_below_100);
        assert_eq!(fired.map(|(rec, _)| rec), Some(TradeRecommendation::Buy));
    }

    #[test]
    fn transition_is_silent_while_condition_persists() {
        assert!(fire_on_transition(&[dec!(101), dec!(102)], above_or_below_100).is_none());
    }

    #[test]
    fn transition_fires_when_direction_flips() {
        let fired = fire_on_transition(&[dec!(101), dec!(99)], above_or_below_100);
        assert_eq!(fired.map(|(rec, _)| rec), Some(TradeRecommendation::Sell));
    }

    #[test]
    fn transition_fires_on_first_bar_when_condition_already_true() {
        let fired = fire_on_transition(&[dec!(101)], above_or_below_100);
        assert_eq!(fired.map(|(rec, _)| rec), Some(TradeRecommendation::Buy));
    }

    /// One tick per minute at second 0, starting 00:00.
    fn minute_series(closes: &[Decimal]) -> Vec<PricePoint> {
        closes
            .iter()
            .enumerate()
            .map(|(i, &p)| point(p, 0, i as u32, 0))
            .collect()
    }

    /// 45 minutes of steep decline (-1/min) then a decelerating decline
    /// (-0.1/min): RSI stays deeply oversold while MACD turns up through its
    /// signal line — the textbook oversold-bounce Buy setup.
    fn oversold_bounce_closes() -> Vec<Decimal> {
        let mut closes: Vec<Decimal> = (0..45).map(|i| dec!(200) - Decimal::from(i)).collect();
        let mut last = *closes.last().unwrap();
        for _ in 0..14 {
            last -= dec!(0.1);
            closes.push(last);
        }
        closes
    }

    #[test]
    fn quant_fires_one_buy_per_setup_not_one_per_bar() {
        let e = QuantSignalEngine::new(14, 12, 26, 9);
        let pts = minute_series(&oversold_bounce_closes());

        let signals: Vec<_> = (1..pts.len())
            .filter_map(|i| e.evaluate(&window(pts[i], &pts[..i])))
            .collect();

        assert_eq!(
            signals.len(),
            1,
            "expected exactly one signal, got {signals:?}"
        );
        let s = &signals[0];
        assert_eq!(s.recommendation, TradeRecommendation::Buy);
        let SignalReason::Momentum {
            rsi,
            macd_histogram,
            ..
        } = s.reason
        else {
            panic!("expected a Momentum reason, got {:?}", s.reason);
        };
        assert!(rsi < dec!(30), "RSI {rsi} should be oversold");
        assert!(
            macd_histogram > Decimal::ZERO,
            "histogram {macd_histogram} should be positive"
        );
    }

    #[test]
    fn quant_does_not_fire_mid_bar() {
        let e = QuantSignalEngine::new(14, 12, 26, 9);
        let pts = minute_series(&oversold_bounce_closes());
        let fired_at = (1..pts.len())
            .find(|&i| e.evaluate(&window(pts[i], &pts[..i])).is_some())
            .expect("fixture must produce a signal at some bar open");

        // Same history, but the current tick lands inside the last closed bar's minute.
        let mid_bar = point(pts[fired_at - 1].price, 0, (fired_at - 1) as u32, 30);
        assert!(e.evaluate(&window(mid_bar, &pts[..fired_at])).is_none());
    }

    // ── Configurable bar size and RSI bands ─────────────────────────────────

    #[test]
    fn five_minute_bars_close_only_on_five_minute_boundaries() {
        let hist = [point(dec!(100), 0, 0, 0), point(dec!(101), 0, 3, 0)];
        assert_eq!(
            closed_bars_at_bar_open(&hist, &point(dec!(102), 0, 4, 59), 300),
            None
        );
        assert_eq!(
            closed_bars_at_bar_open(&hist, &point(dec!(102), 0, 5, 0), 300),
            Some(vec![dec!(101)])
        );
    }

    /// One tick every `bar_minutes`, starting 00:00 (hours roll over via chrono).
    fn spaced_series(closes: &[Decimal], bar_minutes: i64) -> Vec<PricePoint> {
        let start = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        closes
            .iter()
            .enumerate()
            .map(|(i, &price)| PricePoint {
                price,
                ts: Timestamp::from_utc(start + TimeDelta::minutes(i as i64 * bar_minutes)),
            })
            .collect()
    }

    fn signals_over(e: &QuantSignalEngine, pts: &[PricePoint]) -> Vec<Signal> {
        (1..pts.len())
            .filter_map(|i| e.evaluate(&window(pts[i], &pts[..i])))
            .collect()
    }

    #[test]
    fn quant_on_fifteen_minute_bars_fires_one_buy_per_setup() {
        let e = QuantSignalEngine::new(14, 12, 26, 9)
            .with_bar(TimeDelta::minutes(15))
            .unwrap();
        let signals = signals_over(&e, &spaced_series(&oversold_bounce_closes(), 15));
        assert_eq!(signals.len(), 1, "got {signals:?}");
        assert_eq!(signals[0].recommendation, TradeRecommendation::Buy);
    }

    #[test]
    fn quant_respects_configured_rsi_bands() {
        // The fixture's RSI is 0; an oversold band of 0 can never be undercut.
        let e = QuantSignalEngine::new(14, 12, 26, 9)
            .with_rsi_bands(0, 100)
            .unwrap();
        assert!(signals_over(&e, &minute_series(&oversold_bounce_closes())).is_empty());
    }

    #[test]
    fn invalid_bar_or_bands_are_rejected() {
        let e = || QuantSignalEngine::new(14, 12, 26, 9);
        assert!(
            e().with_bar(TimeDelta::seconds(90)).is_err(),
            "bars must be whole minutes"
        );
        assert!(e().with_bar(TimeDelta::zero()).is_err());
        assert!(
            e().with_rsi_bands(70, 30).is_err(),
            "oversold must be below overbought"
        );
        assert!(e().with_rsi_bands(30, 101).is_err());
    }

    #[test]
    fn required_history_covers_warmup_plus_transition_bars() {
        // max(14, 26 + 9) = 35 warm-up bars, +1 previous bar for the transition
        // check, +1 bar that is still forming.
        let e = QuantSignalEngine::new(14, 12, 26, 9)
            .with_bar(TimeDelta::minutes(15))
            .unwrap();
        assert_eq!(e.required_history(), TimeDelta::minutes(37 * 15));
        assert_eq!(
            QuantSignalEngine::new(14, 12, 26, 9).required_history(),
            TimeDelta::minutes(37)
        );
    }

    // ── Trend filter ─────────────────────────────────────────────────────────

    fn daily_series(closes: &[Decimal]) -> Vec<PricePoint> {
        let start = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        closes
            .iter()
            .enumerate()
            .map(|(i, &price)| PricePoint {
                price,
                ts: Timestamp::from_utc(start + TimeDelta::days(i as i64)),
            })
            .collect()
    }

    fn trend_signals(
        e: &TrendSignalEngine,
        pts: &[PricePoint],
    ) -> Vec<(TradeRecommendation, Decimal)> {
        (1..pts.len())
            .filter_map(|i| e.evaluate(&window(pts[i], &pts[..i])))
            .map(|s| (s.recommendation, s.price))
            .collect()
    }

    #[test]
    fn trend_buys_on_crossing_above_its_average_and_sells_on_crossing_below() {
        let e = TrendSignalEngine::new(3, TimeDelta::days(1)).unwrap();
        // Closes by day; each day's single tick both closes the previous bar and opens the next.
        let closes = [10, 10, 10, 9, 12, 13, 14, 15, 11, 10, 9].map(Decimal::from);
        let pts = daily_series(&closes);
        // Bar 2 closes at the average (10 vs 10): no view. Bar 3 (9 < 9.67): Sell.
        // Bar 4 (12 > 10.33): Buy, then stays above through bar 7. Bar 8 (11 < 13.33): Sell.
        assert_eq!(
            trend_signals(&e, &pts),
            vec![
                (TradeRecommendation::Sell, Decimal::from(12)),
                (TradeRecommendation::Buy, Decimal::from(13)),
                (TradeRecommendation::Sell, Decimal::from(10)),
            ]
        );
    }

    #[test]
    fn trend_reason_carries_the_average_and_its_span() {
        let e = TrendSignalEngine::new(3, TimeDelta::days(1)).unwrap();
        let pts = daily_series(&[10, 10, 10, 12, 12].map(Decimal::from));
        let signal = (1..pts.len())
            .find_map(|i| e.evaluate(&window(pts[i], &pts[..i])))
            .unwrap();
        assert_eq!(
            signal.reason,
            SignalReason::TrendCross {
                average: dec!(32) / dec!(3),
                span: TimeDelta::days(3)
            }
        );
    }

    #[test]
    fn trend_ignores_ticks_inside_a_forming_bar() {
        let e = TrendSignalEngine::new(3, TimeDelta::days(1)).unwrap();
        let pts = daily_series(&[10, 10, 10, 12].map(Decimal::from));
        let mid_day = PricePoint {
            price: dec!(50),
            ts: Timestamp::from_utc(Utc.with_ymd_and_hms(2024, 1, 4, 12, 0, 0).unwrap()),
        };
        assert!(e.evaluate(&window(mid_day, &pts)).is_none());
    }

    #[test]
    fn trend_parameters_are_validated_and_size_the_window() {
        assert!(
            TrendSignalEngine::new(1, TimeDelta::days(1)).is_err(),
            "an average needs 2+ bars"
        );
        assert!(TrendSignalEngine::new(50, TimeDelta::seconds(30)).is_err());
        let e = TrendSignalEngine::new(50, TimeDelta::days(1)).unwrap();
        assert_eq!(e.required_history(), TimeDelta::days(52));
    }
}
