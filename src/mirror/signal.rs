//! Copy-trade signal engine — the heart of the Mirror bot's anti-manipulation
//! design.
//!
//! We are structurally *second*: the leader fills first and we follow. A
//! manipulator can exploit that by pumping a bracket so copy-bots buy, then
//! dumping into them. The defenses live here:
//!
//! 1. **Net-over-window** — we never act on a single fill. The leader's fills in
//!    a market are netted over a rolling window; only a *sustained* net long
//!    position past a share threshold triggers a buy. A fast buy-then-dump (and
//!    wash round-trips) nets ≈0 and never fires.
//! 2. **Unwind detection** — if the leader's most-recent action in a market is a
//!    sell, we never *enter* (he's already leaving) and we *mirror his exit*.
//! 3. **METAR strict-denial** — we refuse to buy a bracket the realized daily
//!    extreme has made physically impossible (the window has closed and the
//!    extreme sits clearly outside the bracket). This never *forces* a buy; it
//!    only vetoes one.
//!
//! The slippage and book-depth guards live in the executor (they need a live
//! order book). This module is pure and fully unit-tested.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};

use crate::observer::state::Bucket;
use crate::types::Side;

use super::state::MirrorSignal;
use super::{TempMetric, TempUnit};

/// Minimum shares for a legal CLOB exit — below this we cannot mirror a sell.
pub const MIN_SELL_SHARES: f64 = 5.0;

/// One executed leader fill, retained inside the rolling window.
#[derive(Clone, Debug, PartialEq)]
pub struct LeaderFill {
    pub tx_hash: String,
    pub ts: DateTime<Utc>,
    pub condition_id: String,
    pub asset: String,
    pub side: Side,
    pub size: f64,
    pub price: f64,
}

/// Rolling per-`(condition_id, asset)` history of the leader's fills.
#[derive(Clone, Debug, Default)]
pub struct LeaderBook {
    windows: HashMap<(String, String), Vec<LeaderFill>>,
}

impl LeaderBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a fill. Dedup by `tx_hash` is the caller's responsibility (done in
    /// the runtime against the persisted seen-set), but we guard here too so a
    /// double-ingest within one process is harmless.
    pub fn ingest(&mut self, fill: LeaderFill) {
        let key = (fill.condition_id.clone(), fill.asset.clone());
        let v = self.windows.entry(key).or_default();
        if v.iter().any(|f| f.tx_hash == fill.tx_hash) {
            return;
        }
        v.push(fill);
    }

    /// Drop fills older than `window` before `now`; remove empty buckets.
    pub fn prune(&mut self, now: DateTime<Utc>, window: Duration) {
        let cutoff = now - window;
        for v in self.windows.values_mut() {
            v.retain(|f| f.ts >= cutoff);
        }
        self.windows.retain(|_, v| !v.is_empty());
    }

    /// Signed net shares in-window (BUY +, SELL −).
    pub fn net_shares(&self, condition_id: &str, asset: &str) -> f64 {
        self.windows
            .get(&(condition_id.to_string(), asset.to_string()))
            .map(|v| {
                v.iter()
                    .map(|f| match f.side {
                        Side::Buy => f.size,
                        Side::Sell => -f.size,
                    })
                    .sum()
            })
            .unwrap_or(0.0)
    }

    /// Price of the most-recent in-window fill (anchors the slippage guard).
    pub fn last_price(&self, condition_id: &str, asset: &str) -> Option<f64> {
        self.windows
            .get(&(condition_id.to_string(), asset.to_string()))
            .and_then(|v| v.iter().max_by_key(|f| f.ts).map(|f| f.price))
    }

    /// True iff the most-recent in-window action is a sell — the leader is
    /// reducing/exiting this position.
    pub fn is_unwinding(&self, condition_id: &str, asset: &str) -> bool {
        self.windows
            .get(&(condition_id.to_string(), asset.to_string()))
            .and_then(|v| v.iter().max_by_key(|f| f.ts))
            .map(|f| f.side == Side::Sell)
            .unwrap_or(false)
    }

    /// Distinct `(condition_id, asset)` keys currently tracked.
    pub fn keys(&self) -> impl Iterator<Item = &(String, String)> {
        self.windows.keys()
    }
}

/// Static descriptors for one bracket the leader has touched, plus the climate
/// window parameters used by the strict-denial gate.
pub struct MirrorContext<'a> {
    pub condition_id: &'a str,
    /// CLOB YES token id — must equal the asset the leader traded.
    pub token_id: &'a str,
    pub neg_risk: bool,
    pub bracket_label: &'a str,
    /// Bracket edges are in the market's native unit.
    pub bracket: &'a Bucket,
    pub metric: TempMetric,
    pub unit: TempUnit,
    pub peak_heat_end_hour: u32,
    pub dawn_end_hour: u32,
    pub margin_c: i32,
    /// Local hour at the city (0–23).
    pub local_hour: u32,
}

impl MirrorContext<'_> {
    fn window_end_hour(&self) -> u32 {
        match self.metric {
            TempMetric::Highest => self.peak_heat_end_hour,
            TempMetric::Lowest => self.dawn_end_hour,
        }
    }
}

/// Does the realized daily extreme make this bracket physically impossible?
///
/// Only ever returns `true` (a veto) when:
/// - the extreme window has closed (the extreme can no longer move into the
///   bracket), **and**
/// - the observed extreme sits at least `margin` (native unit) outside the
///   bracket edge.
///
/// With no observation we never deny — the user wants to follow the leader
/// unless METAR *strictly* contradicts the trade.
pub fn metar_denies_buy(ctx: &MirrorContext, observed_c: Option<i32>) -> bool {
    let Some(c) = observed_c else {
        return false;
    };
    if ctx.local_hour < ctx.window_end_hour() {
        return false; // extreme can still move into the bracket
    }
    let observed = ctx.unit.celsius_to_native(c);
    let margin = ctx.unit.margin_from_celsius(ctx.margin_c).max(1);
    let over_top = ctx.bracket.upper.is_some_and(|u| observed - u >= margin);
    let under_bottom = ctx.bracket.lower.is_some_and(|l| l - observed >= margin);
    over_top || under_bottom
}

/// Decide whether to mirror the leader *into* this bracket.
///
/// `already_active` is true when our own position state already blocks a new buy
/// (held, in-flight, or sold) — we then never re-enter.
pub fn evaluate_buy(
    ctx: &MirrorContext,
    book: &LeaderBook,
    observed_c: Option<i32>,
    net_shares_threshold: f64,
    already_active: bool,
) -> Option<MirrorSignal> {
    if already_active {
        return None;
    }
    let net = book.net_shares(ctx.condition_id, ctx.token_id);
    if net <= net_shares_threshold {
        return None; // not a sustained-enough net long
    }
    if book.is_unwinding(ctx.condition_id, ctx.token_id) {
        return None; // leader's last action was a sell — he's leaving
    }
    if metar_denies_buy(ctx, observed_c) {
        return None; // bracket is physically impossible
    }
    let leader_price = book.last_price(ctx.condition_id, ctx.token_id)?;
    Some(MirrorSignal::Buy {
        condition_id: ctx.condition_id.to_string(),
        token_id: ctx.token_id.to_string(),
        neg_risk: ctx.neg_risk,
        bracket_label: ctx.bracket_label.to_string(),
        leader_price,
        leader_trigger_size: net,
        observed_extreme_c: observed_c,
    })
}

/// Decide whether to mirror the leader *out* of a bracket we hold.
///
/// No METAR gate (the user wants to follow all of the leader's sells). The
/// CLOB 5-share floor makes partial exits illegal, so a sub-5-share holding
/// returns `None` (the caller logs `ExitHeld` and holds to resolution).
pub fn evaluate_sell(
    ctx: &MirrorContext,
    book: &LeaderBook,
    our_holding: f64,
) -> Option<MirrorSignal> {
    if !book.is_unwinding(ctx.condition_id, ctx.token_id) {
        return None;
    }
    if our_holding < MIN_SELL_SHARES {
        return None; // sub-5-share exits are illegal — hold to resolution
    }
    let leader_price = book.last_price(ctx.condition_id, ctx.token_id)?;
    Some(MirrorSignal::Sell {
        condition_id: ctx.condition_id.to_string(),
        token_id: ctx.token_id.to_string(),
        bracket_label: ctx.bracket_label.to_string(),
        leader_price,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_780_000_000 + secs, 0).unwrap()
    }

    fn fill(tx: &str, secs: i64, side: Side, size: f64, price: f64) -> LeaderFill {
        LeaderFill {
            tx_hash: tx.into(),
            ts: ts(secs),
            condition_id: "0xcid".into(),
            asset: "yes".into(),
            side,
            size,
            price,
        }
    }

    // Single-degree bracket "27°C" → lower == upper == 27 (as discover builds it).
    fn bracket_27() -> Bucket {
        Bucket {
            yes_token_id: "yes".into(),
            no_token_id: Some("no".into()),
            lower: Some(27),
            upper: Some(27),
        }
    }

    fn ctx<'a>(b: &'a Bucket, local_hour: u32) -> MirrorContext<'a> {
        MirrorContext {
            condition_id: "0xcid",
            token_id: "yes",
            neg_risk: false,
            bracket_label: "27°C",
            bracket: b,
            metric: TempMetric::Highest,
            unit: TempUnit::Celsius,
            peak_heat_end_hour: 17,
            dawn_end_hour: 9,
            margin_c: 1,
            local_hour,
        }
    }

    #[test]
    fn buy_then_dump_nets_zero_no_buy() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        book.ingest(fill("b", 10, Side::Sell, 50.0, 0.91));
        let b = bracket_27();
        let c = ctx(&b, 12);
        assert!((book.net_shares("0xcid", "yes")).abs() < 1e-9);
        assert!(book.is_unwinding("0xcid", "yes"));
        assert_eq!(evaluate_buy(&c, &book, Some(27), 5.0, false), None);
    }

    #[test]
    fn sub_threshold_no_fire() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 4.0, 0.90));
        let b = bracket_27();
        let c = ctx(&b, 12);
        assert_eq!(evaluate_buy(&c, &book, Some(27), 5.0, false), None);
    }

    #[test]
    fn metar_denies_impossible_bracket_past_window() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        let b = bracket_27();
        // Observed high 29 °C, 18:00 local (past peak heat) → 27 °C is impossible.
        let c = ctx(&b, 18);
        assert!(metar_denies_buy(&c, Some(29)));
        assert_eq!(evaluate_buy(&c, &book, Some(29), 5.0, false), None);
    }

    #[test]
    fn metar_allows_when_consistent() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        let b = bracket_27();
        let c = ctx(&b, 18);
        assert!(!metar_denies_buy(&c, Some(27)));
        match evaluate_buy(&c, &book, Some(27), 5.0, false) {
            Some(MirrorSignal::Buy {
                leader_price,
                leader_trigger_size,
                ..
            }) => {
                assert!((leader_price - 0.90).abs() < 1e-9);
                assert!((leader_trigger_size - 50.0).abs() < 1e-9);
            }
            other => panic!("expected Buy, got {:?}", other),
        }
    }

    #[test]
    fn no_denial_before_window_even_if_outside() {
        let b = bracket_27();
        // Observed already 29 but it's only noon — we do not strictly deny.
        let c = ctx(&b, 12);
        assert!(!metar_denies_buy(&c, Some(29)));
    }

    #[test]
    fn no_denial_without_observation() {
        let b = bracket_27();
        let c = ctx(&b, 20);
        assert!(!metar_denies_buy(&c, None));
    }

    #[test]
    fn already_active_blocks_buy() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        let b = bracket_27();
        let c = ctx(&b, 12);
        assert_eq!(evaluate_buy(&c, &book, Some(27), 5.0, true), None);
    }

    #[test]
    fn sell_on_unwind_with_holding() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        book.ingest(fill("b", 10, Side::Sell, 30.0, 0.92));
        let b = bracket_27();
        let c = ctx(&b, 12);
        match evaluate_sell(&c, &book, 10.0) {
            Some(MirrorSignal::Sell { leader_price, .. }) => {
                assert!((leader_price - 0.92).abs() < 1e-9);
            }
            other => panic!("expected Sell, got {:?}", other),
        }
    }

    #[test]
    fn sell_held_below_min_holds_to_resolution() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        book.ingest(fill("b", 10, Side::Sell, 30.0, 0.92));
        let b = bracket_27();
        let c = ctx(&b, 12);
        assert_eq!(evaluate_sell(&c, &book, 3.0), None);
    }

    #[test]
    fn no_sell_when_not_unwinding() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        let b = bracket_27();
        let c = ctx(&b, 12);
        assert_eq!(evaluate_sell(&c, &book, 10.0), None);
    }

    #[test]
    fn prune_drops_old_fills() {
        let mut book = LeaderBook::new();
        book.ingest(fill("a", 0, Side::Buy, 50.0, 0.90));
        book.ingest(fill("b", 3600, Side::Buy, 10.0, 0.91));
        // Window 30 min anchored at t=3600 → the t=0 fill drops out.
        book.prune(ts(3600), Duration::minutes(30));
        assert!((book.net_shares("0xcid", "yes") - 10.0).abs() < 1e-9);
    }
}
