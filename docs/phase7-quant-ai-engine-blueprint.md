# Phase 7: Quant & Machine Learning Signal Engine Blueprint

## Goal
Expand signal evaluation capabilities beyond simple TWAP thresholds to include multi-indicator quantitative algorithms and machine learning (ONNX) inference.

## Architecture

### 1. `QuantSignalEngine`
Technical indicator evaluation over 1-minute price buckets aggregated from the rolling `MarketWindow`:
- **RSI (Relative Strength Index)**: Evaluated over `rsi_period` (default: 14).
  - Formula handles gain/loss ratios with exact `rust_decimal::Decimal` arithmetic.
  - Safe against `period == 0` edge cases.
- **MACD (Moving Average Convergence Divergence)**:
  - Evaluates Fast EMA (12), Slow EMA (26), and Signal EMA (9).
- **Signal Logic**: Fires Buy recommendation on bullish momentum divergence and Sell recommendation on overbought exhaustion.
- **Firing discipline**: Indicators are evaluated only on closed 1-minute bars, and a signal fires only on the bar where its setup first appears (level → event). One market setup yields one alert/order, not one per tick. Each `Signal` carries a `SignalReason` (RSI + MACD histogram, TWAP deviation, or model probability) that alerts render in plain language.

### 2. `AiSignalEngine` (ONNX Runtime)
Machine learning inference embedded directly into the Rust process using Microsoft ONNX Runtime (`ort` crate):
- **Features**: `[price, rsi, macd, macd_signal, macd_diff]`.
- **Target**: Directional price movement over a 5-minute forecast horizon.
- **Model Storage**: Pre-trained model exported from Python pipeline to `model.onnx`.
- **Runtime Optimization**:
  - In-memory execution session with Level 3 graph optimization.
  - Non-blocking hot-swap verification decoupled from tick evaluation loops.

### 3. Training Pipeline (`ai_engine/`)
- **Features** are defined once, in Rust (`signal::features::ai_features`): returns over 1/5/15/30 bars, 30-bar volatility, RSI/100, and MACD histogram / price over the last 64 closed 1-minute bars. All are scale-free; raw price is deliberately excluded.
- **Export**: `backtester --klines data/history/binance --export-features data/history/features.csv` writes one row per bar with a label "close higher 15 minutes later". Training reads exactly what the live engine computes.
- **Train**: `ai_engine/train.py` splits chronologically (later 30% held out, label horizon purged at the boundary), fits a shallow random forest, and writes `model.onnx` **only if** it beats both no-skill baselines (constant up-rate log-loss and majority-class accuracy) on the held-out period, after verifying ONNX Runtime reproduces sklearn's probabilities.
- **No automatic retraining or promotion.** A promoted model must still be backtested with `--engine ai` before live use.
