# Phase 2: Signal Refinement Blueprint

## Goal
Transition the basic tick-by-tick observer into a robust, time-aware Signal Engine. We will implement a Time-Weighted Average Price (TWAP) deviation signal and add disk-based persistence for the rolling memory buffer so that the daemon can be restarted without losing its historical context.

## Architectural Changes

### 1. Market Window (`MarketWindow`)
In Phase 1, `MarketSnapshot` held only a `reference` tick and a `current` tick. 
In Phase 2, we introduce `MarketWindow`, which contains:
- `window_start`: The timestamp of the oldest tick in the buffer.
- `current`: The most recent tick.
- `ticks`: A collection of all ticks within the time window.

### 2. Observer Persistence
The `Observer` will now maintain a `VecDeque<Tick>` for the rolling window.
- **Pruning**: On every new tick, the Observer will drop ticks older than `max_window` (e.g. 5 minutes).
- **Persistence**: To survive daemon restarts, the Observer will periodically flush its `VecDeque` to a local `buffer.json` file. On startup, it will attempt to hydrate its buffer from this file, discarding any stale ticks.

### 3. TWAP Signal Engine
Instead of comparing the current price against a single arbitrary reference tick, the `TwapSignalEngine` calculates the Time-Weighted Average Price over the `MarketWindow`.
- **Logic**: It compares the `current.price` against the calculated `TWAP`. If the percentage deviation exceeds `threshold_pct`, it fires a signal.
- **Benefit**: This protects the bot from single-tick anomalies, flash crashes, or sandwich attacks that might otherwise trigger false positives.

## In Scope
- TWAP Math calculations in `crates/signal`.
- `serde` integration for tick persistence in `crates/observer`.
- Updating the main daemon loop to support graceful shutdown/persistence.

## Out of Scope
- Order execution or interacting with the blockchain.
- Historical backtesting (reserved for Phase 3).
