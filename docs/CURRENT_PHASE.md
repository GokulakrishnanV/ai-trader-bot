# Current Phase — Phase 6: Paper Trading & Risk Management / Phase 7: Quant Engine

This file defines the **active phase** and its binding constraints. It is the single source of truth that changes when the project advances a phase; the durable rules in `CLAUDE.md` do not.

## Active Phase

**Phase 6 — Paper Trading & Risk Management (with Phase 7 Quant Signal Engine).**
Detailed designs:
- `docs/phase4-paper-trading-and-risk-blueprint.md`
- `docs/phase7-quant-ai-engine-blueprint.md`
- Historical: `docs/phase1-observer-blueprint.md`, `docs/phase2-signal-refinement-blueprint.md`, `docs/phase3-backtesting-blueprint.md`

## Completed Phases

1. **Phase 1 — Observer & Alerting (COMPLETE)**: Ingests live DEX pool ticks, routes alerts to Telegram/SMTP/File, redacting secrets, zero real funds. Ran live in production for >1 week.
2. **Phase 2 — Signal Refinement (COMPLETE)**: Introduced `MarketWindow`, TWAP calculation, and persistence buffer.
3. **Phase 3 — Backtesting (COMPLETE)**: Replays historical CSV ticks through the exact signal pipeline with `HistoricalMarketDataSource` and event-driven logging.

## In Scope (Active Phases)

- **Market Ingestion**: EVM WebSocket log stream, CSV replay, exact integer/Decimal math (no `f64`).
- **Signal Pipeline**:
  - `TwapSignalEngine`: Mean-reversion deviations against time-weighted averages.
  - `QuantSignalEngine`: Multi-indicator evaluation (RSI, MACD, MACD Signal).
  - `AiSignalEngine`: Machine learning inference using ONNX models (`model.onnx`).
- **Notification Router**: Multi-channel routing (Telegram, SMTP, File) with pair-aware deduplication and secret sanitization.
- **Paper Execution Engine (`crates/executor`)**:
  - Simulated portfolio balances (e.g. 10,000 USDC paper account).
  - Trade tracking in SQLite (`portfolio_balances`, `paper_trades`).
  - Simulated slippage and execution fees.
- **Risk Management**:
  - Hard Stop-Loss %: Automated emergency liquidation if a position drops below entry threshold.
  - Max Drawdown %: Capital freezing if portfolio equity drops below High Water Mark.
- **Persistence & Archiving**:
  - Asynchronous streamed tick logging to SQLite via bounded channels (`mpsc`).
  - Daily tick archiving and compression via `crates/archiver`.

## Out of Scope — Strict Safety Boundary

If a task appears to require any of the following, it belongs to Phase 5 (Production Mainnet Execution) — **stop and ask** rather than implementing it:

- **NO signing keys and NO real funds.** Phase 6/7 holds zero private keys for moving real assets and never submits on-chain transactions.
- **NO real wallet signing**, transaction construction with gas fees, or raw transaction broadcast.
- **NO mainnet capital at risk.** All trades remain strictly simulated within SQLite paper portfolio tables.

## Definition of Done

The bot runs continuously without crashing; handles multi-pair streams without buffer contamination; executes paper trades accurately with simulated risk management; logs structured events without leaking credentials; passes all unit tests; and operates with zero mainnet financial exposure.

## Phase Roadmap

1. **Phase 1 — Observer:** Watch, log, alert. No funds. *(Complete)*
2. **Phase 2 — Signal Refinement:** TWAP, rolling windows, persistence. *(Complete)*
3. **Phase 3 — Backtesting:** Historical replay through trait pipeline. *(Complete)*
4. **Phase 4 & 6 — Paper Trading & Risk:** Simulated execution, stop-loss, max drawdown. *(Active)*
5. **Phase 7 — Quant Signal Engine:** Technical indicators, ML/ONNX inference. *(Active)*
6. **Phase 5 — Mainnet Execution & Custody:** Real signing keys, spend caps, human approval. *(Future)*