//! The strategy contract: what a pluggable trading strategy must provide and
//! the order-intent type it emits.
//!
//! A strategy is a pure signal generator. It never talks to the exchange
//! directly — it returns [`Intent`]s, and every intent must pass the
//! [`RiskManager`](crate::engine::risk::RiskManager) before the broker fills
//! (or paper-records) anything. This keeps all capital controls in one
//! auditable chokepoint regardless of which strategy is running.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::client::PolyClient;
use crate::engine::ledger::{Holding, MarketMarkout, RestingOrder};
use crate::types::{OrderType, Side, Trade};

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
pub struct TickContext {
    pub client: Arc<PolyClient>,
    pub now: chrono::DateTime<chrono::Utc>,
    /// The strategy's per-order cap in USD — the stake to size intents to.
    pub stake_usd: f64,
    /// Tokens the strategy has a fill in, in its current mode, open or
    /// settled — from the ledger, so "one entry per token" survives a
    /// restart.
    pub entered: HashSet<String>,
    /// Shares of each token the strategy holds in its current mode.
    pub held: HashMap<String, f64>,
    /// The same holdings, each with its market and when it was bought.
    pub holdings: Vec<Holding>,
    /// The strategy's orders resting on the book as the tick starts.
    pub resting: Vec<RestingOrder>,
    /// Trade tapes the engine has read this tick, by condition id: those of
    /// the markets any strategy has an order resting in. Newest first.
    pub tapes: Arc<HashMap<String, Vec<Trade>>>,
    /// The worst one-hour markout of the strategy's fills in each market it
    /// has traded, in its current mode.
    pub markouts: Vec<MarketMarkout>,
    /// What the strategy has earned so far this UTC day in its current
    /// mode. Live, the wallet's rewards as the exchange counts them — what
    /// the day is paid on — while they can be read; else what its
    /// [`Strategy::accruals`] have added up to, from the ledger.
    pub accrued_today: f64,
}

/// Income a strategy estimates it earned that is not a trade — a liquidity
/// reward, say. Recorded apart from the track record and never counted in
/// it: nothing in the engine can check the amount.
#[derive(Debug, Clone, PartialEq)]
pub struct Accrual {
    pub condition_id: String,
    pub usd: f64,
    /// How the amount was arrived at.
    pub note: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A pluggable trading strategy. Implementations hold their own state
/// (followed wallets, data feeds, per-token bookkeeping) and emit intents;
/// the engine owns risk, execution, settlement, and the ledger.
pub trait Strategy: Send {
    /// One evaluation pass. Called on every engine tick while the strategy is
    /// not off; returns the orders it wants *right now*. A GTC intent is a
    /// quote: it rests for as long as the strategy keeps returning it with
    /// the same token, side, price and size, and is cancelled on the first
    /// tick it is missing (not on a tick whose evaluation fails). The engine does not
    /// dedupe: a strategy that wants one entry per token must remember what
    /// it already asked for. An `Err` is logged and skips this tick only.
    fn evaluate<'a>(
        &'a mut self,
        ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>>;

    /// Whether a trade at exactly the price of one of its resting orders
    /// fills it on paper. By default only a trade through the price does:
    /// the order's place in the queue is unknown. A strategy whose fills are
    /// its cost can ask for the pessimistic reading.
    fn fills_at_touch(&self) -> bool {
        false
    }

    /// The markets it has quotes in, for the guard to watch. By default
    /// none.
    fn watches(&self) -> Vec<crate::engine::guard::Watch> {
        Vec::new()
    }

    /// Lines for the engine log since the engine last asked — why it left a
    /// market, say.
    fn notes(&mut self) -> Vec<String> {
        Vec::new()
    }

    /// Whether its quotes in one market are a pair, placed together or not
    /// at all. By default each quote stands alone.
    fn quotes_in_pairs(&self) -> bool {
        false
    }

    /// The estimated income at which it stops for the UTC day, if it has
    /// one. By default none.
    fn day_target_usd(&self) -> Option<f64> {
        None
    }

    /// What the strategy estimates it earned outside its trades since the
    /// last call. Asked after every successful `evaluate`.
    fn accruals(&mut self) -> Vec<Accrual> {
        Vec::new()
    }

    /// Orders the strategy passed over since the last call, each with why:
    /// recorded as rejected intents, never sent, so a quiet strategy can be
    /// told from one whose signals were all skipped. Asked after every
    /// successful `evaluate`.
    fn rejections(&mut self) -> Vec<(Intent, String)> {
        Vec::new()
    }

    /// The trades it expects to make next, soonest first, as of `now`. By
    /// default none.
    fn upcoming(&self, _now: chrono::DateTime<chrono::Utc>) -> Vec<Upcoming> {
        Vec::new()
    }
}

/// A trade a strategy expects to make: in `game`, which starts at `start`,
/// it acts on `pick` at `acts_at` (epoch seconds).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Upcoming {
    pub start: i64,
    pub acts_at: i64,
    pub game: String,
    pub pick: String,
    /// The price last seen.
    pub price: Option<f64>,
    /// Why it would not trade at that price, if it would not.
    pub skip: Option<String>,
}
