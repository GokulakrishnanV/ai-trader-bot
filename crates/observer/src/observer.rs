use bot_core::clock::Clock;
use bot_core::clock::Timestamp;
use bot_core::market::{MarketWindow, Pair, PricePoint, Tick};
use chrono::{TimeZone, Utc};
use datasource::MarketDataSource;
use executor::paper::{ExecutionError, Executor};
use futures::StreamExt;
use notify::notifier::{Notification, NotificationKind, Severity};
use notify::router::NotificationRouter;
use rust_decimal::Decimal;
use signal::engine::SignalEngine;
use sqlx::{Row, SqlitePool, sqlite::SqlitePoolOptions};
use std::collections::HashMap;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ObserverError {
    #[error("Failed to subscribe: {0}")]
    Subscribe(String),
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Central coordination daemon that ingests ticks, maintains rolling price windows per pair,
/// dispatches window snapshots to the signal engine, and routes notifications and orders.
pub struct Observer<E, C: Clock, X: Executor> {
    engine: E,
    router: NotificationRouter<C>,
    executor: X,
    buffers: HashMap<Pair, Vec<PricePoint>>,
    max_window: chrono::TimeDelta,
    db_tx: Option<tokio::sync::mpsc::Sender<Tick>>,
    worker_handle: Option<tokio::task::JoinHandle<()>>,
}

impl<E, C: Clock, X: Executor> Drop for Observer<E, C, X> {
    fn drop(&mut self) {
        drop(self.db_tx.take());
    }
}

async fn flush_batch(pool: &SqlitePool, batch: &mut Vec<Tick>) {
    if batch.is_empty() {
        return;
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            tracing::error!("Failed to begin SQLite transaction: {}", e);
            return;
        }
    };

    let to_insert: Vec<Tick> = std::mem::take(batch);
    let mut commit_failed = false;

    for tick in &to_insert {
        let pair_str = &tick.pair.0;
        let price_str = tick.price.to_string();
        let ts_secs = tick.ts.timestamp();
        if let Err(e) =
            sqlx::query("INSERT INTO ticks (pair, price, timestamp_secs) VALUES (?, ?, ?)")
                .bind(pair_str)
                .bind(price_str)
                .bind(ts_secs)
                .execute(&mut *tx)
                .await
        {
            tracing::error!("Failed to insert tick in batch: {}", e);
            commit_failed = true;
            break;
        }
    }

    if !commit_failed && let Err(e) = tx.commit().await {
        tracing::error!("Failed to commit SQLite tick batch: {}", e);
        commit_failed = true;
    }

    if commit_failed {
        tracing::warn!("Batch commit failed; retaining uncommitted ticks for retry");
        batch.extend(to_insert);
        if batch.len() > 5000 {
            let overflow = batch.len() - 5000;
            batch.drain(0..overflow);
            tracing::error!(
                "Dropped {} oldest unpersisted ticks to prevent unbounded memory leak",
                overflow
            );
        }
    }
}

impl<E, C, X> Observer<E, C, X>
where
    E: SignalEngine,
    C: Clock,
    X: Executor,
{
    /// Initializes an [`Observer`] backed by an SQLite database for tick persistence and state hydration.
    ///
    /// # Arguments
    /// * `engine` — The signal evaluation engine ([`SignalEngine`]).
    /// * `router` — Notification router configured with destination channels.
    /// * `executor` — Order execution engine (e.g. `PaperTrader`).
    /// * `max_window` — The maximum duration (in seconds/minutes) of historical ticks to keep in the in-memory window.
    /// * `db_url` — SQLite connection string (e.g. `sqlite://bot_trader.db` or `sqlite::memory:`).
    ///
    /// # Returns
    /// An instantiated [`Observer`] ready to process ticks or consume a data stream.
    ///
    /// # Errors
    /// Returns [`ObserverError::Database`] if SQLite table creation or index initialization fails.
    pub async fn new_with_db(
        engine: E,
        router: NotificationRouter<C>,
        executor: X,
        max_window: chrono::TimeDelta,
        db_url: &str,
    ) -> Result<Self, ObserverError> {
        let connect_opts = sqlx::sqlite::SqliteConnectOptions::from_str(db_url)?
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(connect_opts)
            .await?;

        // Initialize table
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS ticks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pair TEXT NOT NULL,
                price TEXT NOT NULL,
                timestamp_secs INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_ticks_pair_ts ON ticks(pair, timestamp_secs);",
        )
        .execute(&pool)
        .await?;

        // Hydrate in-memory state: Load latest window of ticks for each pair using the injected clock
        let cutoff_secs = router.clock().now().timestamp() - max_window.num_seconds();
        let rows = sqlx::query(
            "SELECT pair, price, timestamp_secs FROM ticks 
             WHERE timestamp_secs >= ? 
             ORDER BY timestamp_secs ASC",
        )
        .bind(cutoff_secs)
        .fetch_all(&pool)
        .await?;

        let mut buffers: HashMap<Pair, Vec<PricePoint>> = HashMap::new();
        for row in rows {
            let pair_str: String = row.get("pair");
            let price_str: String = row.get("price");
            let ts_secs: i64 = row.get("timestamp_secs");

            if let Ok(price) = Decimal::from_str(&price_str)
                && let Some(utc_dt) = Utc.timestamp_opt(ts_secs, 0).single()
            {
                let point = PricePoint {
                    price,
                    ts: Timestamp::from_utc(utc_dt),
                };
                buffers.entry(Pair::new(pair_str)).or_default().push(point);
            }
        }

        // Setup background batch write channel with bounded capacity
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Tick>(10_000);
        let pool_clone = pool.clone();

        let worker_handle = tokio::spawn(async move {
            let mut batch = Vec::with_capacity(100);
            let mut interval = tokio::time::interval(tokio::time::Duration::from_millis(50));
            loop {
                tokio::select! {
                    received = rx.recv() => match received {
                        Some(tick) => {
                            batch.push(tick);
                            if batch.len() >= 100 {
                                flush_batch(&pool_clone, &mut batch).await;
                            }
                        }
                        // Channel closed by shutdown: flush the remainder and exit. This
                        // must live here, not in a `select!` `else` arm, which never runs
                        // while the interval branch keeps firing.
                        None => {
                            flush_batch(&pool_clone, &mut batch).await;
                            break;
                        }
                    },
                    _ = interval.tick() => {
                        if !batch.is_empty() {
                            flush_batch(&pool_clone, &mut batch).await;
                        }
                    }
                }
            }
        });

        Ok(Observer {
            engine,
            router,
            executor,
            buffers,
            max_window,
            db_tx: Some(tx),
            worker_handle: Some(worker_handle),
        })
    }

    /// Explicitly shuts down the persistence worker and ensures all buffered ticks are flushed to SQLite.
    pub async fn shutdown(&mut self) {
        if let Some(tx) = self.db_tx.take() {
            drop(tx);
        }
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.await;
        }
    }

    /// Ingests a new market [`Tick`], updates rolling buffers, checks stop-loss / drawdown risk,
    /// evaluates active trading signals, and routes any fired notifications and orders.
    ///
    /// # Arguments
    /// * `tick` — The latest price observation emitted by the market data source.
    pub async fn process_tick(&mut self, tick: Tick) {
        let current = PricePoint {
            price: tick.price,
            ts: tick.ts,
        };

        let pair_buffer = self.buffers.entry(tick.pair.clone()).or_default();

        // Amortize pruning: only drain when dead ticks accumulate, avoiding O(N) shifts on every tick
        let cutoff_idx = pair_buffer.partition_point(|p| current.ts - p.ts > self.max_window);
        if cutoff_idx >= 128 || (cutoff_idx > 0 && cutoff_idx >= pair_buffer.len() / 2) {
            pair_buffer.drain(0..cutoff_idx);
        }
        let history_slice = if cutoff_idx > 0 && cutoff_idx < pair_buffer.len() {
            let active_cutoff =
                pair_buffer.partition_point(|p| current.ts - p.ts > self.max_window);
            &pair_buffer[active_cutoff..]
        } else {
            pair_buffer.as_slice()
        };

        // Persist to SQLite asynchronously via bounded channel (0ms latency to trading execution)
        if let Some(ref tx) = self.db_tx
            && let Err(tokio::sync::mpsc::error::TrySendError::Full(_)) = tx.try_send(tick.clone())
        {
            tracing::warn!(
                "Observer persistence channel full (10,000 capacity); dropping tick from SQLite write queue"
            );
        }

        let window = MarketWindow {
            pair: tick.pair.clone(),
            current,
            history: history_slice,
        };

        if let Err(e) = self.executor.update_tick(&tick).await {
            tracing::error!("Executor update_tick failed: {:?}", e);
        }

        if let Some(signal) = self.engine.evaluate(&window) {
            let notification = Notification {
                severity: Severity::Info,
                kind: NotificationKind::Signal(signal.clone()),
            };
            let _ = self.router.route(&notification).await;

            match self.executor.execute(&signal).await {
                Ok(()) => {}
                // Expected, not failures: a Buy while already fully in the base asset,
                // a Sell with nothing to sell, or any signal after a drawdown freeze.
                Err(
                    e @ (ExecutionError::InsufficientFunds(_) | ExecutionError::TradingFrozen(_)),
                ) => {
                    tracing::info!(pair = %signal.pair.0, recommendation = ?signal.recommendation, "Signal skipped: {e}");
                }
                Err(e) => tracing::error!("Executor failed to execute signal: {:?}", e),
            }
        }

        pair_buffer.push(current);
    }

    pub async fn run_stream<M: MarketDataSource>(
        &mut self,
        datasource: &M,
        pairs: &[Pair],
    ) -> Result<(), ObserverError> {
        let mut stream = datasource
            .subscribe(pairs)
            .await
            .map_err(|e| ObserverError::Subscribe(e.to_string()))?;

        while let Some(result) = stream.next().await {
            match result {
                Ok(tick) => {
                    self.process_tick(tick).await;
                }
                Err(_) => {
                    // An error item must not advance the reference. Skip processing.
                }
            }
        }

        Ok(())
    }
}
