# Trend-following evaluation, September 2026

**Verdict: a daily trend filter reliably cut the worst losses (drawdowns) on both ETH and BTC in every period and every setting tested. It did not reliably beat simply holding on return or on risk-adjusted return. It beat holding in 2017–2022 and lagged it in 2023–2026. Treat it as a risk-reduction tool, not a way to outperform.**

## Strategy

`TrendSignalEngine`: at each daily close (UTC midnight), hold the coin if the close is above its N-day simple moving average, otherwise hold stablecoin. Signals fire only on crossings. There is no stop-loss; the moving average is the exit.

## Data and protocol (fixed before any results were seen)

- Binance daily candles, Aug 2017 → Aug 2026 (3,302 days), via `scripts/fetch_binance_klines.sh <SYMBOL> 2017-08 2026-08 1d <dir>`.
- Cost 0.1% per fill. The drawdown freeze is disabled so the full period is evaluated.
- ETH training window 2017-08 → 2022-12. Candidates N ∈ {20, 50, 100, 200}. Rule: best Sharpe with ≥ 10 round trips. Judge that one setting once on 2023-01 → 2026-08.
- As a further check, apply the ETH-selected rule unchanged to BTC, which played no part in the selection.

## Results

ETH training (2017-08 → 2022-12; buy & hold +297%, Sharpe 0.76, max drawdown 94%):

| N (days) | Return | Sharpe | Max drawdown | Round trips |
|---|---|---|---|---|
| **20 (selected)** | +2,156% | 1.19 | 64% | 102 |
| 50 | +1,245% | 1.05 | 67% | 54 |
| 100 | +579% | 0.87 | 78% | 29 |
| 200 | +329% | 0.76 | 77% | 15 |

Selected rule (N = 20), out of sample:

| | Return | Sharpe | Max drawdown |
|---|---|---|---|
| ETH 2023-01 → 2026-08, trend | +26% | 0.36 | 49% |
| ETH 2023-01 → 2026-08, buy & hold | +106% | 1.18 | 70% |
| BTC 2017-08 → 2022-12, trend | +728% | 1.02 | 69% |
| BTC 2017-08 → 2022-12, buy & hold | +288% | 0.72 | 84% |
| BTC 2023-01 → 2026-08, trend | +82% | 0.66 | 34% |
| BTC 2023-01 → 2026-08, buy & hold | +375% | 1.14 | 54% |

Diagnostic only, not used for selection because it was seen after the choice was locked: on ETH 2023–2026, N = 50/100/200 returned +238%/+87%/+78%, with Sharpe 0.99/0.62/0.59 and drawdowns of 39–48%. None matched buy & hold's Sharpe of 1.18. How much the return depends on N (+26% to +238%) is itself a warning about fragility.

## Interpretation

- **Robust finding:** exiting when price falls below its average consistently avoided the deepest part of crashes (2018: −94%, 2022: −80%). It did so on both coins and for every N.
- **Regime dependence:** 2017–2022 was dominated by boom-and-bust cycles, where exiting early paid off. 2023–2026 was a steadier bull market with sharp pullbacks: the filter repeatedly sold dips and re-bought higher (only about 20–27% of round trips won), which cost it most of the upside.
- **Parameter luck is large.** A single N is a fragile choice. The standard remedy is to average several lookbacks (for example, hold a fraction of capital equal to the share of 20/50/100/200-day filters that are "in").

## If this is pursued

1. The honest remaining test is **forward paper trading**, which is the only data nobody has seen. That requires `botd` to seed daily closes at startup, because live ticks older than 5 days are archived out of the database.
2. A lookback ensemble needs fractional position sizing in `PaperTrader` (today it is all-in or all-out).
3. No real funds until forward paper results agree with the backtest (Phase 5 gate).
