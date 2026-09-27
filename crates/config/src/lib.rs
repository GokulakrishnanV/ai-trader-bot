//! Strongly-typed configuration for the trading bot daemon with credential masking.

use clap::Parser;
use rust_decimal::Decimal;
pub use secrecy::{ExposeSecret, SecretString};
use std::fmt;

/// Parses a string slice into a zeroizing [`SecretString`].
///
/// # Arguments
/// * `val` — The string value to wrap as a secret.
///
/// # Returns
/// An `Infallible` result wrapping the [`SecretString`].
fn parse_secret_string(val: &str) -> Result<SecretString, std::convert::Infallible> {
    Ok(SecretString::new(val.to_string()))
}

/// Strongly-typed command-line and environment configuration for `botd`.
#[derive(Parser, Clone)]
#[command(author, version, about = "The main daemon for the trading bot")]
pub struct BotConfig {
    /// WebSocket URL for the EVM node
    #[arg(long, env = "BOT_RPC_URL", value_parser = parse_secret_string)]
    pub rpc_url: SecretString,

    /// Path to the age-encrypted secrets file
    #[arg(long, env = "BOT_SECRETS_FILE")]
    pub secrets_file: String,

    /// Telegram Chat ID to send alerts to
    #[arg(long, env = "BOT_CHAT_ID")]
    pub chat_id: String,

    /// RSI Period
    #[arg(long, env = "BOT_RSI_PERIOD", default_value = "14")]
    pub rsi_period: usize,

    /// MACD Fast Period
    #[arg(long, env = "BOT_MACD_FAST", default_value = "12")]
    pub macd_fast: usize,

    /// MACD Slow Period
    #[arg(long, env = "BOT_MACD_SLOW", default_value = "26")]
    pub macd_slow: usize,

    /// MACD Signal Period
    #[arg(long, env = "BOT_MACD_SIGNAL", default_value = "9")]
    pub macd_signal: usize,

    /// Quant engine bar length in minutes (1, 5, 15, 60, ...)
    #[arg(long, env = "BOT_BAR_MINUTES", default_value = "1")]
    pub bar_minutes: i64,

    /// Quant engine: Buy only when RSI is below this level
    #[arg(long, env = "BOT_RSI_OVERSOLD", default_value = "30")]
    pub rsi_oversold: u32,

    /// Quant engine: Sell only when RSI is above this level
    #[arg(long, env = "BOT_RSI_OVERBOUGHT", default_value = "70")]
    pub rsi_overbought: u32,

    /// Simulated cost per paper fill as a fraction (pool fee tier plus slippage/gas allowance)
    #[arg(long, env = "BOT_PAPER_FEE", default_value = "0.001")]
    pub paper_fee: Decimal,

    /// The EVM pool contract address to watch
    #[arg(long, env = "BOT_POOL_ADDRESS")]
    pub pool_address: String,

    /// The trading pair as BASE/QUOTE using the tokens' on-chain symbols (e.g. WETH/USDC).
    /// Token order and decimals are read from the pool at startup and checked against this.
    #[arg(long, env = "BOT_PAIR", default_value = "WETH/USDC")]
    pub pair: String,

    /// The SQLite database URL
    #[arg(long, env = "BOT_DB_URL", default_value = "sqlite://bot_trader.db")]
    pub db_url: String,

    /// Archiver check interval in seconds (default 24h = 86400)
    #[arg(long, env = "BOT_ARCHIVE_INTERVAL_SECS", default_value = "86400")]
    pub archive_interval_secs: u64,

    /// Archiver cutoff in days (default 5 days)
    #[arg(long, env = "BOT_ARCHIVE_CUTOFF_DAYS", default_value = "5")]
    pub archive_cutoff_days: i64,

    /// Archiver retention in days (default 30 days)
    #[arg(long, env = "BOT_ARCHIVE_RETENTION_DAYS", default_value = "30")]
    pub archive_retention_days: i64,

    /// Archive directory path
    #[arg(long, env = "BOT_ARCHIVE_DIR", default_value = "archives")]
    pub archive_dir: String,

    /// Stop loss percentage
    #[arg(long, env = "BOT_STOP_LOSS_PCT", default_value = "2.0")]
    pub stop_loss_pct: Decimal,

    /// Max drawdown percentage
    #[arg(long, env = "BOT_MAX_DRAWDOWN_PCT", default_value = "10.0")]
    pub max_drawdown_pct: Decimal,

    /// Whether to use the AI model for trading
    #[arg(long, env = "BOT_USE_AI")]
    pub use_ai: bool,

    /// Path to the ONNX model file
    #[arg(long, env = "BOT_MODEL_PATH", default_value = "model.onnx")]
    pub model_path: String,
}

impl fmt::Debug for BotConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Redact potential RPC API keys embedded in the URL path, query params, or userinfo
        let raw = self.rpc_url.expose_secret();
        let redacted_rpc = if let Some(proto_end) = raw.find("://") {
            let scheme_end = proto_end + 3;
            let scheme = &raw[..scheme_end];
            let rest = &raw[scheme_end..];
            let (host_port, has_path_or_query) = match rest.find(['/', '?']) {
                Some(idx) => (&rest[..idx], true),
                None => (rest, false),
            };
            let safe_host = if let Some(at_idx) = host_port.rfind('@') {
                &host_port[at_idx + 1..]
            } else {
                host_port
            };
            if has_path_or_query {
                format!("{}{}/[REDACTED_KEY]", scheme, safe_host)
            } else {
                format!("{}{}", scheme, safe_host)
            }
        } else {
            "[REDACTED_RPC]".to_string()
        };

        f.debug_struct("BotConfig")
            .field("rpc_url", &redacted_rpc)
            .field("secrets_file", &self.secrets_file)
            .field("chat_id", &"[REDACTED_CHAT_ID]")
            .field("pair", &self.pair)
            .field("rsi_period", &self.rsi_period)
            .field("macd_fast", &self.macd_fast)
            .field("macd_slow", &self.macd_slow)
            .field("macd_signal", &self.macd_signal)
            .field("bar_minutes", &self.bar_minutes)
            .field("rsi_oversold", &self.rsi_oversold)
            .field("rsi_overbought", &self.rsi_overbought)
            .field("paper_fee", &self.paper_fee)
            .field("pool_address", &self.pool_address)
            .field("db_url", &self.db_url)
            .field("archive_interval_secs", &self.archive_interval_secs)
            .field("archive_cutoff_days", &self.archive_cutoff_days)
            .field("archive_retention_days", &self.archive_retention_days)
            .field("archive_dir", &self.archive_dir)
            .field("stop_loss_pct", &self.stop_loss_pct)
            .field("max_drawdown_pct", &self.max_drawdown_pct)
            .field("use_ai", &self.use_ai)
            .field("model_path", &self.model_path)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bot_config_debug_redacts_rpc_secret_key() {
        let secret_key = "super-secret-alchemy-key-99999";
        let raw_url = format!("wss://arb-mainnet.g.alchemy.com/v2/{}", secret_key);
        let config = BotConfig {
            rpc_url: SecretString::new(raw_url),
            secrets_file: "secrets.age".into(),
            chat_id: "123456789".into(),
            pair: "WETH/USDC".into(),
            rsi_period: 14,
            macd_fast: 12,
            macd_slow: 26,
            macd_signal: 9,
            bar_minutes: 1,
            rsi_oversold: 30,
            rsi_overbought: 70,
            paper_fee: Decimal::new(1, 3),
            pool_address: "0x0000000000000000000000000000000000000000".into(),
            db_url: "sqlite::memory:".into(),
            archive_interval_secs: 86400,
            archive_cutoff_days: 5,
            archive_retention_days: 30,
            archive_dir: "archives".into(),
            stop_loss_pct: Decimal::from(2),
            max_drawdown_pct: Decimal::from(10),
            use_ai: false,
            model_path: "model.onnx".into(),
        };

        let debug_output = format!("{:?}", config);
        assert!(
            !debug_output.contains(secret_key),
            "Secret API key was leaked in Debug output!"
        );
        assert!(debug_output.contains("[REDACTED_KEY]"));
        assert!(
            !debug_output.contains("123456789"),
            "Secret chat ID was leaked in Debug output!"
        );
        assert!(debug_output.contains("[REDACTED_CHAT_ID]"));
    }

    #[test]
    fn test_bot_config_debug_redacts_query_and_nested_paths() {
        let secret_key = "nested-path-key-12345";
        let secret_query = "auth_token=super_secret_query_val";
        let raw_url = format!(
            "wss://arb-mainnet.g.alchemy.com/v2/{}/ws?{}",
            secret_key, secret_query
        );
        let config = BotConfig {
            rpc_url: SecretString::new(raw_url),
            secrets_file: "secrets.age".into(),
            chat_id: "987654321".into(),
            pair: "WBTC/USDC".into(),
            rsi_period: 14,
            macd_fast: 12,
            macd_slow: 26,
            macd_signal: 9,
            bar_minutes: 1,
            rsi_oversold: 30,
            rsi_overbought: 70,
            paper_fee: Decimal::new(1, 3),
            pool_address: "0x1111111111111111111111111111111111111111".into(),
            db_url: "sqlite::memory:".into(),
            archive_interval_secs: 86400,
            archive_cutoff_days: 5,
            archive_retention_days: 30,
            archive_dir: "archives".into(),
            stop_loss_pct: Decimal::from(2),
            max_drawdown_pct: Decimal::from(10),
            use_ai: false,
            model_path: "model.onnx".into(),
        };

        let debug_output = format!("{:?}", config);
        assert!(
            !debug_output.contains(secret_key),
            "Secret nested key leaked!"
        );
        assert!(
            !debug_output.contains("super_secret_query_val"),
            "Secret query parameter leaked!"
        );
        assert!(debug_output.contains("wss://arb-mainnet.g.alchemy.com/[REDACTED_KEY]"));
    }
}
