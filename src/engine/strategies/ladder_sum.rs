//! LadderSum — consistency arbitrage across a complete temperature ladder.
//!
//! Exactly one bracket of a ladder resolves Yes, so the YES asks across *all*
//! brackets must sum to $1. When they sum to materially less, buying one share
//! of every bracket costs `Σ asks` and pays $1 at resolution whatever the
//! weather does. The profit is arithmetic, not a forecast: no METAR, no lock,
//! no view on temperature at all.
//!
//! **Leg risk — the honest caveat.** The engine executes intents
//! independently (FOK per leg, or maker-rested), so nothing guarantees the
//! whole set fills. A partial fill is not a hedge: it is an outright directional
//! position in whichever brackets did fill, bought at a price the strategy never
//! judged on its merits. Until the engine grows atomic multi-leg handling, the
//! mitigations here are (a) emit only when every leg is quoted with depth at
//! least our size, and (b) run in paper mode, where the ledger measures how
//! often the full set *would* have filled at the scanned prices. That shadow
//! record is the evidence needed before this ever runs live. Every intent
//! carries `leg_index`/`legs` in its audit context so a post-mortem can tell a
//! complete set from a partial one. Building atomic execution is out of scope.
//!
//! **Two-stage scan.** Discovery already returns a markets snapshot whose
//! `Outcome::ask` is Gamma's mid, not a tradeable quote. Summing those mids is
//! a free screen — since a real ask is at or above the mid, a ladder whose mid
//! sum is already above the threshold cannot have an ask sum below it, so the
//! screen drops non-candidates without a single CLOB call. Only ladders that
//! survive it get live books, and the decision is made on those.
//!
//! **Capacity note.** The CLOB minimum is 5 shares *and* $1.00 per order, and a
//! ladder always has cheap tail brackets — 5 shares at $0.01 is $0.05, far under
//! the minimum. Clearing it on a $0.01 leg needs 100 shares, which costs ~$100
//! across the ladder and exceeds the risk manager's per-order cap. So at
//! conservative defaults this strategy mostly scans and logs rather than
//! trading. That is the correct behaviour — a partial set is worse than no set
//! — and the binding constraint is the CLOB minimum on cheap legs, not the
//! signal.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::client::PolyClient;
use crate::engine::ledger::Outcome;
use crate::engine::strategies::city_allowed;
use crate::engine::strategy::{Intent, Strategy, TickContext};
use crate::execution::clob_minimum_violation;
use crate::observer::state::Bucket;
use crate::types::{OrderType, Side};
use crate::weatherbot::discover::{discover_open_temp_markets, WeatherBotMarket};
use crate::weatherbot::state::bracket_label;

/// Slack added to the mid-sum screen so Gamma staleness cannot hide a real
/// opportunity. Mids are indicative; a stale one sitting above the true ask
/// would otherwise veto a candidate before the book is ever consulted.
const SCREEN_SLACK: f64 = 0.02;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LadderSumConfig {
    /// Required *gross* shortfall below $1 across the whole ladder — a floor
    /// on `1 − Σ asks`, before fees.
    ///
    /// It cannot be the whole gate, because the fee bill depends on the
    /// ladder's *shape*, not just its sum. Fees are `rate × Σ pᵢ(1 − pᵢ)`: a
    /// concentrated ladder (one favourite near $1, cheap tails) costs almost
    /// nothing — ~0.015/share at 1000 bps — while the same sum spread evenly
    /// over `n` legs costs up to `rate × (1 − 1/n)`, about 0.073/share over
    /// four legs. So an evenly-priced ladder at this default is a *loss* even
    /// though it clears 0.04.
    ///
    /// That is what the `net_per_share > 0` check in [`signal`] is for: this
    /// value screens, and the net check decides. Default 0.04 admits the
    /// concentrated ladders weather markets actually produce while keeping the
    /// screen cheap.
    #[serde(default = "default_min_discount")]
    pub min_discount: f64,
    /// Shares per leg. Every leg buys the same size — that is what makes the
    /// payout exactly $1 per share regardless of which bracket wins.
    #[serde(default = "default_max_shares")]
    pub max_shares: f64,
    /// Markets to pull per discovery sweep (paged at 100).
    #[serde(default = "default_max_markets")]
    pub max_markets: usize,
    /// Re-discover and re-scan every N ticks. The scan costs one book fetch per
    /// bracket of every ladder that survives the mid screen, so it is paced
    /// rather than run every tick.
    #[serde(default = "default_scan_every_ticks")]
    pub scan_every_ticks: u64,
    /// Restrict which ladders this strategy trades; see
    /// [`city_allowed`](crate::engine::strategies::city_allowed). `None`
    /// (default) trades every ladder discovery finds.
    #[serde(default)]
    pub cities: Option<Vec<String>>,
}

impl Default for LadderSumConfig {
    fn default() -> Self {
        Self {
            min_discount: default_min_discount(),
            max_shares: default_max_shares(),
            max_markets: default_max_markets(),
            scan_every_ticks: default_scan_every_ticks(),
            cities: None,
        }
    }
}

fn default_min_discount() -> f64 {
    0.04
}
fn default_max_shares() -> f64 {
    5.0
}
fn default_max_markets() -> usize {
    1500
}
fn default_scan_every_ticks() -> u64 {
    20
}

/// A ladder that clears every arithmetic gate.
#[derive(Debug, Clone, PartialEq)]
pub struct LadderSignal {
    /// Σ of best asks across all brackets.
    pub sum_asks: f64,
    /// `1 − sum_asks`: gross profit per share before fees.
    pub discount: f64,
    /// Profit per share after the estimated taker fee on every leg.
    pub net_per_share: f64,
}

// ── Pure signal math ─────────────────────────────────────────────────────────

/// Is this a *whole* ladder rather than a truncated one?
///
/// The single most dangerous failure mode: discovery groups whatever brackets
/// appear in the pages it fetched, so a page boundary can hand back half a
/// ladder — whose asks sum to well under $1 and look like a spectacular arb
/// while covering none of the outcomes. A real ladder tiles the whole number
/// line: open below, open above, and every interior bracket abutting its
/// neighbour with no gap and no overlap.
///
/// An all-bounded ladder is rejected too. That is deliberate: we cannot tell a
/// genuinely bounded ladder from one missing its open ends, and skipping a real
/// opportunity is cheaper than buying an incomplete set.
pub fn ladder_is_complete(buckets: &[Bucket]) -> bool {
    if buckets.len() < 2 {
        return false;
    }
    if buckets[0].lower.is_some() || buckets[buckets.len() - 1].upper.is_some() {
        return false;
    }
    // Interior edges must abut: the next bracket starts one integer above the
    // previous one's inclusive top.
    buckets.windows(2).all(|w| match (w[0].upper, w[1].lower) {
        (Some(upper), Some(lower)) => upper + 1 == lower,
        _ => false,
    })
}

/// Estimated taker fee per share for buying one share of every leg.
///
/// Polymarket's fee is `size × rate × p × (1 − p)` per order
/// ([`PolyClient::calculate_fee`]), so one share of each leg costs
/// `rate × Σ pᵢ(1 − pᵢ)` in total fees. The bell curve means the cheap tail
/// brackets are nearly free and a leg near 0.50 is the expensive one.
pub fn fee_per_share(asks: &[f64], fee_rate_bps: u64) -> f64 {
    asks.iter()
        .map(|p| PolyClient::calculate_fee(1.0, *p, fee_rate_bps))
        .sum()
}

/// Profit per share at resolution: the $1 payout minus what the set cost,
/// minus the fee on every leg.
pub fn net_per_share(asks: &[f64], fee_rate_bps: u64) -> f64 {
    let sum: f64 = asks.iter().sum();
    (1.0 - sum) - fee_per_share(asks, fee_rate_bps)
}

/// The arithmetic gate. `asks` is one entry per bracket, in ladder order.
///
/// Returns `None` — no trade — when any bracket is unpriced (an incomplete
/// quote is not a complete ladder), when the discount does not reach
/// `min_discount`, or when the fee eats it anyway. The last check is a
/// backstop against a `min_discount` set too low to cover fees.
pub fn signal(
    asks: &[Option<f64>],
    fee_rate_bps: u64,
    cfg: &LadderSumConfig,
) -> Option<LadderSignal> {
    if asks.is_empty() {
        return None;
    }
    // One unpriced bracket means we cannot cover that outcome — no arb.
    let priced: Vec<f64> = asks.iter().copied().collect::<Option<Vec<f64>>>()?;
    if priced
        .iter()
        .any(|p| !(0.0..=1.0).contains(p) || !p.is_finite())
    {
        return None;
    }
    let sum_asks: f64 = priced.iter().sum();
    // Epsilon-tolerant like the risk manager's cap comparisons: summing four
    // legs that are exactly at the threshold lands a whole 1e-16 above it, and
    // rejecting a genuine boundary case on binary rounding is nonsense.
    if sum_asks > 1.0 - cfg.min_discount + 1e-9 {
        return None;
    }
    let net = net_per_share(&priced, fee_rate_bps);
    if net <= 0.0 {
        return None;
    }
    Some(LadderSignal {
        sum_asks,
        discount: 1.0 - sum_asks,
        net_per_share: net,
    })
}

/// Shares to buy on every leg: our cap, limited by the thinnest quote, floored
/// to the CLOB's 2-decimal size precision. Uniform across legs — an uneven set
/// is not a hedge.
pub fn ladder_size(depths: &[f64], max_shares: f64) -> f64 {
    let thinnest = depths.iter().copied().fold(f64::INFINITY, f64::min);
    let size = max_shares.min(thinnest);
    if !size.is_finite() || size <= 0.0 {
        return 0.0;
    }
    (size * 100.0).floor() / 100.0
}

/// First leg that would violate a CLOB minimum, if any.
///
/// Checked across the whole set before emitting anything: the minimum bites on
/// cheap tail brackets, and a set missing its cheap legs is an outright
/// position, not an arb.
pub fn minimum_violation(size: f64, asks: &[f64]) -> Option<String> {
    asks.iter().enumerate().find_map(|(i, p)| {
        clob_minimum_violation(size, *p).map(|why| format!("leg {} @ {:.3}: {}", i, p, why))
    })
}

// ── Strategy ─────────────────────────────────────────────────────────────────

pub struct LadderSum {
    cfg: LadderSumConfig,
    /// Fee rate the engine assumes when the live per-token rate is unavailable.
    assumed_fee_rate_bps: u64,
    discovered: Vec<WeatherBotMarket>,
    /// Gamma mid per token from the last discovery sweep — the free screen.
    mids: HashMap<String, f64>,
    /// Ladders already fired. `group_key` embeds the resolution date, so this
    /// is one shot per ladder per day; a discount that persists across ticks
    /// does not re-emit.
    fired: HashSet<String>,
}

impl LadderSum {
    pub fn new(cfg: LadderSumConfig, assumed_fee_rate_bps: u64) -> Self {
        Self {
            cfg,
            assumed_fee_rate_bps,
            discovered: Vec::new(),
            mids: HashMap::new(),
            fired: HashSet::new(),
        }
    }

    /// Ladders worth spending book fetches on: allowed by config, not already
    /// fired, structurally complete, and cheap enough on Gamma mids to be
    /// plausible.
    fn candidates(&self) -> Vec<&WeatherBotMarket> {
        let screen = 1.0 - self.cfg.min_discount + SCREEN_SLACK;
        self.discovered
            .iter()
            .filter(|wm| {
                if !city_allowed(self.cfg.cities.as_deref(), &wm.city, &wm.icao) {
                    return false;
                }
                if self.fired.contains(&wm.group_key) {
                    return false;
                }
                let buckets: Vec<Bucket> = wm.brackets.iter().map(|b| b.bucket.clone()).collect();
                if !ladder_is_complete(&buckets) {
                    return false;
                }
                let mut sum = 0.0;
                for b in &wm.brackets {
                    match self.mids.get(&b.bucket.yes_token_id) {
                        Some(m) => sum += *m,
                        None => return false,
                    }
                }
                sum <= screen
            })
            .collect()
    }
}

impl Strategy for LadderSum {
    fn name(&self) -> &'static str {
        "ladder-sum"
    }

    async fn evaluate(&mut self, ctx: &TickContext) -> Vec<Intent> {
        // ── Discovery + mid snapshot (paced) ─────────────────────────────
        if self.discovered.is_empty() || ctx.tick.is_multiple_of(self.cfg.scan_every_ticks) {
            let mut markets = Vec::new();
            let mut offset = 0;
            while markets.len() < self.cfg.max_markets {
                match ctx.client.get_markets_page(offset, 100).await {
                    Ok(page) => {
                        let short = page.len() < 100;
                        markets.extend(page);
                        if short {
                            break;
                        }
                        offset += 100;
                    }
                    Err(e) => {
                        tracing::warn!("ladder-sum discovery page failed: {}", e);
                        break;
                    }
                }
            }
            if !markets.is_empty() {
                self.mids = markets
                    .iter()
                    .flat_map(|m| m.outcomes.iter())
                    .filter(|o| o.ask > 0.0)
                    .map(|o| (o.token_id.clone(), o.ask))
                    .collect();
                self.discovered = discover_open_temp_markets(&markets);
                // Forget ladders that have left the market so the one-shot
                // memory stays bounded over a long-running engine.
                let live: HashSet<&str> = self
                    .discovered
                    .iter()
                    .map(|w| w.group_key.as_str())
                    .collect();
                self.fired.retain(|k| live.contains(k.as_str()));
                tracing::info!(
                    groups = self.discovered.len(),
                    "ladder-sum discovery refreshed"
                );
            }
        } else {
            // Between paced scans there is nothing new to judge.
            return Vec::new();
        }

        let candidates: Vec<WeatherBotMarket> = self.candidates().into_iter().cloned().collect();

        let mut intents = Vec::new();
        for wm in &candidates {
            // ── Confirm on live books ────────────────────────────────────
            let mut asks: Vec<Option<f64>> = Vec::with_capacity(wm.brackets.len());
            let mut depths: Vec<f64> = Vec::with_capacity(wm.brackets.len());
            for b in &wm.brackets {
                match ctx.client.get_order_book(&b.bucket.yes_token_id).await {
                    Ok(book) => match book.asks.first().filter(|l| l.price > 0.0) {
                        Some(level) => {
                            asks.push(Some(level.price));
                            depths.push(level.size);
                        }
                        None => {
                            asks.push(None);
                            depths.push(0.0);
                        }
                    },
                    Err(e) => {
                        tracing::warn!(token = %b.bucket.yes_token_id, "book fetch failed: {}", e);
                        asks.push(None);
                        depths.push(0.0);
                    }
                }
            }

            let Some(sig) = signal(&asks, self.assumed_fee_rate_bps, &self.cfg) else {
                continue;
            };
            let priced: Vec<f64> = asks.iter().flatten().copied().collect();

            let size = ladder_size(&depths, self.cfg.max_shares);
            // A whole set or nothing: a partial ladder is an outright bet.
            if let Some(why) = minimum_violation(size, &priced) {
                tracing::info!(
                    ladder = %wm.group_key,
                    sum_asks = sig.sum_asks,
                    size,
                    "ladder-sum: skipping whole ladder — {}",
                    why
                );
                continue;
            }

            let legs = wm.brackets.len();
            for (i, b) in wm.brackets.iter().enumerate() {
                intents.push(Intent {
                    token_id: b.bucket.yes_token_id.clone(),
                    condition_id: b.condition_id.clone(),
                    side: Side::Buy,
                    outcome: Outcome::Yes,
                    limit_price: priced[i],
                    size,
                    order_type: OrderType::Fok,
                    neg_risk: b.neg_risk,
                    label: format!(
                        "{} {} {} (leg {}/{})",
                        wm.city,
                        wm.metric.short(),
                        bracket_label(&b.bucket, wm.unit),
                        i + 1,
                        legs
                    ),
                    context: serde_json::json!({
                        "strategy_signal": "ladder_sum",
                        "ladder": wm.group_key,
                        "sum_asks": sig.sum_asks,
                        "discount": sig.discount,
                        "legs": legs,
                        "leg_index": i,
                        "net_per_share": sig.net_per_share,
                        "size": size,
                        // Live use has leg risk: the engine fills each leg
                        // independently, so a partial set is an outright
                        // position, not a hedge.
                        "leg_risk": "non-atomic multi-leg execution",
                    }),
                });
            }
            self.fired.insert(wm.group_key.clone());
        }
        intents
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LadderSumConfig {
        LadderSumConfig::default()
    }

    fn bucket(lower: Option<i32>, upper: Option<i32>) -> Bucket {
        Bucket {
            yes_token_id: format!("y{:?}{:?}", lower, upper),
            no_token_id: None,
            lower,
            upper,
        }
    }

    /// A well-formed 4-bracket ladder: ≤24, 25, 26, ≥27.
    fn whole_ladder() -> Vec<Bucket> {
        vec![
            bucket(None, Some(24)),
            bucket(Some(25), Some(25)),
            bucket(Some(26), Some(26)),
            bucket(Some(27), None),
        ]
    }

    #[test]
    fn defaults_are_conservative() {
        let c = cfg();
        assert!((c.min_discount - 0.04).abs() < 1e-9);
        assert!((c.max_shares - 5.0).abs() < 1e-9);
        assert_eq!(c.cities, None);
    }

    #[test]
    fn completeness_rejects_truncated_ladders() {
        assert!(ladder_is_complete(&whole_ladder()));

        // Missing the open-below tail — exactly what a page boundary produces.
        assert!(!ladder_is_complete(&whole_ladder()[1..]));
        // Missing the open-above tail.
        assert!(!ladder_is_complete(&whole_ladder()[..3]));
        // A gap in the middle (26 dropped): 25 does not abut 27.
        let gapped = vec![
            bucket(None, Some(24)),
            bucket(Some(25), Some(25)),
            bucket(Some(27), None),
        ];
        assert!(!ladder_is_complete(&gapped));
        // Overlapping brackets are not a partition either.
        let overlap = vec![
            bucket(None, Some(24)),
            bucket(Some(24), Some(25)),
            bucket(Some(26), None),
        ];
        assert!(!ladder_is_complete(&overlap));
        // Degenerate inputs.
        assert!(!ladder_is_complete(&[]));
        assert!(!ladder_is_complete(&[bucket(None, None)]));
    }

    #[test]
    fn fee_formula_matches_the_client_bell_curve() {
        // fee = size × (bps/10_000) × p × (1−p), summed over legs.
        let asks = [0.50, 0.25];
        // 1 × 0.1 × 0.5 × 0.5 = 0.025 ; 1 × 0.1 × 0.25 × 0.75 = 0.01875
        let expected = 0.025 + 0.018_75;
        assert!((fee_per_share(&asks, 1000) - expected).abs() < 1e-6);
        // Cheap tail legs are nearly free — the bell curve peaks at 0.50.
        assert!(fee_per_share(&[0.01], 1000) < fee_per_share(&[0.50], 1000));
        // Net = payout − cost − fees.
        let net = net_per_share(&asks, 1000);
        assert!((net - ((1.0 - 0.75) - expected)).abs() < 1e-6);
    }

    #[test]
    fn signal_fires_at_the_boundary_but_not_above_it() {
        // min_discount 0.04 → the gross sum must be ≤ 0.96.
        let c = cfg();
        // A concentrated ladder — one favourite plus cheap tails, which is the
        // shape weather ladders actually take. Sums to exactly 0.96.
        let at_boundary = [Some(0.90), Some(0.03), Some(0.02), Some(0.01)];

        let s = signal(&at_boundary, 1000, &c).expect("boundary fires");
        assert!((s.sum_asks - 0.96).abs() < 1e-9);
        assert!((s.discount - 0.04).abs() < 1e-9);
        // Fees on a concentrated ladder are ~0.015/share, so ~0.025 survives.
        assert!(
            (s.net_per_share - 0.025_14).abs() < 1e-4,
            "net {}",
            s.net_per_share
        );

        // A hair above the threshold: no trade.
        let above = [Some(0.9001), Some(0.03), Some(0.02), Some(0.01)];
        assert_eq!(signal(&above, 1000, &c), None);
        // A fair ladder summing to $1 is never an arb.
        let fair = [Some(0.94), Some(0.03), Some(0.02), Some(0.01)];
        assert_eq!(signal(&fair, 1000, &c), None);
        // A deeper discount on the same shape leaves more: sum 0.86, fees
        // 0.022, so 0.118 survives.
        let deep = [Some(0.80), Some(0.03), Some(0.02), Some(0.01)];
        let net = signal(&deep, 1000, &c).unwrap().net_per_share;
        assert!((net - 0.118_14).abs() < 1e-4, "net {}", net);
    }

    /// The fee bill is shape-dependent, so `min_discount` alone cannot decide:
    /// an evenly-spread ladder clearing the gross threshold is still a loss.
    /// This is the case the `net_per_share` check exists to catch.
    #[test]
    fn evenly_spread_ladder_at_the_same_sum_is_vetoed_by_fees() {
        let c = cfg();
        let even = [Some(0.24); 4]; // sum 0.96 — clears min_discount
        assert!((net_per_share(&[0.24; 4], 1000) + 0.032_96).abs() < 1e-4);
        assert_eq!(
            signal(&even, 1000, &c),
            None,
            "0.073/share of fees swamps a 0.04 discount"
        );
        // Six evenly-priced legs are worse still.
        assert_eq!(signal(&[Some(0.16); 6], 1000, &c), None);
        // Without fees the very same ladder is a genuine arb.
        assert!(signal(&even, 0, &c).is_some());
    }

    #[test]
    fn signal_vetoes_unpriced_brackets_and_bad_quotes() {
        let c = cfg();
        // One bracket without a quote means one uncovered outcome.
        assert_eq!(
            signal(&[Some(0.20), None, Some(0.20), Some(0.20)], 1000, &c),
            None
        );
        assert_eq!(signal(&[], 1000, &c), None);
        // Nonsense quotes never produce a signal.
        assert_eq!(signal(&[Some(1.5), Some(-0.6)], 1000, &c), None);
        assert_eq!(signal(&[Some(f64::NAN), Some(0.1)], 1000, &c), None);
    }

    #[test]
    fn signal_refuses_when_fees_eat_the_discount() {
        // A discount that clears a misconfigured `min_discount` but not the
        // fees: four legs at 0.50 sum to 2.00 — no. Use a case where the
        // gross discount is positive but smaller than the fee bill.
        let c = LadderSumConfig {
            min_discount: 0.001,
            ..LadderSumConfig::default()
        };
        // Two legs at 0.4995 → sum 0.999, gross discount 0.001. Fee at 1000bps
        // is ~0.025 per leg — far more than the discount.
        assert_eq!(signal(&[Some(0.4995), Some(0.4995)], 1000, &c), None);
        // With no fee at all the same ladder clears.
        assert!(signal(&[Some(0.4995), Some(0.4995)], 0, &c).is_some());
    }

    #[test]
    fn size_is_uniform_and_capped_by_the_thinnest_quote() {
        // Our cap binds when every quote is deep.
        assert!((ladder_size(&[100.0, 80.0, 50.0], 5.0) - 5.0).abs() < 1e-9);
        // The thinnest quote binds otherwise.
        assert!((ladder_size(&[100.0, 3.5, 50.0], 5.0) - 3.5).abs() < 1e-9);
        // Floored to CLOB size precision.
        assert!((ladder_size(&[7.129], 100.0) - 7.12).abs() < 1e-9);
        // An unquoted leg collapses the set to nothing.
        assert_eq!(ladder_size(&[100.0, 0.0], 5.0), 0.0);
        assert_eq!(ladder_size(&[], 5.0), 5.0, "no legs, cap applies");
    }

    #[test]
    fn clob_minimum_vetoes_the_whole_set_on_a_cheap_leg() {
        // 5 shares clears the 5-share floor, but a $0.01 tail leg is $0.05 —
        // under the $1 notional minimum. The whole ladder must be skipped.
        let asks = [0.01, 0.30, 0.60, 0.05];
        let why = minimum_violation(5.0, &asks).expect("cheap leg violates");
        assert!(why.starts_with("leg 0 @ 0.010"), "{}", why);
        assert!(why.contains("notional"));

        // Under the share floor, the first leg reports it.
        assert!(minimum_violation(4.99, &asks).unwrap().contains("5-share"));

        // 100 shares clears $1 on the $0.01 leg, so nothing is violated.
        assert_eq!(minimum_violation(100.0, &asks), None);
        // Sanity: a ladder with no cheap tail passes at 5 shares.
        assert_eq!(minimum_violation(5.0, &[0.25, 0.30, 0.45]), None);
    }

    #[test]
    fn one_shot_per_ladder_per_day() {
        let mut s = LadderSum::new(cfg(), 1000);
        let wm = market("ZSPD-2026-09-01-H", "Shanghai", "ZSPD");
        s.discovered = vec![wm];
        // Mids well under the screen so the ladder is a candidate.
        s.mids = s
            .discovered
            .iter()
            .flat_map(|w| w.brackets.iter())
            .map(|b| (b.bucket.yes_token_id.clone(), 0.20))
            .collect();
        assert_eq!(s.candidates().len(), 1);

        // Once fired, the same ladder is not re-offered on later ticks.
        s.fired.insert("ZSPD-2026-09-01-H".to_string());
        assert!(s.candidates().is_empty());
    }

    #[test]
    fn candidates_screen_on_mids_completeness_and_cities() {
        let mut s = LadderSum::new(cfg(), 1000);
        s.discovered = vec![market("ZSPD-2026-09-01-H", "Shanghai", "ZSPD")];
        let tokens: Vec<String> = s.discovered[0]
            .brackets
            .iter()
            .map(|b| b.bucket.yes_token_id.clone())
            .collect();

        // Mids summing to ~1.00 are far above the screen → not a candidate.
        s.mids = tokens.iter().map(|t| (t.clone(), 0.25)).collect();
        assert!(s.candidates().is_empty(), "fair ladder is screened out");

        // Cheap mids pass the screen.
        s.mids = tokens.iter().map(|t| (t.clone(), 0.20)).collect();
        assert_eq!(s.candidates().len(), 1);

        // A missing mid means an unpriced bracket → no complete ladder.
        s.mids.remove(&tokens[0]);
        assert!(s.candidates().is_empty());

        // The cities allowlist uses the shared helper's semantics.
        s.mids = tokens.iter().map(|t| (t.clone(), 0.20)).collect();
        s.cfg.cities = Some(vec!["Madrid".into()]);
        assert!(s.candidates().is_empty());
        s.cfg.cities = Some(vec!["zspd".into()]);
        assert_eq!(s.candidates().len(), 1, "matches on ICAO too");

        // A truncated ladder is never a candidate, however cheap.
        s.cfg.cities = None;
        s.discovered[0].brackets.remove(0);
        assert!(s.candidates().is_empty());
    }

    // ── Fixtures ─────────────────────────────────────────────────────────

    fn market(group_key: &str, city: &str, icao: &str) -> WeatherBotMarket {
        use crate::weatherbot::discover::WeatherBracket;
        use crate::weatherbot::state::{TempMetric, TempUnit};
        WeatherBotMarket {
            group_key: group_key.to_string(),
            city: city.to_string(),
            icao: icao.to_string(),
            date: chrono::NaiveDate::from_ymd_opt(2026, 9, 1).unwrap(),
            metric: TempMetric::Highest,
            unit: TempUnit::Celsius,
            tz: chrono_tz::Asia::Shanghai,
            end_date: None,
            brackets: whole_ladder()
                .into_iter()
                .enumerate()
                .map(|(i, bucket)| WeatherBracket {
                    bucket,
                    condition_id: format!("0xc{}", i),
                    neg_risk: false,
                })
                .collect(),
        }
    }
}
