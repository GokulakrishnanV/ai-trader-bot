use bot_core::clock::{Clock, SystemClock, Timestamp};
use bot_core::market::TradeRecommendation;
use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use signal::engine::Signal;
use sqlx::{Row, SqlitePool};
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ExecutionError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("Insufficient funds for pair {0}")]
    InsufficientFunds(String),
    #[error("Decimal math overflow")]
    MathOverflow,
    #[error("Invalid risk parameter: {0}")]
    InvalidRiskParameter(String),
    #[error("Invalid non-positive signal price: {0}")]
    InvalidPrice(Decimal),
    #[error("Trading is frozen for pair {0}")]
    TradingFrozen(String),
    #[error("Corrupt paper record: {0}")]
    CorruptRecord(String),
}

/// A pair's paper holdings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Balances {
    /// Base-asset holding, in base token units (e.g. WETH).
    pub base: Decimal,
    /// Quote-asset holding, in quote token units (e.g. USDC).
    pub quote: Decimal,
}

/// Why a simulated fill happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradeAction {
    /// Signal-driven purchase of base with all quote.
    Buy,
    /// Signal-driven sale of all base.
    Sell,
    /// Forced sale: price fell below the stop-loss threshold.
    StopLossSell,
    /// Forced sale: equity fell below the drawdown limit; trading then freezes.
    DrawdownSell,
}

/// One simulated fill from `paper_trades`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaperTrade {
    /// Why the fill happened.
    pub action: TradeAction,
    /// Fill price, quote-per-base.
    pub price: Decimal,
    /// Base units received (buys, after fee) or sold (sells, before fee).
    pub amount: Decimal,
    /// UTC instant of the fill.
    pub ts: Timestamp,
}

/// The order execution trait seam. Receives evaluated trading signals and manages risk on tick updates.
pub trait Executor: Send + Sync {
    /// Executes an order based on the provided trading [`Signal`].
    ///
    /// # Arguments
    /// * `signal` — The evaluated trading signal containing recommended action, target price, and pair.
    ///
    /// # Errors
    /// * Returns [`ExecutionError::InsufficientFunds`] if the simulated balance is zero or inadequate to execute the order.
    /// * Returns [`ExecutionError::MathOverflow`] if price or balance arithmetic overflows fixed-point representation.
    /// * Returns [`ExecutionError::Database`] if SQLite balance or trade queries fail.
    fn execute(&self, signal: &Signal) -> impl Future<Output = Result<(), ExecutionError>> + Send;

    /// Called on every new tick so the executor can manage real-time risk controls (Stop-Loss and Drawdown).
    ///
    /// # Arguments
    /// * `tick` — The latest market tick with price in quote units (e.g. USDC per token).
    ///
    /// # Errors
    /// Implementation-defined; the default does nothing and always returns `Ok(())`.
    fn update_tick(
        &self,
        _tick: &bot_core::market::Tick,
    ) -> impl Future<Output = Result<(), ExecutionError>> + Send {
        async { Ok(()) }
    }
}

/// Simulated order execution engine operating on SQLite paper balances with automated risk management.
#[derive(Clone)]
pub struct PaperTrader<C: Clock = SystemClock> {
    pool: SqlitePool,
    fee_pct: Decimal,
    stop_loss_pct: Decimal,
    max_drawdown_pct: Decimal,
    clock: C,
}

/// Current `portfolio_balances` layout: `base_balance` holds the base asset (e.g. WETH),
/// `quote_balance` holds the quote asset (e.g. USDC).
const BALANCE_LAYOUT_VERSION: i64 = 1;

/// Brings an existing paper database to [`BALANCE_LAYOUT_VERSION`] exactly once.
///
/// Every release before versioning stored USDC in `base_balance` and WETH in `quote_balance`.
/// The first release to use the base/quote layout never compiled, so no unversioned database
/// was ever written in the current layout: an unversioned `portfolio_balances` table is always
/// legacy and has its two columns swapped. A fresh database is simply stamped current.
///
/// # Errors
/// Returns [`ExecutionError::Database`] if inspecting, swapping, or stamping the schema fails;
/// the transaction is rolled back so balances are never left half-migrated.
async fn migrate_balance_layout(pool: &SqlitePool) -> Result<(), ExecutionError> {
    let mut tx = pool.begin().await?;
    sqlx::query("CREATE TABLE IF NOT EXISTS executor_schema (version INTEGER NOT NULL)")
        .execute(&mut *tx)
        .await?;
    let version: Option<i64> = sqlx::query_scalar("SELECT version FROM executor_schema")
        .fetch_optional(&mut *tx)
        .await?;
    if version.is_none() {
        let legacy_table: Option<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'portfolio_balances'",
        )
        .fetch_optional(&mut *tx)
        .await?;
        if legacy_table.is_some() {
            // SQLite evaluates every SET expression against the pre-update row, so this is a true swap.
            let swapped = sqlx::query(
                "UPDATE portfolio_balances SET base_balance = quote_balance, quote_balance = base_balance",
            )
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tracing::warn!(
                rows = swapped,
                "Migrated legacy paper balances to base/quote layout"
            );
        }
        sqlx::query("INSERT INTO executor_schema (version) VALUES (?)")
            .bind(BALANCE_LAYOUT_VERSION)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

impl PaperTrader<SystemClock> {
    /// Creates a new [`PaperTrader`] with the default production [`SystemClock`].
    ///
    /// # Arguments
    /// * `pool` — Connected SQLite pool.
    /// * `stop_loss_pct` — Stop-loss threshold percentage (must be between 0.0 and 100.0, e.g. `2.0`).
    /// * `max_drawdown_pct` — Maximum drawdown percentage from High Water Mark (must be between 0.0 and 100.0, e.g. `10.0`).
    ///
    /// # Returns
    /// An initialized [`PaperTrader`] instance with [`SystemClock`].
    ///
    /// # Errors
    /// * Returns [`ExecutionError::InvalidRiskParameter`] if `stop_loss_pct` or `max_drawdown_pct` is outside `(0.0, 100.0)`.
    /// * Returns [`ExecutionError::Database`] if SQLite schema creation fails.
    pub async fn new(
        pool: SqlitePool,
        stop_loss_pct: Decimal,
        max_drawdown_pct: Decimal,
    ) -> Result<Self, ExecutionError> {
        Self::new_with_clock(pool, stop_loss_pct, max_drawdown_pct, SystemClock).await
    }
}

impl<C: Clock> PaperTrader<C> {
    /// Creates a new [`PaperTrader`] with an injected [`Clock`] implementation and initializes the database tables.
    /// Uses an initial seed balance of 0 WETH (`base_balance`) and 10,000 USDC (`quote_balance`) for simulated trading.
    ///
    /// # Arguments
    /// * `pool` — Connected SQLite pool.
    /// * `stop_loss_pct` — Stop-loss threshold percentage (must be between 0.0 and 100.0, e.g. `2.0`).
    /// * `max_drawdown_pct` — Maximum drawdown percentage from High Water Mark (must be between 0.0 and 100.0, e.g. `10.0`).
    /// * `clock` — The clock implementation used for deterministic event timestamping.
    ///
    /// # Returns
    /// An initialized [`PaperTrader`] instance.
    ///
    /// # Errors
    /// * Returns [`ExecutionError::InvalidRiskParameter`] if `stop_loss_pct` or `max_drawdown_pct` is outside `(0.0, 100.0)`.
    /// * Returns [`ExecutionError::Database`] if SQLite schema creation fails.
    pub async fn new_with_clock(
        pool: SqlitePool,
        stop_loss_pct: Decimal,
        max_drawdown_pct: Decimal,
        clock: C,
    ) -> Result<Self, ExecutionError> {
        let zero = Decimal::ZERO;
        let hundred = rust_decimal_macros::dec!(100.0);
        if stop_loss_pct <= zero || stop_loss_pct >= hundred {
            return Err(ExecutionError::InvalidRiskParameter(format!(
                "stop_loss_pct must be between 0.0 and 100.0, got {}",
                stop_loss_pct
            )));
        }
        if max_drawdown_pct <= zero || max_drawdown_pct >= hundred {
            return Err(ExecutionError::InvalidRiskParameter(format!(
                "max_drawdown_pct must be between 0.0 and 100.0, got {}",
                max_drawdown_pct
            )));
        }
        migrate_balance_layout(&pool).await?;

        // Create tables
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS portfolio_balances (
                pair TEXT PRIMARY KEY,
                base_balance TEXT NOT NULL,
                quote_balance TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS paper_trades (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                pair TEXT NOT NULL,
                action TEXT NOT NULL,
                price TEXT NOT NULL,
                amount TEXT NOT NULL,
                timestamp_secs INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await?;

        // Seed initial balance if not exists for WETH/USDC
        // Standard financial semantics: base = WETH (commodity), quote = USDC (cash settlement currency)
        sqlx::query(
            "INSERT OR IGNORE INTO portfolio_balances (pair, base_balance, quote_balance)
             VALUES (?, ?, ?)",
        )
        .bind("WETH/USDC")
        .bind("0.0") // 0.0 WETH (base asset)
        .bind("10000.0") // 10,000.0 USDC (quote asset)
        .execute(&pool)
        .await?;

        // State table to track HWM, entry price, and freeze status
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS portfolio_state (
                pair TEXT PRIMARY KEY,
                hwm TEXT NOT NULL,
                entry_price TEXT,
                frozen INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await?;

        // Seed state
        sqlx::query(
            "INSERT OR IGNORE INTO portfolio_state (pair, hwm, frozen)
             VALUES (?, ?, ?)",
        )
        .bind("WETH/USDC")
        .bind("10000.0")
        .bind(0)
        .execute(&pool)
        .await?;

        Ok(Self {
            pool,
            fee_pct: rust_decimal_macros::dec!(0.003), // 0.3% simulated LP fee
            stop_loss_pct: stop_loss_pct / rust_decimal_macros::dec!(100.0), // convert 2.0 to 0.02
            max_drawdown_pct: max_drawdown_pct / rust_decimal_macros::dec!(100.0), // convert 10.0 to 0.10
            clock,
        })
    }

    /// Ensures portfolio balance and state rows exist for `pair_str`,
    /// dynamically seeding 0.0 base tokens and 10,000.0 quote currency if not already initialized.
    ///
    /// # Arguments
    /// * `pair_str` — The trading pair identifier (e.g. `"WETH/USDC"` or `"WBTC/USDC"`).
    ///
    /// # Returns
    /// `Ok(())` on successful initialization or if the pair already exists.
    ///
    /// # Errors
    /// Returns [`ExecutionError::Database`] if the SQLite query fails.
    pub async fn ensure_pair_initialized(&self, pair_str: &str) -> Result<(), ExecutionError> {
        sqlx::query(
            "INSERT OR IGNORE INTO portfolio_balances (pair, base_balance, quote_balance)
             VALUES (?, '0.0', '10000.0')",
        )
        .bind(pair_str)
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "INSERT OR IGNORE INTO portfolio_state (pair, hwm, frozen)
             VALUES (?, '10000.0', 0)",
        )
        .bind(pair_str)
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

impl<C: Clock> PaperTrader<C> {
    /// The simulated fee charged on every fill, as a fraction (e.g. `0.003` = 0.3%).
    pub fn fee_pct(&self) -> Decimal {
        self.fee_pct
    }

    /// Replaces the default 0.3% per-fill fee, e.g. with the pool's fee tier.
    ///
    /// # Arguments
    /// * `fee_pct` — fee as a fraction in `[0, 1)` (e.g. `0.0005` for a 0.05% pool).
    ///
    /// # Errors
    /// [`ExecutionError::InvalidRiskParameter`] if `fee_pct` is outside `[0, 1)`.
    pub fn with_fee_pct(mut self, fee_pct: Decimal) -> Result<Self, ExecutionError> {
        if fee_pct < Decimal::ZERO || fee_pct >= Decimal::ONE {
            return Err(ExecutionError::InvalidRiskParameter(format!(
                "fee_pct must be a fraction in [0, 1), got {fee_pct}"
            )));
        }
        self.fee_pct = fee_pct;
        Ok(self)
    }

    /// Reads the current paper holdings for `pair`.
    ///
    /// # Errors
    /// [`ExecutionError::Database`] if the pair has no balance row or the query fails;
    /// [`ExecutionError::CorruptRecord`] if a stored balance is not a decimal.
    pub async fn balances(&self, pair: &str) -> Result<Balances, ExecutionError> {
        let row = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = ?",
        )
        .bind(pair)
        .fetch_one(&self.pool)
        .await?;
        Ok(Balances {
            base: parse_decimal(row.get("base_balance"))?,
            quote: parse_decimal(row.get("quote_balance"))?,
        })
    }

    /// Reads every simulated fill for `pair`, oldest first.
    ///
    /// # Errors
    /// [`ExecutionError::Database`] if the query fails;
    /// [`ExecutionError::CorruptRecord`] if a row has an unknown action, a
    /// non-decimal price/amount, or an out-of-range timestamp.
    pub async fn trades(&self, pair: &str) -> Result<Vec<PaperTrade>, ExecutionError> {
        let rows = sqlx::query(
            "SELECT action, price, amount, timestamp_secs FROM paper_trades WHERE pair = ? ORDER BY id",
        )
        .bind(pair)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                let action = match row.get::<String, _>("action").as_str() {
                    "BUY" => TradeAction::Buy,
                    "SELL" => TradeAction::Sell,
                    "EMERGENCY_SELL_STOPLOSS" => TradeAction::StopLossSell,
                    "EMERGENCY_SELL_DRAWDOWN" => TradeAction::DrawdownSell,
                    other => {
                        return Err(ExecutionError::CorruptRecord(format!(
                            "unknown action {other:?}"
                        )));
                    }
                };
                let secs: i64 = row.get("timestamp_secs");
                let ts = Utc.timestamp_opt(secs, 0).single().ok_or_else(|| {
                    ExecutionError::CorruptRecord(format!("timestamp {secs} out of range"))
                })?;
                Ok(PaperTrade {
                    action,
                    price: parse_decimal(row.get("price"))?,
                    amount: parse_decimal(row.get("amount"))?,
                    ts: Timestamp::from_utc(ts),
                })
            })
            .collect()
    }
}

fn parse_decimal(text: String) -> Result<Decimal, ExecutionError> {
    Decimal::from_str(&text)
        .map_err(|_| ExecutionError::CorruptRecord(format!("{text:?} is not a decimal")))
}

impl<C: Clock> Executor for PaperTrader<C> {
    async fn update_tick(&self, tick: &bot_core::market::Tick) -> Result<(), ExecutionError> {
        let pair_str = tick.pair.0.clone();

        // Guard against non-positive tick prices to prevent erroneous drawdown or math distortion
        if tick.price <= Decimal::ZERO {
            tracing::warn!(
                "Ignoring non-positive tick price {} for {}",
                tick.price,
                pair_str
            );
            return Ok(());
        }

        self.ensure_pair_initialized(&pair_str).await?;

        let mut tx = self.pool.begin().await?;

        // 1. Fetch current balances
        let balance_row = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = ?",
        )
        .bind(&pair_str)
        .fetch_one(&mut *tx)
        .await?;
        let base_balance_str: String = balance_row.get("base_balance");
        let quote_balance_str: String = balance_row.get("quote_balance");

        let base_balance: Decimal = Decimal::from_str(&base_balance_str)
            .map_err(|e| ExecutionError::Database(sqlx::Error::Decode(Box::new(e))))?;
        let quote_balance: Decimal = Decimal::from_str(&quote_balance_str)
            .map_err(|e| ExecutionError::Database(sqlx::Error::Decode(Box::new(e))))?;

        // Calculate total portfolio equity in quote currency (USDC): quote_balance + (base_balance * price)
        let base_val = base_balance
            .checked_mul(tick.price)
            .ok_or(ExecutionError::MathOverflow)?;
        let current_value = quote_balance
            .checked_add(base_val)
            .ok_or(ExecutionError::MathOverflow)?;

        // 2. Fetch state
        let state_row =
            sqlx::query("SELECT hwm, entry_price, frozen FROM portfolio_state WHERE pair = ?")
                .bind(&pair_str)
                .fetch_one(&mut *tx)
                .await?;

        let hwm_str: String = state_row.get("hwm");
        let entry_price_str: Option<String> = state_row.get("entry_price");
        let mut frozen: i64 = state_row.get("frozen");

        let mut hwm: Decimal = hwm_str.parse().unwrap_or(Decimal::ZERO);

        if frozen == 1 {
            return Ok(()); // Already frozen, do nothing
        }

        let mut should_freeze = false;
        let mut should_stop_loss = false;

        // Check HWM & Drawdown
        let drawdown_factor = Decimal::ONE - self.max_drawdown_pct;
        let drawdown_threshold = hwm
            .checked_mul(drawdown_factor)
            .ok_or(ExecutionError::MathOverflow)?;

        if current_value > hwm {
            hwm = current_value;
            // Update HWM
            sqlx::query("UPDATE portfolio_state SET hwm = ? WHERE pair = ?")
                .bind(hwm.to_string())
                .bind(&pair_str)
                .execute(&mut *tx)
                .await?;
        } else if current_value < drawdown_threshold {
            tracing::error!(
                "🚨 MAX DRAWDOWN EXCEEDED! Current: {}, HWM: {}. Freezing trading for {}.",
                current_value,
                hwm,
                pair_str
            );
            should_freeze = true;
        }

        // Check Stop Loss on open base asset position
        if !should_freeze
            && base_balance > Decimal::ZERO
            && let Some(ep_str) = entry_price_str
            && let Ok(entry_price) = ep_str.parse::<Decimal>()
        {
            let sl_factor = Decimal::ONE - self.stop_loss_pct;
            if let Some(sl_threshold) = entry_price.checked_mul(sl_factor)
                && tick.price < sl_threshold
            {
                tracing::warn!(
                    "🚨 STOP LOSS TRIGGERED! Price {} dropped below threshold {} (Entry: {}). Emergency Sell.",
                    tick.price,
                    sl_threshold,
                    entry_price
                );
                should_stop_loss = true;
            }
        }

        if should_freeze || should_stop_loss {
            // Execute emergency SELL if holding base asset (WETH)
            if base_balance > Decimal::ZERO {
                let fee_multiplier = Decimal::ONE - self.fee_pct;
                let base_val = base_balance
                    .checked_mul(tick.price)
                    .ok_or(ExecutionError::MathOverflow)?;
                let usdc_to_receive = base_val
                    .checked_mul(fee_multiplier)
                    .ok_or(ExecutionError::MathOverflow)?;

                let new_base = Decimal::ZERO;
                let new_quote = quote_balance
                    .checked_add(usdc_to_receive)
                    .ok_or(ExecutionError::MathOverflow)?;

                sqlx::query(
                    "UPDATE portfolio_balances SET base_balance = ?, quote_balance = ? WHERE pair = ?",
                )
                .bind(new_base.to_string())
                .bind(new_quote.to_string())
                .bind(&pair_str)
                .execute(&mut *tx)
                .await?;

                // Use the deterministic timestamp from the market tick
                let ts_secs = tick.ts.timestamp();
                sqlx::query(
                    "INSERT INTO paper_trades (pair, action, price, amount, timestamp_secs) VALUES (?, ?, ?, ?, ?)",
                )
                .bind(&pair_str)
                .bind(if should_freeze {
                    "EMERGENCY_SELL_DRAWDOWN"
                } else {
                    "EMERGENCY_SELL_STOPLOSS"
                })
                .bind(tick.price.to_string())
                .bind(base_balance.to_string())
                .bind(ts_secs)
                .execute(&mut *tx)
                .await?;
            }

            // Update state
            if should_freeze {
                frozen = 1;
            }
            sqlx::query("UPDATE portfolio_state SET frozen = ?, entry_price = NULL WHERE pair = ?")
                .bind(frozen)
                .bind(&pair_str)
                .execute(&mut *tx)
                .await?;
        }

        tx.commit().await?;

        Ok(())
    }

    async fn execute(&self, signal: &Signal) -> Result<(), ExecutionError> {
        let pair_str = signal.pair.0.clone();

        // Reject non-positive signal price to prevent divide-by-zero or negative balances
        if signal.price <= Decimal::ZERO {
            tracing::error!(
                "Rejecting trade on pair {}: non-positive signal price {}",
                pair_str,
                signal.price
            );
            return Err(ExecutionError::InvalidPrice(signal.price));
        }

        self.ensure_pair_initialized(&pair_str).await?;

        let mut tx = self.pool.begin().await?;

        // Check if frozen
        let state_row = sqlx::query("SELECT frozen FROM portfolio_state WHERE pair = ?")
            .bind(&pair_str)
            .fetch_one(&mut *tx)
            .await?;
        let frozen: i64 = state_row.get("frozen");
        if frozen == 1 {
            tracing::warn!("Skipping execute: Trading is FROZEN for {}", pair_str);
            return Err(ExecutionError::TradingFrozen(pair_str));
        }

        // 1. Fetch current balances
        let row = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = ?",
        )
        .bind(&pair_str)
        .fetch_one(&mut *tx)
        .await?;
        let base_balance_str: String = row.get("base_balance");
        let quote_balance_str: String = row.get("quote_balance");

        let mut base_balance: Decimal = Decimal::from_str(&base_balance_str)
            .map_err(|e| ExecutionError::Database(sqlx::Error::Decode(Box::new(e))))?;
        let mut quote_balance: Decimal = Decimal::from_str(&quote_balance_str)
            .map_err(|e| ExecutionError::Database(sqlx::Error::Decode(Box::new(e))))?;

        let fee_multiplier = Decimal::ONE - self.fee_pct;

        let (action, amount_traded) = match signal.recommendation {
            TradeRecommendation::Buy => {
                // Buy base (WETH) using quote (USDC)
                if quote_balance <= Decimal::ZERO {
                    tracing::warn!(
                        "Rejecting Buy: No quote balance available for pair {}",
                        pair_str
                    );
                    return Err(ExecutionError::InsufficientFunds(pair_str));
                }
                let usdc_to_spend = quote_balance; // go all-in with cash
                let base_ratio = usdc_to_spend
                    .checked_div(signal.price)
                    .ok_or(ExecutionError::MathOverflow)?;
                let weth_to_receive = base_ratio
                    .checked_mul(fee_multiplier)
                    .ok_or(ExecutionError::MathOverflow)?;

                quote_balance = Decimal::ZERO;
                base_balance = base_balance
                    .checked_add(weth_to_receive)
                    .ok_or(ExecutionError::MathOverflow)?;

                ("BUY", weth_to_receive)
            }
            TradeRecommendation::Sell => {
                // Sell base (WETH) for quote (USDC)
                if base_balance <= Decimal::ZERO {
                    tracing::warn!(
                        "Rejecting Sell: No base tokens available for pair {}",
                        pair_str
                    );
                    return Err(ExecutionError::InsufficientFunds(pair_str));
                }
                let weth_to_spend = base_balance; // go all-in with position
                let quote_val = weth_to_spend
                    .checked_mul(signal.price)
                    .ok_or(ExecutionError::MathOverflow)?;
                let usdc_to_receive = quote_val
                    .checked_mul(fee_multiplier)
                    .ok_or(ExecutionError::MathOverflow)?;

                base_balance = Decimal::ZERO;
                quote_balance = quote_balance
                    .checked_add(usdc_to_receive)
                    .ok_or(ExecutionError::MathOverflow)?;

                ("SELL", weth_to_spend)
            }
        };

        // 2. Update balances
        let base_str = base_balance.to_string();
        let quote_str = quote_balance.to_string();

        sqlx::query(
            "UPDATE portfolio_balances SET base_balance = ?, quote_balance = ? WHERE pair = ?",
        )
        .bind(&base_str)
        .bind(&quote_str)
        .bind(&pair_str)
        .execute(&mut *tx)
        .await?;

        // 3. Log trade using injected Clock
        let price_str = signal.price.to_string();
        let amount_str = amount_traded.to_string();
        let ts_secs = self.clock.now().timestamp();

        sqlx::query(
            "INSERT INTO paper_trades (pair, action, price, amount, timestamp_secs) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&pair_str)
        .bind(action)
        .bind(&price_str)
        .bind(&amount_str)
        .bind(ts_secs)
        .execute(&mut *tx)
        .await?;

        // 4. Update entry_price
        let entry_price_val = if action == "BUY" {
            Some(signal.price.to_string())
        } else {
            None
        };
        sqlx::query("UPDATE portfolio_state SET entry_price = ? WHERE pair = ?")
            .bind(entry_price_val)
            .bind(&pair_str)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;

        tracing::info!(
            "Executed {} on {} at price {}. New Balances -> Base: {}, Quote: {}",
            action,
            pair_str,
            signal.price,
            base_balance,
            quote_balance
        );

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::clock::{FakeClock, Timestamp};
    use bot_core::market::TradeRecommendation;
    use bot_core::market::{Pair, Tick};
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;
    use signal::engine::{Signal, SignalReason};
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn test_risk_management_stop_loss() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let stop_loss = dec!(2.0); // 2%
        let drawdown = dec!(10.0); // 10%
        let trader = PaperTrader::new(pool.clone(), stop_loss, drawdown)
            .await
            .unwrap();

        // 1. Send a BUY signal at $2000 (spends quote USDC to acquire base WETH)
        let pair = Pair("WETH/USDC".to_string());
        let buy_signal = Signal {
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: dec!(2000.0),
            reason: SignalReason::Model { prob_up: None },
        };
        trader.execute(&buy_signal).await.unwrap();

        // Check entry_price
        let row = sqlx::query("SELECT entry_price FROM portfolio_state WHERE pair = 'WETH/USDC'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let entry: Option<String> = row.try_get("entry_price").unwrap_or(None);
        assert_eq!(entry.unwrap(), "2000.0");

        // Check balances after BUY: quote is 0, base (WETH) > 0
        let row_base = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = 'WETH/USDC'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let base_bal: String = row_base.try_get("base_balance").unwrap_or_default();
        let quote_bal: String = row_base.try_get("quote_balance").unwrap_or_default();
        assert_ne!(base_bal, "0");
        assert_eq!(quote_bal, "0");

        // 2. Feed tick at $1980 (1% drop) -> shouldn't trigger SL
        let tick1 = bot_core::market::Tick {
            pair: pair.clone(),
            price: dec!(1980.0),
            ts: Timestamp::from_utc(Utc::now()),
        };
        trader.update_tick(&tick1).await.unwrap();

        let row_b1 = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = 'WETH/USDC'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let b1: String = row_b1.try_get("base_balance").unwrap_or_default();
        let q1: String = row_b1.try_get("quote_balance").unwrap_or_default();
        assert_ne!(b1, "0"); // still holding WETH
        assert_eq!(q1, "0");

        // 3. Feed tick at $1950 (2.5% drop) -> triggers SL (threshold is 1960)
        let tick2 = bot_core::market::Tick {
            pair: pair.clone(),
            price: dec!(1950.0),
            ts: Timestamp::from_utc(Utc::now()),
        };
        trader.update_tick(&tick2).await.unwrap();

        // Check balance - should be liquidated back into quote (USDC)
        let row_b2 = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = 'WETH/USDC'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let b2: String = row_b2.try_get("base_balance").unwrap_or_default();
        let q2: String = row_b2.try_get("quote_balance").unwrap_or_default();

        assert_eq!(b2, "0"); // base WETH liquidated to 0
        assert_ne!(q2, "0"); // quote USDC cash recovered

        // Check entry_price is reset to NULL
        let row = sqlx::query("SELECT entry_price FROM portfolio_state WHERE pair = 'WETH/USDC'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let entry_null: Option<String> = row.try_get("entry_price").unwrap_or(None);
        assert!(entry_null.is_none());
    }

    #[tokio::test]
    async fn test_risk_management_max_drawdown() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let stop_loss = dec!(20.0); // wide stop loss to let drawdown trigger first
        let drawdown = dec!(10.0); // 10%
        let trader = PaperTrader::new(pool.clone(), stop_loss, drawdown)
            .await
            .unwrap();

        let pair = Pair("WETH/USDC".to_string());

        // Buy at $2000
        let buy_signal = Signal {
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: dec!(2000.0),
            reason: SignalReason::Model { prob_up: None },
        };
        trader.execute(&buy_signal).await.unwrap();

        // Feed tick at $1700 (15% drop). Value goes from 10k to 8.5k (below 9k threshold)
        let tick = bot_core::market::Tick {
            pair: pair.clone(),
            price: dec!(1700.0),
            ts: Timestamp::from_utc(Utc::now()),
        };
        trader.update_tick(&tick).await.unwrap();

        // Check frozen state
        let row = sqlx::query("SELECT frozen FROM portfolio_state WHERE pair = 'WETH/USDC'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let frozen: i64 = row.try_get("frozen").unwrap_or(0);
        assert_eq!(frozen, 1);

        // Try to buy again - must return TradingFrozen error
        let res = trader.execute(&buy_signal).await;
        assert!(
            matches!(res, Err(ExecutionError::TradingFrozen(_))),
            "Expected TradingFrozen error when account is frozen, got {:?}",
            res
        );

        // Ensure base is 0 (it liquidated to quote)
        let row_bal = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = 'WETH/USDC'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let base: String = row_bal.try_get("base_balance").unwrap_or_default();
        let quote: String = row_bal.try_get("quote_balance").unwrap_or_default();
        assert_eq!(base, "0");
        assert_ne!(quote, "0");
    }

    #[tokio::test]
    async fn test_paper_trader_with_fake_clock_timestamps() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let fixed_ts = Timestamp::from_utc(Utc.with_ymd_and_hms(2025, 6, 15, 12, 0, 0).unwrap());
        let fake_clock = FakeClock::new(fixed_ts);

        let stop_loss = dec!(2.0);
        let drawdown = dec!(10.0);
        let trader = PaperTrader::new_with_clock(pool.clone(), stop_loss, drawdown, fake_clock)
            .await
            .unwrap();

        let pair = Pair("WETH/USDC".to_string());
        let buy_signal = Signal {
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: dec!(2000.0),
            reason: SignalReason::Model { prob_up: None },
        };
        trader.execute(&buy_signal).await.unwrap();

        let row = sqlx::query("SELECT timestamp_secs FROM paper_trades WHERE pair = 'WETH/USDC'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let logged_ts: i64 = row.try_get("timestamp_secs").unwrap();
        assert_eq!(logged_ts, fixed_ts.timestamp());
    }

    #[tokio::test]
    async fn test_paper_trader_rejects_non_positive_signal_price() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let trader = PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        let pair = Pair("WETH/USDC".to_string());

        // Signal with zero price
        let zero_price_signal = Signal {
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: Decimal::ZERO,
            reason: SignalReason::Model { prob_up: None },
        };
        assert!(matches!(
            trader.execute(&zero_price_signal).await,
            Err(ExecutionError::InvalidPrice(_))
        ));

        // Signal with negative price
        let neg_price_signal = Signal {
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: dec!(-100.0),
            reason: SignalReason::Model { prob_up: None },
        };
        assert!(matches!(
            trader.execute(&neg_price_signal).await,
            Err(ExecutionError::InvalidPrice(_))
        ));

        // Assert no trades were executed
        let count_row = sqlx::query("SELECT COUNT(*) as count FROM paper_trades")
            .fetch_one(&pool)
            .await
            .unwrap();
        let count: i64 = count_row.try_get("count").unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn test_paper_trader_auto_initializes_dynamic_pair() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let trader = PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        // Non-default pair
        let btc_pair = Pair("WBTC/USDC".to_string());
        let tick = bot_core::market::Tick {
            pair: btc_pair.clone(),
            price: dec!(60000.0),
            ts: Timestamp::from_utc(Utc::now()),
        };

        // update_tick should auto-initialize and succeed
        assert!(trader.update_tick(&tick).await.is_ok());

        let row = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = 'WBTC/USDC'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let base: String = row.try_get("base_balance").unwrap();
        let quote: String = row.try_get("quote_balance").unwrap();
        assert_eq!(base, "0.0");
        assert_eq!(quote, "10000.0");
    }

    #[tokio::test]
    async fn test_paper_trader_ignores_non_positive_tick_price() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let trader = PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        let pair = Pair("WETH/USDC".to_string());
        let zero_tick = bot_core::market::Tick {
            pair: pair.clone(),
            price: Decimal::ZERO,
            ts: Timestamp::from_utc(Utc::now()),
        };
        assert!(trader.update_tick(&zero_tick).await.is_ok());

        let neg_tick = bot_core::market::Tick {
            pair: pair.clone(),
            price: dec!(-100.0),
            ts: Timestamp::from_utc(Utc::now()),
        };
        assert!(trader.update_tick(&neg_tick).await.is_ok());

        // Ensure state was not frozen by zero/negative price
        let row = sqlx::query("SELECT frozen FROM portfolio_state WHERE pair = 'WETH/USDC'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let frozen: i64 = row.try_get("frozen").unwrap();
        assert_eq!(frozen, 0);
    }

    #[tokio::test]
    async fn test_paper_trader_rejects_insufficient_funds() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let trader = PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        let pair = Pair("WETH/USDC".to_string());
        // Initial state: 0 WETH, 10000 USDC.
        // Selling WETH when holding 0 WETH must return InsufficientFunds
        let sell_signal = Signal {
            recommendation: TradeRecommendation::Sell,
            pair: pair.clone(),
            price: dec!(2000.0),
            reason: SignalReason::Model { prob_up: None },
        };
        let res = trader.execute(&sell_signal).await;
        assert!(matches!(res, Err(ExecutionError::InsufficientFunds(_))));
    }

    #[tokio::test]
    async fn test_paper_trader_rejects_invalid_risk_parameters() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        // 0% stop loss
        let res1 = PaperTrader::new(pool.clone(), Decimal::ZERO, dec!(10.0)).await;
        assert!(matches!(res1, Err(ExecutionError::InvalidRiskParameter(_))));

        // 150% stop loss
        let res2 = PaperTrader::new(pool.clone(), dec!(150.0), dec!(10.0)).await;
        assert!(matches!(res2, Err(ExecutionError::InvalidRiskParameter(_))));

        // 0% max drawdown
        let res3 = PaperTrader::new(pool.clone(), dec!(2.0), Decimal::ZERO).await;
        assert!(matches!(res3, Err(ExecutionError::InvalidRiskParameter(_))));

        // 100% max drawdown
        let res4 = PaperTrader::new(pool.clone(), dec!(2.0), dec!(100.0)).await;
        assert!(matches!(res4, Err(ExecutionError::InvalidRiskParameter(_))));
    }

    /// A single-connection pool, so every query sees the same in-memory database.
    async fn single_conn_memory_pool() -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap()
    }

    /// Creates the pre-versioning schema, where `base_balance` held USDC and `quote_balance` held WETH.
    async fn seed_legacy_balances(pool: &SqlitePool, usdc: &str, weth: &str) {
        sqlx::query(
            "CREATE TABLE portfolio_balances (
                pair TEXT PRIMARY KEY,
                base_balance TEXT NOT NULL,
                quote_balance TEXT NOT NULL
            )",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO portfolio_balances VALUES ('WETH/USDC', ?, ?)")
            .bind(usdc)
            .bind(weth)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn balances(pool: &SqlitePool, pair: &str) -> (Decimal, Decimal) {
        let row = sqlx::query(
            "SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = ?",
        )
        .bind(pair)
        .fetch_one(pool)
        .await
        .unwrap();
        let base: String = row.get("base_balance");
        let quote: String = row.get("quote_balance");
        (base.parse().unwrap(), quote.parse().unwrap())
    }

    #[tokio::test]
    async fn legacy_balances_are_swapped_into_base_quote_layout() {
        let pool = single_conn_memory_pool().await;
        seed_legacy_balances(&pool, "9500.5", "0.25").await;

        PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        assert_eq!(
            balances(&pool, "WETH/USDC").await,
            (dec!(0.25), dec!(9500.5))
        );
    }

    #[tokio::test]
    async fn legacy_migration_runs_exactly_once() {
        let pool = single_conn_memory_pool().await;
        seed_legacy_balances(&pool, "10000.0", "0.0").await;

        PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();
        PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        assert_eq!(
            balances(&pool, "WETH/USDC").await,
            (dec!(0.0), dec!(10000.0))
        );
    }

    #[tokio::test]
    async fn fresh_database_seeds_zero_base_and_ten_thousand_quote() {
        let pool = single_conn_memory_pool().await;

        PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();
        PaperTrader::new(pool.clone(), dec!(2.0), dec!(10.0))
            .await
            .unwrap();

        assert_eq!(
            balances(&pool, "WETH/USDC").await,
            (dec!(0.0), dec!(10000.0))
        );
    }

    fn buy_at(price: Decimal) -> Signal {
        Signal {
            pair: Pair::new("WETH/USDC"),
            price,
            recommendation: TradeRecommendation::Buy,
            reason: SignalReason::Model { prob_up: None },
        }
    }

    #[tokio::test]
    async fn balances_report_base_and_quote_holdings() {
        let trader = PaperTrader::new(single_conn_memory_pool().await, dec!(2.0), dec!(10.0))
            .await
            .unwrap();
        trader.execute(&buy_at(dec!(2000))).await.unwrap();

        let b = trader.balances("WETH/USDC").await.unwrap();
        // 10,000 USDC / 2,000 = 5 WETH, less the 0.3% fee.
        assert_eq!(
            b,
            Balances {
                base: dec!(4.985),
                quote: dec!(0)
            }
        );
    }

    #[tokio::test]
    async fn trades_are_returned_oldest_first_with_typed_actions() {
        let start = Timestamp::from_utc(Utc.timestamp_opt(1_700_000_000, 0).unwrap());
        let trader = PaperTrader::new_with_clock(
            single_conn_memory_pool().await,
            dec!(2.0),
            dec!(10.0),
            FakeClock::new(start),
        )
        .await
        .unwrap();
        trader.execute(&buy_at(dec!(2000))).await.unwrap();
        // A 5% drop breaches the 2% stop-loss and forces an emergency sell.
        let tick = Tick {
            pair: Pair::new("WETH/USDC"),
            price: dec!(1900),
            ts: start,
        };
        trader.update_tick(&tick).await.unwrap();

        let trades = trader.trades("WETH/USDC").await.unwrap();
        assert_eq!(
            trades,
            vec![
                PaperTrade {
                    action: TradeAction::Buy,
                    price: dec!(2000),
                    amount: dec!(4.985),
                    ts: start
                },
                PaperTrade {
                    action: TradeAction::StopLossSell,
                    price: dec!(1900),
                    amount: dec!(4.985),
                    ts: start
                },
            ]
        );
    }

    #[tokio::test]
    async fn fee_pct_is_the_simulated_fraction_per_fill() {
        let trader = PaperTrader::new(single_conn_memory_pool().await, dec!(2.0), dec!(10.0))
            .await
            .unwrap();
        assert_eq!(trader.fee_pct(), dec!(0.003));
    }

    #[tokio::test]
    async fn custom_fee_applies_to_fills() {
        let trader = PaperTrader::new(single_conn_memory_pool().await, dec!(2.0), dec!(10.0))
            .await
            .unwrap()
            .with_fee_pct(dec!(0.0005))
            .unwrap();
        trader.execute(&buy_at(dec!(2000))).await.unwrap();
        // 10,000 / 2,000 = 5 WETH, less 0.05%.
        assert_eq!(
            trader.balances("WETH/USDC").await.unwrap().base,
            dec!(4.9975)
        );
    }

    #[tokio::test]
    async fn fee_outside_zero_to_one_is_rejected() {
        for bad in [dec!(-0.001), dec!(1), dec!(1.5)] {
            let trader = PaperTrader::new(single_conn_memory_pool().await, dec!(2.0), dec!(10.0))
                .await
                .unwrap();
            assert!(
                matches!(
                    trader.with_fee_pct(bad),
                    Err(ExecutionError::InvalidRiskParameter(_))
                ),
                "{bad}"
            );
        }
    }
}
