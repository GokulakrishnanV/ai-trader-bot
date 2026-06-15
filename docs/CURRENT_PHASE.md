# Current Phase — Phase 1: Read-Only Market Observer

This file defines the **active phase** and its binding constraints. It is the one file that changes when the project advances a phase; the durable rules in `CLAUDE.md` do not. When a phase is finished, replace this file's contents with the next phase's scope and update the blueprint pointer below.

## Active phase

**Phase 1 — Read-only market observer.**
Detailed design: `docs/phase1-observer-blueprint.md`.

## Goal

Run as a tireless daemon that ingests live on-chain (EVM L2) market data, logs it at every hotspot, evaluates a crude configurable signal, and notifies the human via Telegram and/or email with its reasoning. Establish the testing patterns, trait seams, and security/logging foundations that every later phase builds on.

## In scope

- Reading market/pool data through `MarketDataSource`.
- Pure signal detection through `SignalEngine`.
- Notifications through `Notifier` (Telegram, SMTP).
- Secret loading + encryption at rest through `SecretStore` (`age`).
- Structured logging, config loading, and the daemon loop.

## Out of scope — do NOT build this phase

If a task appears to require any of the following, it belongs to a later phase — **stop and ask** rather than implementing it:

- **No signing keys and no funds.** Phase 1 holds no private key for trading and moves no money.
- No wallet signing, transaction construction, or transaction submission.
- No order execution, swaps, transfers, or anything with an irreversible on-chain side effect.
- No paper-trading P&L engine (that is Phase 4) and no backtester (Phase 3). Phase 1 only observes and alerts.

## Definition of done

The observer runs for days; ingests live L2 DEX data; logs every hotspot in structured JSON with secrets provably redacted; fires a configurable signal that reaches the human via Telegram and/or email with reasoning; all `core` / `signal` / `secrets` / `notify` units are green and reviewed; and no key or fund exists anywhere in the system.

## Phase roadmap (orientation only — build only the active phase)

1. **Phase 1 — Observer (active):** watch, log, alert. No funds.
2. **Phase 2 — Signal refinement:** richer dislocation rules, still alert-only.
3. **Phase 3 — Backtesting:** replay historical data through the same trait pipeline.
4. **Phase 4 — Paper trading:** run live, log hypothetical trades, no real money.
5. **Phase 5 — Execution + key custody:** signing keys, spend caps, human approval. Maximum scrutiny — enforce limits with tool permissions / `PreToolUse` hooks, not just prose.