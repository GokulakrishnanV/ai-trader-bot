//! Compile-fail tests proving `Timestamp` cannot be constructed from a
//! naive or non-UTC-zoned datetime — a type-level guarantee of the
//! "all timestamps are UTC" rule, verified by trybuild rather than prose.
//!
//! The committed `.stderr` snapshots pin the exact compiler error message,
//! which is brittle across rustc/chrono version bumps. If this test starts
//! failing after a toolchain or dependency upgrade, regenerate the snapshots
//! with `TRYBUILD=overwrite cargo test -p bot_core --test compile_fail`,
//! diff them to confirm the failure reason is still the intended type
//! mismatch (not something else), then commit the updated `.stderr` files.

#[test]
fn timestamp_rejects_naive_and_non_utc_zoned_datetimes() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/compile_fail/timestamp_from_naive.rs");
    cases.compile_fail("tests/compile_fail/timestamp_from_fixed_offset.rs");
}
