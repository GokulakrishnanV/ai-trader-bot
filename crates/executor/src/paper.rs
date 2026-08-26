use rust_decimal::Decimal;
use signal::engine::Signal;
use sqlx::{SqlitePool, Row};
use thiserror::Error;
use bot_core::market::TradeRecommendation;

#[derive(Debug, Error)]
pub enum ExecutionError {
    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("Insufficient funds for pair {0}")]
    InsufficientFunds(String),
}

/// The Executor trait receives signals and attempts to execute them.
pub trait Executor: Send + Sync {
    async fn execute(&self, signal: &Signal) -> Result<(), ExecutionError>;
    
    /// Called on every new tick so the executor can manage risk (Stop-Loss / Drawdown)
    async fn update_tick(&self, tick: &bot_core::market::Tick) -> Result<(), ExecutionError> {
        Ok(())
    }
}

pub struct PaperTrader {
    pool: SqlitePool,
    fee_pct: Decimal,
    stop_loss_pct: Decimal,
    max_drawdown_pct: Decimal,
}

impl PaperTrader {
    /// Creates a new PaperTrader and initializes the database tables.
    /// Uses an initial balance of 10,000 USDC and 0 WETH for testing.
    pub async fn new(pool: SqlitePool, stop_loss_pct: Decimal, max_drawdown_pct: Decimal) -> Result<Self, ExecutionError> {
        // Create tables
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS portfolio_balances (
                pair TEXT PRIMARY KEY,
                base_balance TEXT NOT NULL,
                quote_balance TEXT NOT NULL
            )"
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
            )"
        )
        .execute(&pool)
        .await?;

        // Seed initial balance if not exists for WETH/USDC
        // base = USDC, quote = WETH
        sqlx::query(
            "INSERT OR IGNORE INTO portfolio_balances (pair, base_balance, quote_balance)
             VALUES (?, ?, ?)"
        )
        .bind("WETH/USDC")
        .bind("10000.0") // 10k USDC
        .bind("0.0") // 0 WETH
        .execute(&pool)
        .await?;

        // State table to track HWM, entry price, and freeze status
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS portfolio_state (
                pair TEXT PRIMARY KEY,
                hwm TEXT NOT NULL,
                entry_price TEXT,
                frozen INTEGER NOT NULL
            )"
        )
        .execute(&pool)
        .await?;

        // Seed state
        sqlx::query(
            "INSERT OR IGNORE INTO portfolio_state (pair, hwm, frozen)
             VALUES (?, ?, ?)"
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
        })
    }
}

impl Executor for PaperTrader {
    async fn update_tick(&self, tick: &bot_core::market::Tick) -> Result<(), ExecutionError> {
        let pair_str = tick.pair.0.clone();

        // 1. Fetch current balances
        let balance_row = sqlx::query("SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = ?")
            .bind(&pair_str)
            .fetch_optional(&self.pool)
            .await?;
            
        let balance_row = match balance_row {
            Some(row) => row,
            None => return Ok(()), // no balance initialized
        };

        let base_balance_str: String = balance_row.get("base_balance");
        let quote_balance_str: String = balance_row.get("quote_balance");
        let base_balance: Decimal = base_balance_str.parse().unwrap_or(Decimal::ZERO);
        let quote_balance: Decimal = quote_balance_str.parse().unwrap_or(Decimal::ZERO);

        // Calculate total portfolio value in USDC
        let current_value = base_balance + (quote_balance * tick.price);

        // 2. Fetch state
        let state_row = sqlx::query("SELECT hwm, entry_price, frozen FROM portfolio_state WHERE pair = ?")
            .bind(&pair_str)
            .fetch_one(&self.pool)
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
        if current_value > hwm {
            hwm = current_value;
            // Update HWM
            sqlx::query("UPDATE portfolio_state SET hwm = ? WHERE pair = ?")
                .bind(hwm.to_string())
                .bind(&pair_str)
                .execute(&self.pool)
                .await?;
        } else if current_value < hwm * (Decimal::ONE - self.max_drawdown_pct) {
            tracing::error!("🚨 MAX DRAWDOWN EXCEEDED! Current: {}, HWM: {}. Freezing trading for {}.", current_value, hwm, pair_str);
            should_freeze = true;
        }

        // Check Stop Loss
        if !should_freeze && quote_balance > Decimal::ZERO {
            if let Some(ep_str) = entry_price_str {
                if let Ok(entry_price) = ep_str.parse::<Decimal>() {
                    let sl_threshold = entry_price * (Decimal::ONE - self.stop_loss_pct);
                    if tick.price < sl_threshold {
                        tracing::warn!("🚨 STOP LOSS TRIGGERED! Price {} dropped below threshold {} (Entry: {}). Emergency Sell.", tick.price, sl_threshold, entry_price);
                        should_stop_loss = true;
                    }
                }
            }
        }

        if should_freeze || should_stop_loss {
            // Execute emergency SELL if holding quote
            if quote_balance > Decimal::ZERO {
                let fee_multiplier = Decimal::ONE - self.fee_pct;
                let usdc_to_receive = (quote_balance * tick.price) * fee_multiplier;
                
                let new_base = base_balance + usdc_to_receive;
                let new_quote = Decimal::ZERO;

                sqlx::query("UPDATE portfolio_balances SET base_balance = ?, quote_balance = ? WHERE pair = ?")
                    .bind(new_base.to_string())
                    .bind(new_quote.to_string())
                    .bind(&pair_str)
                    .execute(&self.pool)
                    .await?;

                let ts_secs = chrono::Utc::now().timestamp();
                sqlx::query(
                    "INSERT INTO paper_trades (pair, action, price, amount, timestamp_secs) VALUES (?, ?, ?, ?, ?)"
                )
                .bind(&pair_str)
                .bind(if should_freeze { "EMERGENCY_SELL_DRAWDOWN" } else { "EMERGENCY_SELL_STOPLOSS" })
                .bind(tick.price.to_string())
                .bind(quote_balance.to_string())
                .bind(ts_secs)
                .execute(&self.pool)
                .await?;
            }

            // Update state
            if should_freeze {
                frozen = 1;
            }
            sqlx::query("UPDATE portfolio_state SET frozen = ?, entry_price = NULL WHERE pair = ?")
                .bind(frozen)
                .bind(&pair_str)
                .execute(&self.pool)
                .await?;
        }

        Ok(())
    }

    async fn execute(&self, signal: &Signal) -> Result<(), ExecutionError> {
        let pair_str = signal.pair.0.clone();

        // Check if frozen
        let state_row = sqlx::query("SELECT frozen FROM portfolio_state WHERE pair = ?")
            .bind(&pair_str)
            .fetch_one(&self.pool)
            .await?;
        let frozen: i64 = state_row.get("frozen");
        if frozen == 1 {
            tracing::warn!("Skipping execute: Trading is FROZEN for {}", pair_str);
            return Ok(());
        }

        // 1. Fetch current balances
        let row = sqlx::query("SELECT base_balance, quote_balance FROM portfolio_balances WHERE pair = ?")
            .bind(&pair_str)
            .fetch_one(&self.pool)
            .await?;

        let base_balance_str: String = row.get("base_balance");
        let quote_balance_str: String = row.get("quote_balance");

        let mut base_balance: Decimal = base_balance_str.parse().unwrap_or(Decimal::ZERO);
        let mut quote_balance: Decimal = quote_balance_str.parse().unwrap_or(Decimal::ZERO);

        let fee_multiplier = Decimal::ONE - self.fee_pct;

        let (action, amount_traded) = match signal.recommendation {
            TradeRecommendation::Buy => {
                // Buy quote (WETH) using base (USDC)
                if base_balance <= Decimal::ZERO {
                    tracing::debug!("Skipping Buy: No USDC available for pair {}", pair_str);
                    return Ok(());
                }
                let usdc_to_spend = base_balance; // go all-in
                let weth_to_receive = (usdc_to_spend / signal.price) * fee_multiplier;

                base_balance = Decimal::ZERO;
                quote_balance += weth_to_receive;

                ("BUY", weth_to_receive)
            }
            TradeRecommendation::Sell => {
                // Sell quote (WETH) for base (USDC)
                if quote_balance <= Decimal::ZERO {
                    tracing::debug!("Skipping Sell: No WETH available for pair {}", pair_str);
                    return Ok(());
                }
                let weth_to_spend = quote_balance; // go all-in
                let usdc_to_receive = (weth_to_spend * signal.price) * fee_multiplier;

                quote_balance = Decimal::ZERO;
                base_balance += usdc_to_receive;

                ("SELL", weth_to_spend)
            }
        };

        // 2. Update balances
        let base_str = base_balance.to_string();
        let quote_str = quote_balance.to_string();

        sqlx::query(
            "UPDATE portfolio_balances SET base_balance = ?, quote_balance = ? WHERE pair = ?"
        )
        .bind(&base_str)
        .bind(&quote_str)
        .bind(&pair_str)
        .execute(&self.pool)
        .await?;

        // 3. Log trade
        let price_str = signal.price.to_string();
        let amount_str = amount_traded.to_string();
        let ts_secs = chrono::Utc::now().timestamp();

        sqlx::query(
            "INSERT INTO paper_trades (pair, action, price, amount, timestamp_secs) VALUES (?, ?, ?, ?, ?)"
        )
        .bind(&pair_str)
        .bind(action)
        .bind(&price_str)
        .bind(&amount_str)
        .bind(ts_secs)
        .execute(&self.pool)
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
            .execute(&self.pool)
            .await?;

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
    use bot_core::clock::Timestamp;
    use bot_core::market::Pair;
    use chrono::Utc;
    use rust_decimal_macros::dec;
    use sqlx::sqlite::SqlitePoolOptions;
    use bot_core::market::TradeRecommendation;
    use signal::engine::Signal;

    #[tokio::test]
    async fn test_risk_management_stop_loss() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let stop_loss = dec!(2.0); // 2%
        let drawdown = dec!(10.0); // 10%
        let trader = PaperTrader::new(pool.clone(), stop_loss, drawdown).await.unwrap();

        // 1. Send a BUY signal at $2000
        let pair = Pair("WETH/USDC".to_string());
        let buy_signal = Signal {
            magnitude_pct: dec!(-5.0),
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: dec!(2000.0),
            elapsed: chrono::TimeDelta::try_seconds(1).unwrap(),
        };
        trader.execute(&buy_signal).await.unwrap();

        // Check entry_price
        let row = sqlx::query("SELECT entry_price FROM portfolio_state WHERE pair = 'WETH/USDC'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let entry: Option<String> = row.try_get("entry_price").unwrap_or(None);
        assert_eq!(entry.unwrap(), "2000.0");

        // 2. Feed tick at $1980 (1% drop) -> shouldn't trigger SL
        let tick1 = bot_core::market::Tick {
            pair: pair.clone(),
            price: dec!(1980.0),
            ts: Timestamp::from_utc(Utc::now()),
        };
        trader.update_tick(&tick1).await.unwrap();

        let row_base = sqlx::query("SELECT base_balance FROM portfolio_balances").fetch_one(&pool).await.unwrap();
        let base: String = row_base.try_get("base_balance").unwrap_or("".to_string());
        assert_eq!(base, "0"); // still holding WETH

        // 3. Feed tick at $1950 (2.5% drop) -> triggers SL (threshold is 1960)
        let tick2 = bot_core::market::Tick {
            pair: pair.clone(),
            price: dec!(1950.0),
            ts: Timestamp::from_utc(Utc::now()),
        };
        trader.update_tick(&tick2).await.unwrap();

        // Check balance - should be back in USDC
        let row_base2 = sqlx::query("SELECT base_balance FROM portfolio_balances").fetch_one(&pool).await.unwrap();
        let base2: String = row_base2.try_get("base_balance").unwrap_or("".to_string());
        
        let row_quote2 = sqlx::query("SELECT quote_balance FROM portfolio_balances").fetch_one(&pool).await.unwrap();
        let quote2: String = row_quote2.try_get("quote_balance").unwrap_or("".to_string());
        
        assert_ne!(base2, "0");
        assert_eq!(quote2, "0");

        // Check entry_price is null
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
        let trader = PaperTrader::new(pool.clone(), stop_loss, drawdown).await.unwrap();

        let pair = Pair("WETH/USDC".to_string());
        
        // Buy at $2000
        let buy_signal = Signal {
            magnitude_pct: dec!(-5.0),
            recommendation: TradeRecommendation::Buy,
            pair: pair.clone(),
            price: dec!(2000.0),
            elapsed: chrono::TimeDelta::try_seconds(1).unwrap(),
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

        // Try to buy again - should be ignored
        trader.execute(&buy_signal).await.unwrap();
        
        // Ensure quote is 0 (it liquidated)
        let row_quote = sqlx::query("SELECT quote_balance FROM portfolio_balances").fetch_one(&pool).await.unwrap();
        let quote: String = row_quote.try_get("quote_balance").unwrap_or("".to_string());
        assert_eq!(quote, "0");
    }
}
