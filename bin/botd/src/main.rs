use alloy::providers::ProviderBuilder;
use alloy::primitives::Address;
use anyhow::{Context, Result};
use clap::Parser;
use secrecy::SecretString;
use std::collections::HashMap;
use std::env;
use std::str::FromStr;
use tracing_subscriber::EnvFilter;
use chrono::Utc;

use bot_core::clock::{Clock, Timestamp};
use bot_core::market::Pair;
use datasource::evm::EvmMarketDataSource;
use notify::notifier::{Severity, Notifier};
use notify::router::{NotificationRouter, Route};
use notify::telegram::{ReqwestClient, TelegramNotifier};
use observer::observer::Observer;
use rust_decimal::Decimal;
use secrets::age_store::AgeFileSecretStore;
use secrets::store::{SecretKey, SecretStore};
use signal::engine::{AiSignalEngine, QuantSignalEngine, SignalEngine};
use archiver::archiver::DataArchiver;

#[derive(Parser, Debug)]
#[command(author, version, about = "The main daemon for the trading bot")]
struct Args {
    /// WebSocket URL for the EVM node
    #[arg(long, env = "BOT_RPC_URL")]
    rpc_url: String,

    /// Path to the age-encrypted secrets file
    #[arg(long, env = "BOT_SECRETS_FILE")]
    secrets_file: String,

    /// Telegram Chat ID to send alerts to
    #[arg(long, env = "BOT_CHAT_ID")]
    chat_id: String,

    /// RSI Period
    #[arg(long, env = "BOT_RSI_PERIOD", default_value = "14")]
    rsi_period: usize,

    /// MACD Fast Period
    #[arg(long, env = "BOT_MACD_FAST", default_value = "12")]
    macd_fast: usize,

    /// MACD Slow Period
    #[arg(long, env = "BOT_MACD_SLOW", default_value = "26")]
    macd_slow: usize,

    /// MACD Signal Period
    #[arg(long, env = "BOT_MACD_SIGNAL", default_value = "9")]
    macd_signal: usize,

    /// The EVM pool contract address to watch
    #[arg(long, env = "BOT_POOL_ADDRESS")]
    pool_address: String,
    /// The SQLite database URL
    #[arg(long, env = "BOT_DB_URL", default_value = "sqlite://bot_trader.db")]
    db_url: String,

    /// Archiver check interval in seconds (default 24h = 86400)
    #[arg(long, env = "BOT_ARCHIVE_INTERVAL_SECS", default_value = "86400")]
    archive_interval_secs: u64,

    /// Archiver cutoff in days (default 5 days)
    #[arg(long, env = "BOT_ARCHIVE_CUTOFF_DAYS", default_value = "5")]
    archive_cutoff_days: i64,

    /// Archiver retention in days (default 30 days)
    #[arg(long, env = "BOT_ARCHIVE_RETENTION_DAYS", default_value = "30")]
    archive_retention_days: i64,

    /// Archive directory path
    #[arg(long, env = "BOT_ARCHIVE_DIR", default_value = "archives")]
    archive_dir: String,

    /// Stop loss percentage
    #[arg(long, env = "BOT_STOP_LOSS_PCT", default_value = "2.0")]
    stop_loss_pct: String,

    /// Max drawdown percentage
    #[arg(long, env = "BOT_MAX_DRAWDOWN_PCT", default_value = "10.0")]
    max_drawdown_pct: String,

    /// Whether to use the AI model for trading
    #[arg(long, env = "BOT_USE_AI")]
    use_ai: bool,

    /// Path to the ONNX model file
    #[arg(long, env = "BOT_MODEL_PATH", default_value = "model.onnx")]
    model_path: String,
}

#[derive(Clone)]
struct UtcClock;

impl Clock for UtcClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_utc(Utc::now())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Attempt to load environment variables from a .env file, ignore if not found
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    tracing::info!("Starting botd daemon...");

    let args = Args::parse();

    let passphrase_str = env::var("BOT_AGE_PASSPHRASE")
        .context("Missing BOT_AGE_PASSPHRASE environment variable")?;
    let passphrase = SecretString::new(passphrase_str);
    
    let secret_store = AgeFileSecretStore::load(std::path::Path::new(&args.secrets_file), &passphrase)
        .context("Failed to load secret store")?;

    let telegram_token = secret_store
        .get(SecretKey::TelegramBotToken)
        .context("Missing TelegramBotToken in secrets file")?;

    let reqwest_client = ReqwestClient::new();
    let telegram_notifier = TelegramNotifier::new(
        reqwest_client,
        telegram_token,
        args.chat_id,
    );

    let route = Route {
        notifier: Box::new(telegram_notifier) as Box<dyn Notifier>,
        min_severity: Severity::Info,
    };
    
    let clock = UtcClock;
    let router = NotificationRouter::new(
        vec![route], 
        chrono::TimeDelta::try_minutes(5).unwrap(),
        clock.clone()
    );

    let pair = Pair("TOKEN0/TOKEN1".to_string());
    
    let pool_address = Address::from_str(&args.pool_address)
        .context("Invalid pool address format")?;
    
    let max_window = chrono::TimeDelta::try_minutes(60).unwrap();
    let engine: Box<dyn SignalEngine> = if args.use_ai {
        tracing::info!("Initializing AiSignalEngine with model at {}...", args.model_path);
        Box::new(AiSignalEngine::new(
            std::path::Path::new(&args.model_path),
            args.rsi_period, 
            args.macd_fast,
            args.macd_slow,
            args.macd_signal,
        ).context("Failed to initialize AiSignalEngine")?)
    } else {
        tracing::info!("Initializing QuantSignalEngine...");
        Box::new(QuantSignalEngine::new(
            args.rsi_period, 
            args.macd_fast,
            args.macd_slow,
            args.macd_signal,
        ))
    };

    let executor_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect(&args.db_url)
        .await
        .context("Failed to connect to executor DB")?;
    
    let stop_loss_pct = Decimal::from_str(&args.stop_loss_pct)
        .context("Invalid stop_loss_pct")?;
    let max_drawdown_pct = Decimal::from_str(&args.max_drawdown_pct)
        .context("Invalid max_drawdown_pct")?;
        
    let paper_trader = executor::paper::PaperTrader::new(executor_pool, stop_loss_pct, max_drawdown_pct)
        .await
        .context("Failed to initialize PaperTrader")?;

    let mut observer = Observer::new_with_db(
        engine,
        router,
        paper_trader,
        max_window,
        &args.db_url,
    ).await.context("Failed to initialize Observer DB")?;

    tracing::info!("Initialization complete. Starting observer loop...");
    let pairs = vec![pair.clone()];
    
    // Spawn archiver task
    let archiver_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&args.db_url)
        .await
        .context("Failed to connect to archiver DB")?;
    let archiver = DataArchiver::new(archiver_pool, &args.archive_dir);
    let interval = args.archive_interval_secs;
    let cutoff = args.archive_cutoff_days;
    let retention = args.archive_retention_days;
    
    tokio::spawn(async move {
        tracing::info!("Archiver task started. Interval: {}s, Cutoff: {} days, Retention: {} days", interval, cutoff, retention);
        loop {
            // Calculate cutoff timestamp (current time - cutoff days)
            let cutoff_ts = chrono::Utc::now().timestamp() - (cutoff * 86400);
            
            if let Err(e) = archiver.archive_historical_data(cutoff_ts).await {
                tracing::error!("Archiver failed to archive historical data: {}", e);
            }
            
            if let Err(e) = archiver.prune_old_archives(retention) {
                tracing::error!("Archiver failed to prune old archives: {}", e);
            }
            
            tokio::time::sleep(tokio::time::Duration::from_secs(interval)).await;
        }
    });

    loop {
        tracing::info!("Connecting to WSS RPC...");
        let ws = alloy::transports::ws::WsConnect::new(&args.rpc_url);
        match ProviderBuilder::new().connect_ws(ws).await {
            Ok(provider) => {
                let mut pool_map = HashMap::new();
                pool_map.insert(pair.clone(), pool_address);
                let data_source = EvmMarketDataSource::new(provider, pool_map);
                
                tracing::info!("Starting observer stream...");
                if let Err(e) = observer.run_stream(&data_source, &pairs).await {
                    tracing::error!("Observer stream error: {:?}", e);
                }
                tracing::warn!("Observer stream ended. Reconnecting in 5 seconds...");
            },
            Err(e) => {
                tracing::error!("Failed to connect to WSS RPC: {:?}", e);
            }
        }
        tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
    }

    Ok(())
}
