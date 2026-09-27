//! `MarketDataSource` trait and `MockMarketDataSource` test double.
//! Shared domain types (`Pair`, `PoolId`, `Tick`) live in `bot_core::market`.

pub mod csv;
pub mod evm;
pub mod mock;
pub mod pool;
pub mod source;

pub use csv::CsvMarketDataSource;
pub use mock::MockMarketDataSource;
pub use source::{DataError, MarketDataSource, TickStream};
