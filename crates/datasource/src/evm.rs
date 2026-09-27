use async_trait::async_trait;
use bot_core::clock::{Clock, SystemClock};
use bot_core::market::{Pair, Tick};
use rust_decimal::{Decimal, MathematicalOps};
use std::collections::HashMap;
use std::sync::Arc;
use tokio_stream::StreamExt;

use crate::source::{DataError, MarketDataSource, TickStream};
use alloy::primitives::{Address, U256};
use alloy::providers::Provider;
use alloy::rpc::types::Filter;
use alloy::sol;

sol! {
    event Swap(
        address indexed sender,
        address indexed recipient,
        int256 amount0,
        int256 amount1,
        uint160 sqrtPriceX96,
        uint128 liquidity,
        int24 tick
    );
}

/// Computes the human-readable [`Decimal`] price from Uniswap v3 `sqrtPriceX96` fixed-point ratio.
///
/// Uniswap v3 stores $\text{sqrtPriceX96} = 2^{96} \cdot \sqrt{\text{token1} / \text{token0}}$, where $\text{token0} < \text{token1}$
/// is determined strictly by canonical numerical contract address.
///
/// # Arguments
/// * `sqrt_price` — `sqrtPriceX96` ($Q64.96$ fixed-point format).
/// * `base_decimals` — Decimals of the base token (e.g. 18 for WETH, 8 for WBTC).
/// * `quote_decimals` — Decimals of the quote token (e.g. 6 for USDC).
/// * `is_token0_base` — `true` if `token0` is the base asset, `false` if `token1` is the base asset.
///
/// # Returns
/// An `Option<Decimal>` carrying the positive, non-zero price with exact fixed-point precision,
/// or `None` if `sqrt_price` is zero or arithmetic fails conversion.
///
/// # Panics
/// Guaranteed not to panic.
pub fn compute_uniswap_v3_price(
    sqrt_price: U256,
    base_decimals: u8,
    quote_decimals: u8,
    is_token0_base: bool,
) -> Option<Decimal> {
    if sqrt_price.is_zero() {
        return None;
    }

    // Decompose Q64.96 into integer quotient and fractional remainder to avoid Decimal overflow
    let q96_mask = (U256::from(1) << 96) - U256::from(1);
    // Checked conversions: an out-of-range sqrtPriceX96 yields None rather than a panic.
    let int_part = u64::try_from(sqrt_price >> 96).ok()?;
    let frac_part = u128::try_from(sqrt_price & q96_mask).ok()?;

    let q48_dec = Decimal::from(281_474_976_710_656_u64); // 2^48
    let frac_ratio = Decimal::from(frac_part)
        .checked_div(q48_dec)?
        .checked_div(q48_dec)?;
    let ratio = Decimal::from(int_part).checked_add(frac_ratio)?;
    let raw_price = ratio.checked_mul(ratio)?;

    let price = if is_token0_base {
        raw_price
    } else {
        Decimal::ONE.checked_div(raw_price)?
    };

    let dec_diff = (base_decimals as i32) - (quote_decimals as i32);
    if dec_diff >= 0 {
        let scale = Decimal::from(10).checked_powi(dec_diff as i64)?;
        price.checked_mul(scale)
    } else {
        let scale = Decimal::from(10).checked_powi((-dec_diff) as i64)?;
        price.checked_div(scale)
    }
}

/// Metadata describing a Uniswap v3 liquidity pool configuration for a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolMetadata {
    /// On-chain contract address of the liquidity pool.
    pub address: Address,
    /// Base token decimals (e.g. 18 for WETH).
    pub base_decimals: u8,
    /// Quote token decimals (e.g. 6 for USDC).
    pub quote_decimals: u8,
    /// Whether token0 in the pool is the base token.
    pub is_token0_base: bool,
}

impl From<Address> for PoolMetadata {
    fn from(address: Address) -> Self {
        Self {
            address,
            base_decimals: 18,
            quote_decimals: 6,
            is_token0_base: false, // Standard Mainnet/Arbitrum USDC (token0) < WETH (token1)
        }
    }
}

/// A live EVM market data source that subscribes to on-chain DEX `Swap` logs via WebSocket RPC.
///
/// Ingests Uniswap v3 swap events and computes token prices in fixed-point decimal base units.
pub struct EvmMarketDataSource<P, C: Clock = SystemClock> {
    provider: Arc<P>,
    pool_map: HashMap<Pair, PoolMetadata>,
    clock: C,
}

impl<P> EvmMarketDataSource<P, SystemClock> {
    /// Creates a new [`EvmMarketDataSource`] with the default production [`SystemClock`].
    ///
    /// # Arguments
    /// * `provider` — The alloy EVM provider instance (e.g. WebSocket connection).
    /// * `pool_map` — Mapping from canonical trading [`Pair`] to its on-chain pool contract [`Address`].
    ///
    /// # Returns
    /// An instantiated [`EvmMarketDataSource`] ready to establish log filters and event streams.
    pub fn new(provider: P, pool_map: HashMap<Pair, Address>) -> Self {
        let meta_map = pool_map
            .into_iter()
            .map(|(pair, addr)| (pair, PoolMetadata::from(addr)))
            .collect();
        Self::new_with_metadata(provider, meta_map, SystemClock)
    }
}

impl<P, C: Clock + Clone> EvmMarketDataSource<P, C> {
    /// Creates a new [`EvmMarketDataSource`] with an injected [`Clock`].
    ///
    /// # Arguments
    /// * `provider` — The alloy EVM provider instance.
    /// * `pool_map` — Mapping from canonical trading [`Pair`] to its on-chain pool contract [`Address`].
    /// * `clock` — Clock implementation for timestamping ingested ticks.
    ///
    /// # Returns
    /// An instantiated [`EvmMarketDataSource`] ready to establish log filters and event streams.
    pub fn new_with_clock(provider: P, pool_map: HashMap<Pair, Address>, clock: C) -> Self {
        let meta_map = pool_map
            .into_iter()
            .map(|(pair, addr)| (pair, PoolMetadata::from(addr)))
            .collect();
        Self::new_with_metadata(provider, meta_map, clock)
    }

    /// Creates a new [`EvmMarketDataSource`] with explicit [`PoolMetadata`] per pair.
    ///
    /// # Arguments
    /// * `provider` — The alloy EVM provider instance.
    /// * `pool_map` — Mapping from canonical trading [`Pair`] to its specific [`PoolMetadata`].
    /// * `clock` — Clock implementation for timestamping ingested ticks.
    ///
    /// # Returns
    /// An instantiated [`EvmMarketDataSource`] ready to establish log filters and event streams.
    pub fn new_with_metadata(
        provider: P,
        pool_map: HashMap<Pair, PoolMetadata>,
        clock: C,
    ) -> Self {
        Self {
            provider: Arc::new(provider),
            pool_map,
            clock,
        }
    }
}

#[async_trait]
impl<P: Provider + Send + Sync + 'static, C: Clock + Clone + Send + Sync + 'static> MarketDataSource
    for EvmMarketDataSource<P, C>
{
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError> {
        let mut addresses = Vec::new();
        for pair in pairs {
            if let Some(meta) = self.pool_map.get(pair) {
                addresses.push(meta.address);
            } else {
                return Err(DataError::Transport(format!("Unknown pair: {:?}", pair)));
            }
        }

        use alloy::sol_types::SolEvent;
        let filter = Filter::new()
            .address(addresses)
            .event_signature(Swap::SIGNATURE_HASH);

        let sub = self
            .provider
            .subscribe_logs(&filter)
            .await
            .map_err(|e| DataError::Transport(e.to_string()))?;

        let log_stream = sub.into_stream();

        let pool_to_meta: HashMap<Address, (Pair, PoolMetadata)> = self
            .pool_map
            .iter()
            .map(|(k, v)| (v.address, (k.clone(), *v)))
            .collect();

        let clock = self.clock.clone();

        let mapped_stream = log_stream.filter_map(move |log| {
            let address = log.address();
            let event = match log.log_decode::<Swap>() {
                Ok(e) => e.inner.data,
                Err(_) => return None,
            };

            let (pair, meta) = match pool_to_meta.get(&address) {
                Some((p, m)) => (p.clone(), *m),
                None => return None,
            };

            // Fixed-point exact price calculation without floating-point (f64) arithmetic.
            let sqrt_price = U256::from(event.sqrtPriceX96);
            let price = match compute_uniswap_v3_price(
                sqrt_price,
                meta.base_decimals,
                meta.quote_decimals,
                meta.is_token0_base,
            ) {
                Some(p) if !p.is_zero() => p,
                _ => {
                    tracing::warn!("Failed to compute valid Uniswap v3 price for pool {}", address);
                    return None;
                }
            };

            let tick = Tick {
                pair,
                price,
                ts: clock.now(),
            };

            Some(Ok(tick))
        });

        Ok(Box::pin(mapped_stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[test]
    fn test_compute_uniswap_v3_price_valid_weth_usdc_token0_quote() {
        // sqrtPrice for $2500 USDC per WETH where token0 = USDC (6 dec), token1 = WETH (18 dec)
        // raw_price = token1 / token0 = 10^18 / (2500 * 10^6) = 400,000,000
        // sqrtPrice = sqrt(400_000_000) * 2^96 = 20,000 * 2^96 = 1584563250285286751870879006720000
        let sqrt_p = U256::from_str_radix("1584563250285286751870879006720000", 10).unwrap();
        let price = compute_uniswap_v3_price(sqrt_p, 18, 6, false);
        assert!(price.is_some());
        let p = price.unwrap();
        assert_eq!(p.round_dp(2), dec!(2500.00));
    }

    #[test]
    fn test_compute_uniswap_v3_price_valid_weth_usdc_token0_base() {
        // sqrtPrice for $2500 USDC per WETH where token0 = WETH (18 dec), token1 = USDC (6 dec)
        // sqrt_p = 3961408125713217069514752
        let sqrt_p = U256::from_str_radix("3961408125713217069514752", 10).unwrap();
        let price = compute_uniswap_v3_price(sqrt_p, 18, 6, true);
        assert!(price.is_some());
        let p = price.unwrap();
        assert_eq!(p.round_dp(2), dec!(2500.00));
    }

    #[test]
    fn test_compute_uniswap_v3_price_valid_wbtc_usdc() {
        // sqrtPrice for $60000 USDC per WBTC where token0 = WBTC (8 dec), token1 = USDC (6 dec)
        // sqrt_p = 1940685714182491821455964110848
        let sqrt_p = U256::from_str_radix("1940685714182491821455964110848", 10).unwrap();
        let price = compute_uniswap_v3_price(sqrt_p, 8, 6, true);
        assert!(price.is_some());
        let p = price.unwrap();
        assert_eq!(p.round_dp(0), dec!(60000.0));
    }

    #[test]
    fn test_compute_uniswap_v3_price_zero_returns_none() {
        assert_eq!(compute_uniswap_v3_price(U256::ZERO, 18, 6, false), None);
    }
}

