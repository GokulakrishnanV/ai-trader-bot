# Phase 1 Build Runbook — Curated Prompts for Claude Code

A sequenced set of copy-paste prompts for building the Phase 1 observer with strict TDD. Work **one unit at a time, in order.** Each unit uses three approval gates (restate → red → green+review); the gates are what let you catch a wrong turn before it's buried under more code. As you get fluent you can compress the gates into fewer messages.

## Setup assumptions

- Repo contains: `CLAUDE.md` (root), `docs/CURRENT_PHASE.md`, `docs/phase1-observer-blueprint.md`, `.claude/agents/code-reviewer.md`.
- Toolchain pinned via `rust-toolchain.toml` (channel `1.95.0`), edition 2024.
- **Model:** build with Sonnet (medium effort). Raise effort to **high** for money-math, concurrency, and review. Optionally pin a stronger model on the `code-reviewer` subagent.

## Build order (dependency-first)

0. Scaffold (workspace + toolchain + telemetry skeleton, no logic)
1. `core` money-math
2. `core` time: `Timestamp` + `Clock`
3. `secrets`: `SecretStore` + redaction
4. `signal`: `SignalEngine` (pure)
5. `notify`: `Notifier` routing
6. `datasource`: live `MarketDataSource` (spec tests first)
7. `observer`: daemon wiring (spec tests first)

---

## The reusable per-unit template

For any unit, fill in the bracketed parts.

**Gate A — understanding check**
```text
Phase 1, work unit: [UNIT NAME]. Read docs/phase1-observer-blueprint.md
[SECTION/TESTS] and CLAUDE.md. Before writing ANY code, restate in your own
words what this unit must do and what each test should verify, including the
edge cases named. List anything ambiguous. Then stop and wait. Do not write code.
```
**Gate B — red**
```text
Good. RED: write [those tests] as Rust unit tests in the `[CRATE]` crate, using
exact values from the spec. Run `cargo test -p [CRATE]` and show me the output.
They must fail because the code doesn't exist yet, not from typos. Then stop.
```
**Gate C — green + review**
```text
GREEN: implement the minimum in `[CRATE]` to pass those tests — nothing the
tests don't require. Run `cargo test -p [CRATE]` and `cargo clippy -- -D warnings`,
show both, then stop. Then I'll have the code-reviewer subagent look at it.
```

---

## Unit 0 — Scaffold

```text
Set up the Phase 1 workspace skeleton ONLY — no business logic yet.
1. Create a Cargo workspace with member crates: core, config, secrets,
   telemetry, datasource, signal, notify, observer, and a bin crate botd.
   Use edition 2024 in every crate.
2. Add rust-toolchain.toml pinning channel "1.95.0" with rustfmt and clippy.
3. Add a .gitignore covering /target, any secrets files, and .env.
4. In telemetry, add a single init function that sets up `tracing` with
   structured JSON output (no logic beyond init).
5. Add one trivial passing test in `core` (e.g. asserts true) so the harness runs.
Then run `cargo build` and `cargo test`, show me the output, and stop.
Do not add domain types, traits, or logic — those come in later units.
```
Review gate: skim the layout yourself, confirm dependency direction in the `Cargo.toml`s (core depends on nothing), then proceed.

---

## Unit 1 — core money-math

- **Gate A:** UNIT NAME = "core money-math"; SECTION/TESTS = "section 6, tests 1–3 (percentage move, decimal/unit conversion, slippage-adjusted output)".
- **Gate B / C:** CRATE = `core`.
- After green, run the review prompt below against `core`.

Reminder to include in Gate C: money amounts use integer base units or a decimal type, never `f64`; every numeric output documents its units per CLAUDE.md.

---

## Unit 2 — core time: `Timestamp` + `Clock`

```text
Gate A — Phase 1, work unit: core time types. Read CLAUDE.md (UTC rule) and
the Clock trait in docs/phase1-observer-blueprint.md §2.4. Restate what
`Timestamp` and `Clock` must guarantee (UTC-only; injectable for tests).
List ambiguities, then stop.
```
Then RED/GREEN with CRATE = `core`. Tests to drive it: a `FakeClock` returns the time it was set to; advancing it changes `now()`; `Timestamp` cannot be constructed from a naive/local time. This unit unblocks the time-windowed signal test later.

---

## Unit 3 — secrets: `SecretStore` + redaction

- **Gate A:** SECTION/TESTS = "section 6 tests 8–9 (no leak in Debug, no leak in logs) and §5 (encryption-at-rest with `age`)".
- **Gate B / C:** CRATE = `secrets`.
- This unit is security-critical: run the review at **high** effort and read the diff yourself line by line, even if green.

---

## Unit 4 — signal: `SignalEngine` (pure)

- **Gate A:** SECTION/TESTS = "section 6 tests 4–7 (no signal on calm market, signal on dislocation, threshold boundary, time-windowed move)".
- **Gate B / C:** CRATE = `signal`. Test 7 uses the `FakeClock` from Unit 2.
- Reminder for Gate C: `SignalEngine` is pure — no I/O, no real clock, no logging side effects.

---

## Unit 5 — notify: `Notifier` routing

- **Gate A:** SECTION/TESTS = "section 6 tests 10–11 (severity routing, dedup/rate-limit) and §4 (configurable Telegram + SMTP behind the trait)".
- **Gate B / C:** CRATE = `notify`. Tests use a `SpyNotifier`, not live Telegram/SMTP.

---

## Units 6–7 — datasource and observer (spec the tests first)

These touch live I/O, so the blueprint doesn't pre-list their unit tests. Do a short design step with the model BEFORE building:

```text
Phase 1, design step for the `[datasource | observer]` unit. Based on
docs/phase1-observer-blueprint.md §2.1 / §1, propose the unit-test list we
should drive this with — covering the trait contract, error/retry behavior,
and (for observer) the wiring of injected dependencies. Output only the test
list with Given/When/Then for each. Do not write code; we'll review the list,
then run the normal red→green loop.
```
Once you've approved the test list, proceed with Gates B/C as usual. For `datasource`, keep the live network impl behind the `MarketDataSource` trait so tests use a mock; reserve any real-network check for a separate, explicitly-marked integration test.

---

## The review prompt (run after each green unit)

```text
Use the code-reviewer subagent to review the `[CRATE]` crate's changes from
this unit. Have it report findings by severity with a verdict. Do not change
any code in response yet — show me the report first.
```
For security-critical units (secrets, and later anything touching keys), add: *"Run the review at high effort and pay special attention to sections 1 and 8 of the reviewer's checklist."*

---

## Advancing

- **Finish a unit:** green + reviewer verdict of APPROVE or APPROVE WITH NITS, nits addressed, then commit. Move to the next unit.
- **Finish Phase 1:** when the Definition of Done in `CURRENT_PHASE.md` is met, come back for the Phase 2 blueprint — informed by what you learned, not guessed in advance.