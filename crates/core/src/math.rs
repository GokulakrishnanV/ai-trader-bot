//! Pure arithmetic for prices, percentages, and slippage.
//!
//! All fractional quantities use [`rust_decimal::Decimal`]; `f64` is banned.
//! Rounding strategy for non-terminating results: [`RoundingStrategy::MidpointAwayFromZero`]
//! at 4 decimal places, documented here so callers can reason about precision.

use rust_decimal::{Decimal, RoundingStrategy};
use thiserror::Error;

/// Errors from core math and conversion operations.
#[derive(Error, Debug, PartialEq)]
pub enum MathError {
    /// Percentage change was requested with a zero baseline price.
    #[error("percentage change from a zero baseline")]
    ZeroBaseline,
    /// An intermediate or final value overflowed the representable range.
    #[error("arithmetic overflow")]
    Overflow,
    /// A [`Decimal`] value has sub-base-unit precision that cannot be
    /// represented as an integer base-unit count without losing value.
    #[error(
        "value has sub-base-unit precision; cannot convert to integer base units without data loss"
    )]
    NonIntegerBaseUnits,
    /// `slippage_pct` was outside the valid range `[0, 100)`.
    #[error(
        "slippage_pct must be in [0, 100); a value outside this range is nonsensical as a protective floor"
    )]
    InvalidSlippage,
    /// The token decimal exponent exceeds [`crate::types::MAX_DECIMALS`].
    #[error("token decimals exceeds the maximum of {}", crate::types::MAX_DECIMALS)]
    ExcessiveDecimals,
}

/// Computes the signed percentage change from `old` to `new`.
///
/// # Arguments
/// * `old` — baseline price in any consistent unit (e.g. USD, ETH); must be non-zero.
/// * `new` — new price in the same unit.
///
/// # Returns
/// Signed percentage change `(new − old) / old × 100`, rounded to 4 decimal
/// places with [`RoundingStrategy::MidpointAwayFromZero`].
///
/// Rounding direction: `MidpointAwayFromZero` (round half away from zero).
/// For a read-only observer this is safe — no funds move on this value alone.
/// Signal rules that compare against a threshold should add an explicit margin
/// rather than relying on rounding behavior at the boundary.
///
/// # Errors
/// * [`MathError::ZeroBaseline`] — `old` is zero (division is undefined).
/// * [`MathError::Overflow`] — an intermediate or final value exceeded
///   [`Decimal`]'s representable range (e.g. very small `old` with large `new`).
pub fn pct_change(old: Decimal, new: Decimal) -> Result<Decimal, MathError> {
    if old.is_zero() {
        return Err(MathError::ZeroBaseline);
    }
    let diff = new.checked_sub(old).ok_or(MathError::Overflow)?;
    let ratio = diff.checked_div(old).ok_or(MathError::Overflow)?;
    let pct = ratio
        .checked_mul(Decimal::ONE_HUNDRED)
        .ok_or(MathError::Overflow)?;
    Ok(pct.round_dp_with_strategy(4, RoundingStrategy::MidpointAwayFromZero))
}

/// Computes the minimum acceptable output after applying a slippage tolerance.
///
/// Operates on human-readable [`Decimal`] amounts (e.g. `1000.5` USDC), not
/// integer base units. The return value is in the same unit as `expected`.
///
/// If the result has sub-base-unit precision the caller is responsible for
/// rounding toward the safe direction (upward for a floor — never understate it).
///
/// # Arguments
/// * `expected` — expected output amount as a human-readable [`Decimal`]
///   (e.g. quote-token amount after the swap).
/// * `slippage_pct` — maximum acceptable slippage as a percentage in `[0, 100)`.
///   E.g. `0.5` means 0.5 %. Must not be negative or ≥ 100.
///
/// # Returns
/// `expected × (1 − slippage_pct / 100)` — the lowest output still acceptable.
///
/// # Errors
/// * [`MathError::InvalidSlippage`] — `slippage_pct` is negative or ≥ 100.
/// * [`MathError::Overflow`] — intermediate multiplication overflowed [`Decimal`].
pub fn min_out_after_slippage(
    expected: Decimal,
    slippage_pct: Decimal,
) -> Result<Decimal, MathError> {
    if slippage_pct.is_sign_negative() || slippage_pct >= Decimal::ONE_HUNDRED {
        return Err(MathError::InvalidSlippage);
    }
    let factor = Decimal::ONE
        .checked_sub(
            slippage_pct
                .checked_div(Decimal::ONE_HUNDRED)
                .ok_or(MathError::Overflow)?,
        )
        .ok_or(MathError::Overflow)?;
    expected.checked_mul(factor).ok_or(MathError::Overflow)
}

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;
    use rust_decimal_macros::dec;
    use std::str::FromStr;

    use crate::math::{MathError, min_out_after_slippage, pct_change};

    // ── pct_change ────────────────────────────────────────────────────────────

    #[test]
    fn pct_change_positive() {
        assert_eq!(pct_change(dec!(100), dec!(105)).unwrap(), dec!(5.0));
    }

    #[test]
    fn pct_change_symmetric_down() {
        // old=100, new=95 → exactly −5.0 %
        assert_eq!(pct_change(dec!(100), dec!(95)).unwrap(), dec!(-5.0));
    }

    #[test]
    fn pct_change_asymmetric_down() {
        // Asymmetry gotcha: old=105, new=100 → −4.7619 % (4 dp).
        // A +5 % move followed by a −5 % move does NOT return to the start.
        let result = pct_change(dec!(105), dec!(100)).unwrap();
        assert_eq!(result, Decimal::from_str("-4.7619").unwrap());
    }

    #[test]
    fn pct_change_zero_baseline_errors() {
        assert!(matches!(
            pct_change(dec!(0), dec!(105)),
            Err(MathError::ZeroBaseline)
        ));
    }

    #[test]
    fn pct_change_tiny_baseline_overflow_errors() {
        // old ≈ 1e-28, new = 1 → ratio ≈ 1e28, ×100 → 1e30 > Decimal::MAX.
        // Must return Overflow, never panic.
        let tiny = Decimal::from_str("0.0000000000000000000000000001").unwrap();
        assert!(matches!(
            pct_change(tiny, Decimal::ONE),
            Err(MathError::Overflow)
        ));
    }

    // ── min_out_after_slippage ────────────────────────────────────────────────

    #[test]
    fn slippage_half_percent() {
        // 1000 × (1 − 0.005) = 995
        assert_eq!(
            min_out_after_slippage(dec!(1000), dec!(0.5)).unwrap(),
            dec!(995)
        );
    }

    #[test]
    fn slippage_zero_percent_is_identity() {
        assert_eq!(
            min_out_after_slippage(dec!(1000), dec!(0)).unwrap(),
            dec!(1000)
        );
    }

    #[test]
    fn slippage_negative_errors() {
        assert!(matches!(
            min_out_after_slippage(dec!(1000), dec!(-1)),
            Err(MathError::InvalidSlippage)
        ));
    }

    #[test]
    fn slippage_exactly_100_errors() {
        assert!(matches!(
            min_out_after_slippage(dec!(1000), dec!(100)),
            Err(MathError::InvalidSlippage)
        ));
    }

    #[test]
    fn slippage_above_100_errors() {
        assert!(matches!(
            min_out_after_slippage(dec!(1000), dec!(150)),
            Err(MathError::InvalidSlippage)
        ));
    }
}
