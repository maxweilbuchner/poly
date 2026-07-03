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
use crate::execution::clob_minimum_violation;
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
}
