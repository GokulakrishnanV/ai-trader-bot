# CLAUDE.md — Trading Bot

Persistent instructions for this repository. Read at the start of every session. This file holds only the **durable** rules that are true in every phase. The **active phase and its current constraints** live in `docs/CURRENT_PHASE.md` — read that file and treat its scope limits as binding. The detailed design for the active phase lives in its own blueprint under `docs/` (named in `CURRENT_PHASE.md`).

## What this project is

A Rust crypto trading bot, built in strict, sequential phases. Each phase has a one-page scope file (`docs/CURRENT_PHASE.md`) and a detailed blueprint. Do not build ahead of the active phase: if a task seems to require a capability that `CURRENT_PHASE.md` lists as out of scope or forbidden, **stop and ask** rather than implementing it.

## Non-negotiable workflow: strict TDD

Every unit of behavior follows red → green → refactor, in this order:
1. **Red:** write the failing test(s) first. Run them. Confirm they fail for the *right* reason.
2. **Green:** write the minimum code to make them pass. Nothing more.
3. **Refactor:** clean up with tests staying green.

Do not write implementation code before its test exists. If I give you a spec section, write its tests first and show me the failing run before implementing.

## Build & test commands

- Build: `cargo build`
- Test (all): `cargo test`
- Test (one crate): `cargo test -p <crate>`
- Lint: `cargo clippy -- -D warnings` (warnings are errors)
- Format: `cargo fmt`

Run `cargo test` and `cargo clippy` before declaring any unit done.

## Architecture

Cargo workspace. Dependency direction is one-way:
- `core` depends on nothing. It holds pure domain types + math, with **no I/O**.
- Everything else depends on `core`.
- `observer` receives concrete implementations by **injection**; it never imports a live data source or notifier directly.

The trait seams are the boundaries — never bypass them:
- `MarketDataSource` — live data in prod, mock/replay in tests.
- `Notifier` — Telegram/SMTP in prod, spy in tests.
- `SecretStore` — encrypted file in prod, in-memory map in tests.
- `Clock` — real clock in prod, `FakeClock` in tests.
- `SignalEngine` — pure; no I/O ever.

Anything reachable by a live network call or the filesystem must sit behind one of these traits so it can be tested with a mock. (The active phase's blueprint details the trait signatures.)

## Security rules (treat as critical)

- **Never** put a secret (API keys, tokens, passwords — and in later phases any signing key) in source code, in committed config, or in a log line.
- Secrets are always wrapped in `secrecy::Secret<T>` and zeroized on drop. Never store a secret in a plain `String`.
- Config structs with credential fields derive a **custom `Debug`** that masks those fields.
- Encryption at rest uses `age`. The encrypted file and its decryption key live in separate locations.
- There must be a test asserting that known secret values appear in **zero** log lines. Do not weaken it.

## Logging rules

- Use `tracing` with structured JSON output.
- Log at the hotspots defined in the active phase's blueprint (typically: startup, data ingest, signal eval, notifications, errors, heartbeat).
- Never swallow an error silently — log it with context (`thiserror` chains) and propagate.
- Secrets are never logged (the `Secret<T>` wrapper makes this structural, not optional).

## Code conventions

- Async runtime is Tokio.
- **All timestamps are UTC.** The `core::Timestamp` type wraps a UTC instant (e.g. `chrono::DateTime<Utc>`). Never store, compare, or log a local or naive (timezone-less) time. Convert to local time only at the final moment of display to the user — never internally, never in persisted data, never in logs.
- Errors: `thiserror` for library crates, `anyhow` at the binary boundary.
- Prefer `?` propagation; reserve `.unwrap()`/`.expect()` for tests and provably-infallible cases with a comment.

## Documentation & code quality

- Code is concise and production-grade: no dead code, no commented-out blocks, no speculative abstraction. Say it once, clearly, then stop.
- Every public item (function, struct, enum, trait, module) carries a rustdoc comment (`///` outer, `//!` for modules) documenting its **contract**:
  - **why** it exists — the intent, not a restatement of its name;
  - **what** it does;
  - `# Arguments` — each parameter, its meaning, and its valid range/constraints;
  - `# Returns` — the meaning of the output **and its units** (e.g. token base units, quote-per-base price, milliseconds, a UTC instant);
  - `# Errors` — the conditions under which it returns `Err`; `# Panics` if it can panic.
- **State units explicitly for every numeric quantity** (money, price, amount, duration, decimals). A missing or wrong unit is a correctness bug here, not a style nit.
- Inline (`//`) comments explain non-obvious **why**. Never write a comment that merely restates what the code plainly does.
- Optimize for a reviewer reading the file cold: clear names, small functions, obvious control flow. If a reader would have to ask "why is this here?", the comment is missing; if they'd have to ask "what does this even do?", the code is too clever.

## Knowledge graph (graphify)

This project maintains a knowledge graph in `graphify-out/` for codebase exploration. The graph captures structural relationships (imports, calls, implementations) and is updated automatically.

### Graph-first exploration

When exploring the codebase:
1. **Check the graph first** — query `graphify-out/graph.json` or open `graphify-out/graph.html` to understand structure before reading files.
2. **Use `/graphify query "<question>"`** to traverse the graph for specific questions (e.g., "what calls ThresholdSignalEngine?", "how does Clock connect to SignalEngine?").
3. **Use `/graphify path "A" "B"`** to find the shortest path between two concepts.
4. **Use `/graphify explain "<node>"`** to get a plain-language explanation of a node and its connections.
5. **Only use grep/glob/read** when the graph lacks the information or you need exact source locations.

### Auto-update after changes

After making code changes, run `/graphify --update` to incrementally update the graph. This keeps the graph in sync without a full rebuild.

The graph is stored in `graphify-out/graph.json` and persists across sessions. Use it as your primary map of the codebase.

## When unsure

Ask before guessing. If a request is ambiguous, conflicts with the active phase's scope in `docs/CURRENT_PHASE.md`, or seems to require spending money or holding keys before the phase that introduces them, **stop and ask** rather than inventing an interpretation. Restate your understanding of a task before starting a non-trivial one.