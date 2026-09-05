---
name: rust-code-review
description: "Comprehensive Rust code review workflow following Senior Principal Engineer standards. Use to review uncommitted git changes, specific crates, or the entire repository for memory safety, borrowing, race conditions, infinite loops, TDD law, and shortcuts."
---

# Rust Code Review Workflow

This skill guides the invocation and execution of the dedicated `rust_code_reviewer` subagent to conduct rigorous, independent reviews on the Rust codebase.

## When to Use This Skill
- When the user asks to review uncommitted changes, staged changes, or a pull request.
- When the user asks to review a crate, module, or the entire repository.
- Before committing or merging any work unit to ensure high engineering quality, no shortcuts, and zero financial/security risk.

## Review Procedures

### 1. Reviewing Uncommitted Changes
1. Run `git status -s` to inspect modified, added, or untracked files.
2. Run `git diff HEAD` to capture uncommitted changes.
3. For each changed file, inspect the full file context using `view_file` (never evaluate diff lines in isolation).
4. Run the review checks against:
   - **Rust Memory & Borrowing**: No unnecessary `.clone()` hacks, no lifetime hazards, no interior mutability panics.
   - **Concurrency & Deadlocks**: No `MutexGuard` across `.await` points, bounded channels, no race conditions.
   - **Infinite Loops**: Clean termination conditions and cancellation token handling in all loops/streams.
   - **TDD Law**: Red-Green-Refactor compliance; reject false-confidence tests or untested edge cases.
   - **Shortcuts & Stubs**: No `todo!()`, `unimplemented!()`, `#[allow(...)]`, or bypassed trait seams.
   - **Trading Safety**: Integer/decimal money math (no `f64`), secret zeroization, UTC timestamps, and phase-scope adherence.
5. Produce the standard structured review report with severity and verdict.

### 2. Reviewing a Specific Crate or Whole Repository
1. Identify the crate(s) in `crates/` or `bin/`.
2. Map crate dependencies in `Cargo.toml` to ensure the one-way dependency rule is respected.
3. Read the public trait contracts, business logic, and test suites.
4. Verify trait seams (`MarketDataSource`, `Notifier`, `SecretStore`, `Clock`, `SignalEngine`) are respected without direct I/O leakage.
5. Check documentation contracts: `# Arguments`, `# Returns` (with explicit measurement units), `# Errors`, and `# Panics`.
6. Compile the final review findings and verdict.
