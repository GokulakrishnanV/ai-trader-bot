//! `MarketDataSource` trait and `MockMarketDataSource` test double.
//! Shared domain types (`Pair`, `PoolId`, `Tick`) live in `bot_core::market`.

pub mod mock;
pub mod source;
pub mod evm;
pub mod pool;
pub mod csv;

pub use mock::MockMarketDataSource;
pub use source::{DataError, MarketDataSource, TickStream};
pub use csv::CsvMarketDataSource;
