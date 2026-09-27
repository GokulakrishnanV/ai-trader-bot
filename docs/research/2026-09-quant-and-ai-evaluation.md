# Strategy evaluation, September 2026

**Verdict: neither the Quant (RSI + MACD) engine nor the AI engine has an edge that survives trading costs on WETH/USDC at minute-to-hour horizons. Do not move toward real funds on either.**

## Data and method

- 12 months of Binance ETHUSDC 1-minute candles (2025-09-01 → 2026-08-31), fetched with `scripts/fetch_binance_klines.sh`. Binance tracks the Arbitrum WETH/USDC 0.05% pool within a median 0.03% per minute.
- 3 weeks of the bot's own pool recordings (2026-08-26 → 2026-09-16) as a second check.
- Cost 0.1% per fill (0.05% pool fee plus a slippage/gas allowance), so 0.2% per round trip.
- Walk-forward protocol, fixed before looking at results: tune on 2025-09 → 2026-04, select the best Sharpe among settings with ≥ 20 round trips, judge that one setting once on 2026-05 → 2026-08.

## Quant engine

`scripts/tune_quant.sh`: 24 settings (bars 1/5/15/60 min × RSI bands 30/70, 25/75, 20/80 × stop-loss 2%/5%), drawdown freeze disabled.

- **Every setting with ≥ 20 round trips lost money in training.** The best was 15-minute bars, RSI 30/70, 2% stop: −21.4%, Sharpe −0.99.
- The highest training Sharpe (60-minute bars, 20/80: +36%) came from **one** trade in 8 months, which is luck, not a strategy.
- Selected setting, held out May–Aug 2026: **−11.6% vs buy & hold +9.2%**, Sharpe −1.33, 28.6% of round trips won.
- On the bot's own pool recordings: +0.3% on 3 trades, which is too few to mean anything.

## AI engine

Features from `signal::features` (scale-free returns, volatility, RSI, MACD histogram), label "higher in 15 minutes", chronological 70/30 split with a purged boundary.

- It beats no-skill baselines on 157,657 held-out minutes: accuracy 52.3% vs 50.6%, log-loss 0.6915 vs 0.6931. The edge is real but tiny.
- Economically it is useless. In its most confident 6% of minutes, the mean next-15-minute return is +0.011%, while a round trip costs 0.20%. The typical 15-minute move is only 0.17%.
- Its probabilities never reach the engine's 0.60/0.40 trade thresholds, so it would not trade at all.
- The model was not installed.

## What this implies

At minute-to-hour horizons on a liquid major pair, typical price moves are about the size of round-trip costs, and simple indicators or small models predict direction only slightly better than a coin flip. The costs dominate. More promising directions trade far less often: for example daily trend-following tested on multiple years of data, where each trade's expected move is large relative to its cost.
