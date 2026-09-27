#!/usr/bin/env bash
# Walk-forward tuning of the Quant engine on Binance 1-minute candles.
#
# Every parameter combination is backtested on the TRAINING window only; the
# caller picks one from that table and judges it once on the later TEST window.
# Tuning on test data would make the test meaningless.
#
# Usage: scripts/tune_quant.sh [TRAIN_FROM] [TRAIN_TO] [OUT_CSV]
set -euo pipefail

train_from="${1:-2025-09-01T00:00:00Z}"
train_to="${2:-2026-05-01T00:00:00Z}"
out="${3:-data/history/tune_train.csv}"
bin="./target/release/backtester"

cargo build --release -p backtester
rm -f "$out"

combos=()
for bar in 1 5 15 60; do
  for bands in "30 70" "25 75" "20 80"; do
    for sl in 2 5; do
      combos+=("$bar $bands $sl")
    done
  done
done

# The drawdown freeze is disabled (99%) so one early loss cannot end the run;
# drawdown is still measured and reported.
printf '%s\n' "${combos[@]}" | xargs -P "$(nproc)" -L 1 bash -c '
  bar=$0 lo=$1 hi=$2 sl=$3
  '"$bin"' --klines data/history/binance --engine quant \
    --from '"$train_from"' --to '"$train_to"' \
    --bar-minutes "$bar" --rsi-oversold "$lo" --rsi-overbought "$hi" \
    --stop-loss-pct "$sl" --max-drawdown-pct 99 --fee 0.001 \
    --signals-log "/tmp/tune-$bar-$lo-$sl.log" \
    --summary-csv '"$out"' > /dev/null
  echo "done bar=$bar rsi=$lo/$hi sl=$sl"
'
