//! Backtester: replays recorded ticks through the live signal → paper-trading
//! pipeline and reports whether the strategy made money, after fees, versus
//! simply buying and holding.

mod export;
mod report;
mod ticks;

use std::io::Write;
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
use signal::engine::{
    AiSignalEngine, QuantSignalEngine, SignalEngine, TrendSignalEngine, TwapSignalEngine,
};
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
    /// Trend filter: hold while the close is above its --sma-bars average of --bar-minutes bars.
    Trend,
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

    /// Trend: bars in the moving average (e.g. 50 with --bar-minutes 1440 = 50-day average).
    #[arg(long, default_value = "50")]
    sma_bars: usize,

    /// Quant/Trend bar length in minutes (1, 5, 15, 60, 1440, ...). Longer bars trade less often.
    #[arg(long, default_value = "1")]
    bar_minutes: i64,

    /// Quant: Buy only when RSI is below this level.
    #[arg(long, default_value = "30")]
    rsi_oversold: u32,

    /// Quant: Sell only when RSI is above this level.
    #[arg(long, default_value = "70")]
    rsi_overbought: u32,

    /// Instead of replaying, write AI training rows (bar time, features, 15-minute-ahead
    /// label) for the loaded ticks to this CSV and exit. See ai_engine/train.py.
    #[arg(long)]
    export_features: Option<PathBuf>,

    /// Append a one-line CSV summary of this run to this file (header written if new).
    #[arg(long)]
    summary_csv: Option<PathBuf>,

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
    /// Market price at the sample, quote-per-base (buy & hold's curve is proportional to it).
    price: Decimal,
    in_position: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args = Args::parse();
    let pair = Pair::new(&args.pair);

    let ticks = load(&args, &pair).await?;
    let (first, last) = match (ticks.first(), ticks.last()) {
        (Some(f), Some(l)) => (f.clone(), l.clone()),
        _ => bail!("no ticks to replay; check --data/--klines/--db and --from/--to"),
    };
    let tick_count = ticks.len();
    tracing::info!(ticks = tick_count, "Loaded ticks");
    if let Some(path) = &args.export_features {
        return write_training_rows(path, &ticks);
    }

    // Scratch files, not in-memory DBs: sqlx recycles idle pool connections,
    // and an in-memory database vanishes with its connection. The paper trader
    // and the observer's tick recorder get separate files so neither waits on
    // the other's write lock.
    let scratch = |name: &str| {
        std::env::temp_dir().join(format!("backtest-{}-{name}.db", std::process::id()))
    };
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

/// The engine and the parameters that apply to it, for the report header.
fn engine_label(args: &Args) -> String {
    match args.engine {
        EngineKind::Quant => format!(
            "Quant engine, {}-min bars, RSI {}/{}",
            args.bar_minutes, args.rsi_oversold, args.rsi_overbought
        ),
        EngineKind::Trend => format!(
            "Trend engine, {}-bar average of {}-min bars",
            args.sma_bars, args.bar_minutes
        ),
        EngineKind::Twap => format!("TWAP engine, {}% threshold", args.twap_threshold_pct),
        EngineKind::Ai => format!("AI engine, model {}", args.model.display()),
    }
}

/// Writes one CSV row per labelled bar: `bar_open_utc, <features...>, up` (1/0).
fn write_training_rows(path: &PathBuf, ticks: &[Tick]) -> Result<()> {
    let (first_minute, closes) = export::minute_closes(ticks).context("no ticks to export")?;
    let rows = export::labelled_rows(&closes);
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(
        out,
        "bar_open_utc,{},up",
        signal::features::AI_FEATURE_NAMES.join(",")
    )?;
    for row in &rows {
        let secs = (first_minute + row.bar as i64) * 60;
        let features: Vec<String> = row.features.iter().map(f64::to_string).collect();
        writeln!(out, "{secs},{},{}", features.join(","), u8::from(row.up))?;
    }
    out.flush()?;
    println!("Wrote {} training rows to {}", rows.len(), path.display());
    Ok(())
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

/// Builds the engine and the history window the observer must keep for it.
fn build_engine(args: &Args) -> Result<(Box<dyn SignalEngine>, TimeDelta)> {
    let hour = TimeDelta::minutes(60);
    Ok(match args.engine {
        EngineKind::Quant => {
            let engine = QuantSignalEngine::new(14, 12, 26, 9)
                .with_bar(TimeDelta::minutes(args.bar_minutes))?
                .with_rsi_bands(args.rsi_oversold, args.rsi_overbought)?;
            let window = engine.required_history();
            (Box::new(engine), window)
        }
        EngineKind::Trend => {
            let engine =
                TrendSignalEngine::new(args.sma_bars, TimeDelta::minutes(args.bar_minutes))?;
            let window = engine.required_history();
            (Box::new(engine), window)
        }
        EngineKind::Twap => (
            Box::new(TwapSignalEngine::new(args.twap_threshold_pct, hour)),
            hour,
        ),
        EngineKind::Ai => {
            let engine = AiSignalEngine::new(&args.model)
                .with_context(|| format!("loading model {}", args.model.display()))?;
            let window = engine.required_history();
            (Box::new(engine), window)
        }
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
        notifier: Box::new(FileLoggerNotifier::new_with_clock(
            args.signals_log.clone(),
            clock.clone(),
        )) as Box<dyn Notifier>,
        min_severity: Severity::Info,
    };
    let router = NotificationRouter::new(vec![route], TimeDelta::minutes(5), clock.clone());

    // The scratch DB is discarded after the run, so skip per-commit fsyncs:
    // the paper trader commits several times per tick.
    let options = SqliteConnectOptions::from_str(trader_db_url)?
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Off);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await?;
    let trader = PaperTrader::new_with_clock(
        pool,
        args.stop_loss_pct,
        args.max_drawdown_pct,
        clock.clone(),
    )
    .await?
    .with_fee_pct(args.fee)?;
    let (engine, window) = build_engine(args)?;
    let mut observer =
        Observer::new_with_db(engine, router, trader.clone(), window, ticks_db_url).await?;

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
            samples.push(EquitySample {
                ts,
                equity: b.quote + b.base * price,
                price,
                in_position: b.base > Decimal::ZERO,
            });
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
    let net_pct = if start_equity.is_zero() {
        Decimal::ZERO
    } else {
        net / start_equity * Decimal::ONE_HUNDRED
    };
    let hold_pct = report::buy_and_hold_return_pct(first.price, last.price, fee);

    let equity: Vec<Decimal> = samples.iter().map(|s| s.equity).collect();
    let daily: Vec<Decimal> = samples
        .chunk_by(|a, b| a.ts.timestamp().div_euclid(86_400) == b.ts.timestamp().div_euclid(86_400))
        .filter_map(|day| day.last().map(|s| s.equity))
        .collect();
    let exposure_pct = if samples.is_empty() {
        Decimal::ZERO
    } else {
        Decimal::from(samples.iter().filter(|s| s.in_position).count())
            / Decimal::from(samples.len())
            * Decimal::ONE_HUNDRED
    };

    let count = |action: TradeAction| trades.iter().filter(|t| t.action == action).count();
    let pnls = report::round_trip_pnls(&trades, fee);
    let wins = pnls.iter().filter(|p| **p > Decimal::ZERO).count();
    let days = Decimal::from((last.ts - first.ts).num_seconds()) / Decimal::from(86_400);

    let max_drawdown = report::max_drawdown_pct(&equity);
    let prices: Vec<Decimal> = samples.iter().map(|s| s.price).collect();
    let hold_max_drawdown = report::max_drawdown_pct(&prices);
    let sharpe = report::annualized_sharpe(&daily);
    let fees = report::fees_paid(&trades, fee);
    let win_rate = (!pnls.is_empty())
        .then(|| Decimal::from(wins) / Decimal::from(pnls.len()) * Decimal::ONE_HUNDRED);
    if let Some(path) = &args.summary_csv {
        let is_new = !path.exists();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        if is_new {
            writeln!(
                file,
                "engine,bar_minutes,sma_bars,rsi_oversold,rsi_overbought,stop_loss_pct,fee,from,to,net_pct,\
                 hold_pct,max_drawdown_pct,hold_max_drawdown_pct,sharpe,round_trips,win_rate_pct,fees_paid,\
                 exposure_pct"
            )?;
        }
        let opt = |d: Option<Decimal>| d.map_or(String::new(), |v| v.round_dp(2).to_string());
        writeln!(
            file,
            "{:?},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            args.engine,
            args.bar_minutes,
            args.sma_bars,
            args.rsi_oversold,
            args.rsi_overbought,
            args.stop_loss_pct,
            fee,
            first.ts.to_rfc3339(),
            last.ts.to_rfc3339(),
            net_pct.round_dp(2),
            hold_pct.round_dp(2),
            max_drawdown.round_dp(2),
            hold_max_drawdown.round_dp(2),
            opt(sharpe),
            pnls.len(),
            opt(win_rate),
            fees.round_dp(2),
            exposure_pct.round_dp(1)
        )?;
    }

    let usd = |d: Decimal| d.round_dp(2);
    let pct = |d: Decimal| format!("{:+}%", d.round_dp(2));
    println!();
    println!(
        "Backtest: {} | {} | {} → {} UTC ({:.1} days, {} ticks)",
        pair.0,
        engine_label(args),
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
    println!(
        "  Buy & hold           {}   <- benchmark: buy everything at the start and wait",
        pct(hold_pct)
    );
    println!(
        "  Beat buy & hold?     {}",
        if net_pct > hold_pct { "YES" } else { "NO" }
    );
    println!();
    println!("RISK");
    println!(
        "  Max drawdown         {}%   <- worst fall from a previous high (buy & hold: {}%)",
        max_drawdown.round_dp(2),
        hold_max_drawdown.round_dp(2)
    );
    match sharpe {
        Some(s) => println!(
            "  Sharpe (annualized)  {}   <- return per unit of risk; above 1 is good, below 0 loses money",
            s.round_dp(2)
        ),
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
    match win_rate {
        None => println!("  Round trips          0"),
        Some(rate) => println!(
            "  Round trips          {} won {} ({}%)",
            pnls.len(),
            wins,
            rate.round_dp(1)
        ),
    }
    println!("  Fees paid            {}", usd(fees));
    if count(TradeAction::DrawdownSell) > 0 {
        println!("  NOTE: the drawdown limit froze trading; later signals were ignored.");
    }
    println!("  Signals log          {}", args.signals_log.display());
    Ok(())
}
