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
use signal::engine::{AiSignalEngine, QuantSignalEngine, SignalEngine};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone)]
struct HistoricalClock {
    current: Arc<std::sync::Mutex<Timestamp>>,
}

impl HistoricalClock {
    fn new(initial: Timestamp) -> Self {
        Self {
            current: Arc::new(std::sync::Mutex::new(initial)),
        }
    }

    fn set(&self, ts: Timestamp) {
        *self.current.lock().unwrap() = ts;
    }
}

impl Clock for HistoricalClock {
    fn now(&self) -> Timestamp {
        *self.current.lock().unwrap()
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
    
    // Setup Clock and Notifier
    let clock = HistoricalClock::new(Timestamp::from_utc(Utc::now()));
    let file_notifier_inst = FileLoggerNotifier::new_with_clock(log_path.clone(), clock.clone());
    let file_notifier = Box::new(file_notifier_inst);
    
    // Setup Router with HistoricalClock
    let dedup_window = chrono::TimeDelta::try_minutes(5).unwrap();
    let route = Route {
        notifier: file_notifier as Box<dyn Notifier>,
        min_severity: Severity::Info,
    };
    let router = NotificationRouter::new(vec![route], dedup_window, clock.clone());

    // AI or Quant config
    let use_ai = std::env::args().any(|arg| arg == "--use-ai");
    let max_window = chrono::TimeDelta::try_minutes(60).unwrap();
    
    let engine: Box<dyn SignalEngine> = if use_ai {
        tracing::info!("Initializing AiSignalEngine...");
        Box::new(AiSignalEngine::new(
            std::path::Path::new("model.onnx"),
            14, 12, 26, 9
        )?)
    } else {
        tracing::info!("Initializing QuantSignalEngine...");
        Box::new(QuantSignalEngine::new(14, 12, 26, 9))
    };

    // Setup Executor (PaperTrader) using an in-memory DB
    let executor_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
        
    let stop_loss_pct = Decimal::from_str("2.0").unwrap();
    let max_drawdown_pct = Decimal::from_str("10.0").unwrap();
    let paper_trader = executor::paper::PaperTrader::new_with_clock(
        executor_pool,
        stop_loss_pct,
        max_drawdown_pct,
        clock.clone(),
    )
    .await?;

    // Setup Observer
    let mut observer = Observer::new_with_db(engine, router, paper_trader, max_window, "sqlite::memory:").await?;

    // Setup CSV Data Source
    let pair = Pair::new("WETH/USDC");
    let csv_source = CsvMarketDataSource::new(PathBuf::from("test_data.csv"));
    let mut stream = csv_source.subscribe(std::slice::from_ref(&pair)).await?;

    let mut tick_count = 0;
    while let Some(result) = stream.next().await {
        match result {
            Ok(tick) => {
                clock.set(tick.ts);
                observer.process_tick(tick).await;
                tick_count += 1;
            }
            Err(e) => {
                tracing::error!("CSV stream error: {}", e);
                break;
            }
        }
    }

    // Flush and drain all remaining ticks before completing backtest
    observer.shutdown().await;

    let elapsed = start_time.elapsed();
    
    let log_data = std::fs::read_to_string(&log_path).unwrap_or_default();
    let signals_fired = log_data.lines().filter(|l| l.contains("SIGNAL:")).count();

    tracing::info!(
        "Backtest complete! Processed {} ticks in {:?}. Signals fired: {}",
        tick_count, elapsed, signals_fired
    );

    Ok(())
}
