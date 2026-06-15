//! Core domain types shared across all crates.

use rust_decimal::Decimal;

use crate::math::MathError;

/// Maximum token decimal exponent accepted by [`TokenAmount`].
///
/// `Decimal` has a 96-bit mantissa (max ≈ 7.92 × 10²⁸). A scale of 10²⁸ fits
/// within that range; 10²⁹ does not. Capping at 28 keeps scale arithmetic safe
/// with no checked arithmetic needed after construction.
pub const MAX_DECIMALS: u8 = 28;

/// `Decimal::MAX` expressed as a `u128` for range-checking before conversion.
///
/// `Decimal::from(val: u128)` panics if `val` exceeds this constant. Any
/// `raw` above this limit cannot be converted to a `Decimal` directly.
const DECIMAL_MAX_U128: u128 = 79_228_162_514_264_337_593_543_950_335;

/// A token amount expressed in integer base units (the smallest on-chain unit).
///
/// On-chain contracts always deal in base units — 1.5 USDC (6 decimals) is
/// `1_500_000` base units. Storing amounts this way matches the chain's own
/// representation and makes exact arithmetic possible without rounding.
///
/// Fields are private to enforce the [`MAX_DECIMALS`] invariant at construction.
/// Build instances with [`TokenAmount::new`] or [`TokenAmount::from_decimal`].
///
/// # Invariant
/// `decimals <= MAX_DECIMALS` — guaranteed by every public constructor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenAmount {
    raw: u128,
    decimals: u8,
}

impl TokenAmount {
    /// Creates a [`TokenAmount`] from an already-known base-unit count.
    ///
    /// # Arguments
    /// * `raw` — base-unit count (on-chain integer representation).
    /// * `decimals` — token decimal exponent from the ERC-20 contract
    ///   (e.g. 6 for USDC, 18 for ETH). Must be ≤ [`MAX_DECIMALS`] (28).
    ///
    /// # Returns
    /// A validated [`TokenAmount`].
    ///
    /// # Errors
    /// [`MathError::ExcessiveDecimals`] if `decimals > MAX_DECIMALS`.
    pub fn new(raw: u128, decimals: u8) -> Result<Self, MathError> {
        if decimals > MAX_DECIMALS {
            return Err(MathError::ExcessiveDecimals);
        }
        Ok(TokenAmount { raw, decimals })
    }

    /// The base-unit count (on-chain integer representation).
    pub fn raw(self) -> u128 {
        self.raw
    }

    /// The token decimal exponent (e.g. 6 for USDC, 18 for ETH).
    pub fn decimals(self) -> u8 {
        self.decimals
    }

    /// Converts this base-unit amount to a human-readable [`Decimal`].
    ///
    /// # Returns
    /// `raw / 10^decimals` as an exact [`Decimal`] (e.g. `1_500_000` at 6 decimals → `1.5`).
    ///
    /// # Errors
    /// [`MathError::Overflow`] if `raw` exceeds `Decimal::MAX` (≈ 7.92 × 10²⁸).
    /// This can happen for tokens with very large supplies (e.g. >7.92e28 base units).
    pub fn to_decimal(self) -> Result<Decimal, MathError> {
        if self.raw > DECIMAL_MAX_U128 {
            return Err(MathError::Overflow);
        }
        // Safety: decimals <= MAX_DECIMALS (28) enforced by constructor;
        // 10^28 < u128::MAX and < Decimal::MAX.
        let scale = Decimal::from(10u128.pow(self.decimals as u32));
        // Safety: self.raw <= DECIMAL_MAX_U128, so Decimal::from(self.raw) is safe.
        Decimal::from(self.raw)
            .checked_div(scale)
            .ok_or(MathError::Overflow)
    }

    /// Converts a human-readable [`Decimal`] to base units.
    ///
    /// # Arguments
    /// * `value` — the human-readable amount (e.g. `1.5` USDC). Must be a
    ///   non-negative value whose product with `10^decimals` is an exact integer.
    /// * `decimals` — the token's decimal exponent. Must be ≤ [`MAX_DECIMALS`] (28).
    ///
    /// # Returns
    /// A [`TokenAmount`] whose `raw` is `value × 10^decimals` as a `u128`.
    ///
    /// # Errors
    /// * [`MathError::ExcessiveDecimals`] — `decimals > MAX_DECIMALS`.
    /// * [`MathError::NonIntegerBaseUnits`] — `value × 10^decimals` has a
    ///   fractional part; converting would silently drop value.
    /// * [`MathError::Overflow`] — result is negative or exceeds `u128::MAX`.
    pub fn from_decimal(value: Decimal, decimals: u8) -> Result<TokenAmount, MathError> {
        if decimals > MAX_DECIMALS {
            return Err(MathError::ExcessiveDecimals);
        }
        // Safety: decimals <= 28, so 10^decimals fits in u128 and Decimal.
        let scale = Decimal::from(10u128.pow(decimals as u32));
        let raw_decimal = value.checked_mul(scale).ok_or(MathError::Overflow)?;
        if !raw_decimal.fract().is_zero() {
            return Err(MathError::NonIntegerBaseUnits);
        }
        // raw_decimal is a non-negative integer here; Decimal::MAX < u128::MAX
        // so any non-negative Decimal integer converts to u128 without overflow.
        let raw = u128::try_from(raw_decimal).map_err(|_| MathError::Overflow)?;
        Ok(TokenAmount { raw, decimals })
    }
}

#[cfg(test)]
mod tests {
    use rust_decimal_macros::dec;

    use crate::math::MathError;
    use crate::types::{MAX_DECIMALS, TokenAmount};

    // ── new() ─────────────────────────────────────────────────────────────────

    #[test]
    fn new_valid() {
        let amt = TokenAmount::new(1_500_000, 6).unwrap();
        assert_eq!(amt.raw(), 1_500_000);
        assert_eq!(amt.decimals(), 6);
    }

    #[test]
    fn new_rejects_excessive_decimals() {
        assert!(matches!(
            TokenAmount::new(0, MAX_DECIMALS + 1),
            Err(MathError::ExcessiveDecimals)
        ));
    }

    #[test]
    fn new_accepts_max_decimals() {
        assert!(TokenAmount::new(1, MAX_DECIMALS).is_ok());
    }

    // ── to_decimal() ─────────────────────────────────────────────────────────

    #[test]
    fn to_decimal_basic() {
        let amt = TokenAmount::new(1_500_000, 6).unwrap();
        assert_eq!(amt.to_decimal().unwrap(), dec!(1.5));
    }

    #[test]
    fn to_decimal_zero_decimals() {
        let amt = TokenAmount::new(42, 0).unwrap();
        assert_eq!(amt.to_decimal().unwrap(), dec!(42));
    }

    #[test]
    fn to_decimal_overflow_errors() {
        // raw one above Decimal::MAX; must return Err instead of panicking.
        let amt = TokenAmount::new(79_228_162_514_264_337_593_543_950_336_u128, 0).unwrap();
        assert!(matches!(amt.to_decimal(), Err(MathError::Overflow)));
    }

    // ── from_decimal() ───────────────────────────────────────────────────────

    #[test]
    fn from_decimal_basic() {
        let amt = TokenAmount::from_decimal(dec!(1.5), 6).unwrap();
        assert_eq!(amt, TokenAmount::new(1_500_000, 6).unwrap());
    }

    #[test]
    fn from_decimal_round_trip() {
        let original = TokenAmount::new(1_500_000, 6).unwrap();
        let human = original.to_decimal().unwrap();
        let back = TokenAmount::from_decimal(human, 6).unwrap();
        assert_eq!(back, original);
    }

    #[test]
    fn from_decimal_non_integer_errors() {
        // 1.5 with 0 decimals → raw = 1.5, not an integer → should error, not truncate.
        assert!(matches!(
            TokenAmount::from_decimal(dec!(1.5), 0),
            Err(MathError::NonIntegerBaseUnits)
        ));
    }

    #[test]
    fn from_decimal_negative_errors() {
        // Negative token amounts are nonsensical; u128 cannot represent them.
        assert!(matches!(
            TokenAmount::from_decimal(dec!(-1), 6),
            Err(MathError::Overflow)
        ));
    }

    #[test]
    fn from_decimal_excessive_decimals_errors() {
        assert!(matches!(
            TokenAmount::from_decimal(dec!(1), MAX_DECIMALS + 1),
            Err(MathError::ExcessiveDecimals)
        ));
    }
}
