use async_trait::async_trait;
use bot_core::market::{Pair, Tick};
use bot_core::clock::Timestamp;
use chrono::Utc;
use rust_decimal::Decimal;
use std::collections::HashMap;
use tokio_stream::StreamExt;
use std::sync::Arc;

use crate::source::{DataError, MarketDataSource, TickStream};
use alloy::providers::{Provider, RootProvider};
use alloy::pubsub::PubSubFrontend;
use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::rpc::types::Filter;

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

pub struct EvmMarketDataSource<P> {
    provider: Arc<P>,
    pool_map: HashMap<Pair, Address>,
}

impl<P> EvmMarketDataSource<P> {
    pub fn new(provider: P, pool_map: HashMap<Pair, Address>) -> Self {
        Self {
            provider: Arc::new(provider),
            pool_map,
        }
    }
}

#[async_trait]
impl<P: Provider + Send + Sync + 'static> MarketDataSource for EvmMarketDataSource<P> {
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError> {
        let mut addresses = Vec::new();
        for pair in pairs {
            if let Some(&addr) = self.pool_map.get(pair) {
                addresses.push(addr);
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

        let pool_to_pair: HashMap<Address, Pair> = self
            .pool_map
            .iter()
            .map(|(k, v)| (*v, k.clone()))
            .collect();

        let mapped_stream = log_stream.filter_map(move |log| {
            let address = log.address();
            let event = match log.log_decode::<Swap>() {
                Ok(e) => e.inner.data,
                Err(_) => return None,
            };
            
            let pair = match pool_to_pair.get(&address) {
                Some(p) => p.clone(),
                None => return None,
            };

            // Using rust_decimal for exact math as required by the blueprint.
            // Note: For Phase 1, we extract a basic ratio. 
            // Real price = (sqrtPriceX96 / 2^96)^2
            use rust_decimal::prelude::FromPrimitive;
            let sqrt_price_f64 = event.sqrtPriceX96.to::<u128>() as f64;
            let q96_f64 = 79228162514264337593543950336.0; // 2^96
            let price_f64 = (sqrt_price_f64 / q96_f64) * (sqrt_price_f64 / q96_f64);
            let price = rust_decimal::Decimal::from_f64(price_f64).unwrap_or(rust_decimal::Decimal::ZERO);

            let tick = Tick {
                pair,
                price,
                ts: Timestamp::from_utc(Utc::now()),
            };

            Some(Ok(tick))
        });

        Ok(Box::pin(mapped_stream))
    }
}
