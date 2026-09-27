use crate::source::{DataError, MarketDataSource, TickStream};
use bot_core::clock::Timestamp;
use bot_core::market::{Pair, Tick};
use chrono::{TimeZone, Utc};
use futures::stream;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::fs::File;
use std::path::PathBuf;

#[derive(Deserialize)]
struct CsvTick {
    timestamp: i64,
    price: Decimal,
}

/// A historical market data source that reads serialized tick rows from a local CSV file.
///
/// Designed for Phase 3 deterministic backtesting replay without network I/O.
pub struct CsvMarketDataSource {
    filepath: PathBuf,
}

impl CsvMarketDataSource {
    /// Creates a new [`CsvMarketDataSource`] pointing to the given CSV file path.
    ///
    /// # Arguments
    /// * `filepath` — Path to the historical CSV dataset containing `timestamp` (UTC epoch seconds)
    ///   and `price` (token quote price, e.g. USDC per WETH).
    ///
    /// # Returns
    /// An instantiated [`CsvMarketDataSource`] ready for streaming subscriptions.
    pub fn new(filepath: PathBuf) -> Self {
        Self { filepath }
    }
}

#[async_trait::async_trait]
impl MarketDataSource for CsvMarketDataSource {
    async fn subscribe(&self, pairs: &[Pair]) -> Result<TickStream, DataError> {
        if pairs.is_empty() {
            return Ok(Box::pin(stream::empty()));
        }

        let filepath = self.filepath.clone();
        let pair = pairs[0].clone();

        let ticks = tokio::task::spawn_blocking(
            move || -> Result<Vec<Result<Tick, DataError>>, DataError> {
                let file =
                    File::open(&filepath).map_err(|e| DataError::Transport(e.to_string()))?;
                let mut rdr = csv::Reader::from_reader(file);

                let mut ticks = Vec::new();
                for result in rdr.deserialize() {
                    let record: CsvTick =
                        result.map_err(|e| DataError::Transport(e.to_string()))?;

                    let dt = Utc
                        .timestamp_opt(record.timestamp, 0)
                        .single()
                        .ok_or_else(|| DataError::Transport("Invalid timestamp".to_string()))?;

                    ticks.push(Ok(Tick {
                        pair: pair.clone(),
                        price: record.price,
                        ts: Timestamp::from_utc(dt),
                    }));
                }
                Ok(ticks)
            },
        )
        .await
        .map_err(|e| DataError::Transport(format!("spawn_blocking error: {}", e)))??;

        // Return a stream that yields these ticks immediately
        let stream = stream::iter(ticks);
        Ok(Box::pin(stream))
    }
}
