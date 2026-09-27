# Backtesting runbook

The backtester replays recorded ticks through the same Observer → signal engine → PaperTrader path that `botd` runs live, then reports whether the strategy made money after costs, compared with simply buying and holding.

## Run it

```bash
cargo build --release -p backtester

./target/release/backtester \
  --data archives/TOKEN0_TOKEN1_*.csv.gz \
  --db sqlite://bot_trader.db \
  --price-multiplier 1000000000000 \
  --engine quant \
  --fee 0.001
```

| Flag | Meaning |
|---|---|
| `--data` | Archive files or directories (`.csv.gz` / `.csv` from the archiver). |
| `--db` | A SQLite database whose `ticks` table is replayed as well. |
| `--price-multiplier` | Converts stored prices to quote-per-base. Recordings made before on-chain pool discovery (everything up to 2026-09-16) stored raw pool ratios; for WETH/USDC use `1000000000000` (10^(18−6)). New recordings need `1`. |
| `--engine` | `quant` (what `botd` runs), `trend` (with `--sma-bars`; daily = `--bar-minutes 1440`), `twap`, or `ai` (with `--model`). |
| `--fee` | Cost per fill as a fraction. The pool is the 0.05% tier; `0.001` adds an allowance for slippage and gas. The default `0.003` is deliberately pessimistic. |
| `--from` / `--to` | Restrict to a UTC window, RFC 3339 (e.g. `2026-09-01T00:00:00Z`). |
| `--stop-loss-pct` / `--max-drawdown-pct` | Same risk limits as `botd`. |

Fired signals are written one per line to `--signals-log` (default `backtest_signals.log`).

## Long history and tuning

- `scripts/fetch_binance_klines.sh ETHUSDC 2025-09 2026-08` downloads verified Binance 1-minute candles into `data/history/binance/`; replay them with `--klines data/history/binance`.
- `scripts/tune_quant.sh` sweeps Quant settings on a training window only and writes `data/history/tune_train.csv`. Pick from that table with a rule fixed in advance, then judge the chosen setting once on a later window (`--from`/`--to`).
- `--export-features <csv>` writes AI training rows; see `ai_engine/train.py`.
- Findings so far: `docs/research/2026-09-quant-and-ai-evaluation.md`, `docs/research/2026-09-trend-following-evaluation.md`.

## Reading the report

- **Net profit/loss vs Buy & hold.** A strategy is only worth running if it beats doing nothing clever. Losing less than buy & hold in a falling market is not a profit.
- **Max drawdown.** The worst fall from a previous high. This is what it feels like to run the strategy.
- **Sharpe (annualized).** Return per unit of volatility. Below 0 loses money; above 1 is good; values from a few weeks of data are noisy.
- **Round trips / win rate.** Buy→sell cycles. A handful of round trips proves nothing either way.
- **Fees paid.** High-frequency strategies often have an edge smaller than their costs.

## Before trusting a result

1. **Enough trades.** Dozens of round trips at least; three is anecdote.
2. **Enough market variety.** Several months covering rising, falling, and sideways periods, not one three-week stretch.
3. **Out-of-sample.** Tune on one period, then judge on a later period you did not look at while tuning.
4. **Realistic costs.** Re-run at a higher `--fee` to check the edge survives.
5. **Paper trading agrees.** Live paper results over several weeks should resemble the backtest before any real money is considered (Phase 5).
