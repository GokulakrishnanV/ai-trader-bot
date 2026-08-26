use anyhow::Result;
use bot_core::clock::{Clock, Timestamp};
use bot_core::market::Pair;
use chrono::Utc;
use datasource::csv::CsvMarketDataSource;
use datasource::MarketDataSource;
use futures::StreamExt;
use notify::file_logger::FileLoggerNotifier;
use notify::notifier::{Notifier, Severity};
use notify::router::{NotificationRouter, Route};
use observer::observer::Observer;
use rust_decimal::Decimal;
use signal::engine::QuantSignalEngine;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone)]
struct UtcClock;

impl Clock for UtcClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_utc(Utc::now())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    tracing::info!("Starting backtester...");

    let start_time = Instant::now();

    // Setup Notifier
    let log_path = PathBuf::from("backtest.log");
    let _ = std::fs::remove_file(&log_path); // clear old log
    
    let file_notifier_inst = FileLoggerNotifier::new(log_path.clone());
    // We can't easily extract the counter from FileLoggerNotifier without changing its API.
    // Let's just read the log file at the end to count signals.
    let file_notifier = Box::new(file_notifier_inst);
    
    // Setup Router with SystemClock
    let clock = UtcClock;
    let max_window = chrono::TimeDelta::try_minutes(5).unwrap();
    let route = Route {
        notifier: file_notifier as Box<dyn Notifier>,
        min_severity: Severity::Info,
    };
    let router = NotificationRouter::new(vec![route], max_window, clock);

    // Setup Engine (RSI(14), MACD(12, 26, 9))
    let max_window = chrono::TimeDelta::try_minutes(60).unwrap();
    let engine = QuantSignalEngine::new(14, 12, 26, 9);

    // Setup Executor (PaperTrader) using an in-memory DB
    let executor_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
        
    let stop_loss_pct = Decimal::from_str("2.0").unwrap();
    let max_drawdown_pct = Decimal::from_str("10.0").unwrap();
    let paper_trader = executor::paper::PaperTrader::new(executor_pool, stop_loss_pct, max_drawdown_pct).await?;

    // Setup Observer
    let mut observer = Observer::new_with_db(engine, router, paper_trader, max_window, "sqlite::memory:").await?;

    // Setup CSV Data Source
    let pair = Pair::new("WETH/USDC");
    let csv_source = CsvMarketDataSource::new(PathBuf::from("test_data.csv"));
    let mut stream = csv_source.subscribe(&[pair.clone()]).await?;

    let mut tick_count = 0;
    while let Some(result) = stream.next().await {
        match result {
            Ok(tick) => {
                observer.process_tick(tick).await;
                tick_count += 1;
            }
            Err(e) => {
                tracing::error!("CSV stream error: {}", e);
                break;
            }
        }
    }

    let elapsed = start_time.elapsed();
    
    let log_data = std::fs::read_to_string(&log_path).unwrap_or_default();
    let signals_fired = log_data.lines().filter(|l| l.contains("SIGNAL:")).count();

    tracing::info!(
        "Backtest complete! Processed {} ticks in {:?}. Signals fired: {}",
        tick_count, elapsed, signals_fired
    );

    Ok(())
}
