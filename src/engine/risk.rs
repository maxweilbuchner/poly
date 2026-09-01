//! Central risk manager — the single gate every strategy intent must pass
//! before execution, live or paper.
//!
//! Capital preservation outranks opportunity: any limit breach rejects the
//! intent with a recorded reason rather than clipping silently, so the audit
//! trail shows exactly which control fired. All limits are per UTC day where
//! time-scoped.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::engine::strategy::Intent;
use crate::execution::{clob_minimum_violation, round_size};
use crate::types::Side;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskConfig {
    /// Most USD notional a single order may spend.
    #[serde(default = "default_per_order_usd")]
    pub per_order_usd: f64,
    /// Circuit breaker: at most this many orders per UTC day.
    #[serde(default = "default_max_orders_per_day")]
    pub max_orders_per_day: u32,
    /// Stop trading for the day once realized PnL is at or below −this.
    #[serde(default = "default_max_daily_loss_usd")]
    pub max_daily_loss_usd: f64,
    /// Cap on total open exposure (cost basis of unresolved trades).
    #[serde(default = "default_max_total_exposure_usd")]
    pub max_total_exposure_usd: f64,
    /// Cap on open exposure in any single binary market.
    #[serde(default = "default_max_market_exposure_usd")]
    pub max_market_exposure_usd: f64,
    /// Kill switch: refuse orders when the mean net PnL of the last
    /// `kill_trailing_n` resolved trades drops below `kill_min_ev` (USD).
    /// Fewer resolved trades than the window → no verdict, trading allowed.
    #[serde(default = "default_kill_trailing_n")]
    pub kill_trailing_n: usize,
    #[serde(default = "default_kill_min_ev")]
    pub kill_min_ev: f64,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            per_order_usd: default_per_order_usd(),
            max_orders_per_day: default_max_orders_per_day(),
            max_daily_loss_usd: default_max_daily_loss_usd(),
            max_total_exposure_usd: default_max_total_exposure_usd(),
            max_market_exposure_usd: default_max_market_exposure_usd(),
            kill_trailing_n: default_kill_trailing_n(),
            kill_min_ev: default_kill_min_ev(),
        }
    }
}

fn default_per_order_usd() -> f64 {
    5.0
}
fn default_max_orders_per_day() -> u32 {
    10
}
fn default_max_daily_loss_usd() -> f64 {
    10.0
}
fn default_max_total_exposure_usd() -> f64 {
    30.0
}
fn default_max_market_exposure_usd() -> f64 {
    6.0
}
fn default_kill_trailing_n() -> usize {
    40
}
fn default_kill_min_ev() -> f64 {
    0.0
}

impl RiskConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.per_order_usd <= 0.0 {
            return Err("per_order_usd must be positive".into());
        }
        if self.max_daily_loss_usd <= 0.0 {
            return Err("max_daily_loss_usd must be positive".into());
        }
        if self.max_market_exposure_usd > self.max_total_exposure_usd {
            return Err(format!(
                "max_market_exposure_usd ({}) exceeds max_total_exposure_usd ({})",
                self.max_market_exposure_usd, self.max_total_exposure_usd
            ));
        }
        if self.kill_trailing_n == 0 {
            return Err("kill_trailing_n must be positive".into());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Position sizing
// ---------------------------------------------------------------------------

/// How the engine decides *how much* to stake, once the caps have decided how
/// much it may stake at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizingMode {
    /// Trade the size the strategy asked for. The engine's original and
    /// default behaviour.
    #[default]
    Fixed,
    /// Scale the stake with bankroll and measured edge (fractional Kelly).
    Kelly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SizingConfig {
    #[serde(default)]
    pub mode: SizingMode,
    /// Fraction *of full Kelly* to stake. Full Kelly maximises long-run growth
    /// only if the win-probability estimate is exact; it isn't, so a quarter is
    /// the sane default — it gives up ~6% of growth for a large cut in variance
    /// and in the damage an overestimated edge can do.
    #[serde(default = "default_kelly_fraction")]
    pub kelly_fraction: f64,
    /// Resolved comparable trades required before Kelly is trusted at all.
    /// Below this the engine falls back to the strategy's own size: a win rate
    /// off five settlements is noise, and Kelly amplifies noise.
    #[serde(default = "default_kelly_min_trades")]
    pub kelly_min_trades: usize,
    /// Bankroll assumed in paper mode, and in live mode when the on-chain
    /// balance cannot be read. Recorded in the audit either way, so a sizing
    /// decision can always be traced back to the bankroll behind it.
    #[serde(default = "default_paper_bankroll")]
    pub paper_bankroll: f64,
}

impl Default for SizingConfig {
    fn default() -> Self {
        Self {
            mode: SizingMode::default(),
            kelly_fraction: default_kelly_fraction(),
            kelly_min_trades: default_kelly_min_trades(),
            paper_bankroll: default_paper_bankroll(),
        }
    }
}

fn default_kelly_fraction() -> f64 {
    0.25
}
fn default_kelly_min_trades() -> usize {
    30
}
fn default_paper_bankroll() -> f64 {
    100.0
}

impl SizingConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.mode == SizingMode::Kelly {
            if !(0.0..=1.0).contains(&self.kelly_fraction) || self.kelly_fraction <= 0.0 {
                return Err(format!(
                    "kelly_fraction ({}) must be in (0, 1] — it is a fraction of full Kelly",
                    self.kelly_fraction
                ));
            }
            if self.kelly_min_trades == 0 {
                return Err("kelly_min_trades must be positive".into());
            }
            if self.paper_bankroll <= 0.0 {
                return Err("paper_bankroll must be positive".into());
            }
        }
        Ok(())
    }
}

/// The arithmetic behind a Kelly decision, recorded verbatim in the audit so a
/// post-mortem never has to re-derive why a stake was what it was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KellyDetail {
    /// Ledger-measured win probability for comparable entries.
    pub win_prob: f64,
    /// Resolved trades behind `win_prob`.
    pub samples: usize,
    /// Full-Kelly stake as a fraction of bankroll.
    pub full_kelly: f64,
    /// `kelly_fraction × full_kelly` — what is actually staked.
    pub applied_fraction: f64,
    pub bankroll: f64,
    /// Stake in USD after the caps clamp it.
    pub stake_usd: f64,
}

/// What the sizing pass decided.
#[derive(Debug, Clone, PartialEq)]
pub enum SizingOutcome {
    /// Keep the strategy's own size (fixed mode, or too little evidence).
    Fixed { reason: String },
    /// Trade this many shares instead.
    Scaled { size: f64, kelly: KellyDetail },
    /// Do not trade, and say why.
    Skip {
        reason: String,
        kelly: Option<KellyDetail>,
    },
}

/// Live portfolio facts the risk manager judges an intent against. The engine
/// rebuilds this from the ledger each tick; the risk manager itself is
/// stateless apart from configuration, so its decisions are reproducible from
/// the audit trail.
#[derive(Debug, Clone, Default)]
pub struct PortfolioState {
    /// Orders already placed this UTC day (live) or recorded (paper).
    pub orders_today: u32,
    /// Realized PnL this UTC day, net of estimated fees.
    pub realized_today: f64,
    /// Cost basis of all open (unresolved) trades.
    pub total_exposure: f64,
    /// Cost basis of open trades per condition id.
    pub market_exposure: HashMap<String, f64>,
    /// Trailing mean net PnL over the last `kill_trailing_n` resolved trades;
    /// `None` until that many have resolved.
    pub trailing_ev: Option<f64>,
}

pub struct RiskManager {
    cfg: RiskConfig,
}

impl RiskManager {
    pub fn new(cfg: RiskConfig) -> Self {
        Self { cfg }
    }

    pub fn config(&self) -> &RiskConfig {
        &self.cfg
    }

    /// Size one intent before it is judged.
    ///
    /// Fractional Kelly: for a binary contract bought at `p` with win
    /// probability `q`, the full-Kelly stake is `f* = (q − p) / (1 − p)` of
    /// bankroll — you are risking `p` to win `1 − p`. `q` is *measured off the
    /// ledger* (`evidence`), never taken from the strategy's own opinion, the
    /// same way settlement reads the on-chain resolution instead of asking the
    /// strategy whether it won.
    ///
    /// Sizing may only shrink an order freely; it may grow one only up to the
    /// caps, which are clamped here so an upsize cannot make [`approve`] reject
    /// an order that would otherwise have been fine. `approve` still binds
    /// afterwards — this is a sizing pass, not a second chokepoint.
    ///
    /// [`approve`]: RiskManager::approve
    pub fn size(
        &self,
        sizing: &SizingConfig,
        intent: &Intent,
        evidence: Option<(f64, usize)>,
        bankroll: f64,
        portfolio: &PortfolioState,
    ) -> SizingOutcome {
        let fixed = |reason: String| SizingOutcome::Fixed { reason };
        if sizing.mode != SizingMode::Kelly {
            return fixed("sizing=fixed".into());
        }
        // Kelly prices a bet being *put on*. A sell is an exit, and the
        // exposure caps deliberately don't bind on it either.
        if intent.side != Side::Buy {
            return fixed("kelly applies to buys only".into());
        }
        let p = intent.limit_price;
        if !p.is_finite() || !(0.01..=0.99).contains(&p) {
            // Leave the malformed price for `approve` to reject by name.
            return fixed("price outside 0.01..=0.99".into());
        }
        if !bankroll.is_finite() || bankroll <= 0.0 {
            return fixed(format!("bankroll ${:.2} unusable", bankroll));
        }
        let Some((q, samples)) = evidence else {
            return fixed("no comparable resolved trades yet".into());
        };
        if samples < sizing.kelly_min_trades {
            return fixed(format!(
                "only {} comparable resolved trades (need {})",
                samples, sizing.kelly_min_trades
            ));
        }

        let full_kelly = (q - p) / (1.0 - p);
        let applied_fraction = (sizing.kelly_fraction * full_kelly).max(0.0);
        let uncapped = bankroll * applied_fraction;
        // The caps are the outer bound on an upsize.
        let market_used = portfolio
            .market_exposure
            .get(&intent.condition_id)
            .copied()
            .unwrap_or(0.0);
        let stake_usd = uncapped
            .min(self.cfg.per_order_usd)
            .min(self.cfg.max_total_exposure_usd - portfolio.total_exposure)
            .min(self.cfg.max_market_exposure_usd - market_used)
            .max(0.0);
        let kelly = KellyDetail {
            win_prob: q,
            samples,
            full_kelly,
            applied_fraction,
            bankroll,
            stake_usd,
        };

        if full_kelly <= 0.0 {
            return SizingOutcome::Skip {
                reason: format!(
                    "no Kelly edge: measured win rate {:.1}% ≤ price {:.3} over {} trades",
                    q * 100.0,
                    p,
                    samples
                ),
                kelly: Some(kelly),
            };
        }
        // Floor, never round up: buying more than Kelly sanctions to clear a
        // minimum is exactly the overbet the sizing exists to prevent.
        let size = round_size(stake_usd / p);
        if let Some(v) = clob_minimum_violation(size, p) {
            return SizingOutcome::Skip {
                reason: format!("kelly stake ${:.2} → {}", stake_usd, v),
                kelly: Some(kelly),
            };
        }
        SizingOutcome::Scaled { size, kelly }
    }

    /// Approve or reject one intent against the current portfolio. Returns
    /// `Err(reason)` naming the specific control that fired.
    pub fn approve(&self, intent: &Intent, portfolio: &PortfolioState) -> Result<(), String> {
        // Order sanity first: a malformed intent must never reach sizing math.
        if !intent.limit_price.is_finite() || !(0.01..=0.99).contains(&intent.limit_price) {
            return Err(format!("price {} outside 0.01..=0.99", intent.limit_price));
        }
        if !intent.size.is_finite() || intent.size <= 0.0 {
            return Err(format!("non-positive size {}", intent.size));
        }
        if let Some(v) = clob_minimum_violation(intent.size, intent.limit_price) {
            return Err(v);
        }

        let notional = intent.size * intent.limit_price;
        if notional > self.cfg.per_order_usd + 1e-9 {
            return Err(format!(
                "order notional ${:.2} exceeds per-order cap ${:.2}",
                notional, self.cfg.per_order_usd
            ));
        }
        if portfolio.orders_today >= self.cfg.max_orders_per_day {
            return Err(format!(
                "daily order cap reached ({})",
                self.cfg.max_orders_per_day
            ));
        }
        if portfolio.realized_today <= -self.cfg.max_daily_loss_usd {
            return Err(format!(
                "daily loss limit hit (realized ${:.2} ≤ −${:.2})",
                portfolio.realized_today, self.cfg.max_daily_loss_usd
            ));
        }
        // Exposure caps only bind when the order *adds* exposure (buys).
        if intent.side == Side::Buy {
            if portfolio.total_exposure + notional > self.cfg.max_total_exposure_usd + 1e-9 {
                return Err(format!(
                    "total exposure ${:.2}+${:.2} would exceed cap ${:.2}",
                    portfolio.total_exposure, notional, self.cfg.max_total_exposure_usd
                ));
            }
            let market = portfolio
                .market_exposure
                .get(&intent.condition_id)
                .copied()
                .unwrap_or(0.0);
            if market + notional > self.cfg.max_market_exposure_usd + 1e-9 {
                return Err(format!(
                    "market exposure ${:.2}+${:.2} would exceed cap ${:.2}",
                    market, notional, self.cfg.max_market_exposure_usd
                ));
            }
        }
        if let Some(ev) = portfolio.trailing_ev {
            if ev < self.cfg.kill_min_ev {
                return Err(format!(
                    "kill switch: trailing {}-trade net EV ${:.4} < ${:.4}",
                    self.cfg.kill_trailing_n, ev, self.cfg.kill_min_ev
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OrderType;

    fn intent(price: f64, size: f64) -> Intent {
        Intent {
            token_id: "tok".into(),
            condition_id: "0xc".into(),
            side: Side::Buy,
            outcome: crate::engine::ledger::Outcome::Yes,
            limit_price: price,
            size,
            order_type: OrderType::Fok,
            neg_risk: false,
            label: "test".into(),
            context: serde_json::Value::Null,
        }
    }

    fn mgr() -> RiskManager {
        RiskManager::new(RiskConfig::default())
    }

    #[test]
    fn approves_in_limit_order_on_empty_book() {
        assert!(mgr()
            .approve(&intent(0.98, 5.1), &PortfolioState::default())
            .is_ok());
    }

    #[test]
    fn rejects_malformed_prices_and_sizes() {
        let p = PortfolioState::default();
        assert!(mgr().approve(&intent(f64::NAN, 5.0), &p).is_err());
        assert!(mgr().approve(&intent(1.5, 5.0), &p).is_err());
        assert!(mgr().approve(&intent(0.98, -1.0), &p).is_err());
        assert!(mgr().approve(&intent(0.98, f64::INFINITY), &p).is_err());
        // CLOB minimums: <5 shares.
        assert!(mgr().approve(&intent(0.98, 2.0), &p).is_err());
    }

    #[test]
    fn rejects_over_notional() {
        // 10 shares at 0.98 = $9.80 > default $5 cap.
        let err = mgr()
            .approve(&intent(0.98, 10.0), &PortfolioState::default())
            .unwrap_err();
        assert!(err.contains("per-order cap"), "{}", err);
    }

    #[test]
    fn rejects_after_daily_order_cap() {
        let p = PortfolioState {
            orders_today: 10,
            ..Default::default()
        };
        assert!(mgr()
            .approve(&intent(0.98, 5.1), &p)
            .unwrap_err()
            .contains("daily order cap"));
    }

    #[test]
    fn rejects_after_daily_loss_limit() {
        let p = PortfolioState {
            realized_today: -10.0,
            ..Default::default()
        };
        assert!(mgr()
            .approve(&intent(0.98, 5.1), &p)
            .unwrap_err()
            .contains("daily loss limit"));
    }

    #[test]
    fn rejects_exposure_breaches_for_buys_only() {
        let mut market = HashMap::new();
        market.insert("0xc".to_string(), 5.0);
        let p = PortfolioState {
            total_exposure: 28.0,
            market_exposure: market,
            ..Default::default()
        };
        // Buy of ~$5 breaches the $30 total cap.
        assert!(mgr()
            .approve(&intent(0.98, 5.1), &p)
            .unwrap_err()
            .contains("total exposure"));
        // A sell reduces exposure — allowed.
        let mut sell = intent(0.98, 5.1);
        sell.side = Side::Sell;
        assert!(mgr().approve(&sell, &p).is_ok());
    }

    #[test]
    fn rejects_market_exposure_breach() {
        let mut market = HashMap::new();
        market.insert("0xc".to_string(), 4.0);
        let p = PortfolioState {
            total_exposure: 4.0,
            market_exposure: market,
            ..Default::default()
        };
        // $5 more into the same market breaches the $6 per-market cap.
        assert!(mgr()
            .approve(&intent(0.98, 5.1), &p)
            .unwrap_err()
            .contains("market exposure"));
    }

    #[test]
    fn kill_switch_blocks_on_negative_trailing_ev() {
        let p = PortfolioState {
            trailing_ev: Some(-0.02),
            ..Default::default()
        };
        assert!(mgr()
            .approve(&intent(0.98, 5.1), &p)
            .unwrap_err()
            .contains("kill switch"));
        // No verdict yet → allowed.
        let p = PortfolioState::default();
        assert!(mgr().approve(&intent(0.98, 5.1), &p).is_ok());
    }

    #[test]
    fn config_validation() {
        assert!(RiskConfig::default().validate().is_ok());
        let bad = RiskConfig {
            max_market_exposure_usd: 50.0,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = RiskConfig {
            per_order_usd: 0.0,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }

    // ── Sizing ────────────────────────────────────────────────────────────

    fn kelly_cfg() -> SizingConfig {
        SizingConfig {
            mode: SizingMode::Kelly,
            ..Default::default()
        }
    }

    #[test]
    fn sizing_defaults_to_fixed_and_changes_nothing() {
        let cfg = SizingConfig::default();
        assert_eq!(cfg.mode, SizingMode::Fixed);
        assert!((cfg.kelly_fraction - 0.25).abs() < 1e-12);
        assert_eq!(cfg.kelly_min_trades, 30);
        assert!((cfg.paper_bankroll - 100.0).abs() < 1e-12);

        let out = mgr().size(
            &cfg,
            &intent(0.98, 5.0),
            Some((0.99, 100)),
            100.0,
            &PortfolioState::default(),
        );
        assert!(matches!(out, SizingOutcome::Fixed { .. }), "{:?}", out);
    }

    #[test]
    fn quarter_kelly_stake_follows_the_formula() {
        // q = 0.99, p = 0.98 → f* = (0.99 − 0.98) / 0.02 = 0.50 of bankroll.
        // Quarter Kelly → 0.125 × $39.20 = $4.90 → 5.00 shares at 0.98.
        let mgr = mgr();
        let out = mgr.size(
            &kelly_cfg(),
            &intent(0.98, 5.0),
            Some((0.99, 40)),
            39.2,
            &PortfolioState::default(),
        );
        let SizingOutcome::Scaled { size, kelly } = out else {
            panic!("expected a scaled size, got {:?}", out);
        };
        assert!((kelly.full_kelly - 0.5).abs() < 1e-9);
        assert!((kelly.applied_fraction - 0.125).abs() < 1e-9);
        assert!((kelly.stake_usd - 4.9).abs() < 1e-9);
        assert!((size - 5.0).abs() < 1e-9, "size was {}", size);
        assert_eq!(kelly.samples, 40);
        // Half the bankroll, half the stake — and now under the 5-share floor,
        // so the same edge declines rather than overbetting to reach it.
        let out = mgr.size(
            &kelly_cfg(),
            &intent(0.98, 5.0),
            Some((0.99, 40)),
            19.6,
            &PortfolioState::default(),
        );
        assert!(matches!(out, SizingOutcome::Skip { .. }), "{:?}", out);
    }

    #[test]
    fn kelly_falls_back_to_fixed_below_the_evidence_threshold() {
        let mgr = mgr();
        let p = PortfolioState::default();
        // 29 resolved comparable trades, threshold 30.
        let out = mgr.size(
            &kelly_cfg(),
            &intent(0.98, 5.0),
            Some((0.99, 29)),
            100.0,
            &p,
        );
        match out {
            SizingOutcome::Fixed { reason } => assert!(reason.contains("29"), "{}", reason),
            other => panic!("expected fallback, got {:?}", other),
        }
        // No history at all → fall back rather than invent a win rate.
        let out = mgr.size(&kelly_cfg(), &intent(0.98, 5.0), None, 100.0, &p);
        assert!(matches!(out, SizingOutcome::Fixed { .. }), "{:?}", out);
        // Unusable bankroll → fall back, never divide into nonsense.
        let out = mgr.size(&kelly_cfg(), &intent(0.98, 5.0), Some((0.99, 40)), 0.0, &p);
        assert!(matches!(out, SizingOutcome::Fixed { .. }), "{:?}", out);
    }

    #[test]
    fn kelly_declines_a_bet_with_no_measured_edge() {
        // Win rate at or below the price: the bet is a coin flip you pay a
        // premium for. f* ≤ 0 → don't bet.
        let out = mgr().size(
            &kelly_cfg(),
            &intent(0.98, 5.0),
            Some((0.97, 40)),
            100.0,
            &PortfolioState::default(),
        );
        match out {
            SizingOutcome::Skip { reason, kelly } => {
                assert!(reason.contains("no Kelly edge"), "{}", reason);
                assert!(kelly.unwrap().full_kelly < 0.0);
            }
            other => panic!("expected a skip, got {:?}", other),
        }
    }

    #[test]
    fn caps_still_bind_after_scaling() {
        let mgr = mgr(); // $5/order, $30 total, $6 per market
        let cfg = kelly_cfg();
        // A huge bankroll wants far more than the per-order cap allows.
        let out = mgr.size(
            &cfg,
            &intent(0.98, 5.0),
            Some((0.99, 40)),
            10_000.0,
            &PortfolioState::default(),
        );
        let SizingOutcome::Scaled { size, kelly } = out else {
            panic!("expected a scaled size, got {:?}", out);
        };
        assert!((kelly.stake_usd - 5.0).abs() < 1e-9, "clamped to per-order");
        assert!(size * 0.98 <= 5.0 + 1e-9);
        // …and the chokepoint independently agrees the result is legal.
        let mut sized = intent(0.98, 5.0);
        sized.size = size;
        assert!(mgr.approve(&sized, &PortfolioState::default()).is_ok());

        // Remaining market headroom binds too: $5.50 of $6 already used.
        let mut p = PortfolioState {
            total_exposure: 5.5,
            ..Default::default()
        };
        p.market_exposure.insert("0xc".into(), 5.5);
        let out = mgr.size(&cfg, &intent(0.98, 5.0), Some((0.99, 40)), 10_000.0, &p);
        // $0.50 of headroom cannot buy 5 shares — declined, not squeezed in.
        match out {
            SizingOutcome::Skip { reason, .. } => assert!(reason.contains("CLOB"), "{}", reason),
            other => panic!("expected a skip, got {:?}", other),
        }
    }

    #[test]
    fn sub_minimum_stake_is_skipped_never_rounded_up() {
        // Thin edge on a small bankroll: 0.25 × 0.05 × $20 = $0.25.
        let out = mgr().size(
            &kelly_cfg(),
            &intent(0.98, 5.0),
            Some((0.981, 40)),
            20.0,
            &PortfolioState::default(),
        );
        match out {
            SizingOutcome::Skip { reason, kelly } => {
                assert!(reason.contains("kelly stake"), "{}", reason);
                // Whatever it wanted, it was under the CLOB floor.
                assert!(kelly.unwrap().stake_usd < 1.0);
            }
            other => panic!("expected a skip, got {:?}", other),
        }
    }

    #[test]
    fn sizing_config_validation() {
        assert!(SizingConfig::default().validate().is_ok());
        for bad in [
            SizingConfig {
                kelly_fraction: 1.5,
                ..kelly_cfg()
            },
            SizingConfig {
                kelly_fraction: 0.0,
                ..kelly_cfg()
            },
            SizingConfig {
                kelly_min_trades: 0,
                ..kelly_cfg()
            },
            SizingConfig {
                paper_bankroll: 0.0,
                ..kelly_cfg()
            },
        ] {
            assert!(bad.validate().is_err(), "{:?} should be rejected", bad);
        }
        // Nonsense under fixed sizing is inert, not an error.
        assert!(SizingConfig {
            kelly_fraction: 9.0,
            ..Default::default()
        }
        .validate()
        .is_ok());
    }
}
