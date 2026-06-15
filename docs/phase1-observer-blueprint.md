# Phase 1 Blueprint — Read-Only Market Observer

**Target:** EVM L2 (Base or Arbitrum) · **Language:** Rust (async, Tokio) · **Method:** strict TDD (red → implement → green → refactor)

This document is the architect's spec. You hand sections of it to Claude Code as work units. It deliberately defines **contracts (traits) and test specifications**, not implementations — the implementations are Claude Code's job, and the tests are how you hold it accountable.

> **Scope reminder.** Phase 1 watches and logs. It holds **no signing keys** and moves **no funds**. It is impossible to lose money here. That is the point. But it *does* hold secrets (API keys, bot token, SMTP password), so the encryption and redaction layers below are built now and reused unchanged when the trading key arrives in Phase 5.

---

## 1. Workspace structure

A Cargo **workspace** of small crates. This isn't ceremony — physical crate boundaries make it *impossible* for one module to reach into another's internals, which is exactly the discipline that keeps later phases bolt-on rather than rewrite. (A single crate with modules is a valid simpler alternative; the workspace is recommended because the trait seams become compiler-enforced.)

```
trading-bot/
├── Cargo.toml                 # [workspace] members
├── crates/
│   ├── core/                  # pure domain types + math. NO I/O. 100% unit-tested.
│   ├── config/                # load + validate configuration
│   ├── secrets/               # SecretStore trait, encryption-at-rest, redaction
│   ├── telemetry/             # tracing/logging setup
│   ├── datasource/            # MarketDataSource trait + live EVM impl + mock
│   ├── signal/                # SignalEngine: pure detection logic
│   ├── notify/                # Notifier trait + Telegram + SMTP + spy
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
    /// Stream of normalized price/pool ticks for the watched pairs.
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError>;

    /// Point-in-time pool state (reserves, liquidity, last price).
    async fn pool_state(&self, pool: PoolId) -> Result<PoolState, DataError>;
}
```

### 2.2 `Notifier` — the human-communication seam

Telegram and SMTP are two implementations; tests use a `SpyNotifier` that records calls instead of sending.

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

1. *Percentage move.* Given price 100.0 then 105.0, when computing pct change, then result is +5.0% (within epsilon). Include the reverse (−5.0%) and a zero-baseline guard (must not divide by zero — returns an error, not `NaN`).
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

`tokio`, `async-trait`, `tracing` + `tracing-subscriber`, `serde` + `serde_json`, `config`, `thiserror` + `anyhow`, `secrecy`, `zeroize`, `age` (or `chacha20poly1305`), `lettre` (SMTP), `teloxide` or `reqwest` (Telegram), and **`alloy`** for EVM — note `ethers-rs` is deprecated, so ignore older tutorials that use it.

---

## 8. Definition of done for Phase 1

The observer runs for days as a daemon; ingests live L2 DEX data; logs every hotspot in structured JSON with secrets provably redacted; fires a (crude, configurable) signal that reaches you via Telegram and/or email with its reasoning; all `core`/`signal`/`secrets`/`notify` units are green; and **no key or fund is anywhere in the system.** When that's true, you have the foundation that Phases 2–5 plug into without a rewrite.

> **Keep separate in your head:** green tests prove the machine works *as designed*. They say nothing about whether the signal is *profitable* — that's what Phase 3 backtesting and Phase 4 paper trading are for. Don't let "all tests pass" masquerade as "ready to trade."