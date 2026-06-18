//! `MarketDataSource` trait — the live/replay seam (blueprint §2.1).
//! `DataError` and `TickStream` are the error and stream types it depends on.

use async_trait::async_trait;
use bot_core::market::{Pair, Tick};
use futures::stream::BoxStream;
use thiserror::Error;

/// Errors returned by [`MarketDataSource`] operations.
#[derive(Error, Debug)]
pub enum DataError {
    /// The underlying transport (EVM RPC, WebSocket, REST API) returned an
    /// error. The string carries the provider-specific message.
    #[error("transport error: {0}")]
    Transport(String),
}

/// A stream of [`Tick`] results from a [`MarketDataSource`] subscription.
///
/// Items are `Result<Tick, DataError>` so that transient errors can surface
/// inline without terminating the stream. Whether the stream continues after
/// an error is implementation-defined (the mock continues; a live impl may
/// reconnect or terminate).
pub type TickStream = BoxStream<'static, Result<Tick, DataError>>;

/// Yields live or replayed price ticks and pool state. The live/replay seam
/// (blueprint §2.1): in production, this talks to an EVM RPC or data API;
/// in tests and Phase 3 backtesting, a pre-loaded implementation feeds the
/// same pipeline without touching the network.
///
/// # Contract
/// Implementations must be `Send + Sync` for use behind a `Box<dyn
/// MarketDataSource>` in multi-threaded async executors.
#[async_trait]
pub trait MarketDataSource: Send + Sync {
    /// Opens a streaming subscription for the given trading pairs.
    ///
    /// # Arguments
    /// * `pairs` — the pairs to subscribe to. An empty slice is valid; the
    ///   returned stream yields no items and ends immediately (idle, not an
    ///   error).
    ///
    /// # Returns
    /// A [`TickStream`] that yields `Ok(Tick)` for each observed price update
    /// and `Err(DataError)` for transient transport problems. The stream ends
    /// when the subscription is exhausted or closed.
    ///
    /// # Errors
    /// [`DataError::Transport`] if the subscription itself cannot be
    /// established (authentication failure, network unreachable). In that case
    /// no stream is produced.
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError>;
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use crate::{DataError, MarketDataSource, MockMarketDataSource};
    use bot_core::clock::Timestamp;
    use bot_core::market::{Pair, Tick};
    use chrono::{TimeZone, Utc};

    fn ts(sec: u32) -> Timestamp {
        Timestamp::from_utc(Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, sec).unwrap())
    }

    fn pair(s: &str) -> Pair {
        Pair::new(s)
    }

    fn tick(pair_str: &str, price: &str, sec: u32) -> Tick {
        Tick {
            pair: pair(pair_str),
            price: price.parse().unwrap(),
            ts: ts(sec),
        }
    }

    /// DS-1: subscribe(&[]) is valid-but-idle — empty pairs list returns an
    /// immediately-ending stream (not an error).
    #[tokio::test]
    async fn empty_subscription_is_valid_and_idle() {
        let mock = MockMarketDataSource::new();
        let stream = mock.subscribe(&[]).await.unwrap();
        let items: Vec<_> = stream.collect().await;
        assert!(items.is_empty());
    }

    /// DS-2: ticks are delivered in the order they were pushed.
    #[tokio::test]
    async fn ticks_delivered_in_insertion_order() {
        let p = pair("ETH/USDC");
        let t1 = tick("ETH/USDC", "100", 0);
        let t2 = tick("ETH/USDC", "101", 1);
        let t3 = tick("ETH/USDC", "102", 2);

        let mut mock = MockMarketDataSource::new();
        mock.push_tick(t1.clone());
        mock.push_tick(t2.clone());
        mock.push_tick(t3.clone());

        let stream = mock.subscribe(&[p]).await.unwrap();
        let items: Vec<_> = stream.collect().await;

        assert_eq!(items.len(), 3);
        assert_eq!(items[0].as_ref().unwrap(), &t1);
        assert_eq!(items[1].as_ref().unwrap(), &t2);
        assert_eq!(items[2].as_ref().unwrap(), &t3);
    }

    /// DS-3: ticks for pairs not in the subscription list are silently dropped.
    #[tokio::test]
    async fn subscribe_filters_to_requested_pairs() {
        let t_eth1 = tick("ETH/USDC", "100", 0);
        let t_btc = tick("BTC/USDC", "50000", 1);
        let t_eth2 = tick("ETH/USDC", "101", 2);

        let mut mock = MockMarketDataSource::new();
        mock.push_tick(t_eth1.clone());
        mock.push_tick(t_btc); // BTC — filtered out when subscribing to ETH only
        mock.push_tick(t_eth2.clone());

        let stream = mock.subscribe(&[pair("ETH/USDC")]).await.unwrap();
        let items: Vec<_> = stream.collect().await;

        let ticks: Vec<Tick> = items.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(ticks.len(), 2);
        assert_eq!(ticks[0], t_eth1);
        assert_eq!(ticks[1], t_eth2);
    }

    /// DS-4: subscribing to multiple pairs delivers all of them.
    #[tokio::test]
    async fn multiple_pairs_both_delivered() {
        let t1 = tick("ETH/USDC", "100", 0);
        let t2 = tick("BTC/USDC", "50000", 1);
        let t3 = tick("ETH/USDC", "101", 2);

        let mut mock = MockMarketDataSource::new();
        mock.push_tick(t1.clone());
        mock.push_tick(t2.clone());
        mock.push_tick(t3.clone());

        let stream = mock
            .subscribe(&[pair("ETH/USDC"), pair("BTC/USDC")])
            .await
            .unwrap();
        let items: Vec<_> = stream.collect().await;

        let ticks: Vec<Tick> = items.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(ticks.len(), 3);
        assert_eq!(ticks[0], t1);
        assert_eq!(ticks[1], t2);
        assert_eq!(ticks[2], t3);
    }

    /// DS-5: a stream-level error is delivered inline and the stream continues
    /// past it — errors are non-terminal in the mock (live impls may reconnect
    /// or terminate; the trait does not mandate either).
    #[tokio::test]
    async fn stream_error_is_inline_and_non_terminal() {
        let t1 = tick("ETH/USDC", "100", 0);
        let t2 = tick("ETH/USDC", "101", 2);

        let mut mock = MockMarketDataSource::new();
        mock.push_tick(t1.clone());
        mock.push_stream_error("transient failure".to_string());
        mock.push_tick(t2.clone());

        let stream = mock.subscribe(&[pair("ETH/USDC")]).await.unwrap();
        let items: Vec<Result<Tick, DataError>> = stream.collect().await;

        assert_eq!(items.len(), 3);
        assert!(items[0].is_ok());
        assert!(items[1].is_err());
        assert!(items[2].is_ok());
        assert_eq!(items[0].as_ref().unwrap(), &t1);
        assert_eq!(items[2].as_ref().unwrap(), &t2);
    }

    /// DS-6: a mock configured to fail the subscribe call itself returns an
    /// error before producing any stream.
    #[tokio::test]
    async fn subscribe_itself_returns_error_when_configured() {
        let mock = MockMarketDataSource::new_failing("auth failed".to_string());
        let result = mock.subscribe(&[pair("ETH/USDC")]).await;
        // BoxStream doesn't implement Debug, so use .err().unwrap() rather than
        // .unwrap_err() (which requires Ok(T): Debug for its panic message).
        let err = result.err().expect("expected DataError from subscribe");
        assert!(matches!(err, DataError::Transport(_)));
    }
}
