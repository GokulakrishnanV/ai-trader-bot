use alloy::primitives::Address;
use alloy::providers::ProviderBuilder;
use anyhow::{Context, Result};
use clap::Parser;
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashMap;
use std::env;
use std::str::FromStr;
use tracing_subscriber::EnvFilter;

use archiver::archiver::DataArchiver;
use bot_core::clock::{Clock, SystemClock};
use bot_core::market::Pair;
use datasource::evm::{EvmMarketDataSource, PoolMetadata};
use datasource::pool::{AlloyPoolInspector, discover_pool};
use notify::notifier::{Notifier, Severity};
use notify::router::{NotificationRouter, Route};
use notify::telegram::{ReqwestClient, TelegramNotifier};
use observer::observer::Observer;
use secrets::age_store::AgeFileSecretStore;
use secrets::store::{SecretKey, SecretStore};
use signal::engine::{AiSignalEngine, QuantSignalEngine, SignalEngine};

use config::BotConfig as Args;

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

    let secret_store =
        AgeFileSecretStore::load(std::path::Path::new(&args.secrets_file), &passphrase)
            .context("Failed to load secret store")?;

    let telegram_token = secret_store
        .get(SecretKey::TelegramBotToken)
        .context("Missing TelegramBotToken in secrets file")?;

    let reqwest_client = ReqwestClient::new();
    let telegram_notifier = TelegramNotifier::new(reqwest_client, telegram_token, args.chat_id);

    let route = Route {
        notifier: Box::new(telegram_notifier) as Box<dyn Notifier>,
        min_severity: Severity::Info,
    };

    let clock = SystemClock;
    let router = NotificationRouter::new(
        vec![route],
        chrono::TimeDelta::try_minutes(5).unwrap(),
        clock,
    );

    let pair = Pair::new(&args.pair);

    let pool_address =
        Address::from_str(&args.pool_address).context("Invalid pool address format")?;

    // Token order and decimals come from the pool contract, never from config:
    // a wrong guess silently inverts or mis-scales every price the bot sees.
    let pool_metadata = discover_pool_metadata(args.rpc_url.expose_secret(), pool_address, &pair)
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                e.to_string()
                    .replace(args.rpc_url.expose_secret(), "[REDACTED]")
            )
        })
        .context("Pool discovery failed; check BOT_PAIR matches the pool's token symbols")?;
    tracing::info!(
        pair = %pair.0,
        pool = %pool_address,
        base_decimals = pool_metadata.base_decimals,
        quote_decimals = pool_metadata.quote_decimals,
        is_token0_base = pool_metadata.is_token0_base,
        "Pool discovered on chain"
    );

    // The observer's window is sized by the engine, so it always holds enough
    // closed bars for the engine to fire.
    let (engine, max_window): (Box<dyn SignalEngine>, chrono::TimeDelta) = if args.use_ai {
        tracing::info!(
            "Initializing AiSignalEngine with model at {}...",
            args.model_path
        );
        let engine = AiSignalEngine::new(std::path::Path::new(&args.model_path))
            .context("Failed to initialize AiSignalEngine")?;
        let window = engine.required_history();
        (Box::new(engine), window)
    } else {
        tracing::info!("Initializing QuantSignalEngine...");
        let engine = QuantSignalEngine::new(
            args.rsi_period,
            args.macd_fast,
            args.macd_slow,
            args.macd_signal,
        )
        .with_bar(chrono::TimeDelta::minutes(args.bar_minutes))?
        .with_rsi_bands(args.rsi_oversold, args.rsi_overbought)?;
        let window = engine.required_history();
        (Box::new(engine), window)
    };

    let connect_opts = args
        .db_url
        .parse::<sqlx::sqlite::SqliteConnectOptions>()
        .context("Failed to parse db_url")?
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(5));

    let executor_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(connect_opts.clone())
        .await
        .context("Failed to connect to executor DB")?;

    let stop_loss_pct = args.stop_loss_pct;
    let max_drawdown_pct = args.max_drawdown_pct;

    let paper_trader =
        executor::paper::PaperTrader::new(executor_pool, stop_loss_pct, max_drawdown_pct)
            .await
            .and_then(|trader| trader.with_fee_pct(args.paper_fee))
            .context("Failed to initialize PaperTrader")?;

    let mut observer =
        Observer::new_with_db(engine, router, paper_trader, max_window, &args.db_url)
            .await
            .context("Failed to initialize Observer DB")?;

    tracing::info!("Initialization complete. Starting observer loop...");
    let pairs = vec![pair.clone()];

    // Spawn archiver task with injected clock and cancellation channel
    let archiver_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(connect_opts)
        .await
        .context("Failed to connect to archiver DB")?;
    let archiver = DataArchiver::new(archiver_pool, &args.archive_dir);
    let interval = args.archive_interval_secs;
    let cutoff = args.archive_cutoff_days;
    let retention = args.archive_retention_days;

    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let archiver_clock = clock;

    let archiver_handle = tokio::spawn(async move {
        tracing::info!(
            "Archiver task started. Interval: {}s, Cutoff: {} days, Retention: {} days",
            interval,
            cutoff,
            retention
        );
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    tracing::info!("Archiver task shutting down gracefully.");
                    break;
                }
                _ = tokio::time::sleep(tokio::time::Duration::from_secs(interval)) => {
                    let cutoff_ts = archiver_clock.now().timestamp() - (cutoff * 86400);

                    if let Err(e) = archiver.archive_historical_data(cutoff_ts).await {
                        tracing::error!("Archiver failed to archive historical data: {}", e);
                    }

                    if let Err(e) = archiver.prune_old_archives(retention) {
                        tracing::error!("Archiver failed to prune old archives: {}", e);
                    }
                }
            }
        }
    });

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("Shutdown signal received (SIGINT). Shutting down botd gracefully...");
        }
        _ = async {
            loop {
                tracing::info!("Connecting to WSS RPC...");
                let ws = alloy::transports::ws::WsConnect::new(args.rpc_url.expose_secret());
                match ProviderBuilder::new().connect_ws(ws).await {
                    Ok(provider) => {
                        let pool_map = HashMap::from([(pair.clone(), pool_metadata)]);
                        let data_source = EvmMarketDataSource::new_with_metadata(provider, pool_map, clock);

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
        } => {}
    }

    let _ = shutdown_tx.send(true);
    let _ = archiver_handle.await;
    observer.shutdown().await;
    tracing::info!("botd shutdown complete.");
    Ok(())
}

/// Opens a short-lived RPC connection and reads the pool's token metadata.
async fn discover_pool_metadata(rpc_url: &str, pool: Address, pair: &Pair) -> Result<PoolMetadata> {
    let ws = alloy::transports::ws::WsConnect::new(rpc_url);
    let provider = ProviderBuilder::new().connect_ws(ws).await?;
    Ok(discover_pool(&AlloyPoolInspector::new(provider), pool, pair).await?)
}
