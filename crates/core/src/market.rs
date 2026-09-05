//! Shared market-data vocabulary: trading pairs, pool identifiers, and raw
//! price ticks. Lives in `bot_core` so every crate that reasons about prices
//! (`signal`, `observer`) can name these types without depending on
//! `datasource`, which carries network-heavy EVM crates in later phases.

use rust_decimal::Decimal;

use crate::clock::Timestamp;

/// A trading-pair identifier (e.g. `"ETH/USDC"`).
///
/// The string format is opaque to `bot_core`; each data-source implementation
/// documents the convention it uses. Callers that compare pairs must use the
/// same convention consistently.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Pair(pub String);

impl Pair {
    /// Wraps a string as a [`Pair`] identifier.
    ///
    /// # Arguments
    /// * `s` — any string identifying a trading pair.
    pub fn new(s: impl Into<String>) -> Self {
        Pair(s.into())
    }
}

/// An on-chain pool address or identifier, opaque to `bot_core`.
///
/// Reserved for `pool_state` queries (Phase 2+). Defined here now so the
/// type is available in `bot_core` when needed without a crate-boundary change.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PoolId(pub String);

impl PoolId {
    /// Wraps a string as a [`PoolId`].
    pub fn new(s: impl Into<String>) -> Self {
        PoolId(s.into())
    }
}

/// A normalized price tick: the observed price for a trading pair at a UTC
/// instant. Emitted by the market-data layer and consumed by the observer,
/// which converts it into the signal engine's input vocabulary.
///
/// Carries only the minimum needed to detect a price dislocation: which pair,
/// what price (in quote-per-base units), and when. Pool reserves and liquidity
/// depth belong in a separate type added when a consumer needs them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    /// The trading pair this observation belongs to.
    pub pair: Pair,
    /// Price in quote-per-base units (e.g. USDC per ETH). Scale and precision
    /// are determined by the data source; no arithmetic is performed here.
    pub price: Decimal,
    /// UTC instant the price was observed at the source.
    pub ts: Timestamp,
}

/// A simple price observation at an instant in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PricePoint {
    /// Price in quote-per-base units.
    pub price: Decimal,
    /// UTC instant the price was observed.
    pub ts: Timestamp,
}

/// A time-bound window of market observations borrowing historical ticks without heap allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketWindow<'a> {
    /// The trading pair this window is for.
    pub pair: Pair,
    /// The most recent price observation.
    pub current: PricePoint,
    /// Historical price observations within the time window, ordered chronologically.
    pub history: &'a [PricePoint],
}

/// A recommendation for a trade execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeRecommendation {
    Buy,
    Sell,
}
