use crate::source::{MarketDataSource, TickStream, DataError};
use anyhow::Context;
use bot_core::clock::Timestamp;
use bot_core::market::{Pair, Tick};
use chrono::{TimeZone, Utc};
use futures::stream;
use rust_decimal::Decimal;
use serde::Deserialize;
use std::fs::File;
use std::path::PathBuf;
use std::pin::Pin;

#[derive(Deserialize)]
struct CsvTick {
    timestamp: i64,
    price: Decimal,
}

pub struct CsvMarketDataSource {
    filepath: PathBuf,
}

impl CsvMarketDataSource {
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
        
        let file = File::open(&self.filepath).map_err(|e| DataError::Transport(e.to_string()))?;
        let mut rdr = csv::Reader::from_reader(file);
        
        // We only mock one pair for this simple CSV backtester
        let pair = pairs[0].clone();
        
        let mut ticks = Vec::new();
        for result in rdr.deserialize() {
            let record: CsvTick = result.map_err(|e| DataError::Transport(e.to_string()))?;
            
            // Convert to DateTime<Utc> using timestamp_opt
            let dt = Utc.timestamp_opt(record.timestamp, 0)
                .single()
                .ok_or_else(|| DataError::Transport("Invalid timestamp".to_string()))?;
            
            ticks.push(Ok(Tick {
                pair: pair.clone(),
                price: record.price,
                ts: Timestamp::from_utc(dt),
            }));
        }
        
        // Return a stream that yields these ticks immediately
        let stream = stream::iter(ticks);
        Ok(Box::pin(stream))
    }
}
