//! Turns an approved intent into a fill. On paper it fills against the live
//! order book — never a chart or midpoint price, which reads ~0.50 on an
//! empty book — and charges the market's real taker fee, so a paper trail
//! only records trades that could have happened. Live, it places the order
//! on the exchange and reads back what matched.
//!
//! A GTC order rests. On paper it takes what the book offers inside its
//! limit on the way in, and the rest fills later, when the market's real
//! trades print through its price ([`tape_fill`]). Live it goes to the
//! exchange with an expiry ([`LIVE_REST_SECS`]), so a quote the engine stops
//! looking after — because it stopped — leaves the book on its own.

use std::collections::HashMap;

use crate::client::PolyClient;
use crate::engine::ledger::RestingOrder;
use crate::engine::strategy::Intent;
use crate::engine::Mode;
use crate::error::AppError;
use crate::types::{
    Exchange, OrderBook, OrderStatus, OrderType, PlaceOrderParams, PriceLevel, Side, Trade,
};

/// Exchange minimums (CLAUDE.md "Key Constraints").
const MIN_SHARES: f64 = 5.0;
const MIN_NOTIONAL_USD: f64 = 1.0;

/// Fee rate assumed when a market's schedule can't be read: the highest
/// published non-crypto taker rate, so a failed lookup never flatters PnL.
pub const FALLBACK_FEE_RATE: f64 = 0.05;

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
    /// A live order may or may not be on the exchange. Never retried: the
    /// engine takes the strategy off live trading instead.
    Unknown(String),
    /// A GTC order now on the book, after taking the fill (if any) the book
    /// offered inside its limit, with the exchange's order id when live.
    Resting(Option<Fill>, Option<String>),
}

/// How much of resting `order` the market's `trades` filled since its tape
/// mark, and the new mark.
///
/// A buy fills on prints strictly below its price and a sell on prints
/// strictly above: only a trade *through* the level proves the level traded,
/// whatever our place in its queue. With `at_touch`, a print at the order's
/// own price fills it too — the reading in which we were first in the queue,
/// for a strategy whose fills are its cost. A print on the market's other
/// outcome counts at one minus its price — a taker buying No at 0.45 sells
/// Yes at 0.55.
pub fn tape_fill(order: &RestingOrder, trades: &[Trade], at_touch: bool) -> (f64, i64) {
    // How far a print may be from the price and still count.
    let reach = if at_touch { 1e-9 } else { -1e-9 };
    let mut through = 0.0;
    let mut mark = order.tape_ts;
    for t in trades {
        let ts = t.timestamp as i64;
        if ts <= order.tape_ts {
            continue;
        }
        mark = mark.max(ts);
        let price = if t.token_id == order.token_id {
            t.price
        } else {
            1.0 - t.price
        };
        let is_through = match order.side {
            Side::Buy => price < order.price + reach,
            Side::Sell => price > order.price - reach,
        };
        if is_through {
            through += t.size;
        }
    }
    (through.min(order.remaining()), mark)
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

/// How long a live order gets to report its fill before its fate counts as
/// unknown. FOK and IOC orders match or die at once.
const FILL_POLLS: u32 = 5;
const FILL_POLL_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Default)]
pub struct Broker {
    /// Taker fee rate per condition id, read once per run.
    fee_rates: HashMap<String, f64>,
}

impl Broker {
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

    /// Executes `intent` on paper or on the exchange. `held` is the shares
    /// of the token the strategy can still sell in that mode: what it holds,
    /// less what already rests for sale.
    pub async fn execute(
        &mut self,
        client: &PolyClient,
        mode: Mode,
        intent: &Intent,
        held: f64,
    ) -> Execution {
        let resting = intent.order_type == OrderType::Gtc;
        if resting && intent.size * intent.limit_price < MIN_NOTIONAL_USD {
            return Execution::Rejected(format!(
                "order ${:.2} is below the ${MIN_NOTIONAL_USD:.0} minimum",
                intent.size * intent.limit_price
            ));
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
        if resting && mode == Mode::Live {
            let fee_rate = self.fee_rate(client, &intent.condition_id).await;
            return place_resting(client, intent, fee_rate).await;
        }
        if resting {
            let fee_rate = self.fee_rate(client, &intent.condition_id).await;
            // Without a book to cross, the whole order rests.
            let taken = match client.get_order_book(&intent.token_id).await {
                Ok(book) => walk_book(
                    &book,
                    intent.side,
                    intent.limit_price,
                    intent.size,
                    fee_rate,
                ),
                Err(_) => None,
            };
            return match taken {
                Some(fill) if fill.size >= intent.size - 1e-9 => Execution::Filled(fill),
                // Too little left to be an order of its own.
                Some(fill) if intent.size - fill.size < MIN_SHARES => Execution::Partial(fill),
                taken => Execution::Resting(taken, None),
            };
        }
        let fee_rate = self.fee_rate(client, &intent.condition_id).await;
        if mode == Mode::Live {
            return place_live(client, intent, fee_rate).await;
        }
        let book = match client.get_order_book(&intent.token_id).await {
            Ok(book) => book,
            Err(e) => return Execution::Unfilled(format!("order book unavailable: {e}")),
        };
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

/// How long a live resting order lasts on the exchange. The engine renews
/// a quote it still wants once the exchange has let it expire; one it left
/// behind by stopping is gone within the hour.
pub const LIVE_REST_SECS: u64 = 3600;

/// The exchange ignores the last minute of an order's life: an expiry must
/// lie this much past the time wanted.
const EXPIRY_GRACE_SECS: u64 = 60;

/// Places resting `intent` on the exchange and reports what matched on the
/// way in, booked at the limit with the schedule's fee like a taker fill.
/// What matches later is read from the order's status
/// (`engine::sync_live`).
async fn place_resting(client: &PolyClient, intent: &Intent, fee_rate: f64) -> Execution {
    let exchange = client
        .get_exchange(&intent.token_id)
        .await
        .unwrap_or(Exchange::Ctf);
    let now = chrono::Utc::now().timestamp() as u64;
    let params = PlaceOrderParams {
        token_id: intent.token_id.clone(),
        price: intent.limit_price,
        size: (intent.size * 100.0).floor() / 100.0,
        side: intent.side,
        order_type: OrderType::Gtc,
        expiry: Some(now + LIVE_REST_SECS + EXPIRY_GRACE_SECS),
        exchange,
    };
    let order_id = match client.place_order(&params).await {
        Ok(id) => id,
        Err(e @ (AppError::Api { .. } | AppError::Auth(_))) => {
            return Execution::Rejected(e.to_string())
        }
        Err(e) => return Execution::Unknown(format!("order may have been placed: {e}")),
    };
    // One look: a quote that crossed the book matched at once. If the look
    // fails, later status reads book it, as a maker fill.
    let matched = match client.get_order_status(&order_id).await {
        Ok(Some(status)) => status.size_matched,
        _ => 0.0,
    };
    let taken = (matched > 0.0).then_some(Fill {
        price: params.price,
        size: matched,
        fee: matched * fee_rate * params.price * (1.0 - params.price),
    });
    match taken {
        Some(fill) if fill.size >= params.size - 1e-9 => Execution::Filled(fill),
        taken => Execution::Resting(taken, Some(order_id)),
    }
}

/// Places `intent` on the exchange and reports what matched.
///
/// The exchange does not return a fill price, so the fill is booked at the
/// limit — the worst price the order could have had — and the fee is the
/// schedule's fee at that price.
async fn place_live(client: &PolyClient, intent: &Intent, fee_rate: f64) -> Execution {
    let exchange = client
        .get_exchange(&intent.token_id)
        .await
        .unwrap_or(Exchange::Ctf);
    let params = PlaceOrderParams {
        token_id: intent.token_id.clone(),
        price: intent.limit_price,
        // The exchange takes sizes to two decimals.
        size: (intent.size * 100.0).floor() / 100.0,
        side: intent.side,
        order_type: intent.order_type,
        expiry: None,
        exchange,
    };
    let order_id = match client.place_order(&params).await {
        Ok(id) => id,
        // The exchange answered and said no: nothing was placed.
        Err(e @ (AppError::Api { .. } | AppError::Auth(_))) => {
            return Execution::Rejected(e.to_string())
        }
        // Anything else may have reached the exchange.
        Err(e) => return Execution::Unknown(format!("order may have been placed: {e}")),
    };
    for attempt in 0..FILL_POLLS {
        if attempt > 0 {
            tokio::time::sleep(FILL_POLL_DELAY).await;
        }
        let Ok(Some(status)) = client.get_order_status(&order_id).await else {
            continue;
        };
        let fill = Fill {
            price: params.price,
            size: status.size_matched,
            fee: status.size_matched * fee_rate * params.price * (1.0 - params.price),
        };
        if status.size_matched >= params.size - 1e-9 {
            return Execution::Filled(fill);
        }
        match status.status {
            OrderStatus::Filled | OrderStatus::Cancelled if status.size_matched > 0.0 => {
                return Execution::Partial(fill)
            }
            OrderStatus::Cancelled => {
                return Execution::Unfilled(format!("order {order_id} was not matched"))
            }
            _ => {}
        }
    }
    Execution::Unknown(format!("order {order_id} did not report a fill"))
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

    fn resting(side: Side, price: f64, size: f64, filled: f64) -> RestingOrder {
        RestingOrder {
            id: 1,
            strategy: "s".into(),
            mode: Mode::Paper,
            order_id: None,
            tape_filled: 0.0,
            token_id: "yes".into(),
            condition_id: "0xc".into(),
            side,
            price,
            size,
            filled,
            label: String::new(),
            tape_ts: 100,
            placed: 0,
        }
    }

    fn print(token: &str, ts: u64, price: f64, size: f64) -> Trade {
        Trade {
            token_id: token.into(),
            timestamp: ts,
            price,
            size,
            side: None,
        }
    }

    #[test]
    fn at_touch_a_print_at_the_price_fills_too() {
        let bid = resting(Side::Buy, 0.70, 10.0, 0.0);
        assert_eq!(
            tape_fill(&bid, &[print("yes", 101, 0.70, 4.0)], true),
            (4.0, 101)
        );
        assert_eq!(
            tape_fill(&bid, &[print("yes", 101, 0.71, 4.0)], true),
            (0.0, 101)
        );
        let ask = resting(Side::Sell, 0.80, 10.0, 0.0);
        assert_eq!(
            tape_fill(&ask, &[print("yes", 101, 0.80, 4.0)], true),
            (4.0, 101)
        );
        // A buy of No at 0.30 is a sale of Yes at 0.70.
        assert_eq!(
            tape_fill(&bid, &[print("no", 101, 0.30, 4.0)], true),
            (4.0, 101)
        );
    }

    #[test]
    fn a_resting_buy_fills_only_on_prints_through_its_price() {
        let bid = resting(Side::Buy, 0.70, 10.0, 0.0);
        // Below the bid: the level traded.
        assert_eq!(
            tape_fill(&bid, &[print("yes", 101, 0.69, 4.0)], false),
            (4.0, 101)
        );
        // At the bid: maybe ahead of us in the queue, maybe not — no fill.
        assert_eq!(
            tape_fill(&bid, &[print("yes", 101, 0.70, 4.0)], false),
            (0.0, 101)
        );
        // Above it: nothing to do with us.
        assert_eq!(
            tape_fill(&bid, &[print("yes", 101, 0.75, 4.0)], false),
            (0.0, 101)
        );
    }

    #[test]
    fn a_resting_sell_mirrors_the_buy() {
        let ask = resting(Side::Sell, 0.80, 10.0, 0.0);
        assert_eq!(
            tape_fill(&ask, &[print("yes", 101, 0.81, 4.0)], false),
            (4.0, 101)
        );
        assert_eq!(
            tape_fill(&ask, &[print("yes", 101, 0.80, 4.0)], false),
            (0.0, 101)
        );
        assert_eq!(
            tape_fill(&ask, &[print("yes", 101, 0.70, 4.0)], false),
            (0.0, 101)
        );
    }

    #[test]
    fn a_print_on_the_other_outcome_counts_at_one_minus_its_price() {
        let bid = resting(Side::Buy, 0.70, 10.0, 0.0);
        // No at 0.31 is Yes at 0.69: through the bid.
        assert_eq!(
            tape_fill(&bid, &[print("no", 101, 0.31, 4.0)], false),
            (4.0, 101)
        );
        // No at 0.30 is Yes at 0.70: at the bid.
        assert_eq!(
            tape_fill(&bid, &[print("no", 101, 0.30, 4.0)], false),
            (0.0, 101)
        );
        let ask = resting(Side::Sell, 0.80, 10.0, 0.0);
        // No at 0.19 is Yes at 0.81: through the ask.
        assert_eq!(
            tape_fill(&ask, &[print("no", 101, 0.19, 4.0)], false),
            (4.0, 101)
        );
    }

    #[test]
    fn only_prints_after_the_mark_count_and_never_more_than_remains() {
        let bid = resting(Side::Buy, 0.70, 10.0, 7.0);
        let tape = [
            print("yes", 130, 0.65, 2.0),
            print("yes", 120, 0.68, 5.0),
            // At and before the mark: already applied.
            print("yes", 100, 0.60, 50.0),
            print("yes", 90, 0.60, 50.0),
        ];
        // 7 shares printed through, 3 remain; the mark moves to the newest.
        assert_eq!(tape_fill(&bid, &tape, false), (3.0, 130));
        assert_eq!(tape_fill(&bid, &[], false), (0.0, 100));
    }

    #[test]
    fn the_fee_is_charged_per_level_on_the_bell_curve() {
        let fill = walk_book(&book(), Side::Buy, 0.82, 25.0, 0.05).unwrap();
        let expected = 10.0 * 0.05 * 0.80 * 0.20 + 15.0 * 0.05 * 0.82 * 0.18;
        assert!((fill.fee - expected).abs() < 1e-12);
    }
}
