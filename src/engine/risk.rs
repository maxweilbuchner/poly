//! Capital controls every intent passes before the broker sees it.
//!
//! Limits are per strategy, plus one engine-wide exposure cap. Only buys are
//! gated: a sell closes exposure, and the broker refuses to sell more than
//! the strategy holds.

use serde::Deserialize;

use crate::engine::strategy::Intent;
use crate::types::Side;

#[derive(Debug, Clone, PartialEq, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RiskConfig {
    /// Largest notional (size × limit price) of one order.
    pub per_order_usd: f64,
    /// Filled orders per UTC day.
    pub max_orders_per_day: u32,
    /// Buys stop for the day once the day's settled PnL is this far negative.
    pub max_daily_loss_usd: f64,
    /// Open exposure over all of the strategy's positions.
    pub max_total_exposure_usd: f64,
    /// Open exposure in one market.
    pub max_market_exposure_usd: f64,
    /// Open exposure in one event — its markets resolve together.
    pub max_event_exposure_usd: f64,
    /// Kill switch: once this many positions have settled, buys stop while
    /// the mean PnL of the latest `kill_trailing_n` is below `kill_min_ev`.
    pub kill_trailing_n: usize,
    pub kill_min_ev: f64,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            per_order_usd: 5.0,
            max_orders_per_day: 20,
            max_daily_loss_usd: 10.0,
            max_total_exposure_usd: 50.0,
            max_market_exposure_usd: 10.0,
            max_event_exposure_usd: 10.0,
            kill_trailing_n: 40,
            kill_min_ev: 0.0,
        }
    }
}

impl RiskConfig {
    pub fn validate(&self) -> Result<(), String> {
        let positive = [
            ("per_order_usd", self.per_order_usd),
            ("max_daily_loss_usd", self.max_daily_loss_usd),
            ("max_total_exposure_usd", self.max_total_exposure_usd),
            ("max_market_exposure_usd", self.max_market_exposure_usd),
            ("max_event_exposure_usd", self.max_event_exposure_usd),
        ];
        for (name, v) in positive {
            if !(v.is_finite() && v > 0.0) {
                return Err(format!("risk.{name} must be positive"));
            }
        }
        if self.max_orders_per_day == 0 {
            return Err("risk.max_orders_per_day must be at least 1".into());
        }
        if self.kill_trailing_n == 0 {
            return Err("risk.kill_trailing_n must be at least 1".into());
        }
        if !self.kill_min_ev.is_finite() {
            return Err("risk.kill_min_ev must be a number".into());
        }
        Ok(())
    }
}

/// What the ledger knows about a strategy at the moment one intent is judged.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PortfolioState {
    pub orders_today: u32,
    /// PnL of the positions that settled today (UTC).
    pub realized_today: f64,
    pub total_exposure: f64,
    /// Exposure in the intent's market and event.
    pub market_exposure: f64,
    pub event_exposure: f64,
    /// Mean PnL of the latest `kill_trailing_n` settled positions; `None`
    /// until that many have settled.
    pub trailing_ev: Option<f64>,
    /// Open exposure of every strategy together.
    pub engine_exposure: f64,
}

// Float sums of cent amounts land a hair off the cap they equal.
const EPS: f64 = 1e-9;

/// Judges one intent. `Err` carries the reason recorded with the rejection.
pub fn approve(
    cfg: &RiskConfig,
    engine_cap_usd: f64,
    intent: &Intent,
    state: &PortfolioState,
) -> Result<(), String> {
    if !(intent.limit_price.is_finite() && intent.limit_price > 0.0 && intent.limit_price < 1.0) {
        return Err(format!(
            "limit price {} is outside (0, 1)",
            intent.limit_price
        ));
    }
    if !(intent.size.is_finite() && intent.size > 0.0) {
        return Err(format!("size {} is not positive", intent.size));
    }
    if intent.side == Side::Sell {
        return Ok(());
    }
    let notional = intent.size * intent.limit_price;
    if notional > cfg.per_order_usd + EPS {
        return Err(format!(
            "order ${notional:.2} exceeds the per-order cap ${:.2}",
            cfg.per_order_usd
        ));
    }
    if state.orders_today >= cfg.max_orders_per_day {
        return Err(format!(
            "daily order cap reached ({})",
            cfg.max_orders_per_day
        ));
    }
    if state.realized_today <= -cfg.max_daily_loss_usd {
        return Err(format!(
            "daily loss limit hit (${:.2} settled today)",
            state.realized_today
        ));
    }
    if let Some(ev) = state.trailing_ev {
        if ev < cfg.kill_min_ev {
            return Err(format!(
                "kill switch: mean PnL of the last {} positions is ${ev:.3}",
                cfg.kill_trailing_n
            ));
        }
    }
    let caps = [
        ("market", state.market_exposure, cfg.max_market_exposure_usd),
        ("event", state.event_exposure, cfg.max_event_exposure_usd),
        ("strategy", state.total_exposure, cfg.max_total_exposure_usd),
        ("engine", state.engine_exposure, engine_cap_usd),
    ];
    for (name, open, cap) in caps {
        if open + notional > cap + EPS {
            return Err(format!(
                "{name} exposure ${open:.2} + ${notional:.2} exceeds the cap ${cap:.2}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OrderType;

    fn intent(side: Side, size: f64, price: f64) -> Intent {
        Intent {
            token_id: "tok".into(),
            condition_id: "0xc".into(),
            event_slug: "ev".into(),
            outcome: "Yes".into(),
            side,
            limit_price: price,
            size,
            order_type: OrderType::Fok,
            label: "test".into(),
            context: serde_json::Value::Null,
        }
    }

    fn judge(state: PortfolioState) -> Result<(), String> {
        approve(
            &RiskConfig::default(),
            200.0,
            &intent(Side::Buy, 10.0, 0.5),
            &state,
        )
    }

    #[test]
    fn a_buy_inside_every_limit_passes() {
        assert_eq!(judge(PortfolioState::default()), Ok(()));
    }

    #[test]
    fn per_order_cap_is_inclusive() {
        let cfg = RiskConfig::default();
        let state = PortfolioState::default();
        assert!(approve(&cfg, 200.0, &intent(Side::Buy, 10.0, 0.5), &state).is_ok());
        let over = approve(&cfg, 200.0, &intent(Side::Buy, 10.1, 0.5), &state);
        assert!(over.unwrap_err().contains("per-order cap"));
    }

    #[test]
    fn each_limit_rejects_with_its_own_reason() {
        let cases: [(PortfolioState, &str); 7] = [
            (
                PortfolioState {
                    orders_today: 20,
                    ..Default::default()
                },
                "daily order cap",
            ),
            (
                PortfolioState {
                    realized_today: -10.0,
                    ..Default::default()
                },
                "daily loss limit",
            ),
            (
                PortfolioState {
                    trailing_ev: Some(-0.01),
                    ..Default::default()
                },
                "kill switch",
            ),
            (
                PortfolioState {
                    market_exposure: 5.01,
                    ..Default::default()
                },
                "market exposure",
            ),
            (
                PortfolioState {
                    event_exposure: 5.01,
                    ..Default::default()
                },
                "event exposure",
            ),
            (
                PortfolioState {
                    total_exposure: 45.01,
                    ..Default::default()
                },
                "strategy exposure",
            ),
            (
                PortfolioState {
                    engine_exposure: 195.01,
                    ..Default::default()
                },
                "engine exposure",
            ),
        ];
        for (state, reason) in cases {
            let err = judge(state).unwrap_err();
            assert!(err.contains(reason), "{err} should mention {reason}");
        }
    }

    #[test]
    fn exposure_exactly_at_the_cap_passes() {
        assert!(judge(PortfolioState {
            market_exposure: 5.0,
            event_exposure: 5.0,
            total_exposure: 45.0,
            engine_exposure: 195.0,
            ..Default::default()
        })
        .is_ok());
    }

    #[test]
    fn a_kill_switch_at_its_floor_stays_open() {
        assert!(judge(PortfolioState {
            trailing_ev: Some(0.0),
            ..Default::default()
        })
        .is_ok());
    }

    #[test]
    fn sells_skip_the_buy_limits_but_not_validation() {
        let cfg = RiskConfig::default();
        let blocked = PortfolioState {
            orders_today: 99,
            trailing_ev: Some(-1.0),
            ..Default::default()
        };
        assert!(approve(&cfg, 200.0, &intent(Side::Sell, 500.0, 0.5), &blocked).is_ok());
        assert!(approve(&cfg, 200.0, &intent(Side::Sell, 5.0, 1.0), &blocked).is_err());
        assert!(approve(&cfg, 200.0, &intent(Side::Buy, f64::NAN, 0.5), &blocked).is_err());
    }

    #[test]
    fn validate_names_the_bad_field() {
        let cfg = RiskConfig {
            max_event_exposure_usd: 0.0,
            ..Default::default()
        };
        assert_eq!(
            cfg.validate().unwrap_err(),
            "risk.max_event_exposure_usd must be positive"
        );
        assert!(RiskConfig::default().validate().is_ok());
    }
}
