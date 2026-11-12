//! The strategy contract: what a pluggable trading strategy must provide and
//! the order-intent type it emits.
//!
//! A strategy is a pure signal generator. It never talks to the exchange
//! directly — it returns [`Intent`]s, and every intent must pass the
//! [`RiskManager`](crate::engine::risk::RiskManager) before the broker fills
//! (or paper-records) anything. This keeps all capital controls in one
//! auditable chokepoint regardless of which strategy is running.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::client::PolyClient;
use crate::types::{OrderType, Side};

/// One desired order, emitted by a strategy on a tick. Prices are CLOB
/// probabilities (0–1); sizes are shares.
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    /// CLOB token id to trade.
    pub token_id: String,
    /// Market the token belongs to — used for settlement and the per-market
    /// exposure limit.
    pub condition_id: String,
    /// Event the market belongs to. Markets of one event resolve together,
    /// so the per-event exposure limit and the clustered statistics key on it.
    pub event_slug: String,
    /// Name of the outcome `token_id` pays on ("Yes", "No", "Donald Trump").
    /// Settlement compares it against the market's resolution.
    pub outcome: String,
    pub side: Side,
    pub limit_price: f64,
    pub size: f64,
    pub order_type: OrderType,
    /// Short human label for the ledger (e.g. "Fed hikes 25 bps — No").
    pub label: String,
    /// Strategy-specific context, recorded verbatim with the intent so a
    /// post-mortem never has to re-derive what the strategy saw.
    pub context: serde_json::Value,
}

/// Everything the engine hands a strategy on each tick.
// Read by strategies, and no strategy kind ships in the binary yet.
#[allow(dead_code)]
pub struct TickContext {
    pub client: Arc<PolyClient>,
    pub now: chrono::DateTime<chrono::Utc>,
    /// Tick counter since engine start (strategies use it to pace slow work
    /// like discovery without owning their own timers).
    pub tick: u64,
    /// The strategy's per-order cap in USD — the stake to size intents to.
    pub stake_usd: f64,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A pluggable trading strategy. Implementations hold their own state
/// (followed wallets, data feeds, per-token bookkeeping) and emit intents;
/// the engine owns risk, execution, settlement, and the ledger.
pub trait Strategy: Send {
    /// One evaluation pass. Called on every engine tick while the strategy is
    /// not off; returns the orders it wants *right now*. The engine does not
    /// dedupe: a strategy that wants one entry per token must remember what
    /// it already asked for. An `Err` is logged and skips this tick only.
    fn evaluate<'a>(
        &'a mut self,
        ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>>;
}
