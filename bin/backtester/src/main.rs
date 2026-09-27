//! Backtester: replays recorded ticks through the live signal → paper-trading
//! pipeline and reports whether the strategy made money, after fees, versus
//! simply buying and holding.

mod report;
mod ticks;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use bot_core::clock::{Clock, Timestamp};
use bot_core::market::{Pair, Tick};
use chrono::{DateTime, TimeDelta, Utc};
use clap::{Parser, ValueEnum};
use executor::paper::{PaperTrader, TradeAction};
use notify::file_logger::FileLoggerNotifier;
use notify::notifier::{Notifier, Severity};
use notify::router::{NotificationRouter, Route};
use observer::observer::Observer;
use rust_decimal::Decimal;
use signal::engine::{AiSignalEngine, QuantSignalEngine, SignalEngine, TwapSignalEngine};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous};
use std::str::FromStr;

/// Which signal engine to replay.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum EngineKind {
    /// RSI + MACD on closed 1-minute bars (what botd runs by default).
    Quant,
    /// Mean reversion against the time-weighted average price.
    Twap,
    /// ONNX model inference (requires --model).
    Ai,
}

/// Replay recorded ticks through the trading pipeline and report performance.
#[derive(Parser, Debug)]
struct Args {
    /// Archive files or directories (`.csv.gz` / `.csv` as written by the archiver).
    #[arg(long = "data", num_args = 1..)]
    data: Vec<PathBuf>,

    /// Binance 1-minute kline CSVs or directories (see scripts/fetch_binance_klines.sh).
    #[arg(long = "klines", num_args = 1..)]
    klines: Vec<PathBuf>,

    /// SQLite database whose `ticks` table is replayed too (e.g. `sqlite://data/bot_trader.db`).
    #[arg(long)]
    db: Option<String>,

    /// Pair label for every replayed tick (recordings may carry a placeholder label).
    #[arg(long, default_value = "WETH/USDC")]
    pair: String,

    /// Multiplier from stored price to quote-per-base. Recordings made before
    /// on-chain pool discovery stored raw pool ratios: use 1000000000000 for WETH/USDC.
    #[arg(long, default_value = "1")]
    price_multiplier: Decimal,

    /// Only replay ticks at or after this UTC instant (RFC 3339, e.g. 2026-09-01T00:00:00Z).
    #[arg(long)]
    from: Option<DateTime<Utc>>,

    /// Only replay ticks before this UTC instant (RFC 3339).
    #[arg(long)]
    to: Option<DateTime<Utc>>,

    #[arg(long, value_enum, default_value = "quant")]
    engine: EngineKind,

    /// ONNX model for `--engine ai`.
    #[arg(long, default_value = "model.onnx")]
    model: PathBuf,

    /// TWAP deviation threshold in percent (e.g. 2.0) for `--engine twap`.
    #[arg(long, default_value = "2.0")]
    twap_threshold_pct: Decimal,

    /// Stop-loss in percent below entry (e.g. 2.0), as in botd.
    #[arg(long, default_value = "2.0")]
    stop_loss_pct: Decimal,

    /// Max drawdown in percent below the equity high-water mark (e.g. 10.0), as in botd.
    #[arg(long, default_value = "10.0")]
    max_drawdown_pct: Decimal,

    /// Cost per fill as a fraction: the pool fee tier plus any slippage allowance
    /// (e.g. 0.0005 for a 0.05% pool). Defaults to botd's conservative 0.003.
    #[arg(long, default_value = "0.003")]
    fee: Decimal,

    /// Where fired signals are logged, one line each.
    #[arg(long, default_value = "backtest_signals.log")]
    signals_log: PathBuf,
}

/// A clock the replay loop sets to each tick's timestamp, so every component
/// that asks "what time is it?" sees recorded time, not wall time.
#[derive(Clone)]
struct HistoricalClock(Arc<Mutex<Timestamp>>);

impl HistoricalClock {
    fn set(&self, ts: Timestamp) {
        // A poisoned lock means a replay thread panicked; propagating the panic is correct.
        *self.0.lock().expect("historical clock lock poisoned") = ts;
    }
}

impl Clock for HistoricalClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().expect("historical clock lock poisoned")
    }
}

/// Portfolio value observed at one minute boundary.
struct EquitySample {
    ts: Timestamp,
    /// Quote + base × price, in quote units.
    equity: Decimal,
    in_position: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let args = Args::parse();
    let pair = Pair::new(&args.pair);

    let ticks = load(&args, &pair).await?;
    let (first, last) = match (ticks.first(), ticks.last()) {
        (Some(f), Some(l)) => (f.clone(), l.clone()),
        _ => bail!("no ticks to replay; check --data/--klines/--db and --from/--to"),
    };
    let tick_count = ticks.len();
    tracing::info!(ticks = tick_count, "Loaded ticks");

    // Scratch files, not in-memory DBs: sqlx recycles idle pool connections,
    // and an in-memory database vanishes with its connection. The paper trader
    // and the observer's tick recorder get separate files so neither waits on
    // the other's write lock.
    let scratch = |name: &str| std::env::temp_dir().join(format!("backtest-{}-{name}.db", std::process::id()));
    let (trader_db, ticks_db) = (scratch("trader"), scratch("ticks"));
    let url = |path: &PathBuf| format!("sqlite://{}?mode=rwc", path.display());
    let result = replay(&args, &pair, ticks, &url(&trader_db), &url(&ticks_db)).await;
    for path in [&trader_db, &ticks_db] {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
    let (trader, samples) = result?;

    print_report(&args, &pair, (&first, &last, tick_count), &trader, &samples).await
}

async fn load(args: &Args, pair: &Pair) -> Result<Vec<Tick>> {
    let mut ticks = ticks::load_archives(&args.data, pair, args.price_multiplier)?;
    ticks.extend(ticks::load_klines(&args.klines, pair)?);
    if let Some(db) = &args.db {
        ticks.extend(ticks::load_db_ticks(db, pair, args.price_multiplier).await?);
    }
    let from = args.from.map(Timestamp::from_utc);
    let to = args.to.map(Timestamp::from_utc);
    ticks.retain(|t| from.is_none_or(|f| t.ts >= f) && to.is_none_or(|end| t.ts < end));
    Ok(ticks::merge_ticks(ticks))
}

fn build_engine(args: &Args) -> Result<Box<dyn SignalEngine>> {
    Ok(match args.engine {
        EngineKind::Quant => Box::new(QuantSignalEngine::new(14, 12, 26, 9)),
        EngineKind::Twap => Box::new(TwapSignalEngine::new(args.twap_threshold_pct, TimeDelta::minutes(60))),
        EngineKind::Ai => Box::new(
            AiSignalEngine::new(&args.model, 14, 12, 26, 9)
                .with_context(|| format!("loading model {}", args.model.display()))?,
        ),
    })
}

/// Drives every tick through the same Observer → engine → PaperTrader path as botd.
async fn replay(
    args: &Args,
    pair: &Pair,
    ticks: Vec<Tick>,
    trader_db_url: &str,
    ticks_db_url: &str,
) -> Result<(PaperTrader<HistoricalClock>, Vec<EquitySample>)> {
    let clock = HistoricalClock(Arc::new(Mutex::new(ticks[0].ts)));

    let _ = std::fs::remove_file(&args.signals_log);
    let route = Route {
        notifier: Box::new(FileLoggerNotifier::new_with_clock(args.signals_log.clone(), clock.clone())) as Box<dyn Notifier>,
        min_severity: Severity::Info,
    };
    let router = NotificationRouter::new(vec![route], TimeDelta::minutes(5), clock.clone());

    // The scratch DB is discarded after the run, so skip per-commit fsyncs:
    // the paper trader commits several times per tick.
    let options = SqliteConnectOptions::from_str(trader_db_url)?
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Off);
    let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(2).connect_with(options).await?;
    let trader = PaperTrader::new_with_clock(pool, args.stop_loss_pct, args.max_drawdown_pct, clock.clone())
        .await?
        .with_fee_pct(args.fee)?;
    let mut observer =
        Observer::new_with_db(build_engine(args)?, router, trader.clone(), TimeDelta::minutes(60), ticks_db_url).await?;

    let mut samples = Vec::new();
    let mut last_minute = None;
    for tick in ticks {
        clock.set(tick.ts);
        let (price, ts) = (tick.price, tick.ts);
        observer.process_tick(tick).await;

        let minute = ts.timestamp() / 60;
        if last_minute != Some(minute) {
            last_minute = Some(minute);
            let b = trader.balances(&pair.0).await?;
            samples.push(EquitySample { ts, equity: b.quote + b.base * price, in_position: b.base > Decimal::ZERO });
        }
    }
    observer.shutdown().await;
    Ok((trader, samples))
}

async fn print_report(
    args: &Args,
    pair: &Pair,
    (first, last, tick_count): (&Tick, &Tick, usize),
    trader: &PaperTrader<HistoricalClock>,
    samples: &[EquitySample],
) -> Result<()> {
    let trades = trader.trades(&pair.0).await?;
    let fee = trader.fee_pct();
    let end = trader.balances(&pair.0).await?;

    let start_equity = samples.first().map_or(Decimal::ZERO, |s| s.equity);
    let end_equity = end.quote + end.base * last.price;
    let net = end_equity - start_equity;
    let net_pct = if start_equity.is_zero() { Decimal::ZERO } else { net / start_equity * Decimal::ONE_HUNDRED };
    let hold_pct = report::buy_and_hold_return_pct(first.price, last.price, fee);

    let equity: Vec<Decimal> = samples.iter().map(|s| s.equity).collect();
    let hourly: Vec<Decimal> = samples
        .chunk_by(|a, b| a.ts.timestamp() / 3600 == b.ts.timestamp() / 3600)
        .filter_map(|hour| hour.last().map(|s| s.equity))
        .collect();
    let exposure_pct = if samples.is_empty() {
        Decimal::ZERO
    } else {
        Decimal::from(samples.iter().filter(|s| s.in_position).count()) / Decimal::from(samples.len())
            * Decimal::ONE_HUNDRED
    };

    let count = |action: TradeAction| trades.iter().filter(|t| t.action == action).count();
    let pnls = report::round_trip_pnls(&trades, fee);
    let wins = pnls.iter().filter(|p| **p > Decimal::ZERO).count();
    let days = Decimal::from((last.ts - first.ts).num_seconds()) / Decimal::from(86_400);

    let usd = |d: Decimal| d.round_dp(2);
    let pct = |d: Decimal| format!("{:+}%", d.round_dp(2));
    println!();
    println!(
        "Backtest: {} | {:?} engine | {} → {} UTC ({:.1} days, {} ticks)",
        pair.0,
        args.engine,
        first.ts.to_rfc3339(),
        last.ts.to_rfc3339(),
        days,
        tick_count
    );
    println!();
    println!("RESULT");
    println!("  Start value          {} (quote units)", usd(start_equity));
    println!("  End value            {}", usd(end_equity));
    println!("  Net profit/loss      {} ({})", usd(net), pct(net_pct));
    println!("  Buy & hold           {}   <- benchmark: buy everything at the start and wait", pct(hold_pct));
    println!(
        "  Beat buy & hold?     {}",
        if net_pct > hold_pct { "YES" } else { "NO" }
    );
    println!();
    println!("RISK");
    println!("  Max drawdown         {}%   <- worst fall from a previous high", report::max_drawdown_pct(&equity).round_dp(2));
    match report::annualized_sharpe(&hourly) {
        Some(s) => println!("  Sharpe (annualized)  {}   <- return per unit of risk; above 1 is good, below 0 loses money", s.round_dp(2)),
        None => println!("  Sharpe (annualized)  n/a  <- no variation in value (never traded?)"),
    }
    println!("  Time in market       {}%", exposure_pct.round_dp(1));
    println!();
    println!("TRADING");
    println!(
        "  Fills                {} ({} buys, {} sells, {} stop-loss exits, {} drawdown exits)",
        trades.len(),
        count(TradeAction::Buy),
        count(TradeAction::Sell),
        count(TradeAction::StopLossSell),
        count(TradeAction::DrawdownSell)
    );
    if pnls.is_empty() {
        println!("  Round trips          0");
    } else {
        println!(
            "  Round trips          {} won {} ({}%)",
            pnls.len(),
            wins,
            (Decimal::from(wins) / Decimal::from(pnls.len()) * Decimal::ONE_HUNDRED).round_dp(1)
        );
    }
    println!("  Fees paid            {}", usd(report::fees_paid(&trades, fee)));
    if count(TradeAction::DrawdownSell) > 0 {
        println!("  NOTE: the drawdown limit froze trading; later signals were ignored.");
    }
    println!("  Signals log          {}", args.signals_log.display());
    Ok(())
}
