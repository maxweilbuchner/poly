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
    /// Buys stop for the UTC day once what was sold or settled that day has
    /// lost this much.
    pub max_daily_loss_usd: f64,
    /// Open exposure over all of the strategy's positions.
    pub max_total_exposure_usd: f64,
    /// Open exposure in one market.
    pub max_market_exposure_usd: f64,
    /// Open exposure in one event — its markets resolve together.
    pub max_event_exposure_usd: f64,
    /// Kill switch: once this many positions have closed — sold out, or their
    /// market resolved — buys stop while the mean PnL of the latest
    /// `kill_trailing_n`, with the rewards paid meanwhile, is below
    /// `kill_min_ev`.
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
    /// PnL taken today (UTC): of the shares sold, and of those whose market
    /// was settled.
    pub realized_today: f64,
    pub total_exposure: f64,
    /// Exposure in the intent's market and event.
    pub market_exposure: f64,
    pub event_exposure: f64,
    /// Mean PnL of the latest `kill_trailing_n` closed positions, with the
    /// rewards paid since the first of them closed; `None` until that many
    /// have closed.
    pub trailing_ev: Option<f64>,
    /// Open exposure of every strategy together.
    pub engine_exposure: f64,
}

// Float sums of cent amounts land a hair off the cap they equal.
const EPS: f64 = 1e-9;

/// Why a strategy may not buy at all, in any market: a loss stop has tripped.
pub fn loss_stop(cfg: &RiskConfig, state: &PortfolioState) -> Option<String> {
    if state.realized_today <= -cfg.max_daily_loss_usd {
        return Some(format!(
            "daily loss limit hit (${:.2} lost today)",
            -state.realized_today
        ));
    }
    let ev = state.trailing_ev.filter(|ev| *ev < cfg.kill_min_ev)?;
    Some(format!(
        "kill switch: mean PnL of the last {} positions is ${ev:.3}",
        cfg.kill_trailing_n
    ))
}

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
    if let Some(reason) = loss_stop(cfg, state) {
        return Err(reason);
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

/// Judges `intents` — quotes in one market — as one: each against the state
/// with the ones before it counted, so a pair is approved only when both
/// legs fit together.
pub fn approve_all(
    cfg: &RiskConfig,
    engine_cap_usd: f64,
    intents: &[&Intent],
    state: &PortfolioState,
) -> Result<(), String> {
    let mut state = state.clone();
    for intent in intents {
        approve(cfg, engine_cap_usd, intent, &state)?;
        if intent.side == Side::Buy {
            let notional = intent.size * intent.limit_price;
            state.total_exposure += notional;
            state.market_exposure += notional;
            state.event_exposure += notional;
            state.engine_exposure += notional;
            state.orders_today += 1;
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

    #[test]
    fn a_pair_is_judged_with_its_first_leg_counted() {
        let cfg = RiskConfig {
            per_order_usd: 20.0,
            max_total_exposure_usd: 22.0,
            max_market_exposure_usd: 22.0,
            max_event_exposure_usd: 22.0,
            ..RiskConfig::default()
        };
        let state = PortfolioState {
            total_exposure: 5.0,
            ..Default::default()
        };
        let (yes, no) = (intent(Side::Buy, 20.0, 0.28), intent(Side::Buy, 20.0, 0.62));
        // Each leg fits alone ($5 + $5.60, $5 + $12.40); together they don't.
        assert!(approve(&cfg, 1000.0, &yes, &state).is_ok());
        assert!(approve(&cfg, 1000.0, &no, &state).is_ok());
        let err = approve_all(&cfg, 1000.0, &[&yes, &no], &state).unwrap_err();
        assert!(err.contains("strategy exposure"), "{err}");
        assert!(approve_all(&cfg, 1000.0, &[&yes], &state).is_ok());
        // Room for both: approved together.
        let roomy = PortfolioState::default();
        assert!(approve_all(&cfg, 1000.0, &[&yes, &no], &roomy).is_ok());
        // The second leg counts as an order of the day too.
        let last_order = PortfolioState {
            orders_today: cfg.max_orders_per_day - 1,
            ..Default::default()
        };
        assert!(approve_all(&cfg, 1000.0, &[&yes, &no], &last_order).is_err());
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
