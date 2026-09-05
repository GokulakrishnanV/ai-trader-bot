//! Deterministic-time seam: [`Timestamp`], the [`Clock`] trait, and [`FakeClock`]
//! for tests. Production code must never read the wall clock directly —
//! it asks a [`Clock`] for the time. [`Timestamp::from_utc`] is the only way
//! to build a [`Timestamp`], so a naive or non-UTC-zoned datetime cannot be
//! used to construct one; see `tests/compile_fail.rs` for the proof.
//!
//! Do not add a `Deserialize` impl, a `From<NaiveDateTime>`/`From<DateTime<Tz>>`
//! impl, or an accessor that exposes the inner `DateTime<Utc>` for round-tripping
//! through a non-UTC type — any of those would reopen the hole this type closes.

use std::ops::Sub;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use thiserror::Error;

/// Errors from clock operations.
#[derive(Error, Debug, PartialEq)]
pub enum ClockError {
    /// The requested advance, or the resulting instant, exceeds the
    /// representable range of [`chrono::TimeDelta`] or [`DateTime<Utc>`].
    #[error("clock advance overflowed the representable time range")]
    Overflow,
}

/// A UTC instant. The only public constructor takes a [`DateTime<Utc>`],
/// making it impossible to build one from a naive or non-UTC-zoned datetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(DateTime<Utc>);

impl Timestamp {
    /// Wraps an existing UTC instant.
    ///
    /// # Arguments
    /// * `dt` — a UTC-zoned datetime.
    ///
    /// # Returns
    /// A [`Timestamp`] wrapping the same instant as `dt`.
    pub fn from_utc(dt: DateTime<Utc>) -> Self {
        Timestamp(dt)
    }

    /// Returns the number of non-leap seconds since January 1, 1970 00:00:00 UTC.
    ///
    /// # Returns
    /// Total seconds since Unix epoch as an `i64`.
    pub fn timestamp(&self) -> i64 {
        self.0.timestamp()
    }

    /// Formats the UTC timestamp using RFC 3339 format (e.g. `2025-01-01T00:00:00+00:00`).
    ///
    /// # Returns
    /// An RFC 3339 formatted [`String`] representing the UTC instant.
    pub fn to_rfc3339(&self) -> String {
        self.0.to_rfc3339()
    }
}

impl Sub for Timestamp {
    type Output = TimeDelta;

    /// Elapsed time from `rhs` to `self`. Negative if `rhs` is later than `self`.
    ///
    /// # Returns
    /// A [`TimeDelta`] — the gap between two instants, not a duration to
    /// schedule by. [`FakeClock::advance`] takes [`std::time::Duration`]
    /// (unsigned, for moving a clock forward); this is the read-only
    /// counterpart for measuring an already-elapsed gap, which may be zero
    /// but is never advanced through.
    fn sub(self, rhs: Timestamp) -> TimeDelta {
        self.0 - rhs.0
    }
}

/// Deterministic-time seam. Production code asks "what time is it" through
/// this trait; tests substitute [`FakeClock`] instead of the wall clock.
///
/// # Contract
/// Implementations always return a UTC instant (enforced structurally by
/// [`Timestamp`]). Implementations are **not** required to be monotonic —
/// a wall-clock-backed implementation may observe time moving backward
/// (e.g. an NTP correction); callers that need monotonicity must handle
/// that explicitly.
pub trait Clock: Send + Sync {
    /// Returns the current [`Timestamp`] as seen by this clock.
    fn now(&self) -> Timestamp;
}

/// A test double for [`Clock`] whose time is set and advanced manually,
/// never read from the wall clock.
///
/// `FakeClock` is `pub` (not `#[cfg(test)]`-gated) so other crates can use it
/// as a dev-dependency in their own tests — including future backtesting and
/// replay harnesses, which may advance it by large or adversarial durations.
/// [`FakeClock::advance`] therefore returns a [`Result`] rather than panicking.
#[derive(Debug, Clone, Copy)]
pub struct FakeClock {
    current: Timestamp,
}

impl FakeClock {
    /// Creates a [`FakeClock`] starting at `start`.
    pub fn new(start: Timestamp) -> Self {
        FakeClock { current: start }
    }

    /// Moves this clock's time forward by `duration`.
    ///
    /// # Arguments
    /// * `duration` — amount of time to advance by. `std::time::Duration` is
    ///   unsigned, so the clock can only move forward, never backward.
    ///
    /// # Errors
    /// [`ClockError::Overflow`] if `duration` exceeds [`TimeDelta`]'s
    /// representable range (~292 million years), or if adding it to the
    /// current time would exceed the maximum representable [`DateTime<Utc>`]
    /// (year ~262143).
    pub fn advance(&mut self, duration: Duration) -> Result<(), ClockError> {
        let delta = TimeDelta::from_std(duration).map_err(|_| ClockError::Overflow)?;
        let next = self
            .current
            .0
            .checked_add_signed(delta)
            .ok_or(ClockError::Overflow)?;
        self.current = Timestamp(next);
        Ok(())
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        self.current
    }
}

/// Production [`Clock`] backed by the host's UTC wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_utc(Utc::now())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{DateTime, TimeZone, Utc};

    use crate::clock::{Clock, ClockError, FakeClock, Timestamp};

    fn ts(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Timestamp {
        Timestamp::from_utc(
            Utc.with_ymd_and_hms(year, month, day, hour, min, sec)
                .unwrap(),
        )
    }

    #[test]
    fn fakeclock_returns_set_time() {
        let start = ts(2024, 1, 1, 0, 0, 0);
        let clock = FakeClock::new(start);
        assert_eq!(clock.now(), start);
    }

    #[test]
    fn fakeclock_advance_changes_now() {
        let start = ts(2024, 1, 1, 0, 0, 0);
        let mut clock = FakeClock::new(start);
        clock.advance(Duration::from_secs(60)).unwrap();
        let expected = ts(2024, 1, 1, 0, 1, 0);
        assert_eq!(clock.now(), expected);
    }

    #[test]
    fn fakeclock_advance_zero_is_noop() {
        let start = ts(2024, 1, 1, 0, 0, 0);
        let mut clock = FakeClock::new(start);
        clock.advance(Duration::ZERO).unwrap();
        assert_eq!(clock.now(), start);
    }

    #[test]
    fn fakeclock_advance_duration_exceeding_timedelta_range_errors() {
        let mut clock = FakeClock::new(ts(2024, 1, 1, 0, 0, 0));
        // u64::MAX seconds vastly exceeds TimeDelta's ~292-million-year range.
        let huge = Duration::from_secs(u64::MAX);
        assert_eq!(clock.advance(huge), Err(ClockError::Overflow));
    }

    #[test]
    fn fakeclock_advance_past_max_representable_instant_errors() {
        let mut clock = FakeClock::new(Timestamp::from_utc(DateTime::<Utc>::MAX_UTC));
        assert_eq!(
            clock.advance(Duration::from_secs(1)),
            Err(ClockError::Overflow)
        );
    }

    #[test]
    fn timestamp_ordering() {
        let earlier = ts(2024, 1, 1, 0, 0, 0);
        let later = ts(2024, 1, 1, 0, 1, 0);
        assert!(earlier < later);
    }

    #[test]
    fn timestamp_sub_yields_elapsed_timedelta() {
        let earlier = ts(2024, 1, 1, 0, 0, 0);
        let later = ts(2024, 1, 1, 0, 1, 0);
        assert_eq!(later - earlier, chrono::TimeDelta::seconds(60));
    }

    #[test]
    fn timestamp_sub_is_negative_when_rhs_is_later() {
        let earlier = ts(2024, 1, 1, 0, 0, 0);
        let later = ts(2024, 1, 1, 0, 1, 0);
        assert_eq!(earlier - later, chrono::TimeDelta::seconds(-60));
    }
}
