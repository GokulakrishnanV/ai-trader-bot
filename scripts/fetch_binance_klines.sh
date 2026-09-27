#!/usr/bin/env bash
# Downloads Binance spot candles (public data, no API key) for backtesting,
# verifying each file against Binance's published SHA-256.
#
# Usage: scripts/fetch_binance_klines.sh SYMBOL FIRST_MONTH LAST_MONTH [INTERVAL] [OUT_DIR]
#   e.g. scripts/fetch_binance_klines.sh ETHUSDC 2025-09 2026-08
#        scripts/fetch_binance_klines.sh ETHUSDT 2017-08 2026-08 1d data/history/binance-1d
# Output: <OUT_DIR>/<SYMBOL>-<INTERVAL>-<YYYY-MM>.csv (default OUT_DIR data/history/binance)
set -euo pipefail

symbol="${1:-ETHUSDC}"
first="${2:?first month, e.g. 2025-09}"
last="${3:?last month, e.g. 2026-08}"
interval="${4:-1m}"
out="${5:-data/history/binance}"
base="https://data.binance.vision/data/spot/monthly/klines/${symbol}/${interval}"
mkdir -p "$out"

month="$first"
while [[ "$month" < "$last" || "$month" == "$last" ]]; do
  name="${symbol}-${interval}-${month}"
  if [[ -f "$out/$name.csv" ]]; then
    echo "have $name.csv"
  else
    echo "fetching $name.zip"
    curl -fsS --retry 3 -o "$out/$name.zip" "$base/$name.zip"
    curl -fsS --retry 3 -o "$out/$name.zip.CHECKSUM" "$base/$name.zip.CHECKSUM"
    (cd "$out" && sha256sum --check --quiet "$name.zip.CHECKSUM")
    unzip -o -q "$out/$name.zip" -d "$out"
    rm "$out/$name.zip" "$out/$name.zip.CHECKSUM"
  fi
  month="$(date -u -d "${month}-01 +1 month" +%Y-%m)"
done
