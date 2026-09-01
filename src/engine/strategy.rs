//! The strategy contract: what a pluggable trading strategy must provide and
//! the order-intent type it emits.
//!
//! A strategy is a pure signal generator. It never talks to the exchange
//! directly — it returns [`Intent`]s, and every intent must pass the central
//! [`RiskManager`](crate::engine::risk::RiskManager) before the engine's
//! executor places (or paper-records) anything. This keeps all capital
//! controls in one auditable chokepoint regardless of which strategy is
//! running.

use std::sync::Arc;

use crate::client::PolyClient;
use crate::engine::ledger::Outcome;
use crate::types::{OrderType, Side};

/// One desired order, emitted by a strategy on a tick. Prices are CLOB
/// probabilities (0–1); sizes are shares.
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    /// CLOB token id to trade.
    pub token_id: String,
    /// Binary market the token belongs to — used for settlement lookup and
    /// per-market exposure limits.
    pub condition_id: String,
    pub side: Side,
    /// Which leg of the binary market `token_id` is. Settlement compares it
    /// against the market's resolution, so a strategy buying the NO leg books
    /// its PnL with the right sign. Defaults to YES.
    pub outcome: Outcome,
    pub limit_price: f64,
    pub size: f64,
    pub order_type: OrderType,
    pub neg_risk: bool,
    /// Short human label for the ledger/audit (e.g. "Madrid H 34°C").
    pub label: String,
    /// Strategy-specific context, recorded verbatim in the audit trail so a
    /// post-mortem never has to re-derive what the strategy saw.
    pub context: serde_json::Value,
}

/// Everything the engine hands a strategy on each tick.
pub struct TickContext {
    pub client: Arc<PolyClient>,
    /// Plain HTTP client for non-Polymarket feeds (METAR, forecasts, …).
    pub http: Arc<reqwest::Client>,
    pub now: chrono::DateTime<chrono::Utc>,
    /// Tick counter since engine start (strategies use it to pace slow work
    /// like market re-discovery without owning their own timers).
    pub tick: u64,
    /// Whether this run places real orders. Strategies must not use it to
    /// *widen* what they trade live — the engine's paper-first rule stands —
    /// but a strategy may run an extra **paper-only** arm to build evidence for
    /// a thesis its live gates do not yet admit. `false` in every default and
    /// test construction.
    pub live: bool,
}

/// A pluggable trading strategy. Implementations hold their own state
/// (discovered markets, data feeds, per-token bookkeeping) and emit intents;
/// the engine owns risk, execution, settlement, and the ledger.
pub trait Strategy: Send {
    /// Stable machine name, used for the CLI (`poly engine run <name>`),
    /// ledger rows, and audit records.
    fn name(&self) -> &'static str;

    /// One evaluation pass. Called on every engine tick; returns the orders
    /// the strategy wants *right now*. Must be idempotent across ticks — the
    /// engine dedupes per token, but a strategy should not rely on it.
    fn evaluate(
        &mut self,
        ctx: &TickContext,
    ) -> impl std::future::Future<Output = Vec<Intent>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_carries_strategy_context() {
        let i = Intent {
            token_id: "tok".into(),
            condition_id: "0xc".into(),
            side: Side::Buy,
            outcome: Outcome::Yes,
            limit_price: 0.98,
            size: 5.1,
            order_type: OrderType::Fok,
            neg_risk: true,
            label: "Madrid H 34°C".into(),
            context: serde_json::json!({ "observed": 34, "headroom": 1 }),
        };
        assert_eq!(i.context["observed"], 34);
    }
}
