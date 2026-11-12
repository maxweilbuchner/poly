//! Turns an approved intent into a fill. The paper broker fills against the
//! live order book — never a chart or midpoint price, which reads ~0.50 on
//! an empty book — and charges the market's real taker fee, so a paper trail
//! only records trades that could have happened.

use std::collections::HashMap;

use crate::client::PolyClient;
use crate::engine::strategy::Intent;
use crate::types::{OrderBook, OrderType, PriceLevel, Side};

/// Exchange minimums (CLAUDE.md "Key Constraints").
const MIN_SHARES: f64 = 5.0;
const MIN_NOTIONAL_USD: f64 = 1.0;

/// Fee rate assumed when a market's schedule can't be read: the highest
/// published non-crypto taker rate, so a failed lookup never flatters PnL.
const FALLBACK_FEE_RATE: f64 = 0.05;

#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    /// Size-weighted average price over the levels taken.
    pub price: f64,
    pub size: f64,
    pub fee: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Execution {
    Filled(Fill),
    Partial(Fill),
    /// Nothing fillable inside the limit; the reason says what the book had.
    Unfilled(String),
    /// The order itself is not acceptable.
    Rejected(String),
}

/// Takes liquidity from `book` up to `size` shares without crossing `limit`.
/// Returns the fill at `fee_rate`, or `None` when no level is inside the
/// limit.
pub fn walk_book(
    book: &OrderBook,
    side: Side,
    limit: f64,
    size: f64,
    fee_rate: f64,
) -> Option<Fill> {
    let levels: &[PriceLevel] = match side {
        Side::Buy => &book.asks,
        Side::Sell => &book.bids,
    };
    let mut filled = 0.0;
    let mut notional = 0.0;
    let mut fee = 0.0;
    for level in levels {
        let inside = match side {
            Side::Buy => level.price <= limit + 1e-9,
            Side::Sell => level.price >= limit - 1e-9,
        };
        if !inside || filled >= size {
            break;
        }
        let take = level.size.min(size - filled);
        filled += take;
        notional += take * level.price;
        fee += take * fee_rate * level.price * (1.0 - level.price);
    }
    (filled > 0.0).then(|| Fill {
        price: notional / filled,
        size: filled,
        fee,
    })
}

#[derive(Default)]
pub struct PaperBroker {
    /// Taker fee rate per condition id, read once per run.
    fee_rates: HashMap<String, f64>,
}

impl PaperBroker {
    async fn fee_rate(&mut self, client: &PolyClient, condition_id: &str) -> f64 {
        if let Some(rate) = self.fee_rates.get(condition_id) {
            return *rate;
        }
        let rate = match client.get_taker_fee_rate(condition_id).await {
            Ok(Some(rate)) => rate,
            Ok(None) | Err(_) => {
                tracing::warn!(
                    "engine: no fee schedule for {condition_id}, assuming {FALLBACK_FEE_RATE}"
                );
                // Not cached: the next order asks again.
                return FALLBACK_FEE_RATE;
            }
        };
        self.fee_rates.insert(condition_id.to_string(), rate);
        rate
    }

    /// Fills `intent` on paper. `held` is the shares of the token the
    /// strategy holds, which bounds a sell.
    pub async fn execute(&mut self, client: &PolyClient, intent: &Intent, held: f64) -> Execution {
        if intent.order_type == OrderType::Gtc {
            return Execution::Rejected("resting orders are not supported yet".into());
        }
        if intent.size < MIN_SHARES {
            return Execution::Rejected(format!(
                "size {} is below the {MIN_SHARES}-share minimum",
                intent.size
            ));
        }
        if intent.side == Side::Sell && intent.size > held + 1e-9 {
            return Execution::Rejected(format!(
                "sell of {} exceeds the {held} shares held",
                intent.size
            ));
        }
        let book = match client.get_order_book(&intent.token_id).await {
            Ok(book) => book,
            Err(e) => return Execution::Unfilled(format!("order book unavailable: {e}")),
        };
        let fee_rate = self.fee_rate(client, &intent.condition_id).await;
        let Some(fill) = walk_book(
            &book,
            intent.side,
            intent.limit_price,
            intent.size,
            fee_rate,
        ) else {
            return Execution::Unfilled(format!(
                "nothing on the book inside {}",
                intent.limit_price
            ));
        };
        let complete = fill.size >= intent.size - 1e-9;
        if !complete && intent.order_type == OrderType::Fok {
            return Execution::Unfilled(format!(
                "book has {:.2} of {} shares inside {}",
                fill.size, intent.size, intent.limit_price
            ));
        }
        if fill.size < MIN_SHARES || fill.size * fill.price < MIN_NOTIONAL_USD {
            return Execution::Unfilled(format!(
                "fillable {:.2} shares (${:.2}) is below the exchange minimum",
                fill.size,
                fill.size * fill.price
            ));
        }
        if complete {
            Execution::Filled(fill)
        } else {
            Execution::Partial(fill)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> OrderBook {
        let level = |price, size| PriceLevel { price, size };
        OrderBook {
            token_id: "tok".into(),
            bids: vec![level(0.78, 10.0), level(0.75, 40.0)],
            asks: vec![level(0.80, 10.0), level(0.82, 20.0), level(0.90, 100.0)],
        }
    }

    #[test]
    fn a_buy_walks_the_asks_up_to_its_limit() {
        let fill = walk_book(&book(), Side::Buy, 0.82, 25.0, 0.0).unwrap();
        assert_eq!(fill.size, 25.0);
        // 10 @ 0.80 + 15 @ 0.82
        assert!((fill.price - (8.0 + 12.3) / 25.0).abs() < 1e-12);
    }

    #[test]
    fn a_buy_stops_at_the_limit_even_when_short() {
        let fill = walk_book(&book(), Side::Buy, 0.82, 50.0, 0.0).unwrap();
        assert_eq!(fill.size, 30.0);
        assert!(walk_book(&book(), Side::Buy, 0.79, 5.0, 0.0).is_none());
    }

    #[test]
    fn a_sell_walks_the_bids_down_to_its_limit() {
        let fill = walk_book(&book(), Side::Sell, 0.75, 20.0, 0.0).unwrap();
        assert_eq!(fill.size, 20.0);
        assert!((fill.price - (7.8 + 7.5) / 20.0).abs() < 1e-12);
        assert!(walk_book(&book(), Side::Sell, 0.79, 5.0, 0.0).is_none());
    }

    #[test]
    fn the_fee_is_charged_per_level_on_the_bell_curve() {
        let fill = walk_book(&book(), Side::Buy, 0.82, 25.0, 0.05).unwrap();
        let expected = 10.0 * 0.05 * 0.80 * 0.20 + 15.0 * 0.05 * 0.82 * 0.18;
        assert!((fill.fee - expected).abs() < 1e-12);
    }
}
