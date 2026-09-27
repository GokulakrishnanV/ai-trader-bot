//! Training-data export for the AI engine: each closed 1-minute bar becomes a
//! row of [`signal::features::ai_features`] plus a label saying whether the
//! price was higher [`LABEL_HORIZON_BARS`] minutes later.

use bot_core::market::Tick;
use rust_decimal::Decimal;
use signal::features::{AI_LOOKBACK_BARS, ai_features};

/// Minutes ahead the label looks: the model predicts "higher in 15 minutes?".
pub const LABEL_HORIZON_BARS: usize = 15;

/// Continuous 1-minute closes from chronologically sorted ticks.
///
/// Empty minutes repeat the previous close with no cap, so index `i` is always
/// minute `first_minute + i`, which keeps each exported row's timestamp exact.
///
/// # Returns
/// `(first_minute, closes)` where `first_minute` is Unix seconds / 60 of the
/// first bar; `None` for no ticks.
pub fn minute_closes(ticks: &[Tick]) -> Option<(i64, Vec<Decimal>)> {
    let first_minute = ticks.first()?.ts.timestamp().div_euclid(60);
    let mut closes: Vec<Decimal> = Vec::new();
    for tick in ticks {
        let index = usize::try_from(tick.ts.timestamp().div_euclid(60) - first_minute).ok()?;
        if let Some(&last) = closes.last() {
            closes.resize(index.max(closes.len() - 1) + 1, last);
        } else {
            closes.push(tick.price);
        }
        closes[index] = tick.price;
    }
    Some((first_minute, closes))
}

/// One exported training row.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Index of the bar the features describe (its close is the "now" price).
    pub bar: usize,
    /// Model inputs, in [`signal::features::AI_FEATURE_NAMES`] order.
    pub features: [f64; 7],
    /// Whether the close `LABEL_HORIZON_BARS` bars later is strictly higher.
    pub up: bool,
}

/// Every bar with a full feature lookback behind it and a label horizon ahead.
///
/// # Arguments
/// * `closes` — continuous 1-minute closes, oldest first.
pub fn labelled_rows(closes: &[Decimal]) -> Vec<Row> {
    let last_labelled = closes.len().saturating_sub(LABEL_HORIZON_BARS);
    (AI_LOOKBACK_BARS - 1..last_labelled)
        .filter_map(|bar| {
            let features = ai_features(&closes[bar + 1 - AI_LOOKBACK_BARS..=bar])?;
            Some(Row {
                bar,
                features,
                up: closes[bar + LABEL_HORIZON_BARS] > closes[bar],
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::clock::Timestamp;
    use bot_core::market::Pair;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    fn tick(price: Decimal, secs: i64) -> Tick {
        Tick {
            pair: Pair::new("WETH/USDC"),
            price,
            ts: Timestamp::from_utc(Utc.timestamp_opt(secs, 0).unwrap()),
        }
    }

    #[test]
    fn minute_closes_take_the_last_tick_and_fill_gaps_without_limit() {
        let ticks = [
            tick(dec!(1), 600),
            tick(dec!(2), 630),
            tick(dec!(5), 60 * 10 + 60 * 300),
        ];
        let (first, closes) = minute_closes(&ticks).unwrap();
        assert_eq!(first, 10);
        assert_eq!(closes.len(), 301);
        assert_eq!(
            (closes[0], closes[150], closes[300]),
            (dec!(2), dec!(2), dec!(5))
        );
    }

    #[test]
    fn rows_need_a_full_lookback_and_a_full_horizon() {
        let closes: Vec<Decimal> = (0..(AI_LOOKBACK_BARS + LABEL_HORIZON_BARS + 3) as i64)
            .map(|i| dec!(100) + Decimal::from(i % 5))
            .collect();
        let rows = labelled_rows(&closes);
        let bars: Vec<usize> = rows.iter().map(|r| r.bar).collect();
        let first = AI_LOOKBACK_BARS - 1;
        assert_eq!(bars, (first..first + 4).collect::<Vec<_>>());
        for r in &rows {
            assert_eq!(r.up, closes[r.bar + LABEL_HORIZON_BARS] > closes[r.bar]);
            assert_eq!(Some(r.features), ai_features(&closes[..=r.bar]));
        }
    }
}
