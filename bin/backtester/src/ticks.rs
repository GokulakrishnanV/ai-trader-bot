//! Loads recorded ticks for replay: archiver `.csv.gz`/`.csv` files and the
//! live SQLite `ticks` table, merged into one chronological series.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use bot_core::clock::Timestamp;
use bot_core::market::{Pair, Tick};
use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use std::str::FromStr;

/// Parses archiver CSV (`pair,price,timestamp_secs` with a header row).
///
/// # Arguments
/// * `reader` — decompressed CSV bytes.
/// * `pair` — label applied to every tick; archived labels are ignored because
///   older builds wrote a placeholder (`TOKEN0/TOKEN1`).
/// * `multiplier` — scales each stored price into quote-per-base units. Use `1`
///   for current recordings; legacy recordings stored the raw pool ratio and
///   need `10^(base_decimals − quote_decimals)` (e.g. `10^12` for WETH/USDC).
///
/// # Errors
/// If a row is not three fields, or its price/timestamp does not parse; the
/// error names the 1-based line.
pub fn parse_archive_csv(reader: impl Read, pair: &Pair, multiplier: Decimal) -> Result<Vec<Tick>> {
    csv::Reader::from_reader(reader)
        .records()
        .enumerate()
        .map(|(i, record)| {
            // Line 1 is the header, so record i sits on line i + 2.
            let line = i + 2;
            let parse = || -> Result<Tick> {
                let record = record?;
                if record.len() != 3 {
                    bail!("expected 3 fields, found {}", record.len());
                }
                let price = parse_price(&record[1])?
                    .checked_mul(multiplier)
                    .context("price overflows after scaling")?;
                Ok(Tick {
                    pair: pair.clone(),
                    price,
                    ts: parse_secs(&record[2])?,
                })
            };
            parse().with_context(|| format!("line {line}"))
        })
        .collect()
}

/// Accepts plain decimals and the scientific notation older builds could emit.
fn parse_price(text: &str) -> Result<Decimal> {
    Decimal::from_str(text)
        .or_else(|_| Decimal::from_scientific(text))
        .with_context(|| format!("price {text:?} is not a number"))
}

fn parse_secs(text: &str) -> Result<Timestamp> {
    from_unix_secs(
        text.parse()
            .with_context(|| format!("timestamp {text:?} is not an integer"))?,
    )
}

fn from_unix_secs(secs: i64) -> Result<Timestamp> {
    let utc = Utc
        .timestamp_opt(secs, 0)
        .single()
        .with_context(|| format!("timestamp {secs} out of range"))?;
    Ok(Timestamp::from_utc(utc))
}

/// Loads every archive at `paths`: files directly, directories by their
/// `.csv.gz` and `.csv` entries. Gzip is detected by the `.gz` extension.
///
/// # Arguments
/// See [`parse_archive_csv`] for `pair` and `multiplier`.
///
/// # Errors
/// If a path cannot be read or any file fails to parse; the error names the file.
pub fn load_archives(paths: &[PathBuf], pair: &Pair, multiplier: Decimal) -> Result<Vec<Tick>> {
    let mut ticks = Vec::new();
    for file in expand_paths(paths)? {
        let handle =
            std::fs::File::open(&file).with_context(|| format!("opening {}", file.display()))?;
        let parsed = if file.extension().is_some_and(|e| e == "gz") {
            parse_archive_csv(flate2::read::GzDecoder::new(handle), pair, multiplier)
        } else {
            parse_archive_csv(handle, pair, multiplier)
        };
        ticks.extend(parsed.with_context(|| format!("reading {}", file.display()))?);
    }
    Ok(ticks)
}

fn expand_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(path)
                .with_context(|| format!("listing {}", path.display()))?
                .map(|entry| entry.map(|e| e.path()))
                .collect::<std::io::Result<_>>()?;
            entries.retain(|p| is_archive(p));
            entries.sort();
            files.extend(entries);
        } else {
            files.push(path.clone());
        }
    }
    Ok(files)
}

fn is_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    // "._*" files are macOS resource forks copied alongside real archives.
    !name.starts_with("._") && (name.ends_with(".csv.gz") || name.ends_with(".csv"))
}

/// Loads the live bot's SQLite `ticks` table. Stored pair labels are ignored
/// for the same reason as in [`parse_archive_csv`].
///
/// # Errors
/// If the database cannot be opened or a row fails to parse.
pub async fn load_db_ticks(db_url: &str, pair: &Pair, multiplier: Decimal) -> Result<Vec<Tick>> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(db_url)
        .await
        .with_context(|| format!("opening {db_url}"))?;
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT price, timestamp_secs FROM ticks ORDER BY timestamp_secs, id")
            .fetch_all(&pool)
            .await?;
    rows.into_iter()
        .map(|(price, secs)| {
            let price = parse_price(&price)?
                .checked_mul(multiplier)
                .context("price overflows after scaling")?;
            Ok(Tick {
                pair: pair.clone(),
                price,
                ts: from_unix_secs(secs)?,
            })
        })
        .collect()
}

/// Parses Binance spot kline CSV (no header; `open_time, open, high, low,
/// close, volume, close_time, ...`) of any interval into four ticks per
/// candle, so intra-candle extremes reach the stop-loss check rather than only closes.
///
/// Tick order follows the usual OHLC path assumption: a rising candle
/// (close ≥ open) is taken to dip before it rallies (O, L, H, C); a falling
/// candle to rally before it dips (O, H, L, C). Ticks sit at the start, one
/// third, and two thirds of the candle, and one second before it ends, so the
/// close is the candle's last tick.
///
/// # Arguments
/// * `reader` — kline CSV bytes. Times may be in milliseconds (files before
///   2025) or microseconds (2025 onward).
/// * `pair` — label for every tick. Prices are already quote-per-base.
///
/// # Errors
/// If a row has fewer than 7 fields or a field does not parse; names the line.
pub fn parse_binance_klines(reader: impl Read, pair: &Pair) -> Result<Vec<Tick>> {
    let mut ticks = Vec::new();
    let mut csv = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(reader);
    for (i, record) in csv.records().enumerate() {
        let parse = || -> Result<[(i64, Decimal); 4]> {
            let record = record?;
            if record.len() < 7 {
                bail!("expected at least 7 fields, found {}", record.len());
            }
            let t0 = parse_binance_secs(&record[0])?;
            // close_time is the candle's last instant, so +1 s gives its length.
            let length = parse_binance_secs(&record[6])? + 1 - t0;
            if length <= 0 {
                bail!("close_time precedes open_time");
            }
            let [open, high, low, close] = [1, 2, 3, 4].map(|i| parse_price(&record[i]));
            let (open, high, low, close) = (open?, high?, low?, close?);
            let (second, third) = if close >= open {
                (low, high)
            } else {
                (high, low)
            };
            Ok([
                (t0, open),
                (t0 + length / 3, second),
                (t0 + 2 * length / 3, third),
                (t0 + length - 1, close),
            ])
        };
        for (secs, price) in parse().with_context(|| format!("line {}", i + 1))? {
            ticks.push(Tick {
                pair: pair.clone(),
                price,
                ts: from_unix_secs(secs)?,
            });
        }
    }
    Ok(ticks)
}

/// Converts a Binance timestamp to Unix seconds. Spot files switched from
/// milliseconds to microseconds in 2025; the magnitude tells them apart.
fn parse_binance_secs(text: &str) -> Result<i64> {
    let raw: i64 = text
        .parse()
        .with_context(|| format!("timestamp {text:?}"))?;
    Ok(if raw >= 100_000_000_000_000 {
        raw / 1_000_000
    } else {
        raw / 1_000
    })
}

/// Loads every Binance kline CSV at `paths` (files, or directories of `.csv`).
///
/// # Errors
/// If a path cannot be read or a file fails to parse; the error names the file.
pub fn load_klines(paths: &[PathBuf], pair: &Pair) -> Result<Vec<Tick>> {
    let mut ticks = Vec::new();
    for file in expand_paths(paths)? {
        let handle =
            std::fs::File::open(&file).with_context(|| format!("opening {}", file.display()))?;
        ticks.extend(
            parse_binance_klines(handle, pair)
                .with_context(|| format!("reading {}", file.display()))?,
        );
    }
    Ok(ticks)
}

/// Sorts ticks chronologically and drops exact duplicates (same instant and price),
/// which appear where archive files and the live database overlap.
pub fn merge_ticks(ticks: Vec<Tick>) -> Vec<Tick> {
    let mut seen = std::collections::HashSet::new();
    let mut unique: Vec<Tick> = ticks
        .into_iter()
        .filter(|t| seen.insert((t.ts.timestamp(), t.price)))
        .collect();
    // Stable sort: ticks within the same second keep their recorded order, so
    // a bar's close is the last price seen, not the highest.
    unique.sort_by_key(|t| t.ts);
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_utc(Utc.timestamp_opt(secs, 0).unwrap())
    }

    fn tick(price: Decimal, secs: i64) -> Tick {
        Tick {
            pair: Pair::new("WETH/USDC"),
            price,
            ts: at(secs),
        }
    }

    #[test]
    fn archive_rows_are_relabelled_and_scaled() {
        let csv = "pair,price,timestamp_secs\n\
                   TOKEN0/TOKEN1,0.000000002458,1788062714\n\
                   TOKEN0/TOKEN1,2.4591e-9,1788062720\n";
        let ticks = parse_archive_csv(csv.as_bytes(), &Pair::new("WETH/USDC"), dec!(1000000000000))
            .unwrap();
        assert_eq!(
            ticks,
            vec![tick(dec!(2458), 1788062714), tick(dec!(2459.1), 1788062720)]
        );
    }

    #[test]
    fn bad_rows_are_reported_with_their_line() {
        let csv = "pair,price,timestamp_secs\nWETH/USDC,2000,1\nWETH/USDC,oops,2\n";
        let err =
            parse_archive_csv(csv.as_bytes(), &Pair::new("WETH/USDC"), Decimal::ONE).unwrap_err();
        assert!(format!("{err:#}").contains("line 3"), "error was: {err:#}");
    }

    #[test]
    fn merge_sorts_and_drops_exact_duplicates_only() {
        let merged = merge_ticks(vec![
            tick(dec!(3), 30),
            tick(dec!(1), 10),
            tick(dec!(1), 10),
            tick(dec!(2), 10),
        ]);
        assert_eq!(
            merged,
            vec![tick(dec!(1), 10), tick(dec!(2), 10), tick(dec!(3), 30)]
        );
    }

    #[test]
    fn rising_kline_expands_to_open_low_high_close() {
        // 2026-08-01T00:00:00Z in microseconds.
        let csv = "1785542400000000,100,110,95,105,1,1785542459999999,0,0,0,0,0\n";
        let ticks = parse_binance_klines(csv.as_bytes(), &Pair::new("WETH/USDC")).unwrap();
        let t0 = 1_785_542_400;
        assert_eq!(
            ticks,
            vec![
                tick(dec!(100), t0),
                tick(dec!(95), t0 + 20),
                tick(dec!(110), t0 + 40),
                tick(dec!(105), t0 + 59)
            ]
        );
    }

    #[test]
    fn falling_kline_expands_to_open_high_low_close_and_accepts_milliseconds() {
        let csv = "1704067200000,100,104,90,92,1,1704067259999,0,0,0,0,0\n";
        let ticks = parse_binance_klines(csv.as_bytes(), &Pair::new("WETH/USDC")).unwrap();
        let t0 = 1_704_067_200;
        assert_eq!(
            ticks,
            vec![
                tick(dec!(100), t0),
                tick(dec!(104), t0 + 20),
                tick(dec!(90), t0 + 40),
                tick(dec!(92), t0 + 59)
            ]
        );
    }

    #[test]
    fn short_kline_rows_are_reported_with_their_line() {
        let csv = "1704067200000,100,104,90,92,1,1704067259999\n1704067260000,100\n";
        let err = parse_binance_klines(csv.as_bytes(), &Pair::new("WETH/USDC")).unwrap_err();
        assert!(format!("{err:#}").contains("line 2"), "error was: {err:#}");
    }

    #[test]
    fn daily_kline_spreads_ticks_across_the_day() {
        // 2024-01-01 daily candle in milliseconds: close_time is the last millisecond of the day.
        let csv = "1704067200000,100,110,95,105,1,1704153599999,0,0,0,0,0\n";
        let ticks = parse_binance_klines(csv.as_bytes(), &Pair::new("WETH/USDC")).unwrap();
        let t0 = 1_704_067_200;
        assert_eq!(
            ticks,
            vec![
                tick(dec!(100), t0),
                tick(dec!(95), t0 + 28_800),
                tick(dec!(110), t0 + 57_600),
                tick(dec!(105), t0 + 86_399)
            ]
        );
    }

    #[test]
    fn kline_rows_need_a_close_time() {
        let csv = "1704067200000,100,104,90,92\n";
        let err = parse_binance_klines(csv.as_bytes(), &Pair::new("WETH/USDC")).unwrap_err();
        assert!(format!("{err:#}").contains("line 1"), "error was: {err:#}");
    }
}
