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
                Ok(Tick { pair: pair.clone(), price, ts: parse_secs(&record[2])? })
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
    from_unix_secs(text.parse().with_context(|| format!("timestamp {text:?} is not an integer"))?)
}

fn from_unix_secs(secs: i64) -> Result<Timestamp> {
    let utc = Utc.timestamp_opt(secs, 0).single().with_context(|| format!("timestamp {secs} out of range"))?;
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
        let handle = std::fs::File::open(&file).with_context(|| format!("opening {}", file.display()))?;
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
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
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
    let rows: Vec<(String, i64)> = sqlx::query_as("SELECT price, timestamp_secs FROM ticks ORDER BY timestamp_secs, id")
        .fetch_all(&pool)
        .await?;
    rows.into_iter()
        .map(|(price, secs)| {
            let price = parse_price(&price)?.checked_mul(multiplier).context("price overflows after scaling")?;
            Ok(Tick { pair: pair.clone(), price, ts: from_unix_secs(secs)? })
        })
        .collect()
}

/// Sorts ticks chronologically and drops exact duplicates (same instant and price),
/// which appear where archive files and the live database overlap.
pub fn merge_ticks(ticks: Vec<Tick>) -> Vec<Tick> {
    let mut seen = std::collections::HashSet::new();
    let mut unique: Vec<Tick> = ticks.into_iter().filter(|t| seen.insert((t.ts.timestamp(), t.price))).collect();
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
        Tick { pair: Pair::new("WETH/USDC"), price, ts: at(secs) }
    }

    #[test]
    fn archive_rows_are_relabelled_and_scaled() {
        let csv = "pair,price,timestamp_secs\n\
                   TOKEN0/TOKEN1,0.000000002458,1788062714\n\
                   TOKEN0/TOKEN1,2.4591e-9,1788062720\n";
        let ticks = parse_archive_csv(csv.as_bytes(), &Pair::new("WETH/USDC"), dec!(1000000000000)).unwrap();
        assert_eq!(ticks, vec![tick(dec!(2458), 1788062714), tick(dec!(2459.1), 1788062720)]);
    }

    #[test]
    fn bad_rows_are_reported_with_their_line() {
        let csv = "pair,price,timestamp_secs\nWETH/USDC,2000,1\nWETH/USDC,oops,2\n";
        let err = parse_archive_csv(csv.as_bytes(), &Pair::new("WETH/USDC"), Decimal::ONE).unwrap_err();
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
        assert_eq!(merged, vec![tick(dec!(1), 10), tick(dec!(2), 10), tick(dec!(3), 30)]);
    }
}
