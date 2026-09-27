//! Plain-language rendering of a [`Signal`]: what to do and why, written for
//! an operator who does not read indicator values fluently.

use bot_core::market::TradeRecommendation;
use chrono::TimeDelta;
use rust_decimal::Decimal;
use signal::engine::{Signal, SignalReason};

/// Renders a signal as two plain-text lines: the action, then the reason.
///
/// Shared by every channel so Telegram, email, and the file log explain a
/// signal identically. Contains no markup; channels add their own.
///
/// # Arguments
/// * `signal` — the fired signal.
///
/// # Returns
/// Text such as `"BUY WETH/USDC at 2451.23\nWhy: ..."`. Prices are
/// quote-per-base, rounded to 6 dp with trailing zeros removed.
pub fn describe_signal(signal: &Signal) -> String {
    let action = match signal.recommendation {
        TradeRecommendation::Buy => "BUY",
        TradeRecommendation::Sell => "SELL",
    };
    format!(
        "{action} {} at {}\nWhy: {}",
        signal.pair.0,
        display_price(signal.price),
        explain(signal)
    )
}

/// The reason line, phrased from the engine's evidence.
fn explain(signal: &Signal) -> String {
    let is_buy = signal.recommendation == TradeRecommendation::Buy;
    match signal.reason {
        SignalReason::Momentum {
            rsi,
            macd_histogram,
            rsi_threshold,
        } => {
            let (zone, direction) = if is_buy {
                (format!("oversold (below {rsi_threshold})"), "up")
            } else {
                (format!("overbought (above {rsi_threshold})"), "down")
            };
            format!(
                "RSI {} is {zone} and MACD histogram {} shows momentum turning {direction}.",
                rsi.round_dp(1),
                signed(display_price(macd_histogram))
            )
        }
        SignalReason::TwapDeviation {
            twap,
            deviation_pct,
            span,
        } => {
            let side = if deviation_pct.is_sign_negative() {
                "below"
            } else {
                "above"
            };
            format!(
                "price is {}% {side} its {} average of {}.",
                deviation_pct.abs().normalize(),
                span_label(span),
                display_price(twap)
            )
        }
        SignalReason::TrendCross { average, span } => {
            let (side, trend) = if is_buy {
                ("above", "an uptrend")
            } else {
                ("below", "a downtrend")
            };
            format!(
                "price closed {side} its {} average of {}, signalling {trend}.",
                span_label(span),
                display_price(average)
            )
        }
        SignalReason::Model { prob_up: Some(p) } => format!(
            "model gives a {}% chance the price rises over its forecast horizon.",
            (p * Decimal::ONE_HUNDRED).round_dp(1).normalize()
        ),
        SignalReason::Model { prob_up: None } => format!(
            "model predicts the price {} over its forecast horizon.",
            if is_buy { "rises" } else { "falls" }
        ),
    }
}

/// Rounds a quote-per-base price to 6 dp and drops trailing zeros.
fn display_price(price: Decimal) -> Decimal {
    price.round_dp(6).normalize()
}

/// Prefixes non-negative values with `+` so direction reads at a glance.
fn signed(value: Decimal) -> String {
    if value.is_sign_negative() {
        value.to_string()
    } else {
        format!("+{value}")
    }
}

/// Renders a window length in its largest whole unit: `50-day`, `6-hour`,
/// `30-minute`, or `45-second`.
fn span_label(span: TimeDelta) -> String {
    let secs = span.num_seconds();
    match secs {
        s if s >= 86_400 && s % 86_400 == 0 => format!("{}-day", s / 86_400),
        s if s >= 3_600 && s % 3_600 == 0 => format!("{}-hour", s / 3_600),
        s if s >= 60 => format!("{}-minute", s / 60),
        s => format!("{s}-second"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::market::Pair;
    use rust_decimal_macros::dec;

    fn signal(recommendation: TradeRecommendation, reason: SignalReason) -> Signal {
        Signal {
            pair: Pair::new("WETH/USDC"),
            price: dec!(2451.2300001),
            recommendation,
            reason,
        }
    }

    #[test]
    fn momentum_buy_explains_oversold_and_rising_momentum() {
        let text = describe_signal(&signal(
            TradeRecommendation::Buy,
            SignalReason::Momentum {
                rsi: dec!(27.4321),
                macd_histogram: dec!(0.82),
                rsi_threshold: 30,
            },
        ));
        assert_eq!(
            text,
            "BUY WETH/USDC at 2451.23\n\
             Why: RSI 27.4 is oversold (below 30) and MACD histogram +0.82 shows momentum turning up."
        );
    }

    #[test]
    fn momentum_sell_explains_overbought_and_falling_momentum() {
        let text = describe_signal(&signal(
            TradeRecommendation::Sell,
            SignalReason::Momentum {
                rsi: dec!(74.06),
                macd_histogram: dec!(-0.5100),
                rsi_threshold: 70,
            },
        ));
        assert_eq!(
            text,
            "SELL WETH/USDC at 2451.23\n\
             Why: RSI 74.1 is overbought (above 70) and MACD histogram -0.51 shows momentum turning down."
        );
    }

    #[test]
    fn twap_explains_deviation_from_average() {
        let text = describe_signal(&signal(
            TradeRecommendation::Sell,
            SignalReason::TwapDeviation {
                twap: dec!(2334.5),
                deviation_pct: dec!(5.0000),
                span: TimeDelta::minutes(30),
            },
        ));
        assert_eq!(
            text,
            "SELL WETH/USDC at 2451.23\n\
             Why: price is 5% above its 30-minute average of 2334.5."
        );
    }

    #[test]
    fn model_explains_probability() {
        let text = describe_signal(&signal(
            TradeRecommendation::Buy,
            SignalReason::Model {
                prob_up: Some(dec!(0.7234)),
            },
        ));
        assert_eq!(
            text,
            "BUY WETH/USDC at 2451.23\n\
             Why: model gives a 72.3% chance the price rises over its forecast horizon."
        );
    }

    #[test]
    fn model_without_probability_explains_label() {
        let text = describe_signal(&signal(
            TradeRecommendation::Sell,
            SignalReason::Model { prob_up: None },
        ));
        assert_eq!(
            text,
            "SELL WETH/USDC at 2451.23\n\
             Why: model predicts the price falls over its forecast horizon."
        );
    }

    #[test]
    fn trend_cross_explains_the_average_in_days() {
        let text = describe_signal(&signal(
            TradeRecommendation::Buy,
            SignalReason::TrendCross {
                average: dec!(2300.5),
                span: TimeDelta::days(50),
            },
        ));
        assert_eq!(
            text,
            "BUY WETH/USDC at 2451.23\n\
             Why: price closed above its 50-day average of 2300.5, signalling an uptrend."
        );
        let text = describe_signal(&signal(
            TradeRecommendation::Sell,
            SignalReason::TrendCross {
                average: dec!(2500),
                span: TimeDelta::hours(6),
            },
        ));
        assert!(
            text.ends_with(
                "Why: price closed below its 6-hour average of 2500, signalling a downtrend."
            ),
            "{text}"
        );
    }
}
