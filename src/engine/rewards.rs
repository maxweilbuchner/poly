//! `rewards` — rests two-sided quotes in liquidity-reward markets nobody
//! else is quoting.
//!
//! A reward market pays a daily pool to resting orders within `max_spread`
//! of its midpoint, in proportion to their score `((v − s) / v)² × size`
//! (`v` the max spread, `s` the distance from the midpoint). Where no other
//! order scores, any quote inside `v` has the whole score, so this strategy
//! sits as far out as still counts — to be filled as rarely as possible —
//! on both sides, using cash only: a buy of the first outcome below the
//! book's midpoint, and a buy of the second below one minus it.
//!
//! The midpoint is what the pool scores from, so both quotes sit the same
//! distance from it; a market also needs a recent trade inside 0.10–0.90.
//! A fill means someone knew better: the market is dropped and the
//! position held to resolution.
//!
//! What the quotes would earn is an *estimate*, reported through
//! [`Strategy::accruals`] and kept out of the track record: live, at the
//! share of each pool the exchange reports for the wallet's orders
//! (`/rewards/user/percentages`); on paper, or when that can't be read, from
//! the published formula.
//! It is conservative for a lone quoter — one sampled minute alone is the
//! whole day's pool by the formula, where this accrues a minute's worth —
//! and unverified either way: only a real payout can confirm it.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::engine::follow::days_to_end;
use crate::engine::guard::Watch;
use crate::engine::ledger::{Holding, MarketMarkout, RestingOrder};
use crate::engine::strategy::{Accrual, BoxFuture, Intent, Strategy, TickContext};
use crate::engine::Mode;
use crate::types::{OrderBook, OrderType, PriceLevel, PricePoint, RewardMarket, Side, Trade};

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Params {
    /// Markets quoted at once.
    max_markets: usize,
    /// Smallest pool, in USD per day, worth quoting.
    min_rate_per_day: f64,
    /// Skip markets whose minimum scoring size is above this many shares.
    max_min_size: f64,
    /// Quote this many shares a side, or the market's minimum scoring size
    /// where that is more: the share of a pool grows with it, and so does
    /// what a fill costs. Unset: the minimum.
    quote_shares: Option<f64>,
    /// Skip markets that end sooner than this many days from now.
    min_days_to_end: f64,
    /// Leave markets alone that opened for orders less than this many hours
    /// ago, but for one at a time while the UTC day is short of the payout
    /// floor: new markets pay the most and fill the worst. Unset: no check.
    min_age_hours: Option<f64>,
    /// Where to quote, as a fraction of the max spread from the anchor.
    spread_frac: f64,
    /// Skip markets whose last trade is older than this.
    max_anchor_age_days: f64,
    /// Hours between passes over the reward list.
    reselect_hours: f64,
    /// Count a trade at a quote's own price as a fill, not only one through
    /// it: fills are this strategy's cost, so the record errs towards more.
    fill_at_touch: bool,
    /// Skip markets carrying any of these Gamma tags (case ignored): topics
    /// settled by a scheduled release, such as earnings or economic data,
    /// that fills a quote the moment it is out.
    skip_tags: Vec<String>,
    /// Keep quoting a market after a fill, offering the filled shares back
    /// as that side of the quote, instead of holding them to resolution.
    recycle_fills: bool,
    /// Enter a market others quote too when our share of its pool is worth
    /// at least this many USD a day, and stay while it is worth half that:
    /// an estimate wobbling around one threshold leaves and re-enters all
    /// day. Unset: only markets nobody else quotes.
    min_income_per_day: Option<f64>,
    /// Have the engine's guard watch the quoted markets on the live feed
    /// and take the buys off the moment the price runs at them.
    guard: bool,
    /// Skip markets whose price moved more than this, as a fraction of the
    /// max spread, from one hour to the next in the last three days: a
    /// price that jumps past the quotes fills them before the guard sees
    /// it. Unset: no check.
    max_move_frac: Option<f64>,
    /// Sit each quote behind at least this many times its size of others'
    /// orders at its price or better, moving it further out where needed: a
    /// sweep fills them first. Unset: no check.
    min_queue_ahead: Option<f64>,
    /// With `min_queue_ahead`, also sit each quote behind the largest burst
    /// of trades that hit its side of the book in this many hours: one
    /// that size again would otherwise reach it. Unset: no check.
    queue_burst_hours: Option<f64>,
    /// Never quote a market again, nor any of its event, once one of its
    /// fills stood this many USD a share against us an hour later: the
    /// fill was someone who knew better. Unset: no check.
    max_markout_loss: Option<f64>,
    /// Stop for the rest of the UTC day once it has earned this many USD
    /// (live, as the exchange counts it), and quote only markets whose
    /// share can still bring the day to Polymarket's payout floor: a day
    /// under it pays nothing, so its fills are risk for no income. Unset:
    /// neither.
    day_target_usd: Option<f64>,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            max_markets: 25,
            min_rate_per_day: 1.0,
            max_min_size: 50.0,
            quote_shares: None,
            min_days_to_end: 3.0,
            min_age_hours: None,
            spread_frac: 0.8,
            max_anchor_age_days: 7.0,
            reselect_hours: 6.0,
            fill_at_touch: true,
            skip_tags: Vec::new(),
            recycle_fills: false,
            min_income_per_day: None,
            guard: false,
            max_move_frac: None,
            min_queue_ahead: None,
            queue_burst_hours: None,
            max_markout_loss: None,
            day_target_usd: None,
        }
    }
}

impl Params {
    fn validate(&self) -> Result<(), String> {
        if self.max_markets == 0 {
            return Err("params.max_markets must be at least 1".into());
        }
        let positive = [
            ("min_rate_per_day", self.min_rate_per_day),
            ("max_min_size", self.max_min_size),
            ("max_anchor_age_days", self.max_anchor_age_days),
            ("reselect_hours", self.reselect_hours),
        ];
        for (name, v) in positive {
            if !v.is_finite() || v <= 0.0 {
                return Err(format!("params.{name} must be positive"));
            }
        }
        if !self.min_days_to_end.is_finite() || self.min_days_to_end < 0.0 {
            return Err("params.min_days_to_end must be zero or more".into());
        }
        let optional = [
            ("quote_shares", self.quote_shares),
            ("min_age_hours", self.min_age_hours),
            ("min_income_per_day", self.min_income_per_day),
            ("max_move_frac", self.max_move_frac),
            ("day_target_usd", self.day_target_usd),
            ("min_queue_ahead", self.min_queue_ahead),
            ("queue_burst_hours", self.queue_burst_hours),
            ("max_markout_loss", self.max_markout_loss),
        ];
        for (name, v) in optional {
            if v.is_some_and(|v| !v.is_finite() || v <= 0.0) {
                return Err(format!("params.{name} must be positive"));
            }
        }
        if !(self.spread_frac > 0.0 && self.spread_frac < 1.0) {
            return Err("params.spread_frac must be between 0 and 1".into());
        }
        Ok(())
    }

    /// Shares a side to quote in `m`.
    fn size(&self, m: &RewardMarket) -> f64 {
        self.quote_shares.unwrap_or(0.0).max(m.min_size)
    }
}

// ── The published scoring formula ─────────────────────────────────────────────

/// Divisor for single-sided liquidity ("c", 3.0 on all markets).
const SINGLE_SIDED_DIVISOR: f64 = 3.0;

/// Score of one share `distance` from the midpoint, under max spread `v`.
fn score(v: f64, distance: f64) -> f64 {
    if distance >= v {
        0.0
    } else {
        ((v - distance) / v).powi(2)
    }
}

/// `Q_min` of our quotes and of everything else on `book`, with our `bid`
/// and `ask` for `size` shares in it.
///
/// Orders under `min_size` neither score nor move the midpoint. Everyone
/// else is scored as one maker, which is the most they could score together.
fn scores(book: &OrderBook, bid: f64, ask: f64, size: f64, min_size: f64, v: f64) -> (f64, f64) {
    let counts = |levels: &[PriceLevel]| -> Vec<PriceLevel> {
        levels
            .iter()
            .filter(|l| l.size >= min_size)
            .cloned()
            .collect()
    };
    let (bids, asks) = (counts(&book.bids), counts(&book.asks));
    let best_bid = bids.iter().map(|l| l.price).fold(bid, f64::max);
    let best_ask = asks.iter().map(|l| l.price).fold(ask, f64::min);
    let mid = (best_bid + best_ask) / 2.0;
    let at = |price: f64| score(v, (price - mid).abs());
    let side = |levels: &[PriceLevel]| levels.iter().map(|l| at(l.price) * l.size).sum::<f64>();
    let q_min = |one: f64, two: f64| {
        if (0.10..=0.90).contains(&mid) {
            one.min(two).max(one.max(two) / SINGLE_SIDED_DIVISOR)
        } else {
            // Near the ends only two-sided liquidity scores.
            one.min(two)
        }
    };
    (
        q_min(at(bid) * size, at(ask) * size),
        q_min(side(&bids), side(&asks)),
    )
}

/// `book` without our own live quotes in the market of `first` and
/// `second`: the exchange shows them, and they are nobody else's. A buy of
/// the second outcome at p sits on the first's book as an ask at 1 − p, a
/// sell of it as a bid at 1 − p.
/// Paper quotes were never on it.
fn without_own(
    mut book: OrderBook,
    first: &str,
    second: &str,
    resting: &[RestingOrder],
) -> OrderBook {
    for o in resting.iter().filter(|o| o.mode == Mode::Live) {
        let (levels, price) = match (o.token_id.as_str(), o.side) {
            (t, Side::Buy) if t == first => (&mut book.bids, o.price),
            (t, Side::Sell) if t == first => (&mut book.asks, o.price),
            (t, Side::Buy) if t == second => (&mut book.asks, 1.0 - o.price),
            (t, Side::Sell) if t == second => (&mut book.bids, 1.0 - o.price),
            _ => continue,
        };
        if let Some(level) = levels.iter_mut().find(|l| (l.price - price).abs() < 1e-9) {
            level.size -= o.remaining();
        }
        levels.retain(|l| l.size > 1e-9);
    }
    book
}

/// Our share of the pool at this moment: 0 when our quotes don't score.
fn share(ours: f64, others: f64) -> f64 {
    if ours > 0.0 {
        ours / (ours + others)
    } else {
        0.0
    }
}

// ── Quoting ───────────────────────────────────────────────────────────────────

/// The bid and ask to quote around `anchor`: `frac × v` out on each side,
/// moved inwards to the market's `tick` so both stay inside `v`. `None`
/// when no such pair of prices exists.
fn quote_prices(anchor: f64, v: f64, frac: f64, tick: f64) -> Option<(f64, f64)> {
    let s = frac * v;
    let on_tick = |steps: f64| (steps * tick * 1e6).round() / 1e6;
    let bid = on_tick(((anchor - s) / tick - 1e-9).ceil());
    let ask = on_tick(((anchor + s) / tick + 1e-9).floor());
    let valid = bid >= tick - 1e-9 && ask <= 1.0 - tick + 1e-9 && bid < anchor && anchor < ask;
    valid.then_some((bid, ask))
}

/// The price of the level in `levels`, best first, at which at least `need`
/// shares rest at it or better: a quote there or further out has them
/// ahead of it. `None` when the whole side holds less.
fn behind(levels: &[PriceLevel], need: f64) -> Option<f64> {
    let mut ahead = 0.0;
    levels.iter().find_map(|l| {
        ahead += l.size;
        (ahead >= need - 1e-9).then_some(l.price)
    })
}

/// The largest burst of trades that hit one side of the book since `since`
/// (epoch seconds): on the bids (`down`: sales of `first`, or buys of the
/// other outcome, matched against a bid for `first`) or on the asks, trades
/// less than `BURST_SECS` apart added up — one taker sweeping the book, or
/// several, faster than a quote can be taken off.
fn largest_burst(trades: &[Trade], first: &str, down: bool, since: u64) -> f64 {
    let mut hits: Vec<(u64, f64)> = trades
        .iter()
        .filter(|t| t.timestamp >= since)
        .filter_map(|t| {
            let hits_bids = matches!(
                (t.token_id == first, t.side?),
                (true, Side::Sell) | (false, Side::Buy)
            );
            (hits_bids == down).then_some((t.timestamp, t.size))
        })
        .collect();
    hits.sort_by_key(|&(ts, _)| ts);
    let (mut largest, mut run, mut last) = (0.0_f64, 0.0, None);
    for (ts, size) in hits {
        if last.is_some_and(|last| ts - last > BURST_SECS) {
            run = 0.0;
        }
        run += size;
        last = Some(ts);
        largest = largest.max(run);
    }
    largest
}

/// The market's last traded price in terms of `first_token`, if a trade
/// newer than `max_age_days` exists. A print on the other outcome counts at
/// one minus its price.
fn anchor(trades: &[Trade], first_token: &str, now: i64, max_age_days: f64) -> Option<f64> {
    let latest = trades.iter().max_by_key(|t| t.timestamp)?;
    let age_days = (now - latest.timestamp as i64) as f64 / 86_400.0;
    if age_days > max_age_days {
        return None;
    }
    Some(if latest.token_id == first_token {
        latest.price
    } else {
        1.0 - latest.price
    })
}

/// The last trade, if it is recent enough and not near an end, where a
/// quote that loses one side stops scoring at all. A market without one is
/// not quoted.
fn fair_value(trades: &[Trade], first_token: &str, now: i64, max_age_days: f64) -> Option<f64> {
    anchor(trades, first_token, now, max_age_days).filter(|a| (0.10..=0.90).contains(a))
}

/// The midpoint the pool scores from: between the best bid and the best ask
/// of at least `min_size` shares. `None` when a side has no such order.
fn midpoint(book: &OrderBook, min_size: f64) -> Option<f64> {
    let best = |levels: &[PriceLevel], better: fn(f64, f64) -> f64| {
        levels
            .iter()
            .filter(|l| l.size >= min_size)
            .map(|l| l.price)
            .reduce(better)
    };
    Some((best(&book.bids, f64::max)? + best(&book.asks, f64::min)?) / 2.0)
}

/// The price to quote around, `s` out on each side, so both quotes sit the
/// same distance from the midpoint they are scored from — the midpoint of
/// `book` (others' orders only) with the quotes in it. Where others' best
/// orders sit inside the quotes that is their midpoint; where they sit
/// outside, the quotes make the midpoint, and the last trade `last` stays
/// the centre.
fn centre(book: &OrderBook, min_size: f64, last: f64, s: f64) -> f64 {
    let with_quotes = |at: f64| {
        let mut book = book.clone();
        book.bids.push(PriceLevel {
            price: at - s,
            size: min_size,
        });
        book.asks.push(PriceLevel {
            price: at + s,
            size: min_size,
        });
        midpoint(&book, min_size).unwrap_or(at)
    };
    // Each step halves the distance to where the two agree.
    let mut at = last;
    for _ in 0..30 {
        at = with_quotes(at);
    }
    if (0.10..=0.90).contains(&at) {
        at
    } else {
        last
    }
}

/// The largest change between consecutive points of `history` at or after
/// `since` (epoch seconds); 0 with fewer than two.
fn largest_move(history: &[PricePoint], since: u64) -> f64 {
    let recent: Vec<f64> = history
        .iter()
        .filter(|(ts, _)| *ts >= since)
        .map(|&(_, p)| p)
        .collect();
    recent
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f64::max)
}

/// How much a share a fill in `m`, or in another market of its event, stood
/// against us an hour on, when that is more than `max`: the market is not
/// quoted again.
fn burned(max: Option<f64>, m: &RewardMarket, markouts: &[MarketMarkout]) -> Option<f64> {
    let max = max?;
    let event = event_key(m);
    markouts
        .iter()
        .filter(|o| o.condition_id == m.condition_id || o.event_slug == event)
        .map(|o| -o.per_share)
        .filter(|&loss| loss > max)
        .reduce(f64::max)
}

/// `shares` cut to the exchange's two decimals, when an order of them at
/// `price` is large enough to place. Holdings too small stay held.
fn sellable(shares: f64, price: f64) -> Option<f64> {
    let shares = (shares * 100.0 + 1e-9).floor() / 100.0;
    (shares >= MIN_ORDER_SHARES && shares * price >= MIN_ORDER_USD).then_some(shares)
}

/// Where to offer held shares that cost `cost` a share on average, the
/// latest bought at `bought_at`, into `book`: others' orders, in the held
/// outcome's own prices.
///
/// The offer starts at cost, not at the market: a sweep that filled us
/// usually overshoots, and the price tends to come back, so an offer that
/// follows the price down sells at the dip (2026-12-16 replay of 116 fills:
/// about 30¢ a fill better). From `EXIT_HOLD_HOURS` it comes down
/// `EXIT_DECAY_PER_HOUR`, and from `EXIT_STOP_HOURS` what they cost no
/// longer counts, so the cash is not locked for good. It is never
/// under the market's own offer — `market` where given (a quoted market's
/// fair price plus a little), else the best ask — nor on or under the best
/// bid.
///
/// The best bid is taken at once, as a taker at `fee_rate`, when it is
/// within `EXIT_MAX_DISCOUNT` of the midpoint and clears the floor after
/// the fee, or, however low, once the shares have been held
/// `EXIT_STOP_HOURS`. `None` when there is no price to go by.
fn offer_price(
    book: &OrderBook,
    tick: f64,
    cost: f64,
    bought_at: DateTime<Utc>,
    now: DateTime<Utc>,
    fee_rate: f64,
    market: Option<f64>,
) -> Option<f64> {
    let hours = (now - bought_at).num_seconds() as f64 / 3600.0;
    let floor = if hours >= EXIT_STOP_HOURS {
        0.0
    } else {
        cost - EXIT_DECAY_PER_HOUR * (hours - EXIT_HOLD_HOURS).max(0.0)
    };
    let (bid, ask) = (
        book.bids.first().map(|l| l.price),
        book.asks.first().map(|l| l.price),
    );
    if let (Some(bid), Some(ask)) = (bid, ask) {
        let fee = fee_rate * bid * (1.0 - bid);
        let close = (ask - bid) / 2.0 <= EXIT_MAX_DISCOUNT + 1e-9;
        if close && (bid - fee >= floor - 1e-9 || hours >= EXIT_STOP_HOURS) {
            return Some(bid);
        }
    }
    let market = market.or(ask)?;
    let price = market.max(floor).max(bid.map_or(0.0, |bid| bid + tick));
    let on_tick = ((price / tick - 1e-9).ceil() * tick * 1e6).round() / 1e6;
    (on_tick < 1.0).then_some(on_tick)
}

/// `book` in the other outcome's prices: its bids are this one's asks.
fn flipped(book: &OrderBook) -> OrderBook {
    let flip = |levels: &[PriceLevel]| {
        levels
            .iter()
            .map(|l| PriceLevel {
                price: ((1.0 - l.price) * 1e6).round() / 1e6,
                size: l.size,
            })
            .collect()
    };
    OrderBook {
        token_id: String::new(),
        bids: flip(&book.asks),
        asks: flip(&book.bids),
    }
}

/// Sells of the shares held in markets that are not among the `quoted`
/// ones: dropped, they would otherwise sit until resolution.
async fn exits(ctx: &TickContext, quoted: &HashSet<&str>) -> Vec<Intent> {
    let held: Vec<&Holding> = ctx
        .holdings
        .iter()
        .filter(|h| !quoted.contains(h.condition_id.as_str()))
        .collect();
    let books =
        futures_util::future::join_all(held.iter().map(|h| ctx.client.get_order_book(&h.token_id)))
            .await;
    let fees = futures_util::future::join_all(
        held.iter()
            .map(|h| ctx.client.get_taker_fee_rate(&h.condition_id)),
    )
    .await;
    held.into_iter()
        .zip(books)
        .zip(fees)
        .filter_map(|((h, book), fee)| {
            // Our own offer is not the market's price. (No token is "".)
            let book = without_own(book.ok()?, &h.token_id, "", &ctx.resting);
            // An unknown fee is taken high, so the bid is not taken blind.
            let fee_rate = fee.ok().flatten().unwrap_or(EXIT_UNKNOWN_FEE_RATE);
            // The tick is unknown here: a cent is on every market's grid.
            let price = offer_price(&book, 0.01, h.cost, h.bought_at, ctx.now, fee_rate, None)?;
            Some(Intent {
                token_id: h.token_id.clone(),
                condition_id: h.condition_id.clone(),
                event_slug: h.event_slug.clone(),
                outcome: h.outcome.clone(),
                side: Side::Sell,
                limit_price: (price * 1e6).round() / 1e6,
                size: sellable(h.shares, price)?,
                order_type: OrderType::Gtc,
                label: h.label.clone(),
                context: serde_json::json!({ "exit": true }),
            })
        })
        .collect()
}

/// The event a market belongs to, for "one market per event": its slug, or
/// the market itself when it has none.
fn event_key(m: &RewardMarket) -> String {
    if m.event_slug.is_empty() {
        m.condition_id.clone()
    } else {
        m.event_slug.clone()
    }
}

/// A market being quoted.
#[derive(Debug, Clone)]
struct Quoted {
    market: RewardMarket,
    tick: f64,
    /// The fair-value estimate the current quotes sit around.
    anchor: f64,
    /// The book and tape the market was chosen on, for the tick that chose
    /// it to quote from rather than read again.
    seen: Option<(OrderBook, Vec<Trade>)>,
    /// When it was chosen.
    since: DateTime<Utc>,
    /// When it opened for orders, where Gamma says.
    opened: Option<DateTime<Utc>>,
}

impl Quoted {
    fn first(&self) -> &(String, String) {
        &self.market.tokens[0]
    }
    fn second(&self) -> &(String, String) {
        &self.market.tokens[1]
    }
}

struct Rewards {
    params: Params,
    markets: Vec<Quoted>,
    /// When the reward list is next read.
    next_select: Option<DateTime<Utc>>,
    /// Whether the day's target was reached as of the last tick.
    done: bool,
    /// When the reward list was last read, and with it the pools' sizes.
    rates_at: Option<DateTime<Utc>>,
    /// When they are next read without looking for new markets.
    next_refresh: Option<DateTime<Utc>>,
    last_tick: Option<DateTime<Utc>>,
    /// Estimated since the engine last asked.
    pending: Vec<Accrual>,
    /// Log lines since the engine last asked.
    notes: Vec<String>,
    /// The markets quoted this tick, and where.
    watching: Vec<Watch>,
    /// When the reward list was read for a market to switch to, and what of
    /// it is still to be looked at, the largest pool last.
    search: Option<(DateTime<Utc>, Vec<RewardMarket>)>,
    /// Markets switched from, or left because they no longer fit a quote or
    /// paid too little, by condition id, and when.
    left: HashMap<String, DateTime<Utc>>,
}

pub fn construct(params: &toml::Value) -> Result<Box<dyn Strategy>, String> {
    let params: Params = params
        .clone()
        .try_into()
        .map_err(|e| format!("params: {e}"))?;
    params.validate()?;
    Ok(Box::new(Rewards {
        params,
        markets: Vec::new(),
        next_select: None,
        done: false,
        rates_at: None,
        next_refresh: None,
        last_tick: None,
        pending: Vec::new(),
        notes: Vec::new(),
        watching: Vec::new(),
        search: None,
        left: HashMap::new(),
    }))
}

/// Candidates looked at per pass, per market wanted: each costs a book, a
/// tape and a tick-size request.
const CHECKS_PER_MARKET: usize = 8;
/// Candidates looked at per pass however few markets are wanted: the
/// best-paying markets are mostly contested, so a small book has to look as
/// far down the list as a large one. A book quoting nothing looks at them all.
const MIN_CHECKS: usize = 200;
/// Candidates looked at together. A batch is read in full even when its
/// first markets already fill the set, so it stays small.
const PROBE_BATCH: usize = 8;
/// How soon a pass that failed, or came up short because requests failed,
/// is tried again.
const RETRY_MINS: i64 = 10;
/// How often the quoted markets' pools are read again between passes: a
/// pool that ends or shrinks must not keep accruing at its old rate. Pools
/// are cut during the day ($55 to $1 on 2026-12-14), so not long.
const REFRESH_MINS: i64 = 5;
/// How soon a pass that found fewer markets than it may quote looks again,
/// rather than at the next pass. A market dropped between passes is replaced
/// at once.
const REFILL_MINS: i64 = 10;
/// Quotable candidates compared per market wanted: the pass takes those
/// paying the most, not the first in pool order.
const RANK_DEPTH: usize = 5;
/// A market is kept while its share is worth this fraction of what it took
/// to enter.
const STAY_FRAC: f64 = 0.5;
/// A quoted market paying less than it takes to enter is switched for one
/// worth this many times as much: the formula, all there is to judge a market
/// not quoted yet, promises more than the exchange then pays (on 2026-12-25
/// the exchange paid a median 0.83 of it, 0.26 where it promised 5% or more).
const SWITCH_FACTOR: f64 = 2.0;
/// How long a market is quoted before it can be switched.
const SWITCH_SETTLE_MINS: i64 = 10;
/// Candidates looked at per tick for a market to switch to. The guard cannot
/// pull a quote while a tick runs, and a look at all of them takes over a
/// minute.
const SWITCH_CHECKS: usize = 24;
/// The smallest day Polymarket pays out; a day under it is forfeited.
pub(crate) const PAYOUT_MIN_USD: f64 = 1.0;
/// Pool sizes older than this accrue nothing — the list could not be read.
const MAX_RATE_AGE_MINS: i64 = 30;
/// Longest gap between ticks that still accrues: a stalled or restarted
/// engine did not have quotes scoring in the meantime.
const MAX_ACCRUAL_MINS: f64 = 2.0;
/// How far back `max_move_frac` looks at the hourly price.
const MOVE_WINDOW_HOURS: i64 = 72;
/// How long held shares are offered at no less than their cost.
const EXIT_HOLD_HOURS: f64 = 12.0;
/// How fast the offer comes down after that, a share an hour.
const EXIT_DECAY_PER_HOUR: f64 = 0.01;
/// After this long what held shares cost no longer counts: they go at a
/// close bid, else at the market's own offer. A replay of 1,089 fills on
/// 2026-12-29 put a day about 1¢ a share ahead of two.
const EXIT_STOP_HOURS: f64 = 24.0;
/// How far over its fair price (the quote's anchor) a quoted market offers
/// held shares, as a share of its max spread: inside the quote's own ask,
/// to score more.
const EXIT_INSIDE_FRAC: f64 = 0.2;
/// How far under the midpoint the bid may be for held shares to go at it.
const EXIT_MAX_DISCOUNT: f64 = 0.03;
/// Trades closer together than this make one burst (`largest_burst`).
const BURST_SECS: u64 = 2;
/// The fee rate assumed where the market's is unknown, as the broker does.
const EXIT_UNKNOWN_FEE_RATE: f64 = 0.05;
/// The exchange's smallest order, in shares and in USD: holdings below
/// either are not offered back.
const MIN_ORDER_SHARES: f64 = 5.0;
const MIN_ORDER_USD: f64 = 1.0;

/// The next UTC midnight after `now`, when a reward day ends.
fn next_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    (now.date_naive() + chrono::Days::new(1))
        .and_hms_opt(0, 0, 0)
        .expect("midnight exists")
        .and_utc()
}

/// Why the strategy stops quoting `q`, for the engine log — whose own line
/// only says the quotes were taken off.
fn leaving(q: &Quoted, reason: &str) -> String {
    format!("leaving {}: {reason}", q.market.question)
}

/// Why a market with [`Rewards::leftovers`] is not quoted.
const LEFTOVERS: &str = "the shares held there are too few to score; still offering them";

impl Rewards {
    /// The prices to quote `q` at against `book`, and what our share of
    /// its pool is worth a day. `Err` says why there are none: no prices fit
    /// the tick, they would cross the book, they don't score, or others'
    /// orders leave too little of the pool — any at all unless
    /// `min_income_per_day` is set; see [`Self::floor`] for how little.
    /// The share is the formula's, or `live_share` (0–1) when the exchange
    /// reports one for quotes already resting: the formula can be off by
    /// half either way, and what the exchange reports is what it pays.
    fn quotes(
        &self,
        q: &Quoted,
        book: &OrderBook,
        trades: &[Trade],
        ctx: &TickContext,
        staying: bool,
        live_share: Option<f64>,
    ) -> Result<(f64, f64, f64), String> {
        let m = &q.market;
        let size = self.params.size(m);
        let (mut bid, mut ask) =
            quote_prices(q.anchor, m.max_spread, self.params.spread_frac, q.tick)
                .ok_or("no quote fits the tick")?;
        // The queue guards buys against a sweep. While shares are offered
        // back the market has no buy, and the sell is meant to fill.
        let held = |token: &str, price: f64| {
            let shares = ctx.held.get(token).copied().unwrap_or(0.0);
            sellable(shares, price).filter(|_| self.params.recycle_fills)
        };
        let selling = held(&q.first().0, ask).is_some() || held(&q.second().0, 1.0 - bid).is_some();
        if let Some(times) = self.params.min_queue_ahead.filter(|_| !selling) {
            let burst = |down| {
                self.params.queue_burst_hours.map_or(0.0, |hours| {
                    let since = ctx.now.timestamp() - (hours * 3600.0) as i64;
                    largest_burst(trades, &q.first().0, down, since.max(0) as u64)
                })
            };
            let need = times * size;
            let (need_bid, need_ask) = (need.max(burst(true)), need.max(burst(false)));
            let shallow = |need: f64| format!("less than {need:.0} shares ahead of a quote");
            bid = bid.min(behind(&book.bids, need_bid).ok_or_else(|| shallow(need_bid))?);
            ask = ask.max(behind(&book.asks, need_ask).ok_or_else(|| shallow(need_ask))?);
        }
        let crosses = book.asks.first().is_some_and(|l| l.price <= bid)
            || book.bids.first().is_some_and(|l| l.price >= ask);
        if crosses {
            return Err("the quotes would cross the book".into());
        }
        // A side that does not score carries its risk for nothing.
        let mut with_ours = book.clone();
        with_ours.bids.push(PriceLevel { price: bid, size });
        with_ours.asks.push(PriceLevel { price: ask, size });
        let mid = midpoint(&with_ours, m.min_size).unwrap_or(q.anchor);
        if score(m.max_spread, mid - bid) <= 0.0 || score(m.max_spread, ask - mid) <= 0.0 {
            return Err("a quote would sit outside the max spread".into());
        }
        let (ours, others) = scores(book, bid, ask, size, m.min_size, m.max_spread);
        if ours <= 0.0 {
            return Err("the quotes would not score".into());
        }
        let income = live_share.unwrap_or_else(|| share(ours, others)) * m.rate_per_day;
        if others > 0.0 && self.params.min_income_per_day.is_none() {
            return Err("others quote it too".into());
        }
        let floor = self.floor(ctx, staying);
        if income < floor {
            let whose = if live_share.is_some() {
                "the exchange puts our share at"
            } else {
                "our share is"
            };
            return Err(format!("{whose} ${income:.2}/day, under ${floor:.2}/day"));
        }
        Ok((bid, ask, income))
    }

    /// The least a market's share must be worth a day to enter it, or half
    /// that to stay: `min_income_per_day` in a market others quote too, and
    /// with `day_target_usd`, while the UTC day is short of the payout
    /// floor, what each of `max_markets` must earn for the rest of it to
    /// reach the floor. That is at least `min_income_per_day`, unless the
    /// payout is in reach: once all the markets quoted until midnight cost
    /// less than it, at `min_income_per_day` a day each (about what fills
    /// cost), a day that would otherwise pay nothing is rescued by quoting
    /// under it.
    fn floor(&self, ctx: &TickContext, staying: bool) -> f64 {
        let base = self.params.min_income_per_day.unwrap_or(0.0);
        let mut floor = base;
        if self.params.day_target_usd.is_some() && ctx.accrued_today < PAYOUT_MIN_USD {
            let left = (next_midnight(ctx.now) - ctx.now).num_seconds().max(60) as f64 / 86_400.0;
            let markets = self.params.max_markets as f64;
            let need = (PAYOUT_MIN_USD - ctx.accrued_today) / (left * markets);
            floor = if base * left * markets < PAYOUT_MIN_USD {
                need
            } else {
                base.max(need)
            };
        }
        if staying {
            floor * STAY_FRAC
        } else {
            floor
        }
    }

    /// Whether `m` can be quoted at all, before any request is spent on it.
    fn eligible(&self, m: &RewardMarket, ctx: &TickContext) -> bool {
        m.tokens.len() == 2
            && m.rate_per_day >= self.params.min_rate_per_day
            && m.min_size <= self.params.max_min_size
            && m.max_spread > 0.0
            && (self.params.recycle_fills || m.tokens.iter().all(|(t, _)| !ctx.entered.contains(t)))
            && self.ends_in_time(m.end_date.as_deref(), ctx.now)
            && burned(self.params.max_markout_loss, m, &ctx.markouts).is_none()
            && !self.leftovers(m, ctx)
    }

    /// Whether shares held in `m` are enough to offer back but too few to
    /// score: no buy goes on beside the offer, so the market would take a
    /// place and earn nothing. `exits` offers them without one.
    fn leftovers(&self, m: &RewardMarket, ctx: &TickContext) -> bool {
        self.params.recycle_fills
            && ctx.holdings.iter().any(|h| {
                h.condition_id == m.condition_id
                    && sellable(h.shares, h.cost).is_some_and(|shares| shares < m.min_size)
            })
    }

    /// Whether `q` opened less than `min_age_hours` ago. One without an
    /// opening time counts as old.
    fn is_new(&self, q: &Quoted, now: DateTime<Utc>) -> bool {
        self.params
            .min_age_hours
            .zip(q.opened)
            .is_some_and(|(hours, at)| ((now - at).num_seconds() as f64) < hours * 3600.0)
    }

    /// Whether `q` may be quoted beside `others` for its age: a new market
    /// only as the one new market, on a day still short of its payout, or
    /// while shares held there are offered back, with no buy beside them.
    fn age_allows<'a>(
        &self,
        q: &Quoted,
        mut others: impl Iterator<Item = &'a Quoted>,
        ctx: &TickContext,
    ) -> bool {
        let offering = || {
            self.params.recycle_fills
                && ctx.holdings.iter().any(|h| {
                    h.condition_id == q.market.condition_id && sellable(h.shares, h.cost).is_some()
                })
        };
        !self.is_new(q, ctx.now)
            || offering()
            || ctx.accrued_today < PAYOUT_MIN_USD && !others.any(|o| self.is_new(o, ctx.now))
    }

    /// Whether a market ending at `end` ends late enough to quote.
    fn ends_in_time(&self, end: Option<&str>, now: DateTime<Utc>) -> bool {
        end.and_then(|end| days_to_end(end, now))
            .is_some_and(|days| days >= self.params.min_days_to_end)
    }

    /// Looks at one candidate: its book, last trade and tick, and what our
    /// share of its pool would be worth a day. `Ok(None)` when it cannot be
    /// quoted, `Err` when a request failed and nothing is known about it.
    /// A market `quoted` already, by a run before a restart, is looked at
    /// only for where to quote it: what it pays is judged at the tick, with
    /// the hysteresis of a market staying.
    async fn probe(
        &self,
        ctx: &TickContext,
        mut market: RewardMarket,
        quoted: bool,
    ) -> Result<Option<(Quoted, f64)>, String> {
        // The list can still show a pool that has been cut: asked alone,
        // the exchange says what it pays now.
        market.rate_per_day = ctx
            .client
            .get_reward_rate(&market.condition_id)
            .await
            .map_err(|e| e.to_string())?;
        if market.rate_per_day < self.params.min_rate_per_day {
            return Ok(None);
        }
        let (first, second) = (market.tokens[0].0.clone(), market.tokens[1].0.clone());
        let book = ctx
            .client
            .get_order_book(&first)
            .await
            .map_err(|e| e.to_string())?;
        let trades = ctx
            .client
            .get_trades(&market.condition_id, 50)
            .await
            .map_err(|e| e.to_string())?;
        let Some(last) = fair_value(
            &trades,
            &first,
            ctx.now.timestamp(),
            self.params.max_anchor_age_days,
        ) else {
            return Ok(None);
        };
        // Our own live quotes, left by an earlier run, compete with nobody.
        // The book passed on stays whole: quoting takes them out itself.
        let others = without_own(book.clone(), &first, &second, &ctx.resting);
        let tick = ctx.client.get_tick_size(&first).await.unwrap_or(0.01);
        let mut q = Quoted {
            anchor: centre(
                &others,
                market.min_size,
                last,
                self.params.spread_frac * market.max_spread,
            ),
            market,
            tick,
            seen: None,
            since: ctx.now,
            opened: None,
        };
        let income = if quoted {
            f64::INFINITY
        } else {
            match self.quotes(&q, &others, &trades, ctx, false, None) {
                Ok((_, _, income)) => income,
                Err(_) => return Ok(None),
            }
        };
        // The list's end date is its event's: a market of the event can end
        // tonight. Its own end is what counts, from here on too.
        let Some((end, tags, opened)) = ctx
            .client
            .get_market_end(&q.market.condition_id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let skipped = tags.iter().any(|t| {
            self.params
                .skip_tags
                .iter()
                .any(|s| s.eq_ignore_ascii_case(t))
        });
        if (skipped && !quoted) || !self.ends_in_time(end.as_deref(), ctx.now) {
            return Ok(None);
        }
        q.opened = opened;
        if !quoted && !self.age_allows(&q, self.markets.iter(), ctx) {
            return Ok(None);
        }
        if let Some(frac) = self.params.max_move_frac.filter(|_| !quoted) {
            let history = ctx
                .client
                .get_price_history(&first, "1w", 60)
                .await
                .map_err(|e| e.to_string())?;
            let since = (ctx.now.timestamp() - MOVE_WINDOW_HOURS * 3600).max(0) as u64;
            if largest_move(&history, since) > frac * q.market.max_spread {
                return Ok(None);
            }
        }
        q.market.end_date = end;
        q.seen = Some((book, trades));
        Ok(Some((q, income)))
    }

    /// Re-reads the reward list and rebuilds the set of quoted markets:
    /// those already quoted that still have a pool, then of the markets it
    /// can quote those whose share pays the most, one market per event.
    /// Returns how many candidates could not be looked at because a request
    /// failed.
    async fn select(&mut self, ctx: &TickContext) -> Result<usize, String> {
        let list = ctx
            .client
            .get_reward_markets()
            .await
            .map_err(|e| format!("reward list: {e}"))?;
        let recycle = self.params.recycle_fills;
        // Recycling, a market it holds shares in is its own to quote again,
        // and looked at first; otherwise any market it ever entered is done.
        let own =
            |m: &RewardMarket| recycle && m.tokens.iter().any(|(t, _)| ctx.held.contains_key(t));
        // After a restart the strategy knows of no market it quotes, but
        // its live quotes still rest: the first pass takes their markets as
        // quoted now.
        let first_pass = self.rates_at.is_none();
        let resumed = |m: &RewardMarket| {
            first_pass
                && ctx
                    .resting
                    .iter()
                    .any(|o| o.mode == Mode::Live && m.tokens.iter().any(|(t, _)| *t == o.token_id))
        };
        // A market quoted now is kept over a new one paying more: leaving
        // is for when it stops paying enough.
        let current = |m: &RewardMarket| {
            resumed(m)
                || self
                    .markets
                    .iter()
                    .any(|q| q.market.condition_id == m.condition_id)
        };
        // An event the strategy holds a position in is taken already.
        let mut events: HashSet<String> = list
            .iter()
            .filter(|m| {
                m.tokens.iter().any(|(t, _)| {
                    if recycle {
                        ctx.held.contains_key(t)
                    } else {
                        ctx.entered.contains(t)
                    }
                })
            })
            .map(event_key)
            .collect();
        // Quoting nothing, it has no buys for the guard to watch while a long
        // pass runs, and what the top of the list leaves can sit far down it
        // (two $21 pools paying about 80¢ a day ranked near 450 on 2026-12-18):
        // it looks at every candidate.
        let mut checks = if self.markets.is_empty() {
            usize::MAX
        } else {
            (self.params.max_markets * CHECKS_PER_MARKET).max(MIN_CHECKS)
        };
        let mut failed = 0;
        // What the list says now of the markets quoted, to say why one goes.
        let listed: Vec<RewardMarket> = list
            .iter()
            .filter(|m| {
                let quoted = |q: &Quoted| q.market.condition_id == m.condition_id;
                self.markets.iter().any(quoted)
            })
            .cloned()
            .collect();
        // A market whose shares are offered back scores one side, which the
        // formula doesn't know: left for paying too little, it would be
        // chosen again at once, and left again. `exits` offers the shares.
        let hours = self.params.reselect_hours;
        self.left
            .retain(|_, at| ((ctx.now - *at).num_seconds() as f64) < hours * 3600.0);
        let mut candidates: Vec<RewardMarket> = list
            .into_iter()
            .filter(|m| self.eligible(m, ctx))
            .filter(|m| current(m) || !own(m) || !self.left.contains_key(&m.condition_id))
            .collect();
        candidates.sort_by_key(|m| (!current(m), !own(m)));
        // Each quotable market: first those quoted now, then its own, then
        // by what its share pays.
        let mut found: Vec<(u8, bool, f64, Quoted)> = Vec::new();
        let this = &*self;
        for batch in candidates.chunks(PROBE_BATCH) {
            if found.len() >= this.params.max_markets * RANK_DEPTH {
                break;
            }
            let looks = batch.iter().map(|market| {
                let current = this
                    .markets
                    .iter()
                    .find(|q| q.market.condition_id == market.condition_id);
                let resume = current.is_none() && resumed(market);
                let probe = current.is_none()
                    && checks > 0
                    && (own(market) || !events.contains(&event_key(market)));
                if probe && !resume {
                    checks -= 1;
                }
                async move {
                    match current {
                        Some(q) => Ok(this
                            .ends_in_time(q.market.end_date.as_deref(), ctx.now)
                            .then(|| {
                                let q = Quoted {
                                    market: RewardMarket {
                                        end_date: q.market.end_date.clone(),
                                        ..market.clone()
                                    },
                                    seen: None,
                                    ..q.clone()
                                };
                                (q, f64::INFINITY)
                            })),
                        None if probe || resume => this.probe(ctx, market.clone(), resume).await,
                        None => Ok(None),
                    }
                }
            });
            let looked = futures_util::future::join_all(looks).await;
            for (market, quoted) in batch.iter().zip(looked) {
                match quoted {
                    Ok(Some((q, income))) => {
                        let rank = if current(market) {
                            2
                        } else {
                            u8::from(own(market))
                        };
                        found.push((rank, own(market), income, q));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::debug!("rewards: probe failed: {e}");
                        failed += 1;
                    }
                }
            }
        }
        found.sort_by(|a, b| b.0.cmp(&a.0).then(b.2.total_cmp(&a.2)));
        let mut chosen: Vec<Quoted> = Vec::new();
        for (_, own, _, q) in found {
            if chosen.len() >= self.params.max_markets {
                break;
            }
            // Markets of one event move together.
            let event = event_key(&q.market);
            if events.contains(&event) && !own {
                continue;
            }
            if !self.age_allows(&q, chosen.iter(), ctx) {
                continue;
            }
            events.insert(event);
            chosen.push(q);
        }
        for q in &self.markets {
            let same = |m: &RewardMarket| m.condition_id == q.market.condition_id;
            if chosen.iter().any(|c| same(&c.market)) {
                continue;
            }
            let reason = match listed.iter().find(|m| same(m)) {
                None => "it is no longer on the reward list".to_string(),
                Some(m) if m.rate_per_day < self.params.min_rate_per_day => {
                    format!("its pool fell to ${:.2}/day", m.rate_per_day)
                }
                Some(m) if self.leftovers(m, ctx) => LEFTOVERS.to_string(),
                Some(_) => "it no longer qualifies".to_string(),
            };
            self.notes.push(leaving(q, &reason));
        }
        self.markets = chosen;
        self.rates_at = Some(ctx.now);
        self.next_refresh = Some(ctx.now + chrono::Duration::minutes(REFRESH_MINS));
        Ok(failed)
    }

    /// Switches the worst-paid of `kept`, `(market, USD a day)`, when it pays
    /// less than it takes to enter, for a market worth [`SWITCH_FACTOR`] times
    /// as much. Looks at a few candidates per call, over the ticks at all of
    /// them. The new market is quoted from the next tick, as the old one's
    /// quotes come off.
    async fn switch(&mut self, ctx: &TickContext, kept: &mut [(Quoted, f64)]) {
        let floor = self.floor(ctx, false);
        let settled = ctx.now - chrono::Duration::minutes(SWITCH_SETTLE_MINS);
        // A market with shares offered back keeps earning on them.
        let holds = |m: &RewardMarket| m.tokens.iter().any(|(t, _)| ctx.held.contains_key(t));
        let Some(worst) = (0..kept.len())
            .filter(|&i| kept[i].1 < floor && kept[i].0.since <= settled)
            .filter(|&i| !holds(&kept[i].0.market))
            .min_by(|&a, &b| kept[a].1.total_cmp(&kept[b].1))
        else {
            return;
        };
        let read_mins = |at: DateTime<Utc>| (ctx.now - at).num_minutes();
        if self.search.as_ref().is_none_or(|(at, rest)| {
            read_mins(*at) >= MAX_RATE_AGE_MINS || rest.is_empty() && read_mins(*at) >= REFILL_MINS
        }) {
            let mut list = match ctx.client.get_reward_markets().await {
                Ok(list) => list,
                Err(e) => {
                    tracing::warn!("rewards: reward list: {e}; not looking for a better market");
                    Vec::new()
                }
            };
            let held: HashSet<String> = list.iter().filter(|m| holds(m)).map(event_key).collect();
            list.retain(|m| self.eligible(m, ctx) && !held.contains(&event_key(m)));
            list.reverse();
            self.search = Some((ctx.now, list));
        }
        let hours = self.params.reselect_hours;
        self.left
            .retain(|_, at| ((ctx.now - *at).num_seconds() as f64) < hours * 3600.0);
        // Markets of one event move together; the one that goes makes room.
        let taken: HashSet<String> = kept
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != worst)
            .map(|(_, (q, _))| event_key(&q.market))
            .collect();
        let Some((_, rest)) = &mut self.search else {
            return;
        };
        let mut looks = rest.split_off(rest.len().saturating_sub(SWITCH_CHECKS));
        looks.retain(|m| {
            !self.left.contains_key(&m.condition_id)
                && !taken.contains(&event_key(m))
                && m.condition_id != kept[worst].0.market.condition_id
        });
        let stay = || {
            let others = kept.iter().enumerate().filter(|&(i, _)| i != worst);
            others.map(|(_, (q, _))| q)
        };
        let mut best: Option<(Quoted, f64)> = None;
        for batch in looks.chunks(PROBE_BATCH) {
            let probes = batch.iter().map(|m| self.probe(ctx, m.clone(), false));
            for look in futures_util::future::join_all(probes).await {
                match look {
                    Ok(Some(found))
                        if best.as_ref().is_none_or(|b| found.1 > b.1)
                            && self.age_allows(&found.0, stay(), ctx) =>
                    {
                        best = Some(found)
                    }
                    Ok(_) => {}
                    Err(e) => tracing::debug!("rewards: probe failed: {e}"),
                }
            }
        }
        let pays = kept[worst].1;
        let Some((mut new, income)) = best.filter(|(_, income)| *income >= SWITCH_FACTOR * pays)
        else {
            return;
        };
        // What it was judged on is old by the tick that quotes it.
        new.seen = None;
        let old = std::mem::replace(&mut kept[worst], (new, income)).0;
        self.notes.push(leaving(
            &old,
            &format!(
                "switching to {}, worth about ${income:.2}/day against ${pays:.2}/day",
                kept[worst].0.market.question
            ),
        ));
        self.left.insert(old.market.condition_id, ctx.now);
    }

    /// Reads the pool of every quoted market again — one request each, not
    /// the list — and drops those whose pool has ended or become too small.
    /// All or nothing: one failed read leaves every size as it was.
    async fn refresh_rates(&mut self, ctx: &TickContext) -> Result<(), String> {
        let reads = futures_util::future::join_all(
            self.markets
                .iter()
                .map(|q| ctx.client.get_reward_rate(&q.market.condition_id)),
        )
        .await;
        let rates: Vec<f64> = reads
            .into_iter()
            .collect::<Result<_, _>>()
            .map_err(|e| format!("reward pool: {e}"))?;
        for (q, rate) in self.markets.iter_mut().zip(rates) {
            q.market.rate_per_day = rate;
        }
        let min = self.params.min_rate_per_day;
        let notes = &mut self.notes;
        self.markets.retain(|q| {
            let keep = q.market.rate_per_day >= min;
            if !keep {
                notes.push(leaving(
                    q,
                    &format!("its pool fell to ${:.2}/day", q.market.rate_per_day),
                ));
            }
            keep
        });
        self.rates_at = Some(ctx.now);
        Ok(())
    }

    /// What the quotes resting in `q` earned over the last `minutes`: at the
    /// share the exchange reports for them (`live_share`, 0–1) when it has
    /// one, else at the formula's.
    fn accrue(
        &mut self,
        ctx: &TickContext,
        q: &Quoted,
        book: &OrderBook,
        minutes: f64,
        live_share: Option<f64>,
    ) {
        let m = &q.market;
        let resting = |token: &str, side: Side| {
            ctx.resting
                .iter()
                .find(|o| {
                    o.token_id == token && o.side == side && o.remaining() >= m.min_size - 1e-9
                })
                .map(|o| o.price)
        };
        // An order on the second outcome at p sits on the first's book at
        // 1 − p, on the other side.
        let (first, second) = (&q.first().0, &q.second().0);
        let bid =
            resting(first, Side::Buy).or_else(|| resting(second, Side::Sell).map(|p| 1.0 - p));
        let ask =
            resting(first, Side::Sell).or_else(|| resting(second, Side::Buy).map(|p| 1.0 - p));
        let formula = match (bid, ask) {
            (Some(bid), Some(ask)) => {
                let size = self.params.size(m);
                let (ours, others) = scores(book, bid, ask, size, m.min_size, m.max_spread);
                Some(share(ours, others))
            }
            _ => None,
        };
        let (share, note) = match (live_share, formula) {
            (Some(live), Some(f)) => (
                live,
                format!(
                    "exchange: {:.1}% of a ${:.0}/day pool (formula {:.1}%)",
                    live * 100.0,
                    m.rate_per_day,
                    f * 100.0
                ),
            ),
            (Some(live), None) => (
                live,
                format!(
                    "exchange: {:.1}% of a ${:.0}/day pool",
                    live * 100.0,
                    m.rate_per_day
                ),
            ),
            (None, Some(f)) => (
                f,
                format!(
                    "estimate: {:.0}% of a ${:.0}/day pool",
                    f * 100.0,
                    m.rate_per_day
                ),
            ),
            (None, None) => return,
        };
        if share > 0.0 && minutes > 0.0 {
            self.pending.push(Accrual {
                condition_id: m.condition_id.clone(),
                usd: m.rate_per_day / 1440.0 * share * minutes,
                note,
            });
        }
    }
}

impl Strategy for Rewards {
    fn evaluate<'a>(
        &'a mut self,
        ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>> {
        Box::pin(async move {
            // The day's target reached: no more fills to risk until the next
            // UTC day. A choice, not a payout limit: what a day earns past
            // the floor is paid in full.
            if let Some(target) = self
                .params
                .day_target_usd
                .filter(|t| ctx.accrued_today >= *t)
            {
                if !self.done {
                    self.notes.push(format!(
                        "done for the UTC day: ${:.2} earned, at the ${target:.2} target",
                        ctx.accrued_today
                    ));
                }
                self.markets.clear();
                self.watching.clear();
                self.last_tick = Some(ctx.now);
                self.done = true;
                // Not a time: going from paper to live, the count drops from
                // the estimate to the exchange's, and the day goes on.
                self.next_select = None;
                return Ok(if self.params.recycle_fills {
                    exits(ctx, &HashSet::new()).await
                } else {
                    Vec::new()
                });
            }
            self.done = false;
            let mut pool_ended = false;
            if self.next_select.is_none_or(|at| ctx.now >= at) {
                let first_pass = self.next_select.is_none();
                let selected = self.select(ctx).await;
                let none = selected.is_ok() && self.markets.is_empty();
                let short = self.markets.len() < self.params.max_markets;
                match selected {
                    // Short of markets because requests failed: the pass
                    // says little about what can be quoted.
                    Ok(failed) if failed > 0 && self.markets.len() < self.params.max_markets => {
                        self.next_select = Some(ctx.now + chrono::Duration::minutes(RETRY_MINS));
                        tracing::warn!(
                            "rewards: {failed} markets could not be read; \
                             choosing again in {RETRY_MINS} minutes"
                        );
                    }
                    // A book short of markets looks again soon, as one that
                    // lost a market does: an empty place earns nothing until
                    // the next pass, hours away.
                    Ok(_) if short => {
                        self.next_select = Some(ctx.now + chrono::Duration::minutes(REFILL_MINS));
                    }
                    Ok(_) => {
                        let secs = (self.params.reselect_hours * 3600.0) as i64;
                        self.next_select = Some(ctx.now + chrono::Duration::seconds(secs));
                    }
                    Err(e) => {
                        self.next_select = Some(ctx.now + chrono::Duration::minutes(RETRY_MINS));
                        if first_pass {
                            return Err(e);
                        }
                        tracing::warn!("rewards: {e}; keeping the current markets");
                    }
                }
                // Otherwise a book with nothing to quote is silent until it
                // looks again.
                if let Some(at) = self.next_select.filter(|_| none) {
                    let floor = self.floor(ctx, false);
                    let floor = if floor > 0.0 {
                        format!(" (entry floor ${floor:.2}/day)")
                    } else {
                        String::new()
                    };
                    self.notes.push(format!(
                        "no market qualifies{floor}; looking again at {}",
                        at.with_timezone(&chrono::Local).format("%H:%M")
                    ));
                }
            } else if self.next_refresh.is_some_and(|at| ctx.now >= at) {
                self.next_refresh = Some(ctx.now + chrono::Duration::minutes(REFRESH_MINS));
                let had = self.markets.len();
                if let Err(e) = self.refresh_rates(ctx).await {
                    tracing::warn!("rewards: {e}; pool sizes not refreshed");
                }
                pool_ended = self.markets.len() < had;
            }
            let rates_known = self
                .rates_at
                .is_some_and(|at| (ctx.now - at).num_minutes() < MAX_RATE_AGE_MINS);
            let minutes = self.last_tick.filter(|_| rates_known).map_or(0.0, |last| {
                ((ctx.now - last).num_seconds() as f64 / 60.0).clamp(0.0, MAX_ACCRUAL_MINS)
            });
            self.last_tick = Some(ctx.now);
            let before = self.markets.len();

            let max_loss = self.params.max_markout_loss;
            self.markets.retain(|q| {
                let loss = burned(max_loss, &q.market, &ctx.markouts);
                if let Some(loss) = loss {
                    self.notes.push(leaving(
                        q,
                        &format!(
                            "a fill stood {:.1}¢ a share against us an hour later",
                            loss * 100.0
                        ),
                    ));
                }
                loss.is_none()
            });

            let (left, markets): (Vec<_>, Vec<_>) = std::mem::take(&mut self.markets)
                .into_iter()
                .partition(|q| self.leftovers(&q.market, ctx));
            self.markets = markets;
            self.notes
                .extend(left.iter().map(|q| leaving(q, LEFTOVERS)));

            let (markets, left): (Vec<_>, Vec<_>) = std::mem::take(&mut self.markets)
                .into_iter()
                .partition(|q| self.age_allows(q, std::iter::empty(), ctx));
            self.markets = markets;
            let hours = self.params.min_age_hours.unwrap_or_default();
            let reason = format!(
                "it opened under {hours} hours ago and the day has reached its \
                 ${PAYOUT_MIN_USD:.0} payout"
            );
            self.notes.extend(left.iter().map(|q| leaving(q, &reason)));

            // Unless it recycles them, a fill on either side ends the market
            // for this strategy.
            if !self.params.recycle_fills {
                self.markets.retain(|q| {
                    let filled = q.market.tokens.iter().any(|(t, _)| ctx.entered.contains(t));
                    if filled {
                        self.notes.push(leaving(q, "a quote filled"));
                    }
                    !filled
                });
            }

            let mut intents = Vec::new();
            let mut kept = Vec::new();
            let mut watching = Vec::new();
            let mut markets = std::mem::take(&mut self.markets);
            // Live, the exchange says what share its live orders have; the
            // formula stands in for paper quotes and when it can't be read.
            let exchange = if ctx.resting.iter().any(|o| o.mode == Mode::Live) {
                match ctx.client.get_reward_percentages().await {
                    Ok(shares) => Some(shares),
                    Err(e) => {
                        tracing::warn!("rewards: reward shares unreadable: {e}");
                        None
                    }
                }
            } else {
                None
            };
            // Every market's book and tape, read together — unless the
            // pass that chose it, or the engine, has read them this tick.
            let seen: Vec<_> = markets.iter_mut().map(|q| q.seen.take()).collect();
            let reads = futures_util::future::join_all(markets.iter().zip(seen).map(
                |(q, seen)| async move {
                    if let Some((book, trades)) = seen {
                        return (Some(book), Some(trades));
                    }
                    let condition_id = &q.market.condition_id;
                    let book = async { ctx.client.get_order_book(&q.first().0).await.ok() };
                    let tape = async {
                        match ctx.tapes.get(condition_id) {
                            Some(trades) => Some(trades.clone()),
                            None => ctx.client.get_trades(condition_id, 50).await.ok(),
                        }
                    };
                    futures_util::future::join(book, tape).await
                },
            ))
            .await;
            for (mut q, (book, trades)) in markets.into_iter().zip(reads) {
                let m = q.market.clone();
                let Some(book) = book else {
                    // Blind this tick: say nothing, which cancels the quotes.
                    kept.push((q, f64::INFINITY));
                    continue;
                };
                let book = without_own(book, &q.first().0, &q.second().0, &ctx.resting);
                // Listed only while our orders score; absent, they earn
                // nothing — but a market just entered may not be listed
                // yet, so only a share it does list judges the market.
                let reported = exchange
                    .as_ref()
                    .and_then(|s| s.get(&m.condition_id).map(|p| p / 100.0));
                let live_share = exchange.as_ref().map(|_| reported.unwrap_or(0.0));
                self.accrue(ctx, &q, &book, minutes, live_share);
                // Follow the midpoint, but not every wiggle: requote only
                // once it has moved half the quoting distance.
                // A tape that cannot be read leaves the anchor where it is.
                if let Some(trades) = &trades {
                    let Some(last) = fair_value(
                        trades,
                        &q.first().0,
                        ctx.now.timestamp(),
                        self.params.max_anchor_age_days,
                    ) else {
                        // The last trade has aged out or left the band:
                        // out until the next pass.
                        self.notes.push(leaving(
                            &q,
                            "its last trade is too old or outside 0.10–0.90",
                        ));
                        continue;
                    };
                    let s = self.params.spread_frac * m.max_spread;
                    let latest = centre(&book, m.min_size, last, s);
                    let moved = (latest - q.anchor).abs();
                    if moved > self.params.spread_frac * m.max_spread / 2.0 {
                        q.anchor = latest;
                    }
                }
                let (bid, ask, income) = match self.quotes(
                    &q,
                    &book,
                    trades.as_deref().unwrap_or(&[]),
                    ctx,
                    true,
                    reported,
                ) {
                    Ok(quotes) => quotes,
                    Err(reason) => {
                        // Out until the next pass.
                        self.notes.push(leaving(&q, &reason));
                        self.left.insert(m.condition_id, ctx.now);
                        continue;
                    }
                };
                let context = serde_json::json!({
                    "anchor": q.anchor,
                    "max_spread": m.max_spread,
                    "rate_per_day": m.rate_per_day,
                });
                // Each side is a buy, or — recycling — a sell of the shares
                // held of the other outcome: the bid on the first is a sell
                // of the second, the ask on it a sell of the first, offered
                // from what they cost (`offer_price`; shares the ledger has
                // no cost for go at the quote's own price, 1 − bid or ask).
                // Holdings too small for an order of their own stay held.
                // While shares are offered back, the other side's buy stays
                // off: it would add to them, lower each time the price falls.
                let (first, second) = (&m.tokens[0], &m.tokens[1]);
                let size = self.params.size(&m);
                let holding = |token: &str| {
                    ctx.held
                        .get(token)
                        .filter(|_| self.params.recycle_fills)
                        .map(|&shares| (shares, ctx.holdings.iter().find(|h| h.token_id == token)))
                };
                let fee_rate = if holding(&first.0).or(holding(&second.0)).is_some() {
                    let fee = ctx.client.get_taker_fee_rate(&m.condition_id).await;
                    fee.ok().flatten().unwrap_or(EXIT_UNKNOWN_FEE_RATE)
                } else {
                    EXIT_UNKNOWN_FEE_RATE
                };
                let offer = |token: &str, book: &OrderBook, fair: f64, quoted: f64| {
                    let (shares, h) = holding(token)?;
                    let price = match h {
                        Some(h) => offer_price(
                            book,
                            q.tick,
                            h.cost,
                            h.bought_at,
                            ctx.now,
                            fee_rate,
                            Some(fair + EXIT_INSIDE_FRAC * m.max_spread),
                        )?,
                        None => quoted,
                    };
                    sellable(shares, price).map(|shares| (price, shares))
                };
                let (held_second, held_first) = (
                    offer(&second.0, &flipped(&book), 1.0 - q.anchor, 1.0 - bid),
                    offer(&first.0, &book, q.anchor, ask),
                );
                let sides = [
                    match (held_second, held_first) {
                        (Some((price, shares)), _) => Some((second, Side::Sell, price, shares)),
                        (None, Some(_)) => None,
                        (None, None) => Some((first, Side::Buy, bid, size)),
                    },
                    match (held_first, held_second) {
                        (Some((price, shares)), _) => Some((first, Side::Sell, price, shares)),
                        (None, Some(_)) => None,
                        (None, None) => Some((second, Side::Buy, 1.0 - ask, size)),
                    },
                ];
                watching.push(Watch {
                    condition_id: m.condition_id.clone(),
                    first: first.0.clone(),
                    second: second.0.clone(),
                    anchor: q.anchor,
                    bid,
                    ask,
                });
                for ((token, outcome), side, price, size) in sides.into_iter().flatten() {
                    intents.push(Intent {
                        token_id: token.clone(),
                        condition_id: m.condition_id.clone(),
                        // The key the markets were chosen by, so risk
                        // counts the same events.
                        event_slug: event_key(&m),
                        outcome: outcome.clone(),
                        side,
                        limit_price: (price * 1e6).round() / 1e6,
                        size,
                        order_type: OrderType::Gtc,
                        label: format!("{} — {}", m.question, outcome),
                        context: context.clone(),
                    });
                }
                kept.push((q, income));
            }
            if self.params.recycle_fills {
                let quoted: HashSet<&str> = kept
                    .iter()
                    .map(|(q, _)| q.market.condition_id.as_str())
                    .collect();
                intents.extend(exits(ctx, &quoted).await);
            }
            // A market lost between passes is replaced at the next tick, not
            // hours later.
            if (kept.len() < before || pool_ended)
                && kept.len() < self.params.max_markets
                && self.next_select.is_none_or(|at| at > ctx.now)
            {
                self.next_select = Some(ctx.now);
            }
            // With a place free, the next pass fills it first.
            if kept.len() >= self.params.max_markets {
                self.switch(ctx, &mut kept).await;
            }
            self.markets = kept.into_iter().map(|(q, _)| q).collect();
            self.watching = watching;
            Ok(intents)
        })
    }

    fn fills_at_touch(&self) -> bool {
        self.params.fill_at_touch
    }

    fn quotes_in_pairs(&self) -> bool {
        true
    }

    fn day_target_usd(&self) -> Option<f64> {
        self.params.day_target_usd
    }

    fn accruals(&mut self) -> Vec<Accrual> {
        std::mem::take(&mut self.pending)
    }

    fn notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    fn watches(&self) -> Vec<Watch> {
        if self.params.guard {
            self.watching.clone()
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(price: f64, size: f64) -> PriceLevel {
        PriceLevel { price, size }
    }

    fn book(bids: &[(f64, f64)], asks: &[(f64, f64)]) -> OrderBook {
        OrderBook {
            token_id: "first".into(),
            bids: bids.iter().map(|&(p, s)| level(p, s)).collect(),
            asks: asks.iter().map(|&(p, s)| level(p, s)).collect(),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn score_is_quadratic_and_ends_at_the_max_spread() {
        assert_eq!(score(0.04, 0.0), 1.0);
        assert!(close(score(0.04, 0.02), 0.25));
        assert!(close(score(0.04, 0.03), 0.0625));
        assert_eq!(score(0.04, 0.04), 0.0);
        assert_eq!(score(0.04, 0.10), 0.0);
    }

    #[test]
    fn alone_in_an_empty_or_wide_book_we_have_the_whole_score() {
        // 0.03 out on each side of 0.50 under a 0.04 max spread.
        for b in [book(&[], &[]), book(&[(0.33, 80.0)], &[(0.67, 80.0)])] {
            let (ours, others) = scores(&b, 0.47, 0.53, 20.0, 20.0, 0.04);
            assert!(close(ours, 20.0 * 0.0625), "{ours}");
            assert_eq!(others, 0.0);
            assert_eq!(share(ours, others), 1.0);
        }
    }

    #[test]
    fn competing_depth_takes_its_share() {
        // A tighter two-sided maker: the midpoint stays 0.50.
        let b = book(&[(0.49, 100.0)], &[(0.51, 100.0)]);
        let (ours, others) = scores(&b, 0.47, 0.53, 20.0, 20.0, 0.04);
        assert!(close(ours, 20.0 * 0.0625));
        assert!(close(others, 100.0 * 0.5625));
        assert!(close(share(ours, others), 1.25 / (1.25 + 56.25)));
    }

    #[test]
    fn orders_under_the_minimum_size_neither_score_nor_move_the_midpoint() {
        let b = book(&[(0.49, 19.0)], &[(0.50, 5.0)]);
        let (ours, others) = scores(&b, 0.47, 0.53, 20.0, 20.0, 0.04);
        assert!(close(ours, 20.0 * 0.0625));
        assert_eq!(others, 0.0);
    }

    #[test]
    fn a_better_bid_moves_the_midpoint_away_from_our_quotes() {
        // A 0.49 bid makes the midpoint 0.51: our bid is now 0.04 away.
        let b = book(&[(0.49, 50.0)], &[]);
        let (ours, others) = scores(&b, 0.47, 0.53, 20.0, 20.0, 0.04);
        // Our ask scores (0.02 out), our bid does not: single-sided, a third.
        assert!(close(ours, 20.0 * 0.25 / 3.0), "{ours}");
        // Their bid alone, 0.02 out, also at a third.
        assert!(close(others, 50.0 * 0.25 / 3.0), "{others}");
    }

    #[test]
    fn near_the_ends_single_sided_liquidity_does_not_score() {
        // Midpoint 0.05: outside 0.10–0.90.
        let b = book(&[(0.04, 100.0)], &[]);
        let (ours, others) = scores(&b, 0.03, 0.06, 20.0, 20.0, 0.04);
        // We are two-sided: the smaller side counts.
        assert!(ours > 0.0);
        // They are one-sided: nothing.
        assert_eq!(others, 0.0);
    }

    #[test]
    fn quotes_sit_inside_the_max_spread_on_the_tick() {
        // 0.8 × 0.045 = 0.036 out, on a 0.01 tick: moved in to 0.03.
        assert_eq!(quote_prices(0.50, 0.045, 0.8, 0.01), Some((0.47, 0.53)));
        // An anchor off the tick: each side to the nearest tick inside.
        assert_eq!(quote_prices(0.503, 0.045, 0.8, 0.01), Some((0.47, 0.53)));
        // A finer tick keeps more of the distance.
        assert_eq!(quote_prices(0.50, 0.045, 0.8, 0.001), Some((0.464, 0.536)));
        for (anchor, v, tick) in [
            (0.50, 0.045, 0.01),
            (0.317, 0.035, 0.01),
            (0.62, 0.055, 0.001),
        ] {
            let (bid, ask) = quote_prices(anchor, v, 0.8, tick).unwrap();
            assert!(anchor - bid < v && ask - anchor < v, "{anchor} {bid} {ask}");
        }
    }

    #[test]
    fn no_quote_when_the_tick_is_too_coarse_or_the_price_too_near_an_end() {
        // 0.8 × 0.005 = 0.004 out: both sides round to the anchor's tick.
        assert_eq!(quote_prices(0.50, 0.005, 0.8, 0.01), None);
        // The bid would be at or below zero.
        assert_eq!(quote_prices(0.02, 0.045, 0.8, 0.01), None);
        assert_eq!(quote_prices(0.98, 0.045, 0.8, 0.01), None);
    }

    fn trade(token: &str, ts: u64, price: f64) -> Trade {
        Trade {
            token_id: token.into(),
            timestamp: ts,
            price,
            size: 10.0,
            side: None,
        }
    }

    #[test]
    fn the_anchor_is_the_newest_print_in_terms_of_the_first_outcome() {
        let now = 1_000_000;
        let tape = [
            trade("first", 900_000, 0.40),
            trade("second", 950_000, 0.55),
        ];
        // The newest print is on the second outcome: 1 − 0.55.
        assert!(close(anchor(&tape, "first", now, 7.0).unwrap(), 0.45));
        assert_eq!(anchor(&tape[..1], "first", now, 7.0), Some(0.40));
        // 100,000 s is over a day old.
        assert_eq!(anchor(&tape[..1], "first", now, 1.0), None);
        assert_eq!(anchor(&[], "first", now, 7.0), None);
    }

    #[test]
    fn params_are_validated_with_the_field_named() {
        let build = |text: &str| construct(&text.parse::<toml::Value>().unwrap()).map(|_| ());
        assert_eq!(build(""), Ok(()));
        assert!(build("spread_frac = 1.0")
            .unwrap_err()
            .contains("spread_frac"));
        assert!(build("max_markets = 0")
            .unwrap_err()
            .contains("max_markets"));
        assert!(build("min_rate_per_day = 0")
            .unwrap_err()
            .contains("min_rate_per_day"));
        assert!(build("quote_shares = 0")
            .unwrap_err()
            .contains("quote_shares"));
        assert!(build("min_age_hours = 0")
            .unwrap_err()
            .contains("min_age_hours"));
        assert!(build("max_marketz = 3")
            .unwrap_err()
            .starts_with("params: "));
    }

    // ── against a mock API ───────────────────────────────────────────────────

    use std::sync::Arc;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A server whose reward list has market `m1` (tokens `m1-yes`/`m1-no`,
    /// 20-share orders within 4.5¢) and whose book for it is wide and empty
    /// of scoring orders.
    async fn server() -> MockServer {
        server_with_book(&[(0.33, 80.0)], &[(0.67, 80.0)]).await
    }

    /// [`server`] with `m1-yes`'s book given as (price, size) levels.
    async fn server_with_book(bids: &[(f64, f64)], asks: &[(f64, f64)]) -> MockServer {
        let levels = |l: &[(f64, f64)]| {
            l.iter()
                .map(|&(p, s)| serde_json::json!({ "price": p.to_string(), "size": s.to_string() }))
                .collect::<Vec<_>>()
        };
        let server = MockServer::start().await;
        let row = serde_json::json!({
            "condition_id": "m1",
            "question": "Question?",
            "event_slug": "e1",
            "end_date": "2099-06-01 00:00:00+00",
            "rewards_min_size": 20,
            "rewards_max_spread": 4.5,
            "rewards_config": [{ "rate_per_day": 100.0 }],
            "tokens": [
                { "token_id": "m1-yes", "outcome": "Yes" },
                { "token_id": "m1-no", "outcome": "No" },
            ],
        });
        Mock::given(method("GET"))
            .and(path("/rewards/markets/multi"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [row], "next_cursor": "LTE=" })),
            )
            .mount(&server)
            .await;
        // Asked alone, the same pool; tests change it at a higher priority.
        Mock::given(method("GET"))
            .and(path("/rewards/markets/m1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [row], "next_cursor": "LTE=" })),
            )
            .with_priority(10)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/markets"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{ "endDate": "2099-06-01T00:00:00Z" }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/book"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "bids": levels(bids),
                "asks": levels(asks),
            })))
            .mount(&server)
            .await;
        server
    }

    /// The tape of every market for its next `first_n` reads: one print on
    /// `m1-yes` at `price`, `age` seconds before `now`.
    async fn tape(server: &MockServer, now: DateTime<Utc>, price: f64, age: i64, first_n: u64) {
        let print = serde_json::json!({
            "side": "BUY",
            "token_id": "m1-yes",
            "condition_id": "m1",
            "price": price,
            "size": 50.0,
            "timestamp": now.timestamp() - age,
        });
        Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": [print] })),
            )
            .up_to_n_times(first_n)
            .mount(server)
            .await;
    }

    fn ctx(server: &MockServer, now: DateTime<Utc>) -> TickContext {
        let uri = server.uri();
        TickContext {
            client: Arc::new(crate::client::PolyClient::new_test(&uri, &uri, &uri)),
            now,
            stake_usd: 50.0,
            entered: HashSet::new(),
            held: Default::default(),
            holdings: Vec::new(),
            resting: Vec::new(),
            tapes: Default::default(),
            markouts: Vec::new(),
            accrued_today: 0.0,
        }
    }

    /// `quotes` as orders resting on the book.
    fn resting(quotes: &[Intent]) -> Vec<crate::engine::ledger::RestingOrder> {
        quotes
            .iter()
            .map(|q| crate::engine::ledger::RestingOrder {
                id: 0,
                strategy: "book".into(),
                mode: crate::engine::Mode::Paper,
                order_id: None,
                tape_filled: 0.0,
                token_id: q.token_id.clone(),
                condition_id: q.condition_id.clone(),
                side: q.side,
                price: q.limit_price,
                size: q.size,
                filled: 0.0,
                label: q.label.clone(),
                tape_ts: 0,
                placed: 0,
            })
            .collect()
    }

    fn strategy() -> Box<dyn Strategy> {
        construct(&toml::Value::Table(Default::default())).unwrap()
    }

    #[test]
    fn our_live_quotes_are_taken_out_of_the_book_and_paper_ones_never_were() {
        let quotes = vec![
            Intent {
                token_id: "first".into(),
                limit_price: 0.46,
                ..test_quote()
            },
            Intent {
                token_id: "second".into(),
                limit_price: 0.46,
                ..test_quote()
            },
        ];
        let mut live = resting(&quotes);
        for o in &mut live {
            o.mode = Mode::Live;
        }
        // Ours: 20 bid at 0.46, and the second's bid as a 0.54 ask. Someone
        // else's 30 shares share our bid level.
        let b = book(&[(0.46, 50.0), (0.40, 100.0)], &[(0.54, 20.0)]);
        let levels = |l: &[PriceLevel]| l.iter().map(|l| (l.price, l.size)).collect::<Vec<_>>();
        let mine = without_own(b.clone(), "first", "second", &live);
        assert_eq!(levels(&mine.bids), [(0.46, 30.0), (0.40, 100.0)]);
        assert!(mine.asks.is_empty());

        for o in &mut live {
            o.mode = Mode::Paper;
        }
        let paper = without_own(b.clone(), "first", "second", &live);
        assert_eq!(levels(&paper.bids), levels(&b.bids));
        assert_eq!(levels(&paper.asks), levels(&b.asks));
    }

    fn test_quote() -> Intent {
        Intent {
            token_id: String::new(),
            condition_id: "m".into(),
            event_slug: "e".into(),
            outcome: "Yes".into(),
            side: Side::Buy,
            limit_price: 0.5,
            size: 20.0,
            order_type: OrderType::Gtc,
            label: "q".into(),
            context: serde_json::Value::Null,
        }
    }

    #[tokio::test]
    async fn a_pass_cut_short_by_failed_requests_is_tried_again_soon() {
        let server = server().await;
        let now = Utc::now();
        // The tape cannot be read on the first pass.
        Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .respond_with(ResponseTemplate::new(400))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();

        assert!(rewards
            .evaluate(&ctx(&server, now))
            .await
            .unwrap()
            .is_empty());
        // Not after ten minutes of a six-hour wait, but after the retry delay.
        let soon = now + chrono::Duration::minutes(RETRY_MINS - 1);
        assert!(rewards
            .evaluate(&ctx(&server, soon))
            .await
            .unwrap()
            .is_empty());
        let later = now + chrono::Duration::minutes(RETRY_MINS + 1);
        assert_eq!(
            rewards.evaluate(&ctx(&server, later)).await.unwrap().len(),
            2
        );
    }

    #[tokio::test]
    async fn a_dropped_market_is_replaced_at_the_next_tick_not_the_next_pass() {
        let server = server().await;
        let now = Utc::now();
        // Chosen at 0.50; the next tick's print leaves the band; then the
        // market is quiet at 0.50 again.
        tape(&server, now, 0.50, 3600, 1).await;
        tape(&server, now, 0.94, 60, 1).await;
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();
        let at = |mins: i64| ctx(&server, now + chrono::Duration::minutes(mins));

        assert_eq!(rewards.evaluate(&at(0)).await.unwrap().len(), 2);
        assert!(
            rewards.evaluate(&at(1)).await.unwrap().is_empty(),
            "dropped"
        );
        // Hours before the six-hour pass.
        assert_eq!(rewards.evaluate(&at(2)).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn quotes_end_when_the_last_trade_ages_out() {
        let server = server().await;
        let now = Utc::now();
        // Six days old against a seven-day limit.
        tape(&server, now, 0.50, 6 * 86_400, u64::MAX).await;
        let mut rewards = strategy();

        assert_eq!(rewards.evaluate(&ctx(&server, now)).await.unwrap().len(), 2);
        assert!(rewards.notes().is_empty());
        let later = now + chrono::Duration::days(2);
        assert!(rewards
            .evaluate(&ctx(&server, later))
            .await
            .unwrap()
            .is_empty());
        // The engine log says why.
        let notes = rewards.notes();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("last trade is too old"), "{notes:?}");
    }

    #[test]
    fn the_centre_is_where_the_quotes_sit_evenly_around_the_scoring_midpoint() {
        let s = 0.036;
        // Others inside the quotes on both sides: their midpoint. A 5-share
        // bid is under the minimum: it neither scores nor counts.
        let b = book(&[(0.48, 5.0), (0.47, 100.0)], &[(0.49, 100.0)]);
        assert!(close(midpoint(&b, 20.0).unwrap(), 0.48));
        assert!(close(centre(&b, 20.0, 0.51, s), 0.48));
        // Outside on both: the quotes make the midpoint, the last trade
        // stays the centre.
        let wide = book(&[(0.33, 80.0)], &[(0.67, 80.0)]);
        assert!(close(centre(&wide, 20.0, 0.40, s), 0.40));
        // A bid inside, an ask outside: the quote's bid meets theirs.
        let one = book(&[(0.45, 100.0)], &[(0.67, 100.0)]);
        assert!(close(centre(&one, 20.0, 0.40, s), 0.45 + s));
        // Pulled out of 0.10–0.90: the last trade.
        let low = book(&[(0.03, 100.0)], &[(0.05, 100.0)]);
        assert_eq!(centre(&low, 20.0, 0.2, s), 0.2);
    }

    #[test]
    fn the_largest_move_counts_only_the_window() {
        let history = [(0, 0.30), (3600, 0.50), (7200, 0.52), (10_800, 0.49)];
        assert!(close(largest_move(&history, 0), 0.20));
        assert!(close(largest_move(&history, 3600), 0.03));
        assert_eq!(largest_move(&history, 10_800), 0.0);
    }

    /// `m1-yes`'s hourly price over the last hours, oldest first.
    async fn history(server: &MockServer, now: DateTime<Utc>, prices: &[f64]) {
        let n = prices.len() as i64;
        let points: Vec<_> = prices
            .iter()
            .enumerate()
            .map(|(i, p)| {
                serde_json::json!({ "timestamp": now.timestamp() - (n - i as i64) * 3600, "price": p })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/v2/prices-history"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": points })),
            )
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_market_whose_price_jumps_is_not_quoted() {
        for (prices, quoted) in [
            // 3¢ an hour at most, under the 4.5¢ max spread.
            (&[0.47, 0.50, 0.48, 0.50][..], true),
            // A 6¢ hour.
            (&[0.47, 0.50, 0.44, 0.50][..], false),
        ] {
            let server = server().await;
            let now = Utc::now();
            tape(&server, now, 0.50, 3600, u64::MAX).await;
            history(&server, now, prices).await;
            let mut rewards = strategy_with("max_move_frac = 1.0");
            let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
            assert_eq!(!quotes.is_empty(), quoted, "{prices:?}");
        }
    }

    #[tokio::test]
    async fn quotes_sit_behind_enough_of_others_orders() {
        // 1,000 shares wanted ahead. Bids: 900 down to 0.46, 1,400 to 0.44,
        // so the bid moves out from 0.45 to 0.44. Asks: 1,000 at 0.49, so
        // the ask stays at 0.51.
        let bids = [(0.47, 500.0), (0.46, 400.0), (0.44, 500.0)];
        let server = server_with_book(&bids, &[(0.49, 1000.0)]).await;
        let now = Utc::now();
        tape(&server, now, 0.48, 3600, u64::MAX).await;
        let params = "min_queue_ahead = 50\nmin_income_per_day = 0.01";
        let quotes = strategy_with(params)
            .evaluate(&ctx(&server, now))
            .await
            .unwrap();
        let prices: Vec<_> = quotes.iter().map(|q| q.limit_price).collect();
        assert_eq!(prices, [0.44, 0.49]);

        // Only 100 shares of asks, or the 1,000 so far out that an ask
        // behind them would not score: no quotes at all.
        for asks in [&[(0.49, 100.0)][..], &[(0.49, 100.0), (0.56, 1000.0)]] {
            let server = server_with_book(&bids, asks).await;
            tape(&server, now, 0.48, 3600, u64::MAX).await;
            let quotes = strategy_with(params)
                .evaluate(&ctx(&server, now))
                .await
                .unwrap();
            assert!(quotes.is_empty(), "{asks:?}");
        }
    }

    fn print(token: &str, side: Side, size: f64, timestamp: u64) -> Trade {
        Trade {
            token_id: token.into(),
            timestamp,
            price: 0.5,
            size,
            side: Some(side),
        }
    }

    #[test]
    fn a_burst_is_one_sides_trades_seconds_apart_added_up() {
        let trades = [
            // Hitting the bids: Yes sold, and No bought (a Yes bid matched).
            print("y", Side::Sell, 60.0, 1000),
            print("n", Side::Buy, 40.0, 1001),
            print("y", Side::Sell, 7.0, 1002),
            // An ask taken in between belongs to the other side's bursts.
            print("y", Side::Buy, 500.0, 1001),
            // Three seconds on: a new burst.
            print("y", Side::Sell, 100.0, 1005),
            // Before the window.
            print("y", Side::Sell, 900.0, 10),
        ];
        assert_eq!(largest_burst(&trades, "y", true, 100), 107.0);
        assert_eq!(largest_burst(&trades, "y", true, 0), 900.0);
        assert_eq!(largest_burst(&trades, "y", false, 100), 500.0);
        assert_eq!(largest_burst(&[], "y", true, 0), 0.0);
    }

    #[tokio::test]
    async fn a_larger_quote_enters_on_a_larger_share_and_never_under_the_minimum() {
        // Others' 40 shares a side at our prices: 20 of ours are a third of
        // the $100 pool, 40 are half.
        let server = server_with_book(&[(0.48, 40.0)], &[(0.52, 40.0)]).await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let sizes = |params: &'static str| {
            let at = ctx(&server, now);
            async move {
                let quotes = strategy_with(params).evaluate(&at).await.unwrap();
                quotes.iter().map(|q| q.size).collect::<Vec<_>>()
            }
        };
        let base = "min_income_per_day = 1.0";
        assert_eq!(sizes(base).await, [20.0, 20.0]);
        assert_eq!(
            sizes("min_income_per_day = 1.0\nquote_shares = 30").await,
            [30.0, 30.0]
        );
        assert_eq!(
            sizes("min_income_per_day = 1.0\nquote_shares = 5").await,
            [20.0, 20.0]
        );
        // The bar 20 shares miss, 60 clear.
        let (small, large) = (
            sizes("min_income_per_day = 25.0").await,
            sizes("min_income_per_day = 25.0\nquote_shares = 60").await,
        );
        assert!(small.is_empty(), "{small:?}");
        assert_eq!(large, [60.0, 60.0]);
    }

    #[tokio::test]
    async fn a_quote_sits_behind_the_largest_recent_burst_on_its_side() {
        let bids = [(0.47, 500.0), (0.46, 400.0), (0.44, 500.0)];
        let server = server_with_book(&bids, &[(0.49, 1000.0)]).await;
        let now = Utc::now();
        let at = |ago: i64| (now.timestamp() - ago) as u64;
        let prints = |trades: &[(&str, &str, f64, f64, u64)]| {
            trades
                .iter()
                .map(|&(token, side, price, size, timestamp)| {
                    serde_json::json!({ "side": side, "token_id": token, "condition_id": "m1",
                        "price": price, "size": size, "timestamp": timestamp })
                })
                .collect::<Vec<_>>()
        };
        // Newest first: a small print at 0.48, a 1,100-share sale of Yes ten
        // minutes ago, and a bigger one two days ago, out of the window.
        let tape = prints(&[
            ("m1-yes", "BUY", 0.48, 5.0, at(60)),
            ("m1-yes", "SELL", 0.46, 400.0, at(599)),
            ("m1-yes", "SELL", 0.47, 700.0, at(600)),
            ("m1-yes", "SELL", 0.40, 5000.0, at(2 * 86_400)),
        ]);
        Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": tape })),
            )
            .mount(&server)
            .await;
        let prices = |quotes: Vec<Intent>| quotes.iter().map(|q| q.limit_price).collect::<Vec<_>>();
        let base = "min_queue_ahead = 5\nmin_income_per_day = 0.01";
        // 100 shares ahead are enough at 0.47 already.
        let plain = strategy_with(base)
            .evaluate(&ctx(&server, now))
            .await
            .unwrap();
        assert!(prices(plain)[0] > 0.44);
        // Behind 1,100: 900 down to 0.46, so out to 0.44. Nothing that size
        // took the asks: that side keeps its 100.
        let quotes = strategy_with(&format!("{base}\nqueue_burst_hours = 24"))
            .evaluate(&ctx(&server, now))
            .await
            .unwrap();
        assert_eq!(prices(quotes), [0.44, 0.49]);
    }

    fn rewards_with(params: &str) -> Rewards {
        let params: Params = params.parse::<toml::Value>().unwrap().try_into().unwrap();
        Rewards {
            params,
            markets: Vec::new(),
            next_select: None,
            done: false,
            rates_at: None,
            next_refresh: None,
            last_tick: None,
            pending: Vec::new(),
            notes: Vec::new(),
            watching: Vec::new(),
            search: None,
            left: HashMap::new(),
        }
    }

    #[tokio::test]
    async fn the_floor_is_halved_to_stay_and_rises_with_what_the_day_still_needs() {
        let server = server().await;
        let noon = "2026-12-11T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let mut at = ctx(&server, noon);
        let plain = rewards_with("min_income_per_day = 0.75");
        assert!(close(plain.floor(&at, false), 0.75));
        assert!(close(plain.floor(&at, true), 0.375));

        // $0.20 in by noon: the other half day needs $0.80, $1.60 a day.
        at.accrued_today = 0.2;
        let target =
            rewards_with("max_markets = 1\nmin_income_per_day = 0.75\nday_target_usd = 1.25");
        assert!(close(target.floor(&at, false), 1.6));
        assert!(close(target.floor(&at, true), 0.8));
        // Past the payout floor only the configured minimum is left.
        at.accrued_today = 1.1;
        assert!(close(target.floor(&at, false), 0.75));
    }

    #[tokio::test]
    async fn short_of_the_payout_a_late_day_quotes_under_the_floor_split_across_its_markets() {
        let server = server().await;
        let at = |time: &str, accrued: f64| {
            let mut at = ctx(&server, time.parse::<DateTime<Utc>>().unwrap());
            at.accrued_today = accrued;
            at
        };
        let two = rewards_with("max_markets = 2\nmin_income_per_day = 1.0\nday_target_usd = 1.6");

        // 16:00 with $0.73 in: two markets until midnight cost $0.67 at
        // $1 a day each, less than the $1 payout they rescue, so each needs
        // only its half of the $0.27 still missing, $0.41 a day.
        let evening = at("2026-12-14T16:00:00Z", 0.73);
        assert!(close(two.floor(&evening, false), 0.27 / (2.0 / 3.0)));
        assert!(close(two.floor(&evening, true), 0.27 / (2.0 / 3.0) / 2.0));

        // At 01:00 the rest of the day costs more than it rescues: the
        // floor stays.
        assert!(close(
            two.floor(&at("2026-12-14T01:00:00Z", 0.0), false),
            1.0
        ));

        // At 22:00 with $0.20 in, the $0.80 missing needs $4.80 a day from
        // each market, and nothing less is worth quoting for a day that
        // would not be paid.
        assert!(close(
            two.floor(&at("2026-12-14T22:00:00Z", 0.2), false),
            4.8
        ));
    }

    #[tokio::test]
    async fn a_quoted_market_is_kept_on_half_the_share_it_took_to_enter() {
        // Alone, the whole $100 pool; beside an equal pair of orders, half.
        let alone = server().await;
        let shared = server_with_book(&[(0.47, 20.0)], &[(0.53, 20.0)]).await;
        let now = Utc::now();
        tape(&alone, now, 0.50, 3600, u64::MAX).await;
        tape(&shared, now, 0.50, 3600, u64::MAX).await;
        let params = "min_income_per_day = 60.0";

        assert!(strategy_with(params)
            .evaluate(&ctx(&shared, now))
            .await
            .unwrap()
            .is_empty());
        let mut rewards = strategy_with(params);
        let quotes = rewards.evaluate(&ctx(&alone, now)).await.unwrap();
        assert_eq!(quotes.len(), 2);
        let mut later = ctx(&shared, now + chrono::Duration::minutes(1));
        later.resting = resting(&quotes);
        assert_eq!(rewards.evaluate(&later).await.unwrap().len(), 2);
        assert!(rewards.notes().is_empty());
    }

    #[tokio::test]
    async fn after_a_restart_markets_with_live_quotes_are_kept_as_quoted() {
        // Our quotes sit at 0.47 and 0.53. With them taken out of the
        // book an equal pair of others' orders is left: $50 a day, under
        // the $60 to enter, over the $30 to stay.
        let alone = server().await;
        let shared = server_with_book(&[(0.47, 40.0)], &[(0.53, 40.0)]).await;
        let now = Utc::now();
        tape(&alone, now, 0.50, 3600, u64::MAX).await;
        tape(&shared, now, 0.50, 3600, u64::MAX).await;
        let params = "min_income_per_day = 60.0";
        let quotes = strategy_with(params)
            .evaluate(&ctx(&alone, now))
            .await
            .unwrap();
        assert_eq!(quotes.len(), 2);

        // A fresh run, as after a restart, finds the earlier run's quotes
        // resting: live ones keep the market, paper ones never did.
        let restarted = |mode| {
            let mut at = ctx(&shared, now + chrono::Duration::minutes(1));
            at.resting = resting(&quotes)
                .into_iter()
                .map(|mut o| {
                    o.mode = mode;
                    o
                })
                .collect();
            at
        };
        let live = restarted(crate::engine::Mode::Live);
        assert_eq!(
            strategy_with(params).evaluate(&live).await.unwrap().len(),
            2
        );
        let paper = restarted(crate::engine::Mode::Paper);
        assert!(strategy_with(params)
            .evaluate(&paper)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn the_day_ends_at_its_target_and_quoting_resumes_the_next() {
        let server = server().await;
        let now = "2026-12-11T15:00:00Z".parse::<DateTime<Utc>>().unwrap();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy_with("day_target_usd = 1.25");
        assert_eq!(rewards.evaluate(&ctx(&server, now)).await.unwrap().len(), 2);

        let mut done = ctx(&server, now + chrono::Duration::minutes(1));
        done.accrued_today = 1.3;
        assert!(rewards.evaluate(&done).await.unwrap().is_empty());
        let notes = rewards.notes();
        assert!(
            notes.iter().any(|n| n.starts_with("done for the UTC day")),
            "{notes:?}"
        );
        // Said once.
        rewards.evaluate(&done).await.unwrap();
        assert!(rewards.notes().is_empty());

        let tomorrow = ctx(&server, next_midnight(now) + chrono::Duration::minutes(1));
        assert_eq!(rewards.evaluate(&tomorrow).await.unwrap().len(), 2);
    }

    /// On paper the day's count is an estimate, live it is the exchange's: a
    /// strategy done for the day on paper can still have a live day to earn.
    #[tokio::test]
    async fn a_target_reached_on_paper_does_not_hold_back_going_live() {
        let server = server().await;
        let now = "2026-12-11T15:00:00Z".parse::<DateTime<Utc>>().unwrap();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy_with("day_target_usd = 1.25");
        let mut paper = ctx(&server, now);
        paper.accrued_today = 1.3;
        assert!(rewards.evaluate(&paper).await.unwrap().is_empty());

        let mut live = ctx(&server, now + chrono::Duration::minutes(1));
        live.accrued_today = 0.7;
        assert_eq!(rewards.evaluate(&live).await.unwrap().len(), 2);
    }

    /// A server listing `m1`, with a $200 pool and `crowd` shares a side of
    /// others' orders inside our quotes, and `m2`, with $50 to itself.
    async fn two_markets(now: DateTime<Utc>, crowd: f64) -> MockServer {
        markets(now, &[("m1", 200.0, crowd), ("m2", 50.0, 0.0)]).await
    }

    /// A server listing each `(id, pool, shares a side inside our quotes)`.
    async fn markets(now: DateTime<Utc>, listed: &[(&str, f64, f64)]) -> MockServer {
        use wiremock::matchers::query_param;
        let server = MockServer::start().await;
        let row = |id: &str, rate: f64| {
            serde_json::json!({
                "condition_id": id,
                "question": format!("{id}?"),
                "event_slug": format!("e-{id}"),
                "end_date": "2099-06-01 00:00:00+00",
                "rewards_min_size": 20,
                "rewards_max_spread": 4.5,
                "rewards_config": [{ "rate_per_day": rate }],
                "tokens": [
                    { "token_id": format!("{id}-yes"), "outcome": "Yes" },
                    { "token_id": format!("{id}-no"), "outcome": "No" },
                ],
            })
        };
        let rows: Vec<_> = listed.iter().map(|&(id, rate, _)| row(id, rate)).collect();
        Mock::given(method("GET"))
            .and(path("/rewards/markets/multi"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": rows, "next_cursor": "LTE=" })),
            )
            .mount(&server)
            .await;
        for row in &rows {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/rewards/markets/{}",
                    row["condition_id"].as_str().unwrap()
                )))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "data": [row], "next_cursor": "LTE=" })),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/markets"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{ "endDate": "2099-06-01T00:00:00Z" }])),
            )
            .mount(&server)
            .await;
        let book = |bids: f64| {
            serde_json::json!({
                "bids": [{ "price": "0.48", "size": bids.to_string() }],
                "asks": [{ "price": "0.52", "size": bids.to_string() }],
            })
        };
        for &(id, _, size) in listed {
            Mock::given(method("GET"))
                .and(path("/book"))
                .and(query_param("token_id", format!("{id}-yes")))
                .respond_with(ResponseTemplate::new(200).set_body_json(book(size)))
                .mount(&server)
                .await;
        }
        for &(id, ..) in listed {
            let print = serde_json::json!({
                "side": "BUY",
                "token_id": format!("{id}-yes"),
                "condition_id": id,
                "price": 0.50,
                "size": 50.0,
                "timestamp": now.timestamp() - 3600,
            });
            Mock::given(method("GET"))
                .and(path("/v2/trades"))
                .and(query_param("condition", id))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "data": [print] })),
                )
                .mount(&server)
                .await;
        }
        server
    }

    #[tokio::test]
    async fn the_pass_takes_the_market_paying_most_not_the_first_listed() {
        // Listed first with the larger pool, but crowded: a 500-share pair
        // inside our quotes leaves us a few dollars of $200. Alone in the
        // second, all $50.
        let now = Utc::now();
        let server = two_markets(now, 500.0).await;
        let quotes = strategy_with("max_markets = 1\nmin_income_per_day = 1.0")
            .evaluate(&ctx(&server, now))
            .await
            .unwrap();
        assert_eq!(quotes.len(), 2);
        assert!(quotes.iter().all(|q| q.condition_id == "m2"), "{quotes:?}");
    }

    /// Which market a book of one quotes `mins` after it entered `m1`, for
    /// each of `mins`, while the exchange puts its share of `m1`'s $200 at
    /// `m1` percent and of `m2`'s $50 at 50; and what it said. By the formula
    /// all of either pool is its own. $40 a day to enter, $20 to stay.
    async fn quoted_after(m1: f64, held: bool, mins: &[i64]) -> (Vec<String>, Vec<String>) {
        let now = Utc::now();
        let server = two_markets(now, 0.0).await;
        Mock::given(method("GET"))
            .and(path("/rewards/user/percentages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "m1": m1, "m2": 50.0 })),
            )
            .mount(&server)
            .await;
        let mut rewards =
            strategy_with("max_markets = 1\nmin_income_per_day = 40.0\nrecycle_fills = true");
        let mut quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert!(quotes.iter().all(|q| q.condition_id == "m1"), "{quotes:?}");
        let mut quoted = Vec::new();
        for mins in mins {
            let mut at = ctx(&server, now + chrono::Duration::minutes(*mins));
            at.client = authed(&server);
            at.resting = resting(&quotes);
            for o in &mut at.resting {
                o.mode = crate::engine::Mode::Live;
            }
            if held {
                at.held.insert("m1-yes".into(), 20.0);
            }
            quotes = rewards.evaluate(&at).await.unwrap();
            quoted.push(quotes[0].condition_id.clone());
        }
        (quoted, rewards.notes())
    }

    #[tokio::test]
    async fn a_market_paying_little_is_switched_for_one_paying_twice_as_much() {
        // $24 of m1, under the $40 to enter; m2 is worth $50. The switch
        // shows a tick after it is found, so nothing is off the book between.
        let (quoted, notes) = quoted_after(12.0, false, &[1, 11, 12]).await;
        assert_eq!(quoted, ["m1", "m1", "m2"]);
        assert_eq!(
            notes,
            ["leaving m1?: switching to m2?, worth about $50.00/day against $24.00/day"]
        );
    }

    #[tokio::test]
    async fn a_market_is_not_switched_for_one_paying_little_more_or_while_it_holds_shares() {
        // $30 of m1: under the $40 to enter, but $50 is not twice it.
        let (quoted, notes) = quoted_after(15.0, false, &[1, 11, 12, 30]).await;
        assert_eq!(quoted, ["m1"; 4]);
        assert!(notes.is_empty(), "{notes:?}");
        // $44: worth entering, so nothing is looked for.
        assert_eq!(quoted_after(22.0, false, &[11, 12]).await.0, ["m1"; 2]);
        // $24, but its shares are being offered back there.
        assert_eq!(quoted_after(12.0, true, &[11, 12]).await.0, ["m1"; 2]);
    }

    #[tokio::test]
    async fn a_market_switched_from_is_not_switched_back_to() {
        // The exchange gives $25 of m2 too, and the formula still promises
        // all $200 of m1, which it did not pay an hour ago.
        let (quoted, _) = quoted_after(12.0, false, &[11, 12, 30, 31, 60, 61]).await;
        assert_eq!(quoted, ["m1", "m2", "m2", "m2", "m2", "m2"]);
    }

    fn markout(condition_id: &str, event_slug: &str, per_share: f64) -> MarketMarkout {
        MarketMarkout {
            condition_id: condition_id.into(),
            event_slug: event_slug.into(),
            per_share,
        }
    }

    #[tokio::test]
    async fn a_market_or_event_with_a_badly_marked_fill_is_not_quoted_again() {
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        for (markouts, quoted) in [
            (vec![markout("m1", "e1", -0.05)], true),
            (vec![markout("m1", "e1", -0.15)], false),
            // Another market of the same event.
            (vec![markout("m2", "e1", -0.15)], false),
            (vec![markout("m2", "e2", -0.15)], true),
        ] {
            let mut rewards = strategy_with("max_markout_loss = 0.10");
            let mut at = ctx(&server, now);
            at.markouts = markouts.clone();
            let quotes = rewards.evaluate(&at).await.unwrap();
            assert_eq!(!quotes.is_empty(), quoted, "{markouts:?}");
        }
    }

    #[tokio::test]
    async fn a_quoted_market_is_left_once_a_fill_marks_badly() {
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy_with("max_markets = 1\nmax_markout_loss = 0.10");
        assert_eq!(rewards.evaluate(&ctx(&server, now)).await.unwrap().len(), 2);

        let mut later = ctx(&server, now + chrono::Duration::minutes(61));
        later.markouts = vec![markout("m1", "e1", -0.12)];
        assert!(rewards.evaluate(&later).await.unwrap().is_empty());
        let notes = rewards.notes();
        assert!(
            notes.iter().any(|n| n.contains("12.0¢ a share against us")),
            "{notes:?}"
        );
    }

    #[test]
    fn held_shares_wait_for_their_cost_then_come_down_slowly() {
        let now = Utc::now();
        let ago = |hours: i64| now - chrono::Duration::hours(hours);
        let offer = |book: &OrderBook, cost: f64, hours: i64, market: Option<f64>| {
            offer_price(book, 0.01, cost, ago(hours), now, 0.01, market)
        };
        // Bought at 0.475, the price now 0.39/0.40: offered at cost, not
        // dragged down with the price.
        let fallen = book(&[(0.39, 900.0)], &[(0.40, 800.0)]);
        assert_eq!(offer(&fallen, 0.475, 2, None), Some(0.48));
        assert_eq!(offer(&fallen, 0.475, 2, Some(0.405)), Some(0.48));
        // From 12 hours held it comes down a cent an hour.
        assert_eq!(offer(&fallen, 0.475, 17, None), Some(0.43));
        // Bought under a close bid, after its fee: the bid at once.
        assert_eq!(offer(&fallen, 0.30, 2, None), Some(0.39));
        // Never under the market's own offer: the ask, or the price given
        // for it, and one tick over the bid at least.
        let wide = book(&[(0.40, 900.0)], &[(0.50, 800.0)]);
        assert_eq!(offer(&wide, 0.30, 2, None), Some(0.50));
        assert_eq!(offer(&wide, 0.30, 2, Some(0.455)), Some(0.46));
        assert_eq!(offer(&wide, 0.30, 2, Some(0.25)), Some(0.41));
        // A bid that clears the floor after the fee is taken at once...
        let cent = book(&[(0.37, 900.0)], &[(0.38, 600.0)]);
        assert_eq!(offer(&cent, 0.36, 2, None), Some(0.37));
        // ...one under it is not, until the floor has come down to it.
        assert_eq!(offer(&cent, 0.38, 2, None), Some(0.38));
        assert_eq!(offer(&cent, 0.38, 14, None), Some(0.37));
        // After a day the bid is taken whatever the floor, if close.
        assert_eq!(offer(&cent, 0.60, 23, None), Some(0.49));
        assert_eq!(offer(&cent, 0.60, 25, None), Some(0.37));
        // A wide one is not, but the floor is gone: 30 bought at 0.48, the
        // price now 0.27/0.34 (Avengers, 2026-12-28), go at the ask.
        assert_eq!(offer(&wide, 0.60, 25, None), Some(0.50));
        let fled = book(&[(0.27, 127.0)], &[(0.34, 170.0)]);
        assert_eq!(offer(&fled, 0.48, 23, None), Some(0.37));
        assert_eq!(offer(&fled, 0.48, 25, None), Some(0.34));
        // Nobody offers and no midpoint: no price to go by.
        assert_eq!(offer(&book(&[(0.48, 100.0)], &[]), 0.40, 2, None), None);
    }

    fn holding(token: &str, condition_id: &str, shares: f64, cost: f64, hours: i64) -> Holding {
        Holding {
            cost,
            token_id: token.into(),
            condition_id: condition_id.into(),
            event_slug: "e9".into(),
            outcome: "Yes".into(),
            label: "Other? — Yes".into(),
            shares,
            bought_at: Utc::now() - chrono::Duration::hours(hours),
        }
    }

    #[tokio::test]
    async fn shares_in_a_market_no_longer_quoted_are_offered_back() {
        // A tight book others quote: `m1` itself is not quoted.
        let tight = server_with_book(&[(0.48, 100.0)], &[(0.50, 100.0)]).await;
        let now = Utc::now();
        tape(&tight, now, 0.49, 3600, u64::MAX).await;
        let sells = |quotes: Vec<Intent>| {
            quotes
                .into_iter()
                .map(|q| (q.token_id, q.side, q.limit_price, q.size))
                .collect::<Vec<_>>()
        };
        let mut at = ctx(&tight, now);
        at.holdings = vec![
            // Bought over the bid after its fee: offered at the ask.
            holding("x-yes", "x", 20.456, 0.49, 1),
            // Held past the stop: the close bid, under cost.
            holding("y-yes", "y", 30.0, 0.60, EXIT_STOP_HOURS as i64 + 6),
            // Under the exchange's minimum order.
            holding("z-yes", "z", 4.0, 0.49, 1),
        ];

        let mut rewards = strategy_with("recycle_fills = true");
        assert_eq!(
            sells(rewards.evaluate(&at).await.unwrap()),
            [
                ("x-yes".to_string(), Side::Sell, 0.50, 20.45),
                ("y-yes".to_string(), Side::Sell, 0.48, 30.0),
            ]
        );
        // Not recycling: held to resolution, as before.
        assert!(strategy().evaluate(&at).await.unwrap().is_empty());

        // Shares in a market still quoted are that quote's business.
        let wide = server().await;
        tape(&wide, now, 0.50, 3600, u64::MAX).await;
        let mut at = ctx(&wide, now);
        at.holdings = vec![holding("m1-yes", "m1", 20.0, 0.49, 1)];
        let quotes = strategy_with("recycle_fills = true")
            .evaluate(&at)
            .await
            .unwrap();
        assert_eq!(quotes.len(), 2);
        assert!(quotes.iter().all(|q| q.condition_id == "m1"));
    }

    fn strategy_with(params: &str) -> Box<dyn Strategy> {
        construct(&params.parse::<toml::Value>().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn quotes_sit_around_the_midpoint_not_the_last_trade() {
        let server = server_with_book(&[(0.47, 100.0)], &[(0.49, 100.0)]).await;
        let now = Utc::now();
        tape(&server, now, 0.51, 3600, u64::MAX).await;
        let mut rewards = strategy_with("min_income_per_day = 0.01");

        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        let prices: Vec<_> = quotes
            .iter()
            .map(|q| (q.token_id.as_str(), q.limit_price))
            .collect();
        // 3.6¢ out from 0.48 on a 1¢ tick: a 0.45 bid and a 0.51 ask, the
        // ask a buy of the second outcome at 0.49.
        assert_eq!(prices, [("m1-yes", 0.45), ("m1-no", 0.49)]);
    }

    #[tokio::test]
    async fn held_shares_are_offered_back_with_no_buy_beside_them() {
        let server = server_with_book(&[(0.47, 100.0)], &[(0.49, 100.0)]).await;
        let now = Utc::now();
        tape(&server, now, 0.51, 3600, u64::MAX).await;
        let quotes = |token: &str, params: &'static str| {
            let mut at = ctx(&server, now);
            at.held = [(token.to_string(), 20.0)].into();
            async move {
                strategy_with(params)
                    .evaluate(&at)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|q| (q.token_id, q.side, q.limit_price))
                    .collect::<Vec<_>>()
            }
        };
        // A queue of 1,000 wanted ahead, which neither 100-share side holds:
        // it guards buys, and a sell is meant to fill, so it does not apply.
        for params in [
            "min_income_per_day = 0.01\nrecycle_fills = true",
            "min_income_per_day = 0.01\nrecycle_fills = true\nmin_queue_ahead = 50",
        ] {
            // Holding Yes: its ask is the sell, and no Yes buy goes on below
            // it to add to the position while the price falls.
            assert_eq!(
                quotes("m1-yes", params).await,
                [("m1-yes".to_string(), Side::Sell, 0.51)],
                "{params}"
            );
            // Holding No: likewise, the sell sits at one minus the bid.
            assert_eq!(
                quotes("m1-no", params).await,
                [("m1-no".to_string(), Side::Sell, 0.55)],
                "{params}"
            );
        }
    }

    #[tokio::test]
    async fn a_quoted_market_offers_held_shares_from_their_cost() {
        let server = server_with_book(&[(0.47, 100.0)], &[(0.49, 100.0)]).await;
        let now = Utc::now();
        tape(&server, now, 0.51, 3600, u64::MAX).await;
        let quotes = |h: Holding| {
            let mut at = ctx(&server, now);
            at.held = [(h.token_id.clone(), h.shares)].into();
            at.holdings = vec![h];
            async move {
                strategy_with("min_income_per_day = 0.01\nrecycle_fills = true")
                    .evaluate(&at)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|q| (q.token_id, q.side, q.limit_price))
                    .collect::<Vec<_>>()
            }
        };
        // Bought at 0.60: offered there, not at the quote's own 0.51.
        assert_eq!(
            quotes(holding("m1-yes", "m1", 20.0, 0.60, 1)).await,
            [("m1-yes".to_string(), Side::Sell, 0.60)]
        );
        // No bought at 0.60 likewise, in its own prices (0.51/0.53).
        assert_eq!(
            quotes(holding("m1-no", "m1", 20.0, 0.60, 1)).await,
            [("m1-no".to_string(), Side::Sell, 0.60)]
        );
        // Bought well under the bid: the bid, at once.
        assert_eq!(
            quotes(holding("m1-yes", "m1", 20.0, 0.40, 1)).await,
            [("m1-yes".to_string(), Side::Sell, 0.47)]
        );
    }

    #[tokio::test]
    async fn a_pass_that_finds_nothing_says_so() {
        let server = server().await;
        let now = Utc::now();
        // The only market's last trade is past the seven-day limit.
        tape(&server, now, 0.50, 8 * 86_400, u64::MAX).await;
        let mut rewards = strategy();

        assert!(rewards
            .evaluate(&ctx(&server, now))
            .await
            .unwrap()
            .is_empty());
        let notes = rewards.notes();
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].starts_with("no market qualifies; looking again at "),
            "{notes:?}"
        );
        // Not again before the next pass.
        rewards
            .evaluate(&ctx(&server, now + chrono::Duration::minutes(1)))
            .await
            .unwrap();
        assert!(rewards.notes().is_empty());
        // With an entry floor, it says which.
        let mut rewards = strategy_with("min_income_per_day = 1.0");
        rewards.evaluate(&ctx(&server, now)).await.unwrap();
        let notes = rewards.notes();
        assert!(
            notes[0].starts_with("no market qualifies (entry floor $1.00/day); looking again at "),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn a_pass_that_finds_nothing_looks_again_at_the_next_refill() {
        let server = server().await;
        let now = Utc::now();
        // Stale for the first pass, fresh for the next.
        tape(&server, now, 0.50, 8 * 86_400, 1).await;
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();
        let at = |mins: i64| ctx(&server, now + chrono::Duration::minutes(mins));

        assert!(rewards.evaluate(&at(0)).await.unwrap().is_empty());
        assert!(rewards
            .evaluate(&at(REFILL_MINS - 1))
            .await
            .unwrap()
            .is_empty());
        // Hours before the six-hour pass.
        assert_eq!(
            rewards.evaluate(&at(REFILL_MINS + 1)).await.unwrap().len(),
            2
        );
    }

    #[tokio::test]
    async fn a_pass_that_comes_up_short_looks_again_at_the_next_refill() {
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let at = |mins: i64| ctx(&server, now + chrono::Duration::minutes(mins));
        let passes = || async {
            let requests = server.received_requests().await.unwrap();
            let list = |r: &&wiremock::Request| r.url.path() == "/rewards/markets/multi";
            requests.iter().filter(list).count()
        };
        // One market listed. A book that may quote one is full: the next
        // pass is hours away.
        let mut full = strategy_with("max_markets = 1");
        assert_eq!(full.evaluate(&at(0)).await.unwrap().len(), 2);
        full.evaluate(&at(REFILL_MINS + 1)).await.unwrap();
        assert_eq!(passes().await, 1);
        // One that may quote two has a place empty, and looks again.
        let mut short = strategy_with("max_markets = 2");
        assert_eq!(short.evaluate(&at(0)).await.unwrap().len(), 2);
        short.evaluate(&at(REFILL_MINS - 1)).await.unwrap();
        assert_eq!(passes().await, 2);
        short.evaluate(&at(REFILL_MINS + 1)).await.unwrap();
        assert_eq!(passes().await, 3);
    }

    #[tokio::test]
    async fn a_book_quoting_nothing_looks_past_the_check_budget() {
        use wiremock::matchers::path_regex;
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let row = |id: &str| {
            serde_json::json!({
                "condition_id": id,
                "question": format!("{id}?"),
                "event_slug": format!("e-{id}"),
                "end_date": "2099-06-01 00:00:00+00",
                "rewards_min_size": 20,
                "rewards_max_spread": 4.5,
                "rewards_config": [{ "rate_per_day": 100.0 }],
                "tokens": [
                    { "token_id": format!("{id}-yes"), "outcome": "Yes" },
                    { "token_id": format!("{id}-no"), "outcome": "No" },
                ],
            })
        };
        // A full budget of markets whose pool, asked alone, has been cut,
        // listed ahead of the one that pays.
        let mut rows: Vec<_> = (0..MIN_CHECKS).map(|i| row(&format!("c{i}"))).collect();
        rows.push(row("m1"));
        Mock::given(method("GET"))
            .and(path("/rewards/markets/multi"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": rows, "next_cursor": "LTE=" })),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/rewards/markets/c\d+$"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [], "next_cursor": "LTE=" })),
            )
            .mount(&server)
            .await;

        let mut rewards = strategy_with("max_markets = 1");
        assert_eq!(rewards.evaluate(&ctx(&server, now)).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn quotes_end_when_the_last_trade_leaves_the_band() {
        let server = server().await;
        let now = Utc::now();
        // The first tick reads the tape once, when it chooses the market.
        tape(&server, now, 0.50, 3600, 1).await;
        tape(&server, now, 0.94, 60, u64::MAX).await;
        let mut rewards = strategy();

        assert_eq!(rewards.evaluate(&ctx(&server, now)).await.unwrap().len(), 2);
        assert!(rewards
            .evaluate(&ctx(&server, now))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_minute_of_resting_quotes_accrues_a_minute_of_the_pool() {
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();
        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert!(rewards.accruals().is_empty(), "nothing rested before");

        // Both quotes rest through the next minute.
        let mut next = ctx(&server, now + chrono::Duration::minutes(1));
        next.resting = resting(&quotes);
        rewards.evaluate(&next).await.unwrap();

        let accrued = rewards.accruals();
        assert_eq!(accrued.len(), 1);
        // Alone in a $100/day pool: all of one minute's share of it.
        assert!(close(accrued[0].usd, 100.0 / 1440.0), "{}", accrued[0].usd);
    }

    #[tokio::test]
    async fn live_quotes_accrue_at_the_share_the_exchange_reports() {
        use base64::Engine;
        let server = server().await;
        Mock::given(method("GET"))
            .and(path("/rewards/user/percentages"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "m1": 25.0 })),
            )
            .mount(&server)
            .await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let uri = server.uri();
        let authed = Arc::new(crate::client::PolyClient::new_test_with_auth(
            &uri,
            &uri,
            &uri,
            "0x4c0883a69102937d6231471b5dbb6204fe512961708279e36e9a7e9b1b5a2d4e",
            crate::auth::ClobAuth::new(
                "key".into(),
                base64::engine::general_purpose::URL_SAFE
                    .encode(b"supersecret_32bytes_for_testing!"),
                "pass".into(),
            ),
        ));
        let mut rewards = strategy();
        let mut first = ctx(&server, now);
        first.client = Arc::clone(&authed);
        let quotes = rewards.evaluate(&first).await.unwrap();

        let mut next = ctx(&server, now + chrono::Duration::minutes(1));
        next.client = authed;
        next.resting = resting(&quotes)
            .into_iter()
            .map(|mut o| {
                o.mode = crate::engine::Mode::Live;
                o
            })
            .collect();
        rewards.evaluate(&next).await.unwrap();

        let accrued = rewards.accruals();
        assert_eq!(accrued.len(), 1);
        // Alone by the formula, but the exchange says a quarter: a quarter.
        assert!(
            close(accrued[0].usd, 100.0 / 1440.0 * 0.25),
            "{}",
            accrued[0].usd
        );
        assert!(
            accrued[0]
                .note
                .starts_with("exchange: 25.0% of a $100/day pool (formula 100.0%)"),
            "{}",
            accrued[0].note
        );
    }

    /// A client for `server` that can read the wallet's reward shares.
    fn authed(server: &MockServer) -> Arc<crate::client::PolyClient> {
        use base64::Engine;
        let uri = server.uri();
        Arc::new(crate::client::PolyClient::new_test_with_auth(
            &uri,
            &uri,
            &uri,
            "0x4c0883a69102937d6231471b5dbb6204fe512961708279e36e9a7e9b1b5a2d4e",
            crate::auth::ClobAuth::new(
                "key".into(),
                base64::engine::general_purpose::URL_SAFE
                    .encode(b"supersecret_32bytes_for_testing!"),
                "pass".into(),
            ),
        ))
    }

    /// The exchange reporting `percent` of `m1`'s pool as the wallet's.
    async fn share_of_m1(server: &MockServer, percent: f64) {
        Mock::given(method("GET"))
            .and(path("/rewards/user/percentages"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "m1": percent })),
            )
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_quoted_market_is_judged_by_the_share_the_exchange_reports() {
        let params = "min_income_per_day = 60.0";
        let now = Utc::now();
        async fn enter(server: &MockServer, rewards: &mut Box<dyn Strategy>) -> Vec<Intent> {
            let mut first = ctx(server, Utc::now());
            first.client = authed(server);
            rewards.evaluate(&first).await.unwrap()
        }
        fn next(server: &MockServer, quotes: &[Intent]) -> TickContext {
            let mut next = ctx(server, Utc::now() + chrono::Duration::minutes(1));
            next.client = authed(server);
            next.resting = resting(quotes)
                .into_iter()
                .map(|mut o| {
                    o.mode = crate::engine::Mode::Live;
                    o
                })
                .collect();
            next
        }

        // Alone by the formula, $100 a day; the exchange says a quarter,
        // $25, under the $30 it takes to stay.
        let alone = server().await;
        tape(&alone, now, 0.50, 3600, u64::MAX).await;
        share_of_m1(&alone, 25.0).await;
        let mut rewards = strategy_with(params);
        let quotes = enter(&alone, &mut rewards).await;
        assert_eq!(quotes.len(), 2);
        assert!(rewards
            .evaluate(&next(&alone, &quotes))
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            rewards.notes(),
            ["leaving Question?: the exchange puts our share at $25.00/day, under $30.00/day"]
        );

        // Behind 2,000 shares the formula gives about $1 a day; the
        // exchange says half, $50, and the quotes stay.
        let deep = server_with_book(&[(0.47, 2000.0)], &[(0.53, 2000.0)]).await;
        tape(&deep, now, 0.50, 3600, u64::MAX).await;
        share_of_m1(&deep, 50.0).await;
        let mut rewards = strategy_with(params);
        let quotes = enter(&alone, &mut rewards).await;
        assert_eq!(
            rewards.evaluate(&next(&deep, &quotes)).await.unwrap().len(),
            2
        );
        assert!(rewards.notes().is_empty());
    }

    #[tokio::test]
    async fn a_pool_cut_since_the_list_was_read_is_not_entered() {
        // The list still says $100 a day; asked alone, the pool is $1.
        let server = server().await;
        Mock::given(method("GET"))
            .and(path("/rewards/markets/m1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "rewards_config": [{ "rate_per_day": 1.0 }] }],
                "next_cursor": "LTE=",
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy_with("min_rate_per_day = 20");
        assert!(rewards
            .evaluate(&ctx(&server, now))
            .await
            .unwrap()
            .is_empty());
    }

    /// `m1`'s pool, asked alone, as listed for the first `reads` reads; the
    /// mocks after it at a lower priority answer the rest.
    async fn listed_for(server: &MockServer, reads: u64) {
        Mock::given(method("GET"))
            .and(path("/rewards/markets/m1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "rewards_config": [{ "rate_per_day": 100.0 }] }],
                "next_cursor": "LTE=",
            })))
            .up_to_n_times(reads)
            .with_priority(1)
            .mount(server)
            .await;
    }

    /// `m1`'s pool, asked alone, as listed for the first `reads` reads and
    /// ended after them.
    async fn pool_ends_after(server: &MockServer, reads: u64) {
        listed_for(server, reads).await;
        Mock::given(method("GET"))
            .and(path("/rewards/markets/m1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [], "next_cursor": "LTE=" })),
            )
            .with_priority(3)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_pool_that_ends_stops_accruing_at_the_next_refresh() {
        let server = server().await;
        // Asked about `m1` alone after the pass that chose it, the exchange
        // has no pool for it any more.
        pool_ends_after(&server, 1).await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();
        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert_eq!(quotes.len(), 2);

        // Long before the next pass over the list for new markets.
        let mut next = ctx(&server, now + chrono::Duration::minutes(REFRESH_MINS + 1));
        next.resting = resting(&quotes);
        assert!(rewards.evaluate(&next).await.unwrap().is_empty());
        assert!(rewards.accruals().is_empty());
    }

    #[tokio::test]
    async fn a_market_whose_pool_ends_is_replaced_at_the_next_tick() {
        let server = server().await;
        // Asked alone at the refresh, `m1` has no pool; at the pass after
        // it, the pool is back and the market is quoted again.
        listed_for(&server, 1).await;
        Mock::given(method("GET"))
            .and(path("/rewards/markets/m1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [], "next_cursor": "LTE=" })),
            )
            .up_to_n_times(1)
            .with_priority(2)
            .mount(&server)
            .await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();
        let at = |mins: i64| ctx(&server, now + chrono::Duration::minutes(mins));
        assert_eq!(rewards.evaluate(&at(0)).await.unwrap().len(), 2);

        let dropped = REFRESH_MINS + 1;
        assert!(rewards.evaluate(&at(dropped)).await.unwrap().is_empty());
        // Hours before the six-hour pass.
        assert_eq!(rewards.evaluate(&at(dropped + 1)).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn pool_sizes_that_cannot_be_refreshed_stop_accruing() {
        // After the pass that chose it, the server answers for the list,
        // not for one market's pool.
        let server = server().await;
        listed_for(&server, 1).await;
        Mock::given(method("GET"))
            .and(path("/rewards/markets/m1"))
            .respond_with(ResponseTemplate::new(404))
            .with_priority(2)
            .mount(&server)
            .await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        // A full book: no pass re-reads the list in the meantime.
        let mut rewards = strategy_with("max_markets = 1");
        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        let at = |mins: i64| {
            let mut next = ctx(&server, now + chrono::Duration::minutes(mins));
            next.resting = resting(&quotes);
            next
        };

        // One failed refresh: the sizes are a few minutes old and still used.
        assert_eq!(
            rewards.evaluate(&at(REFRESH_MINS + 1)).await.unwrap().len(),
            2
        );
        assert_eq!(rewards.accruals().len(), 1);
        // Past the limit the quotes stay, and earn no estimate.
        let quoted = rewards.evaluate(&at(MAX_RATE_AGE_MINS + 2)).await.unwrap();
        assert_eq!(quoted.len(), 2);
        assert!(rewards.accruals().is_empty());
    }

    #[tokio::test]
    async fn leftovers_too_few_to_score_take_no_market_place() {
        let now = Utc::now();
        let server = two_markets(now, 0.0).await;
        let quoted = |shares: f64| {
            let mut at = ctx(&server, now);
            at.held = [("m1-yes".to_string(), shares)].into();
            at.holdings = vec![holding("m1-yes", "m1", shares, 0.50, 1)];
            async move {
                strategy_with("max_markets = 1\nrecycle_fills = true")
                    .evaluate(&at)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|q| (q.token_id, q.side, q.size))
                    .collect::<Vec<_>>()
            }
        };
        // 8 shares in `m1`, where 20 score: offered back beside a pair in
        // the next market.
        assert_eq!(
            quoted(8.0).await,
            [
                ("m2-yes".to_string(), Side::Buy, 20.0),
                ("m2-no".to_string(), Side::Buy, 20.0),
                ("m1-yes".to_string(), Side::Sell, 8.0),
            ]
        );
        // 20 score as one side of the quote: `m1` keeps the place.
        assert_eq!(
            quoted(20.0).await,
            [("m1-yes".to_string(), Side::Sell, 20.0)]
        );
    }

    #[tokio::test]
    async fn a_market_left_with_too_few_shares_to_score_is_replaced() {
        let now = Utc::now();
        let server = two_markets(now, 0.0).await;
        let mut rewards = strategy_with("max_markets = 1\nrecycle_fills = true");
        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert!(quotes.iter().all(|q| q.condition_id == "m1"), "{quotes:?}");

        // Part of a buy fills.
        let at = |mins: i64| {
            let mut at = ctx(&server, now + chrono::Duration::minutes(mins));
            at.held = [("m1-yes".to_string(), 8.0)].into();
            at.holdings = vec![holding("m1-yes", "m1", 8.0, 0.50, 0)];
            at
        };
        let quotes = rewards.evaluate(&at(1)).await.unwrap();
        assert_eq!(quotes.len(), 1);
        assert_eq!((quotes[0].side, quotes[0].size), (Side::Sell, 8.0));
        assert_eq!(
            rewards.notes(),
            ["leaving m1?: the shares held there are too few to score; still offering them"]
        );
        // The place is filled at the next tick.
        let quotes = rewards.evaluate(&at(2)).await.unwrap();
        let buys = quotes.iter().filter(|q| q.side == Side::Buy);
        assert_eq!(buys.filter(|q| q.condition_id == "m2").count(), 2);
    }

    #[tokio::test]
    async fn a_book_holding_only_leftovers_says_nothing_qualifies() {
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut at = ctx(&server, now);
        at.held = [("m1-yes".to_string(), 8.0)].into();
        at.holdings = vec![holding("m1-yes", "m1", 8.0, 0.50, 1)];
        let mut rewards = strategy_with("recycle_fills = true");
        assert_eq!(rewards.evaluate(&at).await.unwrap().len(), 1);
        let notes = rewards.notes();
        assert!(
            notes.len() == 1 && notes[0].starts_with("no market qualifies"),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn a_pass_that_drops_a_quoted_market_says_why() {
        let server = server().await;
        let now = Utc::now();
        tape(&server, now, 0.50, 3600, u64::MAX).await;
        let mut rewards = strategy();
        assert_eq!(rewards.evaluate(&ctx(&server, now)).await.unwrap().len(), 2);
        // Cut between the first pass and the next.
        let row = serde_json::json!({
            "condition_id": "m1",
            "question": "Question?",
            "event_slug": "e1",
            "end_date": "2099-06-01 00:00:00+00",
            "rewards_min_size": 20,
            "rewards_max_spread": 4.5,
            "rewards_config": [{ "rate_per_day": 0.5 }],
            "tokens": [
                { "token_id": "m1-yes", "outcome": "Yes" },
                { "token_id": "m1-no", "outcome": "No" },
            ],
        });
        Mock::given(method("GET"))
            .and(path("/rewards/markets/multi"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [row], "next_cursor": "LTE=" })),
            )
            .with_priority(1)
            .mount(&server)
            .await;
        let next = ctx(&server, now + chrono::Duration::minutes(REFILL_MINS));
        assert!(rewards.evaluate(&next).await.unwrap().is_empty());
        let notes = rewards.notes();
        assert_eq!(notes[0], "leaving Question?: its pool fell to $0.50/day");
    }

    /// Gamma saying market `id` opened for orders at `at`.
    async fn opened(server: &MockServer, id: &str, at: DateTime<Utc>) {
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(wiremock::matchers::query_param("condition_ids", id))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "endDate": "2099-06-01T00:00:00Z",
                "acceptingOrdersTimestamp": at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            }])))
            .with_priority(1)
            .mount(server)
            .await;
    }

    /// The markets with a buy in `quotes`, each once, in order.
    fn bought(quotes: &[Intent]) -> Vec<&str> {
        let mut ids: Vec<&str> = quotes
            .iter()
            .filter(|q| q.side == Side::Buy)
            .map(|q| q.condition_id.as_str())
            .collect();
        ids.dedup();
        ids
    }

    #[tokio::test]
    async fn a_new_market_is_quoted_only_while_the_day_is_short_of_its_payout() {
        let now = Utc::now();
        let server = two_markets(now, 0.0).await;
        // `m1` pays four times as much, and opened two hours ago.
        opened(&server, "m1", now - chrono::Duration::hours(2)).await;
        for (params, hours, accrued, quoted) in [
            ("min_age_hours = 6", 0, 0.99, "m1"),
            ("min_age_hours = 6", 0, 1.0, "m2"),
            // Six hours old by then.
            ("min_age_hours = 6", 4, 1.0, "m1"),
            ("", 0, 1.0, "m1"),
        ] {
            let mut at = ctx(&server, now + chrono::Duration::hours(hours));
            at.accrued_today = accrued;
            let quotes = strategy_with(&format!("max_markets = 1\n{params}"))
                .evaluate(&at)
                .await
                .unwrap();
            assert_eq!(bought(&quotes), [quoted], "{params} {hours}h ${accrued}");
        }
    }

    #[tokio::test]
    async fn new_markets_are_quoted_one_at_a_time() {
        let now = Utc::now();
        let server = two_markets(now, 0.0).await;
        opened(&server, "m1", now - chrono::Duration::hours(4)).await;
        opened(&server, "m2", now - chrono::Duration::hours(2)).await;
        let mut rewards = strategy_with("max_markets = 2\nmin_age_hours = 6");
        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert_eq!(bought(&quotes), ["m1"]);
        // The next pass, with `m1` quoted already.
        let later = now + chrono::Duration::minutes(REFILL_MINS);
        let quotes = rewards.evaluate(&ctx(&server, later)).await.unwrap();
        assert_eq!(bought(&quotes), ["m1"]);
        // `m1` is no longer new: the place is free for the other.
        let later = now + chrono::Duration::hours(3);
        let quotes = rewards.evaluate(&ctx(&server, later)).await.unwrap();
        assert_eq!(bought(&quotes), ["m1", "m2"]);
    }

    #[tokio::test]
    async fn a_quoted_new_market_is_left_once_the_day_has_its_payout() {
        let now = Utc::now();
        let server = two_markets(now, 0.0).await;
        opened(&server, "m1", now - chrono::Duration::hours(2)).await;
        let mut rewards = strategy_with("max_markets = 1\nmin_age_hours = 6\nrecycle_fills = true");
        let quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert_eq!(bought(&quotes), ["m1"]);

        // A buy filled, and the day passed $1: with no buy on, the market
        // stays while its shares are offered back.
        let at = |mins: i64, shares: f64| {
            let mut at = ctx(&server, now + chrono::Duration::minutes(mins));
            at.accrued_today = 1.2;
            if shares > 0.0 {
                at.held = [("m1-yes".to_string(), shares)].into();
                at.holdings = vec![holding("m1-yes", "m1", shares, 0.50, 0)];
            }
            at
        };
        let quotes = rewards.evaluate(&at(1, 20.0)).await.unwrap();
        assert_eq!(quotes.len(), 1);
        assert_eq!((quotes[0].side, quotes[0].size), (Side::Sell, 20.0));
        assert!(rewards.notes().is_empty());
        // Sold: no new buys go on there.
        assert!(rewards.evaluate(&at(2, 0.0)).await.unwrap().is_empty());
        assert_eq!(
            rewards.notes(),
            ["leaving m1?: it opened under 6 hours ago and the day has reached its $1 payout"]
        );
        // Its place goes to a market that is not new.
        let quotes = rewards.evaluate(&at(3, 0.0)).await.unwrap();
        assert_eq!(bought(&quotes), ["m2"]);

        // Too few shares left to sell put buys on, so they don't keep it.
        let mut rewards = strategy_with("max_markets = 1\nmin_age_hours = 6\nrecycle_fills = true");
        rewards.evaluate(&ctx(&server, now)).await.unwrap();
        assert!(rewards.evaluate(&at(1, 4.0)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_market_is_not_switched_for_a_second_new_one() {
        let now = Utc::now();
        // The exchange pays $24 of `m1`, under the $40 to enter; `m2` is
        // worth $100, but it is new, and so is `m3`, quoted already.
        for (m3_hours, quoted) in [(2, ["m3", "m1"]), (7, ["m3", "m2"])] {
            let server = markets(
                now,
                &[("m1", 200.0, 0.0), ("m2", 100.0, 0.0), ("m3", 300.0, 0.0)],
            )
            .await;
            share_of_m1(&server, 12.0).await;
            opened(&server, "m2", now - chrono::Duration::hours(2)).await;
            opened(&server, "m3", now - chrono::Duration::hours(m3_hours)).await;
            let mut rewards =
                strategy_with("max_markets = 2\nmin_age_hours = 6\nmin_income_per_day = 40.0");
            let mut quotes = rewards.evaluate(&ctx(&server, now)).await.unwrap();
            assert_eq!(bought(&quotes), ["m3", "m1"]);
            for mins in [11, 12] {
                let mut at = ctx(&server, now + chrono::Duration::minutes(mins));
                at.client = authed(&server);
                at.resting = resting(&quotes);
                for o in &mut at.resting {
                    o.mode = Mode::Live;
                }
                quotes = rewards.evaluate(&at).await.unwrap();
            }
            assert_eq!(bought(&quotes), quoted, "m3 opened {m3_hours}h ago");
        }
    }

    #[tokio::test]
    async fn a_market_holding_shares_is_not_chosen_again_right_after_it_was_left() {
        // By the formula `m1` is worth tens of dollars; the exchange pays the
        // one side offered back 2¢.
        let now = Utc::now();
        let server = two_markets(now, 50.0).await;
        share_of_m1(&server, 0.01).await;
        let mut rewards =
            strategy_with("max_markets = 1\nrecycle_fills = true\nmin_income_per_day = 1.0");
        let at = |mins: i64, quotes: &[Intent]| {
            let mut at = ctx(&server, now + chrono::Duration::minutes(mins));
            at.client = authed(&server);
            at.held = [("m1-yes".to_string(), 20.0)].into();
            at.holdings = vec![holding("m1-yes", "m1", 20.0, 0.50, 0)];
            at.resting = resting(quotes);
            for o in &mut at.resting {
                o.mode = Mode::Live;
            }
            at
        };
        let first = rewards.evaluate(&at(0, &[])).await.unwrap();
        assert!(bought(&first).is_empty(), "{first:?}");
        let left = rewards.evaluate(&at(1, &first)).await.unwrap();
        assert_eq!(rewards.notes().len(), 1);
        // From the next tick another market has the place, and stays.
        let mut quotes = left;
        for mins in 2..5 {
            quotes = rewards.evaluate(&at(mins, &quotes)).await.unwrap();
            assert_eq!(bought(&quotes), ["m2"]);
            assert!(quotes.iter().any(|q| q.condition_id == "m1"), "{quotes:?}");
        }
        assert!(rewards.notes().is_empty());
    }
}
