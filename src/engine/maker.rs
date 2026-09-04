//! Passive (maker) execution — resting inside the spread instead of crossing it.
//!
//! The win is mostly *price improvement*, not fee avoidance: fees follow the
//! bell curve `rate × p × (1−p)` (docs.polymarket.com/trading/fees, 2026-09),
//! so at a 0.97 entry the weather taker fee (rate 0.05) is ≈$0.0015/share —
//! small next to the $0.01/share a one-tick-better fill earns on the same
//! trade. On top of that, makers are never charged fees at all, and the Maker
//! Rebates Program redistributes a share of collected taker fees to them. So
//! the engine posts a limit order inside the spread and waits for the market
//! to come to it. This module owns the *decision* half of that: where to post, and what a
//! resting order should do on each engine tick. Placement, cancellation and the
//! ledger stay in [`crate::engine`].
//!
//! The paper simulation is deliberately pessimistic:
//! - a resting bid only counts as filled once the **ask** trades down to or
//!   through it (a trade print at our price is not enough — we may have been
//!   behind in the queue), and
//! - the fill is booked at **our own posted price**, never at the better price
//!   the crossing order offered.
//!
//! One simplification is deliberate: a crossing ask is taken to fill our whole
//! size. Engine orders are a handful of shares (the per-order risk cap is single
//! digits of USD) against books quoting hundreds, so modelling partial fills
//! would add bookkeeping without changing the answer.
//!
//! Posting never crosses: the post price is capped one tick inside the opposite
//! side of the book, so a one-tick spread degrades to joining the bid rather
//! than silently taking and giving back both the price improvement and the
//! maker treatment this mode exists to capture.
//!
//! Known limitation: [`infer_tick`] recognises the 0.01 and 0.001 grids only.
//! Markets decimalized to 0.0025 (some World Cup markets, per the 2026-07-02
//! changelog) would be inferred as 0.001 and could post off-grid; weather
//! markets are unaffected.

use chrono::{DateTime, Utc};

use crate::engine::ledger::Outcome;
use crate::types::{OrderBook, Side};

/// Standard CLOB price increment.
pub const DEFAULT_TICK: f64 = 0.01;
/// Finer increment used by markets that quote sub-cent prices.
pub const FINE_TICK: f64 = 0.001;

const EPS: f64 = 1e-9;

/// Top of book plus the price increment the book itself demonstrates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BookTop {
    pub best_bid: Option<f64>,
    pub best_ask: Option<f64>,
    pub tick: f64,
}

impl BookTop {
    pub fn from_book(book: &OrderBook) -> Self {
        Self {
            best_bid: book.bids.first().map(|l| l.price),
            best_ask: book.asks.first().map(|l| l.price),
            tick: infer_tick(book),
        }
    }
}

/// Infer the market's price increment from the quoted levels.
///
/// The CLOB exposes a per-market tick size, but this client has no endpoint for
/// it and an extra request per post is not worth it. Inferring from the book is
/// safe in the direction that matters: a price on the 0.01 grid is always also
/// on the 0.001 grid, so guessing *coarse* can never produce a rejected price,
/// while guessing fine could. We therefore only claim the fine tick when the
/// book proves it by quoting a sub-cent price.
pub fn infer_tick(book: &OrderBook) -> f64 {
    let sub_cent = |p: &f64| ((p * 100.0).round() / 100.0 - p).abs() > 1e-6;
    let any = book
        .bids
        .iter()
        .chain(book.asks.iter())
        .any(|l| sub_cent(&l.price));
    if any {
        FINE_TICK
    } else {
        DEFAULT_TICK
    }
}

/// Snap `price` onto the tick grid in the conservative direction for `side`:
/// a buy floors (never pays more than intended), a sell ceils.
fn snap_to_tick(price: f64, tick: f64, side: Side) -> f64 {
    let steps = price / tick;
    // Absorb binary-float noise (0.98 / 0.01 is 97.99999…) before rounding, or
    // an on-grid price would be pushed a whole tick off it.
    let steps = if (steps - steps.round()).abs() < 1e-6 {
        steps.round()
    } else {
        match side {
            Side::Buy => steps.floor(),
            Side::Sell => steps.ceil(),
        }
    };
    (steps * tick * 10_000.0).round() / 10_000.0
}

/// Where to rest an order for `side` given `limit_price` and the book.
///
/// Buy: one tick above the best bid, never above the limit and never at or
/// above the best ask (that would cross and pay the taker fee). Sell mirrors.
/// Returns `None` when the resulting price falls outside the tradeable
/// 0.01–0.99 band.
pub fn post_price(side: Side, limit_price: f64, top: &BookTop) -> Option<f64> {
    let raw = match side {
        Side::Buy => {
            let mut p = limit_price.min(top.best_bid.unwrap_or(0.0) + top.tick);
            if let Some(ask) = top.best_ask {
                p = p.min(ask - top.tick);
            }
            p
        }
        Side::Sell => {
            let mut p = limit_price.max(top.best_ask.unwrap_or(1.0) - top.tick);
            if let Some(bid) = top.best_bid {
                p = p.max(bid + top.tick);
            }
            p
        }
    };
    let p = snap_to_tick(raw, top.tick, side);
    (0.01 - EPS..=0.99 + EPS).contains(&p).then_some(p)
}

/// Per-intent maker/taker choice for `execution = "auto"`.
///
/// Maker when posting *inside* the spread is possible — the post becomes the
/// new best bid (ask for sells), front of the queue, earning at least one tick
/// over crossing — or when crossing is not even available within the limit, so
/// resting is the only route to a fill. Taker when the spread is one tick and
/// the far side is within the limit: joining a one-tick book means waiting at
/// the back of the existing queue to save a single tick, and the fill that
/// does arrive there is adversely selected (the market coming down through the
/// bid), so paying the tick to fill *now* is the better trade.
///
/// There is no explicit taker fallback on expiry: strategies re-emit an
/// unfilled intent on a later tick, and the choice re-runs against the book as
/// it stands then — if the spread has collapsed, that re-proposal crosses.
pub fn choose_style(side: Side, limit_price: f64, top: &BookTop) -> crate::engine::ExecutionStyle {
    use crate::engine::ExecutionStyle;
    let Some(posted) = post_price(side, limit_price, top) else {
        // Nowhere legal to rest — attempt the cross (the taker path
        // re-validates against the live book anyway).
        return ExecutionStyle::Taker;
    };
    let can_cross = match side {
        Side::Buy => top.best_ask.is_some_and(|a| a <= limit_price + EPS),
        Side::Sell => top.best_bid.is_some_and(|b| b >= limit_price - EPS),
    };
    let improves = match side {
        Side::Buy => top.best_bid.is_none_or(|b| posted > b + EPS),
        Side::Sell => top.best_ask.is_none_or(|a| posted < a - EPS),
    };
    if can_cross && !improves {
        ExecutionStyle::Taker
    } else {
        ExecutionStyle::Maker
    }
}

/// A risk-approved intent resting on (or, in paper mode, modelled as resting
/// on) the book. Never persisted: an attempt that never fills leaves only audit
/// records, so the ledger — and therefore every metric and the risk manager's
/// portfolio view — contains fills only.
#[derive(Debug, Clone)]
pub struct PendingMakerOrder {
    pub strategy: String,
    pub token_id: String,
    pub condition_id: String,
    pub label: String,
    pub side: Side,
    /// Which leg of the binary market rests here — carried from the intent so
    /// a fill settles with the right sign.
    pub outcome: Outcome,
    /// The intent's price ceiling (buy) / floor (sell) — repricing never
    /// crosses it.
    pub limit_price: f64,
    /// Where the order currently rests.
    pub posted_price: f64,
    pub size: f64,
    pub neg_risk: bool,
    /// Maker fee rate applied if this fills, and where that number came from.
    pub fee_rate_bps: u64,
    pub fee_rate_source: &'static str,
    /// First post — the timeout runs from here, so repricing cannot keep an
    /// attempt alive indefinitely.
    pub posted_at: DateTime<Utc>,
    /// Most recent (re)post — the reprice interval runs from here.
    pub repriced_at: DateTime<Utc>,
    /// Live order id; `None` in paper mode.
    pub order_id: Option<String>,
}

impl PendingMakerOrder {
    /// First 8 chars of the token id, for log lines.
    pub fn token_id_short(&self) -> &str {
        &self.token_id[..self.token_id.len().min(8)]
    }
}

/// What a resting order should do this tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MakerAction {
    /// Keep resting.
    Hold,
    /// The market traded through our price — fill at `posted_price`.
    Fill,
    /// We were outbid and the reprice interval elapsed — repost at this price.
    Reprice(f64),
    /// The timeout elapsed without a fill — give up.
    Expire,
}

/// Decide the fate of one resting order. Precedence is fill → reprice → expire:
/// a crossable book is a fill even on the tick the order would have expired.
pub fn evaluate(
    p: &PendingMakerOrder,
    top: &BookTop,
    now: DateTime<Utc>,
    reprice_secs: u64,
    timeout_secs: u64,
) -> MakerAction {
    let crossed = match p.side {
        Side::Buy => top.best_ask.is_some_and(|a| a <= p.posted_price + EPS),
        Side::Sell => top.best_bid.is_some_and(|b| b >= p.posted_price - EPS),
    };
    if crossed {
        return MakerAction::Fill;
    }

    let since_repost = (now - p.repriced_at).num_seconds().max(0) as u64;
    let outbid = match p.side {
        Side::Buy => top.best_bid.is_some_and(|b| b > p.posted_price + EPS),
        Side::Sell => top.best_ask.is_some_and(|a| a < p.posted_price - EPS),
    };
    if since_repost >= reprice_secs && outbid {
        if let Some(new_price) = post_price(p.side, p.limit_price, top) {
            if (new_price - p.posted_price).abs() > EPS {
                return MakerAction::Reprice(new_price);
            }
        }
    }

    if (now - p.posted_at).num_seconds().max(0) as u64 >= timeout_secs {
        return MakerAction::Expire;
    }
    MakerAction::Hold
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::PriceLevel;

    fn book(bids: &[(f64, f64)], asks: &[(f64, f64)]) -> OrderBook {
        let lvl = |(price, size): &(f64, f64)| PriceLevel {
            price: *price,
            size: *size,
        };
        OrderBook {
            token_id: "tok".into(),
            bids: bids.iter().map(lvl).collect(),
            asks: asks.iter().map(lvl).collect(),
        }
    }

    fn pending(posted: f64, limit: f64, age_secs: i64) -> PendingMakerOrder {
        let now = Utc::now();
        PendingMakerOrder {
            strategy: "test".into(),
            token_id: "tok".into(),
            condition_id: "0xc".into(),
            label: "l".into(),
            side: Side::Buy,
            outcome: Outcome::Yes,
            limit_price: limit,
            posted_price: posted,
            size: 5.0,
            neg_risk: false,
            fee_rate_bps: 0,
            fee_rate_source: "assumed_maker_config",
            posted_at: now - chrono::Duration::seconds(age_secs),
            repriced_at: now - chrono::Duration::seconds(age_secs),
            order_id: None,
        }
    }

    #[test]
    fn tick_is_coarse_unless_the_book_proves_otherwise() {
        assert!((infer_tick(&book(&[(0.96, 10.0)], &[(0.98, 10.0)])) - DEFAULT_TICK).abs() < 1e-12);
        assert!((infer_tick(&book(&[(0.975, 10.0)], &[(0.98, 10.0)])) - FINE_TICK).abs() < 1e-12);
    }

    #[test]
    fn posts_one_tick_inside_the_bid_capped_by_the_limit() {
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.99, 10.0)]));
        assert_eq!(post_price(Side::Buy, 0.98, &top), Some(0.96));
        // The limit binds when it is tighter than one tick above the bid.
        assert_eq!(post_price(Side::Buy, 0.955, &top), Some(0.95));
    }

    #[test]
    fn never_posts_at_or_through_the_ask() {
        // One-tick spread: joining the bid is the only non-crossing post.
        let top = BookTop::from_book(&book(&[(0.97, 10.0)], &[(0.98, 10.0)]));
        assert_eq!(post_price(Side::Buy, 0.98, &top), Some(0.97));
        // Sell side mirrors.
        assert_eq!(post_price(Side::Sell, 0.97, &top), Some(0.98));
    }

    #[test]
    fn post_price_rejects_untradeable_prices() {
        let top = BookTop {
            best_bid: None,
            best_ask: Some(0.02),
            tick: DEFAULT_TICK,
        };
        // ask − tick = 0.01 is still tradeable…
        assert_eq!(post_price(Side::Buy, 0.5, &top), Some(0.01));
        let top = BookTop {
            best_bid: None,
            best_ask: Some(0.01),
            tick: DEFAULT_TICK,
        };
        // …but one tick inside a 0.01 ask is not.
        assert_eq!(post_price(Side::Buy, 0.5, &top), None);
    }

    #[test]
    fn auto_rests_inside_wide_spreads_and_crosses_one_tick_books() {
        use crate::engine::ExecutionStyle;
        // Two-tick spread: posting 0.96 beats the 0.95 bid — rest.
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.97, 10.0)]));
        assert_eq!(choose_style(Side::Buy, 0.98, &top), ExecutionStyle::Maker);
        // One-tick spread with the ask within the limit: joining the bid queue
        // to save one tick is the adversely-selected trade — cross.
        let top = BookTop::from_book(&book(&[(0.97, 10.0)], &[(0.98, 10.0)]));
        assert_eq!(choose_style(Side::Buy, 0.98, &top), ExecutionStyle::Taker);
        // One-tick spread but the ask is above the limit: crossing is not
        // available, so resting is the only route to a fill.
        let top = BookTop::from_book(&book(&[(0.97, 10.0)], &[(0.99, 10.0)]));
        assert_eq!(choose_style(Side::Buy, 0.98, &top), ExecutionStyle::Maker);
        // Empty bid side: any post is an improvement — rest.
        let top = BookTop {
            best_bid: None,
            best_ask: Some(0.98),
            tick: DEFAULT_TICK,
        };
        assert_eq!(choose_style(Side::Buy, 0.98, &top), ExecutionStyle::Maker);
        // Nowhere legal to rest (ask at the floor): attempt the cross.
        let top = BookTop {
            best_bid: None,
            best_ask: Some(0.01),
            tick: DEFAULT_TICK,
        };
        assert_eq!(choose_style(Side::Buy, 0.5, &top), ExecutionStyle::Taker);
        // Sell side mirrors: two-tick spread rests, one-tick crosses.
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.97, 10.0)]));
        assert_eq!(choose_style(Side::Sell, 0.95, &top), ExecutionStyle::Maker);
        let top = BookTop::from_book(&book(&[(0.96, 10.0)], &[(0.97, 10.0)]));
        assert_eq!(choose_style(Side::Sell, 0.96, &top), ExecutionStyle::Taker);
    }

    #[test]
    fn fills_only_when_the_ask_trades_through_our_bid() {
        let p = pending(0.96, 0.98, 10);
        // Ask still above us — no fill.
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.97, 10.0)]));
        assert_eq!(evaluate(&p, &top, Utc::now(), 60, 900), MakerAction::Hold);
        // Ask trades down to our price — filled, and the caller books it at our
        // 0.96, not the 0.96 ask's own price improvement.
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.96, 10.0)]));
        assert_eq!(evaluate(&p, &top, Utc::now(), 60, 900), MakerAction::Fill);
    }

    #[test]
    fn fill_wins_over_expiry() {
        let p = pending(0.96, 0.98, 5_000);
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.96, 10.0)]));
        assert_eq!(evaluate(&p, &top, Utc::now(), 60, 900), MakerAction::Fill);
    }

    #[test]
    fn reprices_when_outbid_after_the_interval() {
        let p = pending(0.96, 0.98, 120);
        let top = BookTop::from_book(&book(&[(0.97, 10.0)], &[(0.99, 10.0)]));
        assert_eq!(
            evaluate(&p, &top, Utc::now(), 60, 900),
            MakerAction::Reprice(0.98)
        );
        // Inside the reprice interval the order holds even though it is behind.
        let fresh = pending(0.96, 0.98, 10);
        assert_eq!(
            evaluate(&fresh, &top, Utc::now(), 60, 900),
            MakerAction::Hold
        );
    }

    #[test]
    fn no_reprice_when_the_limit_leaves_no_room() {
        // Outbid, interval elapsed, but we already rest at our limit.
        let p = pending(0.98, 0.98, 120);
        let top = BookTop::from_book(&book(&[(0.985, 10.0)], &[(0.995, 10.0)]));
        assert_eq!(evaluate(&p, &top, Utc::now(), 60, 900), MakerAction::Hold);
    }

    #[test]
    fn expires_after_the_timeout() {
        let p = pending(0.96, 0.98, 901);
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.99, 10.0)]));
        assert_eq!(evaluate(&p, &top, Utc::now(), 60, 900), MakerAction::Expire);
    }

    #[test]
    fn timeout_runs_from_the_first_post_not_the_last_reprice() {
        let mut p = pending(0.96, 0.98, 901);
        p.repriced_at = Utc::now(); // just repriced
        let top = BookTop::from_book(&book(&[(0.95, 10.0)], &[(0.99, 10.0)]));
        assert_eq!(evaluate(&p, &top, Utc::now(), 60, 900), MakerAction::Expire);
    }
}
