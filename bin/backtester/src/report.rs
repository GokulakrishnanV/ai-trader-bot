//! Pure performance metrics for a finished backtest. No I/O: callers pass in
//! the equity curve and fills; everything here is arithmetic on them.

use executor::paper::{PaperTrade, TradeAction};
use rust_decimal::{Decimal, MathematicalOps};

/// Largest peak-to-trough fall of an equity curve.
///
/// # Arguments
/// * `equity` — portfolio value samples in quote units, oldest first.
///
/// # Returns
/// The worst drawdown as a positive percentage of the preceding peak
/// (e.g. `25` for a fall from 120 to 90); `0` for an empty or never-falling curve.
pub fn max_drawdown_pct(equity: &[Decimal]) -> Decimal {
    let mut peak = Decimal::ZERO;
    let mut worst = Decimal::ZERO;
    for &value in equity {
        peak = peak.max(value);
        if peak > Decimal::ZERO {
            worst = worst.max((peak - value) / peak * Decimal::ONE_HUNDRED);
        }
    }
    worst
}

/// Profit or loss of each completed buy→sell round trip, net of fees.
///
/// A buy spends all quote, so its cost is the quote spent including fee:
/// `amount × price / (1 − fee)`. A sell's proceeds are `amount × price × (1 − fee)`.
/// A position still open at the end is not a completed round trip.
///
/// # Arguments
/// * `trades` — fills, oldest first.
/// * `fee` — fee fraction per fill (e.g. `0.003`).
///
/// # Returns
/// One PnL per round trip, in quote units.
pub fn round_trip_pnls(trades: &[PaperTrade], fee: Decimal) -> Vec<Decimal> {
    let mut open_cost: Option<Decimal> = None;
    let mut pnls = Vec::new();
    for trade in trades {
        match trade.action {
            TradeAction::Buy => open_cost = Some(quote_spent(trade, fee)),
            TradeAction::Sell | TradeAction::StopLossSell | TradeAction::DrawdownSell => {
                if let Some(cost) = open_cost.take() {
                    pnls.push(trade.amount * trade.price * (Decimal::ONE - fee) - cost);
                }
            }
        }
    }
    pnls
}

/// Quote spent by a buy, fee included: the base received was reduced by `fee`.
fn quote_spent(buy: &PaperTrade, fee: Decimal) -> Decimal {
    buy.amount * buy.price / (Decimal::ONE - fee)
}

/// Total simulated fees across all fills.
///
/// # Returns
/// Fees in quote units: `quote_spent × fee` per buy and `amount × price × fee` per sell.
pub fn fees_paid(trades: &[PaperTrade], fee: Decimal) -> Decimal {
    trades
        .iter()
        .map(|t| match t.action {
            TradeAction::Buy => quote_spent(t, fee) * fee,
            TradeAction::Sell | TradeAction::StopLossSell | TradeAction::DrawdownSell => {
                t.amount * t.price * fee
            }
        })
        .sum()
}

/// Return of the passive benchmark: buy with everything at the first price,
/// pay one fee, and hold to the last price (marked to market, like the strategy).
///
/// # Returns
/// Percentage return, e.g. `4.7` for +4.7%.
pub fn buy_and_hold_return_pct(first_price: Decimal, last_price: Decimal, fee: Decimal) -> Decimal {
    ((Decimal::ONE - fee) * last_price / first_price - Decimal::ONE) * Decimal::ONE_HUNDRED
}

/// Days in a year; crypto trades every day, so no trading-day adjustment.
const DAYS_PER_YEAR: u32 = 365;

/// Annualized Sharpe ratio from daily equity (risk-free rate taken as zero).
///
/// Daily sampling is the market convention and works for any bar length,
/// from 1-minute to daily candles.
///
/// # Arguments
/// * `daily_equity` — portfolio value at the end of each UTC day, quote units.
///
/// # Returns
/// `mean(r) / stdev(r) × √365` over daily returns `r`, dimensionless;
/// `None` with fewer than two returns or zero volatility (e.g. never traded).
pub fn annualized_sharpe(daily_equity: &[Decimal]) -> Option<Decimal> {
    let returns: Vec<Decimal> = daily_equity
        .windows(2)
        .map(|w| w[1].checked_div(w[0]).map(|ratio| ratio - Decimal::ONE))
        .collect::<Option<_>>()?;
    if returns.len() < 2 {
        return None;
    }
    let n = Decimal::from(returns.len());
    let mean = returns.iter().sum::<Decimal>() / n;
    // Sample variance (n − 1): the returns are a sample of the strategy's behaviour.
    let variance = returns
        .iter()
        .map(|r| (r - mean) * (r - mean))
        .sum::<Decimal>()
        / (n - Decimal::ONE);
    let stdev = variance.sqrt()?;
    if stdev.is_zero() {
        return None;
    }
    Some(mean / stdev * Decimal::from(DAYS_PER_YEAR).sqrt()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::clock::Timestamp;
    use chrono::{TimeZone, Utc};
    use rust_decimal_macros::dec;

    fn fill(action: TradeAction, price: Decimal, amount: Decimal) -> PaperTrade {
        PaperTrade {
            action,
            price,
            amount,
            ts: Timestamp::from_utc(Utc.timestamp_opt(0, 0).unwrap()),
        }
    }

    #[test]
    fn drawdown_measures_worst_fall_from_a_prior_peak() {
        let curve = [dec!(100), dec!(120), dec!(90), dec!(130), dec!(117)];
        assert_eq!(max_drawdown_pct(&curve), dec!(25));
    }

    #[test]
    fn drawdown_is_zero_for_rising_or_empty_curves() {
        assert_eq!(max_drawdown_pct(&[dec!(1), dec!(2), dec!(3)]), dec!(0));
        assert_eq!(max_drawdown_pct(&[]), dec!(0));
    }

    #[test]
    fn round_trip_pnl_nets_both_fees() {
        let fee = dec!(0.002);
        let trades = [
            fill(TradeAction::Buy, dec!(2000), dec!(0.499)), // cost 0.499×2000/0.998 = 1000
            fill(TradeAction::Sell, dec!(2200), dec!(0.499)), // proceeds 0.499×2200×0.998 = 1095.6044
        ];
        assert_eq!(round_trip_pnls(&trades, fee), vec![dec!(95.6044)]);
    }

    #[test]
    fn forced_exits_close_round_trips_and_open_positions_do_not_count() {
        let fee = dec!(0);
        let trades = [
            fill(TradeAction::Buy, dec!(100), dec!(1)),
            fill(TradeAction::StopLossSell, dec!(90), dec!(1)),
            fill(TradeAction::Buy, dec!(80), dec!(1)),
        ];
        assert_eq!(round_trip_pnls(&trades, fee), vec![dec!(-10)]);
    }

    #[test]
    fn fees_sum_buy_and_sell_legs() {
        let fee = dec!(0.002);
        let trades = [
            fill(TradeAction::Buy, dec!(2000), dec!(0.499)), // 1000 spent → 2 fee
            fill(TradeAction::Sell, dec!(2200), dec!(0.499)), // 1097.8 gross → 2.1956 fee
        ];
        assert_eq!(fees_paid(&trades, fee), dec!(4.1956));
    }

    #[test]
    fn buy_and_hold_pays_one_fee() {
        assert_eq!(
            buy_and_hold_return_pct(dec!(2000), dec!(2200), dec!(0.003)),
            dec!(9.67)
        );
    }

    #[test]
    fn sharpe_of_steady_gains_with_noise_is_positive() {
        let curve = [dec!(100), dec!(101), dec!(101.5), dec!(102.5), dec!(103)];
        let s = annualized_sharpe(&curve).unwrap();
        assert!(s > dec!(0), "expected positive Sharpe, got {s}");
    }

    #[test]
    fn sharpe_is_undefined_without_volatility_or_data() {
        assert_eq!(annualized_sharpe(&[dec!(100), dec!(100), dec!(100)]), None);
        assert_eq!(annualized_sharpe(&[dec!(100), dec!(101)]), None);
    }

    #[test]
    fn sharpe_annualizes_daily_returns_with_365_days() {
        // Daily returns +1%, 0%, +1%, 0%: mean 0.5%, sample stdev 0.5%·√(4/3).
        let curve = [dec!(100), dec!(101), dec!(101), dec!(102.01), dec!(102.01)];
        let expected = (0.75f64).sqrt() * 365f64.sqrt();
        let s: f64 = annualized_sharpe(&curve).unwrap().try_into().unwrap();
        assert!((s - expected).abs() < 1e-6, "got {s}, expected {expected}");
    }
}
