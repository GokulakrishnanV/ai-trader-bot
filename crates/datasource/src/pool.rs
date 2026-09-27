//! Pool discovery: reads a Uniswap v3 pool's tokens from chain and derives
//! the [`PoolMetadata`] that price decoding needs, so token order and decimals
//! are facts read from the contract rather than hand-typed configuration.

use alloy::primitives::Address;
use alloy::providers::Provider;
use alloy::sol;
use async_trait::async_trait;
use bot_core::market::Pair;
use thiserror::Error;

use crate::evm::PoolMetadata;

/// On-chain facts about one ERC-20 token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenInfo {
    /// The token contract address.
    pub address: Address,
    /// The token's `symbol()` (e.g. `"WETH"`, `"USDC"`).
    pub symbol: String,
    /// The token's `decimals()` exponent (e.g. 18 for WETH, 6 for USDC).
    pub decimals: u8,
}

/// Errors from discovering or validating a pool.
#[derive(Debug, Error)]
pub enum PoolError {
    /// The configured pair is not of the form `BASE/QUOTE`.
    #[error("pair {0:?} must be BASE/QUOTE, e.g. \"WETH/USDC\"")]
    MalformedPair(String),
    /// The pool's tokens are not the configured pair's tokens.
    #[error(
        "pool {pool} holds {token0}/{token1} (token0/token1), which does not match pair {pair:?}"
    )]
    PairMismatch {
        /// The pool contract address.
        pool: Address,
        /// The configured pair.
        pair: String,
        /// Symbol of the pool's token0.
        token0: String,
        /// Symbol of the pool's token1.
        token1: String,
    },
    /// A chain read failed.
    #[error("chain read failed: {0}")]
    Transport(String),
}

/// Network seam for reading a pool's two tokens from chain.
#[async_trait]
pub trait PoolInspector: Send + Sync {
    /// Reads the pool's `token0` and `token1`, each with its symbol and decimals.
    ///
    /// # Arguments
    /// * `pool` — a Uniswap v3 pool contract address.
    ///
    /// # Returns
    /// `(token0, token1)` in the pool's canonical order.
    ///
    /// # Errors
    /// [`PoolError::Transport`] if any contract call fails.
    async fn tokens(&self, pool: Address) -> Result<(TokenInfo, TokenInfo), PoolError>;
}

/// Matches the pool's tokens to `pair` and derives price-decoding metadata.
///
/// # Arguments
/// * `pool` — the pool contract address.
/// * `pair` — configured pair as `BASE/QUOTE`, symbols matched case-insensitively.
/// * `token0`, `token1` — the pool's tokens in canonical order.
///
/// # Returns
/// [`PoolMetadata`] with base/quote decimals and which token is the base.
///
/// # Errors
/// [`PoolError::MalformedPair`] if `pair` is not `BASE/QUOTE`;
/// [`PoolError::PairMismatch`] if the pool's symbols are not exactly the pair's.
pub fn resolve_pool_metadata(
    pool: Address,
    pair: &Pair,
    token0: &TokenInfo,
    token1: &TokenInfo,
) -> Result<PoolMetadata, PoolError> {
    let malformed = || PoolError::MalformedPair(pair.0.clone());
    let (base, quote) = pair.0.split_once('/').ok_or_else(malformed)?;
    if base.is_empty() || quote.is_empty() || quote.contains('/') {
        return Err(malformed());
    }

    let is = |token: &TokenInfo, symbol: &str| token.symbol.eq_ignore_ascii_case(symbol);
    let (base_token, quote_token, is_token0_base) = if is(token0, base) && is(token1, quote) {
        (token0, token1, true)
    } else if is(token1, base) && is(token0, quote) {
        (token1, token0, false)
    } else {
        return Err(PoolError::PairMismatch {
            pool,
            pair: pair.0.clone(),
            token0: token0.symbol.clone(),
            token1: token1.symbol.clone(),
        });
    };

    Ok(PoolMetadata {
        address: pool,
        base_decimals: base_token.decimals,
        quote_decimals: quote_token.decimals,
        is_token0_base,
    })
}

/// Reads the pool's tokens through `inspector` and resolves them against `pair`.
///
/// # Errors
/// Any [`PoolError`] from the chain read or from [`resolve_pool_metadata`].
pub async fn discover_pool(
    inspector: &dyn PoolInspector,
    pool: Address,
    pair: &Pair,
) -> Result<PoolMetadata, PoolError> {
    let (token0, token1) = inspector.tokens(pool).await?;
    resolve_pool_metadata(pool, pair, &token0, &token1)
}

sol! {
    #[sol(rpc)]
    interface IUniswapV3PoolTokens {
        function token0() external view returns (address);
        function token1() external view returns (address);
    }

    #[sol(rpc)]
    interface IERC20Metadata {
        function symbol() external view returns (string);
        function decimals() external view returns (uint8);
    }
}

/// [`PoolInspector`] backed by read-only `eth_call`s through an alloy provider.
pub struct AlloyPoolInspector<P> {
    provider: P,
}

impl<P: Provider> AlloyPoolInspector<P> {
    /// Wraps a connected provider. Makes no calls until [`PoolInspector::tokens`].
    pub fn new(provider: P) -> Self {
        Self { provider }
    }

    async fn token_info(&self, address: Address) -> Result<TokenInfo, PoolError> {
        let token = IERC20Metadata::new(address, &self.provider);
        let symbol = token.symbol().call().await.map_err(transport)?;
        let decimals = token.decimals().call().await.map_err(transport)?;
        Ok(TokenInfo {
            address,
            symbol,
            decimals,
        })
    }
}

#[async_trait]
impl<P: Provider> PoolInspector for AlloyPoolInspector<P> {
    async fn tokens(&self, pool: Address) -> Result<(TokenInfo, TokenInfo), PoolError> {
        let contract = IUniswapV3PoolTokens::new(pool, &self.provider);
        let token0 = contract.token0().call().await.map_err(transport)?;
        let token1 = contract.token1().call().await.map_err(transport)?;
        Ok((
            self.token_info(token0).await?,
            self.token_info(token1).await?,
        ))
    }
}

fn transport(e: impl std::fmt::Display) -> PoolError {
    PoolError::Transport(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::address;

    const POOL: Address = address!("0xC6962004f452bE9203591991D15f6b388e09E8D0");

    fn weth() -> TokenInfo {
        TokenInfo {
            address: address!("0x82aF49447D8a07e3bd95BD0d56f35241523fBab1"),
            symbol: "WETH".into(),
            decimals: 18,
        }
    }

    fn usdc() -> TokenInfo {
        TokenInfo {
            address: address!("0xaf88d065e77c8cC2239327C5EDb3A432268e5831"),
            symbol: "USDC".into(),
            decimals: 6,
        }
    }

    #[test]
    fn base_as_token0_is_detected() {
        let meta = resolve_pool_metadata(POOL, &Pair::new("WETH/USDC"), &weth(), &usdc()).unwrap();
        assert_eq!(
            meta,
            PoolMetadata {
                address: POOL,
                base_decimals: 18,
                quote_decimals: 6,
                is_token0_base: true
            }
        );
    }

    #[test]
    fn base_as_token1_is_detected() {
        let meta = resolve_pool_metadata(POOL, &Pair::new("WETH/USDC"), &usdc(), &weth()).unwrap();
        assert_eq!(
            meta,
            PoolMetadata {
                address: POOL,
                base_decimals: 18,
                quote_decimals: 6,
                is_token0_base: false
            }
        );
    }

    #[test]
    fn symbols_match_case_insensitively() {
        let meta = resolve_pool_metadata(POOL, &Pair::new("weth/usdc"), &weth(), &usdc()).unwrap();
        assert!(meta.is_token0_base);
    }

    #[test]
    fn pool_holding_other_tokens_is_rejected_with_its_symbols() {
        let bridged = TokenInfo {
            symbol: "USDC.e".into(),
            ..usdc()
        };
        let err =
            resolve_pool_metadata(POOL, &Pair::new("WETH/USDC"), &weth(), &bridged).unwrap_err();
        assert!(matches!(
            &err,
            PoolError::PairMismatch { token0, token1, .. } if token0 == "WETH" && token1 == "USDC.e"
        ));
        assert!(err.to_string().contains("WETH/USDC.e"));
    }

    #[test]
    fn same_symbol_for_base_and_quote_is_rejected() {
        let err =
            resolve_pool_metadata(POOL, &Pair::new("WETH/WETH"), &weth(), &usdc()).unwrap_err();
        assert!(matches!(err, PoolError::PairMismatch { .. }));
    }

    #[test]
    fn malformed_pair_is_rejected() {
        for bad in ["WETHUSDC", "WETH/", "/USDC", "A/B/C"] {
            let err = resolve_pool_metadata(POOL, &Pair::new(bad), &weth(), &usdc()).unwrap_err();
            assert!(
                matches!(err, PoolError::MalformedPair(_)),
                "{bad} should be malformed"
            );
        }
    }

    struct FakeInspector(Result<(TokenInfo, TokenInfo), String>);

    #[async_trait]
    impl PoolInspector for FakeInspector {
        async fn tokens(&self, _pool: Address) -> Result<(TokenInfo, TokenInfo), PoolError> {
            self.0.clone().map_err(PoolError::Transport)
        }
    }

    #[tokio::test]
    async fn discover_resolves_tokens_read_from_chain() {
        let inspector = FakeInspector(Ok((usdc(), weth())));
        let meta = discover_pool(&inspector, POOL, &Pair::new("WETH/USDC"))
            .await
            .unwrap();
        assert!(!meta.is_token0_base);
        assert_eq!((meta.base_decimals, meta.quote_decimals), (18, 6));
    }

    #[tokio::test]
    async fn discover_propagates_chain_failures() {
        let inspector = FakeInspector(Err("rpc down".into()));
        let err = discover_pool(&inspector, POOL, &Pair::new("WETH/USDC"))
            .await
            .unwrap_err();
        assert!(matches!(err, PoolError::Transport(msg) if msg == "rpc down"));
    }
}
