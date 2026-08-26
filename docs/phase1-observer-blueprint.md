# Phase 1 Blueprint — Read-Only Market Observer

**Target:** EVM L2 (Base or Arbitrum) · **Language:** Rust (async, Tokio) · **Method:** strict TDD (red → implement → green → refactor)

This document is the architect's spec. You hand sections of it to Claude Code as work units. It deliberately defines **contracts (traits) and test specifications**, not implementations — the implementations are Claude Code's job, and the tests are how you hold it accountable.

> **Scope reminder.** Phase 1 watches and logs. It holds **no signing keys** and moves **no funds**. It is impossible to lose money here. That is the point. But it *does* hold secrets (API keys, bot token, SMTP password), so the encryption and redaction layers below are built now and reused unchanged when the trading key arrives in Phase 5.

---

## Conventions (ratified during build)

Cross-cutting rules settled while building the early units. They bind every crate; CLAUDE.md mirrors the load-bearing ones.

**Crate naming.** Workspace packages take a `bot_` prefix on the **package name** to avoid collisions with `std`/ecosystem crates — `core` collides with Rust's built-in `core` (its derive macros emit `core::` paths that misresolve and break doc-test compilation). Directory names under `crates/` stay unprefixed. So: package `bot_core`, directory `crates/core/`; likewise `bot_signal`, `bot_notify`, and so on. Dependents refer to the package name: `bot_core = { path = "../core" }`.

**Domain vocabulary lives in `bot_core`.** Shared types — `Pair`, `PoolId`, `Tick`, `PricePoint`, `MarketSnapshot`, `Signal` — live in `bot_core`, not in the crate that happens to produce them. The reason is the dependency rule: if `Tick` lived in `datasource`, then `observer` (and anything else naming a price) would have to depend on the network-heavy crate, and `signal`'s purity could leak. Putting the vocabulary in core makes a `signal → datasource` dependency structurally impossible. Each functional crate then contributes only *behavior* + its own *error* type (e.g. `datasource` owns the `MarketDataSource` trait, `DataError`, `TickStream`, and the mock — nothing more). Pure mechanical conversions (e.g. `From<&Tick> for PricePoint`, which just drops the pair) also live in core; the *policy* of when to convert belongs to the caller (the observer).

**Numeric representation — never `f64` for money.**
- *Token amounts* are integer **base units** (the smallest on-chain unit). Model as a newtype carrying scale: `TokenAmount { raw: u128, decimals: u8 }`. `u128` is mandatory — 18-decimal tokens (1 ETH = 10¹⁸ wei) overflow `u64`. The newtype prevents mixing differently-scaled amounts or confusing raw with human units.
- *Prices, percentages, ratios, slippage factors* are `rust_decimal::Decimal` — exact decimal arithmetic with an explicit, deterministic rounding mode. No `f64` anywhere in `bot_core` math.
- *Boundary conversion (Unit 6):* Alloy yields `U256` from on-chain reads; convert to `u128` at the datasource boundary with a **checked** conversion that errors on overflow, keeping `bot_core` free of any chain dependency.

**Percentage moves are not symmetric.** A +5% then −5% does not return to the start. Test both the symmetric case (100→95 = −5.0% exactly) and the asymmetric one (105→100 = −4.7619…%, *not* −5%). For terminating results assert exact `Decimal` equality (no epsilon); for repeating results round to a documented scale (e.g. 4 dp) and assert exact equality, so the test pins the rounding rather than tolerating drift.

**Errors — one focused enum per domain/module.** Not a crate-wide `CoreError` grab-bag (callers shouldn't see variants that can't occur for the function they called) and not one type per function (boilerplate without payoff). Group by domain: `MathError { ZeroBaseline, Overflow }` now, a sibling enum per module as they appear. `thiserror` in library crates, `anyhow` at the binary boundary. A function's signature should state precisely how it can fail.

---

## 1. Workspace structure

A Cargo **workspace** of small crates. This isn't ceremony — physical crate boundaries make it *impossible* for one module to reach into another's internals, which is exactly the discipline that keeps later phases bolt-on rather than rewrite. (A single crate with modules is a valid simpler alternative; the workspace is recommended because the trait seams become compiler-enforced.)

```
bot_trader/
├── Cargo.toml                 # [workspace] members
├── crates/
│   ├── core/                  # shared domain vocabulary + math. NO I/O. 100% unit-tested.
│   ├── config/                # load + validate configuration
│   ├── secrets/               # SecretStore trait, encryption-at-rest, redaction
│   ├── telemetry/             # tracing/logging setup
│   ├── datasource/            # MarketDataSource trait + DataError + mock (live EVM impl: later)
│   ├── signal/                # SignalEngine: pure detection logic
│   ├── notify/                # Notifier trait + router + spy (live Telegram/SMTP: later unit)
│   └── observer/              # orchestration: wires everything, runs the loop
└── bin/
    └── botd/                  # thin binary entrypoint (arg parsing → observer)
```

**Dependency direction (one way only):** `core` depends on nothing. Everything depends on `core`. `observer` depends on the traits, never on concrete live implementations directly — it receives them by injection. This is what makes the whole thing testable.

---

## 2. The trait seams (the most important part)

These five traits are the seams where reality plugs in during production and mocks plug in during tests. Get these right and TDD becomes natural; get them wrong and you'll fight the test suite forever.

### 2.1 `MarketDataSource` — the live/replay seam

This is *the* critical boundary. The live implementation talks to an EVM RPC/data API. In Phase 3, a historical-replay implementation of the **same trait** feeds recorded data through the identical pipeline — that's your backtester, for free.

```rust
#[async_trait]
pub trait MarketDataSource: Send + Sync {
    /// Subscribe to a normalized tick stream for the requested pairs.
    /// Per-item `Result` so a transient error surfaces inline without ending the stream.
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError>;

    // pool_state(&self, pool: PoolId) -> Result<PoolState, DataError>
    // DEFERRED to Phase 2 — see note below.
}
```

`Pair`, `PoolId`, and `Tick` come from `bot_core` (see Conventions); `datasource` adds only the trait, `DataError`, the mock, and the stream alias:

```rust
type TickStream = Pin<Box<dyn Stream<Item = Result<Tick, DataError>> + Send>>;
```

**`pool_state` is deferred to Phase 2.** Nothing in Phase 1 consumes pool reserves (the threshold engine reads only `PricePoint`), so the method has no caller and `PoolState` has no consumer to define its shape. Add it — with its test — when a Phase-2 dislocation rule actually needs reserves/liquidity and can say whether it wants raw reserves, `sqrtPriceX96`, or tick liquidity. Adding a trait method later is a cheap, localized change; threading a guessed contract through every impl now is not.

### 2.2 `Notifier` — the human-communication seam

Telegram and SMTP are the eventual live implementations, but they are **deferred** — built in their own unit when a test demands them, so Phase-1 notify work pulls in no `teloxide`/`lettre`. This unit defines the trait, a `SpyNotifier` that records calls, and the `NotificationRouter`. The `Notification` payload, the ordered `Severity` ladder, and the router/dedup shape are specified in §4.

```rust
#[async_trait]
pub trait Notifier: Send + Sync {
    async fn send(&self, msg: &Notification) -> Result<(), NotifyError>;
    fn channel(&self) -> Channel;            // Telegram | Email
}
```

### 2.3 `SecretStore` — the secret-retrieval seam

Code asks for secrets by name; it never knows whether they came from an encrypted file, env vars, or (in tests) an in-memory map. Returns a `Secret<String>` (from the `secrecy` crate) that is redacted in `Debug` and zeroized on drop.

```rust
pub trait SecretStore: Send + Sync {
    fn get(&self, key: SecretKey) -> Result<Secret<String>, SecretError>;
}
```

### 2.4 `Clock` — deterministic time

Any time-based signal ("price moved X% in Y minutes") is untestable against the wall clock. Inject a `Clock`; tests use a `FakeClock` you advance manually.

```rust
pub trait Clock: Send + Sync {
    fn now(&self) -> Timestamp;
}
```

### 2.5 `SignalEngine` — pure detection

No I/O at all. Takes market state in, returns an optional signal out. This purity is why it's the easiest and most valuable thing to TDD.

```rust
pub trait SignalEngine: Send + Sync {
    fn evaluate(&self, snapshot: &MarketSnapshot) -> Option<Signal>;
}
```

---

## 3. Logging & telemetry (detailed, at every hotspot)

Use **`tracing`** + **`tracing-subscriber`** with structured **JSON** output. Spans wrap each major operation so you can follow one tick end-to-end. Configurable verbosity per module via `RUST_LOG` / config.

**Mandatory log points (the "hotspots"):**

| Area | Level | What to log |
|---|---|---|
| Startup | INFO | config summary (**secrets redacted**), watched pairs, data source, build version |
| Data ingest — per batch | DEBUG | tick count, pairs, source latency |
| Data ingest — anomaly | WARN | stale feed, gap, out-of-order tick, reconnect |
| Data ingest — failure | ERROR | provider error + retry/backoff state |
| Signal evaluation | DEBUG | the inputs and the decision (fired / didn't, and why) |
| Signal fired | INFO | full reasoning payload — this is your research record |
| Notification attempt | INFO | channel, severity |
| Notification failure | ERROR | channel, error, whether it was retried |
| Loop tick | TRACE | heartbeat, so silence = something is wrong |
| Any error | ERROR | full context via `thiserror` chains; never swallow |

> **The logging/secrets tension — read this twice.** You asked for *detailed logging everywhere* **and** *strong secret protection*. Those pull against each other: verbose logs are exactly where API keys and tokens leak. Resolve it by design, not vigilance:
> - Secrets are wrapped in `secrecy::Secret<T>`, whose `Debug`/`Display` print `[REDACTED]`. You **cannot** accidentally log them.
> - Add a redaction layer/test that asserts known secret values never appear in emitted log lines.
> - Config structs derive a custom `Debug` that masks credential fields.

---

## 4. Notifications — configurable Telegram + SMTP

- **Telegram:** `teloxide` (or a thin reqwest call to the Bot API). Bot token + chat ID come from `SecretStore`/config.
- **SMTP:** `lettre`. Host, port, username from config; password from `SecretStore`.
- **Configurable behavior** (all in config, no recompile):
  - enable/disable each channel independently;
  - **severity routing** — e.g. INFO/signal → Telegram, ERROR/critical → both;
  - **rate limiting / dedup** so a flapping feed can't spam you 500 times;
  - a `--dry-run` mode that routes everything to logs only.
- A `NotificationRouter` fans one `Notification` out to the enabled `Notifier`s and records per-channel success/failure (logged as above).

**Payload & routing types (ratified):**

```rust
/// A message destined for the human operator.
pub struct Notification {
    pub severity: Severity,
    pub kind: NotificationKind,
}

/// Either a structured signal event or a free-form system message.
pub enum NotificationKind {
    Signal(Signal),   // structured — kept intact so each channel formats it its own way
    System(String),   // startup, errors, heartbeats
}

/// Ordered severity ladder, shared with the logging hotspot table in §3.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity { Debug, Info, Warn, Error }
```

- **Keep the `Signal` structured in the payload** — do not pre-flatten to a `String` at construction, or every channel is stuck with identical text (Telegram markdown vs. plain-text email differ).
- **Dedup on a deliberate identity, not the whole struct.** A `dedup_key()` derived from the signal's *type + pair* (not its momentary price or timestamp), so two reports of the same dislocation that differ only in a rounded price still collapse to one. Severity is part of the key (an INFO and an ERROR about the same thing are worth seeing separately); make that explicit in the test rather than inheriting it from a blanket `derive`.
- **Router shape:** `NotificationRouter::new(routes, dedup_window, clock)` where `dedup_window: TimeDelta` is set at construction (configurable, not a compile-time constant) and `clock: impl Clock` is the same seam from §2.4 — which is what makes the dedup test deterministic under `FakeClock`.
- **Live impls are deferred.** Define only the trait, `SpyNotifier`, and `NotificationRouter` here; `TelegramNotifier`/`SmtpNotifier` get their own unit (with a `MockTransport` seam) when a test demands them. No stubs — an empty stub is untested code in disguise.

---

## The observer loop (contract, Unit 7)

The `observer` wires `MarketDataSource` → `SignalEngine` → `NotificationRouter`, but its logic is split so the decision-making is testable without I/O:

- **`process_tick(&mut self, tick: Tick)` — the synchronous, deterministic core.** Converts the tick to a `PricePoint`, builds the `MarketSnapshot`, calls `evaluate`, and on a fired signal hands a `Notification` to the router. Unit tests drive ticks through this directly.
- **`run_stream(stream: TickStream)` — a thin async driver.** Pulls items and feeds the `Ok` ones to `process_tick`. This is the only async part — the same split as keeping `SignalEngine` pure and isolating the I/O driver.

Ratified rules for this loop:

- **Event-time, never wall-clock.** The snapshot's `current` and `reference` timestamps are the *ticks' own* `ts`, never `clock.now()`. The injected `Clock` serves only `run_stream` concerns (heartbeat, staleness logging); if `process_tick` never reads it, don't thread `Clock` through that path just for symmetry.
- **Rolling reference holds `last_tick: Option<PricePoint>`**, updated after each *successful* tick. A cold start (`None`) produces no signal. An **`Err` item must not advance the reference** — an error is not a tick and must not poison the next comparison.
- **Notification failure is non-fatal.** A dead Telegram/SMTP channel is logged at ERROR (per §3) and swallowed — it never halts the observer or propagates as fatal. Decide what, if anything, in `process_tick` is genuinely fatal in Phase 1; if nothing is, prefer `-> ()` over a `Result` you never populate, and if you keep a `Result`, document that notify failures don't flow into it.
- **The `Signal → Severity` mapping has a defined home.** Where a fired signal becomes a `Notification { severity }` is an explicit decision with its own test, not an accident of construction. Phase 1 maps signals to `Info`; pin that deliberately so the first `Warn`-worthy signal has a place to live.

---

## 5. Secrets & encryption at rest

**Secrets in Phase 1:** data-provider API key(s), Telegram bot token, SMTP password. **Phase 5 adds** the signing key — same machinery, no redesign.

**Rules (non-negotiable):**
1. Never in source. Never committed. Never in plaintext logs (§3 enforces this).
2. **Encrypted at rest — decision: use `age`.** Secrets live in an `age`-encrypted file, decrypted at startup behind `SecretStore`. `age` is chosen over hand-rolling the `chacha20poly1305` primitive because age *uses* ChaCha20-Poly1305 internally while also handling nonce management, passphrase key-derivation, and the on-disk format — the three things that are catastrophic to get wrong by hand. The raw primitive is only justified if you have a specific reason to avoid the dependency; for this project, you don't. Keep the encrypted file and its decryption key in **separate** locations (file on disk, key in env var or OS keyring).
3. In memory, hold secrets in `secrecy::Secret<T>` and **`zeroize`** on drop so they don't linger in freed memory.
4. The encrypted blob and the decryption key live in **different places** (file on disk, key in env/keyring) — never together.
5. Restrictive file permissions (`0600`) on any secrets file; assert this at startup.

**Forward note for Phase 5:** when the signing key joins, it gets the strictest treatment — decrypted only at the moment of signing, zeroized immediately after, never held across an `.await`. Building the pattern now means that change is a new `SecretKey` variant, not an architecture.

---

## 6. First red tests — hand these to Claude Code

Start in `core` and `signal` (pure, no I/O). Each spec is **Given / When / Then** — write the test, watch it fail (red), then implement. Concrete numbers matter: vague tests produce vague code.

**`core` — money math (where silent bugs cost the most):**

1. *Percentage move.* Given price 100 then 105, pct change is +5.0% exactly. Add the symmetric down-move (100→95 = −5.0%) and the **asymmetric** case (105→100 = −4.7619…% rounded to a documented scale — *not* −5%, since percentage moves aren't symmetric). Add a zero-baseline guard returning `MathError::ZeroBaseline`, never `NaN`. Quantities are `Decimal`; assert exact equality, no epsilon.
2. *Decimal/unit conversion.* Given a token with 6 decimals and a raw amount of 1_500_000, when converting to human units, then result is 1.5 — and round-trips back exactly. (Off-by-decimals bugs are the classic money-loser; pin them now.)
3. *Slippage-adjusted output.* Given expected out 1000 and slippage tolerance 0.5%, when computing min-acceptable out, then result is 995.

**`signal` — the SignalEngine (pure):**

4. *No signal on calm market.* Given a snapshot where price is within the threshold band, when `evaluate` runs, then it returns `None`.
5. *Signal on dislocation.* Given a snapshot where the deviation exceeds the configured threshold, when `evaluate` runs, then it returns `Some(Signal)` carrying the reason and the magnitude.
6. *Threshold boundary.* Given a deviation exactly equal to the threshold, then define and pin the behavior (e.g. strictly-greater fires, equal does not) so it can't drift silently.
7. *Time-windowed move (uses `FakeClock`).* Given two ticks 3% apart with the clock advanced 60s, and a rule of ">2% in <120s", when evaluated, then a signal fires; advance the clock to 300s for the same move and assert it does **not**.

**`secrets` — redaction (security as a test, not a hope):**

8. *No leak in Debug.* Given a `Secret<String>("super-secret")`, when formatted with `{:?}`, then the output contains `REDACTED` and never the value.
9. *No leak in logs.* Given the logging stack initialized and a secret passing through a logged code path, when logs are captured, then the secret value appears in **zero** log lines.

**`notify` — routing (uses `SpyNotifier`):**

10. *Severity routing.* Given Telegram=INFO+ and Email=ERROR+, when an ERROR notification is routed, then **both** spies received exactly one call; when an INFO is routed, then only Telegram did.
11. *Dedup/rate-limit.* Given the same alert fired 5× within the window, when routed, then the spy received it once.

---

## 7. Suggested crates (verify versions when you start)

`tokio`, `async-trait`, `tracing` + `tracing-subscriber`, `serde` + `serde_json`, `config`, `thiserror` + `anyhow`, `rust_decimal` (prices/percentages), `chrono` (`Timestamp`/`TimeDelta`), `secrecy`, `zeroize`, `age` (or `chacha20poly1305`), and **`alloy`** for EVM. `lettre` (SMTP) and `teloxide`/`reqwest` (Telegram) are pulled in only when the deferred live-notifier unit is built. Note `ethers-rs` is deprecated — ignore older tutorials that use it.

---

## 8. Definition of done for Phase 1

The observer runs for days as a daemon; ingests live L2 DEX data; logs every hotspot in structured JSON with secrets provably redacted; fires a (crude, configurable) signal that reaches you via Telegram and/or email with its reasoning; all `core`/`signal`/`secrets`/`notify` units are green; and **no key or fund is anywhere in the system.** When that's true, you have the foundation that Phases 2–5 plug into without a rewrite.

> **Keep separate in your head:** green tests prove the machine works *as designed*. They say nothing about whether the signal is *profitable* — that's what Phase 3 backtesting and Phase 4 paper trading are for. Don't let "all tests pass" masquerade as "ready to trade."