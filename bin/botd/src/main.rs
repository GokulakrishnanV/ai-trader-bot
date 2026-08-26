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
use signal::engine::TwapSignalEngine;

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

    /// The signal threshold percentage (e.g., 5.0)
    #[arg(long, env = "BOT_THRESHOLD_PCT", default_value = "5.0")]
    threshold_pct: String,

    /// The EVM pool contract address to watch
    #[arg(long, env = "BOT_POOL_ADDRESS")]
    pool_address: String,
    /// The SQLite database URL
    #[arg(long, env = "BOT_DB_URL", default_value = "sqlite://bot_trader.db")]
    db_url: String,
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
    
    let threshold = Decimal::from_str(&args.threshold_pct)
        .context("Invalid threshold percentage")?;
    let max_window = chrono::TimeDelta::try_minutes(5).unwrap();
    let engine = TwapSignalEngine::new(
        threshold, 
        max_window
    );

    let mut observer = Observer::new_with_db(
        engine,
        router,
        max_window,
        &args.db_url,
    ).await.context("Failed to initialize Observer DB")?;

    tracing::info!("Initialization complete. Starting observer loop...");
    let pairs = vec![pair.clone()];
    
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
