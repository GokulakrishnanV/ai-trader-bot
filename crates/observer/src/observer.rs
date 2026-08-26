use bot_core::clock::Clock;
use bot_core::market::{MarketWindow, Pair, PricePoint, Tick};
use bot_core::clock::Timestamp;
use chrono::{DateTime, TimeZone, Utc};
use datasource::MarketDataSource;
use futures::StreamExt;
use notify::notifier::{Notification, NotificationKind, Severity};
use notify::router::NotificationRouter;
use signal::engine::SignalEngine;
use executor::paper::Executor;
use thiserror::Error;
use std::collections::VecDeque;
use rust_decimal::Decimal;
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool, Row};
use std::str::FromStr;

#[derive(Debug, Error)]
pub enum ObserverError {
    #[error("Failed to subscribe: {0}")]
    Subscribe(String),
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),
}

pub struct Observer<E, C: Clock, X: Executor> {
    engine: E,
    router: NotificationRouter<C>,
    executor: X,
    buffer: VecDeque<PricePoint>,
    max_window: chrono::TimeDelta,
    pool: SqlitePool,
}

impl<E, C, X> Observer<E, C, X>
where
    E: SignalEngine,
    C: Clock,
    X: Executor,
{
    pub async fn new_with_db(
        engine: E,
        router: NotificationRouter<C>,
        executor: X,
        max_window: chrono::TimeDelta,
        db_url: &str,
    ) -> Result<Self, ObserverError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect(db_url)
            .await?;

        // Initialize table
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS ticks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pair TEXT NOT NULL,
                price TEXT NOT NULL,
                timestamp_secs INTEGER NOT NULL
            )"
        )
        .execute(&pool)
        .await?;
        
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_ticks_timestamp ON ticks (timestamp_secs)"
        )
        .execute(&pool)
        .await?;

        // Load recent ticks into memory buffer
        let now_secs = Utc::now().timestamp();
        let cutoff_secs = now_secs - max_window.num_seconds();

        let rows = sqlx::query(
            "SELECT price, timestamp_secs FROM ticks WHERE timestamp_secs >= ? ORDER BY timestamp_secs ASC"
        )
        .bind(cutoff_secs)
        .fetch_all(&pool)
        .await?;

        let mut buffer = VecDeque::new();
        for row in rows {
            let price_str: String = row.get("price");
            let ts_secs: i64 = row.get("timestamp_secs");

            if let (Ok(price), Some(dt)) = (Decimal::from_str(&price_str), Utc.timestamp_opt(ts_secs, 0).single()) {
                buffer.push_back(PricePoint {
                    price,
                    ts: Timestamp::from_utc(dt),
                });
            }
        }

        tracing::info!("Loaded {} recent ticks from database", buffer.len());

        Ok(Self {
            engine,
            router,
            executor,
            buffer,
            max_window,
            pool,
        })
    }

    pub async fn process_tick(&mut self, tick: Tick) {
        tracing::info!("Received tick for pair: price = {}", tick.price);
        let current = PricePoint {
            price: tick.price,
            ts: tick.ts,
        };

        self.buffer.push_back(current);

        // Prune old ticks from memory
        while let Some(front) = self.buffer.front() {
            if current.ts - front.ts > self.max_window {
                self.buffer.pop_front();
            } else {
                break;
            }
        }

        // Persist to SQLite asynchronously (doesn't block the memory buffer)
        let pair_str = tick.pair.0.clone();
        let price_str = tick.price.to_string();
        let ts_secs = tick.ts.timestamp();
        
        let pool = self.pool.clone();
        tokio::spawn(async move {
            if let Err(e) = sqlx::query("INSERT INTO ticks (pair, price, timestamp_secs) VALUES (?, ?, ?)")
                .bind(pair_str)
                .bind(price_str)
                .bind(ts_secs)
                .execute(&pool)
                .await 
            {
                tracing::error!("Failed to insert tick into DB: {}", e);
            }
        });

        let window = MarketWindow {
            pair: tick.pair.clone(),
            current,
            history: self.buffer.iter().copied().collect(),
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
            
            if let Err(e) = self.executor.execute(&signal).await {
                tracing::error!("Executor failed to execute signal: {:?}", e);
            }
        }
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
