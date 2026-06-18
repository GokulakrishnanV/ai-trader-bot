//! [`MockMarketDataSource`] — a pre-loadable test double for
//! [`crate::MarketDataSource`]. Used in `datasource` tests and `observer`
//! integration tests.

use async_trait::async_trait;
use bot_core::market::{Pair, Tick};
use futures::StreamExt;

use crate::source::{DataError, MarketDataSource, TickStream};

/// An item in the mock's pre-loaded sequence.
enum MockItem {
    Tick(Tick),
    /// A transport error to inject at this position in the stream. Stored as
    /// a `String` (the message) so `DataError` need not derive `Clone` to serve
    /// a test double. Always passes through the pair filter — errors are
    /// stream-level, not per-pair.
    Error(String),
}

/// A [`MarketDataSource`] that replays a pre-loaded sequence of ticks and
/// errors instead of touching the network.
///
/// Build with [`MockMarketDataSource::new`] or [`MockMarketDataSource::new_failing`],
/// then call [`push_tick`][Self::push_tick] / [`push_stream_error`][Self::push_stream_error]
/// to populate the sequence. Each call to [`subscribe`][MarketDataSource::subscribe]
/// gets a fresh copy of the sequence filtered to the requested pairs.
pub struct MockMarketDataSource {
    items: Vec<MockItem>,
    /// If `Some`, `subscribe` returns this error before producing any stream.
    subscribe_error: Option<String>,
}

impl Default for MockMarketDataSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MockMarketDataSource {
    /// Creates an empty mock that succeeds on `subscribe` and yields no items.
    pub fn new() -> Self {
        MockMarketDataSource {
            items: vec![],
            subscribe_error: None,
        }
    }

    /// Creates a mock whose `subscribe` always fails with
    /// [`DataError::Transport`] carrying `message`.
    ///
    /// # Arguments
    /// * `message` — the transport error message returned by `subscribe`.
    pub fn new_failing(message: String) -> Self {
        MockMarketDataSource {
            items: vec![],
            subscribe_error: Some(message),
        }
    }

    /// Appends a [`Tick`] to the end of the pre-loaded sequence.
    pub fn push_tick(&mut self, tick: Tick) {
        self.items.push(MockItem::Tick(tick));
    }

    /// Appends a stream-level [`DataError::Transport`] error to the pre-loaded
    /// sequence at this position. The stream continues past the error (non-terminal).
    ///
    /// # Arguments
    /// * `message` — the transport error message to deliver.
    pub fn push_stream_error(&mut self, message: String) {
        self.items.push(MockItem::Error(message));
    }
}

#[async_trait]
impl MarketDataSource for MockMarketDataSource {
    /// Returns a stream built from the pre-loaded sequence, filtered to
    /// `pairs`. An empty `pairs` slice returns an immediately-ending stream.
    /// Stream-level errors always pass through the filter.
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError> {
        if let Some(ref msg) = self.subscribe_error {
            return Err(DataError::Transport(msg.clone()));
        }

        if pairs.is_empty() {
            return Ok(futures::stream::empty().boxed());
        }

        let items: Vec<Result<Tick, DataError>> = self
            .items
            .iter()
            .filter_map(|item| match item {
                MockItem::Tick(tick) => {
                    if pairs.contains(&tick.pair) {
                        Some(Ok(tick.clone()))
                    } else {
                        None
                    }
                }
                MockItem::Error(msg) => Some(Err(DataError::Transport(msg.clone()))),
            })
            .collect();

        Ok(futures::stream::iter(items).boxed())
    }
}
