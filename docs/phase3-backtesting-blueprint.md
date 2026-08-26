# Phase 3: Backtesting Blueprint

## Goal
Build a local backtesting harness that feeds historical market data through the exact same signal pipeline used by the live daemon, allowing for fast, risk-free threshold tuning.

## Architectural Changes

### 1. Historical Data Source (`HistoricalMarketDataSource`)
A new implementation of `MarketDataSource` that reads historical price ticks from a CSV file rather than connecting to a live WebSockets stream. 
- It uses the standard `Tick` structure.
- It parses a basic `timestamp,price` schema.

### 2. Mock Notifier (`FileLoggerNotifier`)
A new implementation of `notify` that writes detailed `Signal` logs to a local `backtest.log` file, and tracks the total number of fired signals in memory. It bypasses any network requests (e.g., Telegram).

### 3. Backtester Entrypoint (`bin/backtester`)
A new daemon binary that sets up the historical data pipeline. 
- The clock is implicit (data comes strictly from the CSV stream).
- It wires `HistoricalMarketDataSource` into the `Observer`, and the `TwapSignalEngine` into the observer just like the live bot.
- It runs as fast as the CPU allows until the CSV stream is exhausted, then outputs a high-level summary report to `stdout`.

## Scripts
A small helper script (e.g., `fetch_history.py`) will be created to query Alchemy for historical `Swap` logs on the Arbitrum WETH/USDC pool and format them into the required CSV schema.
