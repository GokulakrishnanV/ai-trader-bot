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

### 3. Python Training Pipeline (`ai_engine/`)
- `data_loader.py`: Ingests compressed tick archives (`.csv.gz`) or raw tick CSV files (`test_data.csv`), resampling into 1-minute OHLCV close bars.
- `train.py`: Computes feature matrix, trains `RandomForestClassifier` with walk-forward time-series splitting, and exports both `model.joblib` and `model.onnx` via `skl2onnx`.
