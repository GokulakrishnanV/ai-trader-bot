use bot_core::clock::Clock;
use bot_core::market::{MarketWindow, Pair, PricePoint, Tick};
use bot_core::clock::Timestamp;
use chrono::{DateTime, TimeZone, Utc};
use datasource::MarketDataSource;
use futures::StreamExt;
use notify::notifier::{Notification, NotificationKind, Severity};
use notify::router::NotificationRouter;
use signal::engine::SignalEngine;
use thiserror::Error;
use std::collections::VecDeque;
use rust_decimal::Decimal;
use std::fs;

#[derive(Debug, Error)]
pub enum ObserverError {
    #[error("Failed to subscribe: {0}")]
    Subscribe(String),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedTick {
    price: Decimal,
    ts_secs: i64,
}

pub struct Observer<E, C: Clock> {
    engine: E,
    router: NotificationRouter<C>,
    buffer: VecDeque<PricePoint>,
    max_window: chrono::TimeDelta,
}

impl<E, C> Observer<E, C>
where
    E: SignalEngine,
    C: Clock,
{
    pub fn new(engine: E, router: NotificationRouter<C>, max_window: chrono::TimeDelta) -> Self {
        let mut buffer = VecDeque::new();
        if let Ok(data) = fs::read_to_string("buffer.json") {
            if let Ok(persisted) = serde_json::from_str::<Vec<PersistedTick>>(&data) {
                for pt in persisted {
                    if let Some(dt) = Utc.timestamp_opt(pt.ts_secs, 0).single() {
                        buffer.push_back(PricePoint {
                            price: pt.price,
                            ts: Timestamp::from_utc(dt),
                        });
                    }
                }
            }
        }
        Self {
            engine,
            router,
            buffer,
            max_window,
        }
    }

    pub async fn process_tick(&mut self, tick: Tick) {
        tracing::info!("Received tick for pair: price = {}", tick.price);
        let current = PricePoint {
            price: tick.price,
            ts: tick.ts,
        };

        self.buffer.push_back(current);

        // Prune old ticks
        while let Some(front) = self.buffer.front() {
            if current.ts - front.ts > self.max_window {
                self.buffer.pop_front();
            } else {
                break;
            }
        }

        // Persist to disk occasionally (for simplicity, we do it every tick in Phase 2)
        let persisted: Vec<PersistedTick> = self.buffer.iter().map(|p| PersistedTick {
            price: p.price,
            ts_secs: p.ts.timestamp(),
        }).collect();
        let _ = fs::write("buffer.json", serde_json::to_string(&persisted).unwrap_or_default());

        let window = MarketWindow {
            current,
            history: self.buffer.iter().copied().collect(),
        };

        if let Some(signal) = self.engine.evaluate(&window) {
            let notification = Notification {
                severity: Severity::Info,
                kind: NotificationKind::Signal(signal),
            };
            let _ = self.router.route(&notification).await;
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
