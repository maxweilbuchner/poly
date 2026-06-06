use serde::{Deserialize, Serialize};

// ── Market ────────────────────────────────────────────────────────────────────

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
pub struct Market {
    pub condition_id: String,
    pub question: String,
    pub description: Option<String>,
    pub slug: String,
    pub group_slug: String,
    pub status: MarketStatus,
    pub end_date: Option<String>,
    pub volume: f64,
    pub liquidity: f64,
    pub outcomes: Vec<Outcome>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub neg_risk: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum MarketStatus {
    Active,
    Closed,
    Unknown,
}

impl std::fmt::Display for MarketStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MarketStatus::Active => write!(f, "ACTIVE"),
            MarketStatus::Closed => write!(f, "CLOSED"),
            MarketStatus::Unknown => write!(f, "UNKNOWN"),
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub name: String,
    pub token_id: String,
    pub price: f64,
    pub bid: f64,
    pub ask: f64,
    pub bid_depth: f64,
    pub ask_depth: f64,
}

// ── Order Book ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct OrderBook {
    pub token_id: String,
    pub bids: Vec<PriceLevel>,
    pub asks: Vec<PriceLevel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PriceLevel {
    pub price: f64,
    pub size: f64,
}

// ── Orders ────────────────────────────────────────────────────────────────────

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
pub struct Order {
    pub id: String,
    pub asset_id: String,
    pub side: Side,
    pub price: f64,
    pub original_size: f64,
    pub size_matched: f64,
    pub status: OrderStatus,
    pub outcome: String,
    pub market: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Side::Buy => write!(f, "BUY"),
            Side::Sell => write!(f, "SELL"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum OrderStatus {
    Live,
    Filled,
    #[allow(dead_code)]
    PartiallyFilled,
    Cancelled,
    Unknown,
}

impl std::fmt::Display for OrderStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OrderStatus::Live => write!(f, "LIVE"),
            OrderStatus::Filled => write!(f, "FILLED"),
            OrderStatus::PartiallyFilled => write!(f, "PARTIAL"),
            OrderStatus::Cancelled => write!(f, "CANCELLED"),
            OrderStatus::Unknown => write!(f, "UNKNOWN"),
        }
    }
}

// ── Positions ────────────────────────────────────────────────────────────────

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
pub struct Position {
    pub market_id: String,
    pub market_question: String,
    pub outcome: String,
    pub token_id: String,
    pub size: f64,
    pub avg_price: f64,
    pub current_price: f64,
    pub realized_pnl: f64,
    pub unrealized_pnl: f64,
    pub end_date: Option<String>,
    pub neg_risk: bool,
    /// True when the market has closed/resolved (regardless of win/loss).
    pub market_closed: bool,
    /// Won/lost truth once the market has resolved, derived from the market's
    /// settlement `outcomePrices` (the winning outcome settles to 1.0) — not a
    /// last-trade-price guess. `Some(true)` = this outcome won, `Some(false)` =
    /// lost, `None` = unresolved or resolution data unavailable.
    pub won: Option<bool>,
    /// True when the market is resolved and this position holds the winning outcome.
    /// Eligible for on-chain redemption via ConditionalTokens.redeemPositions().
    pub redeemable: bool,
}

/// One executed trade fill from the public data-api `/activity?type=TRADE` feed.
/// Used by the copy-trade (Mirror) bot to follow a leader wallet's fills.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct TradeActivity {
    pub proxy_wallet: String,
    /// Unix seconds.
    pub timestamp: i64,
    pub condition_id: String,
    /// Shares filled.
    pub size: f64,
    /// USDC notional of the fill.
    pub usdc_size: f64,
    pub transaction_hash: String,
    pub price: f64,
    /// CLOB token id of the traded outcome.
    pub asset: String,
    pub side: Side,
    pub outcome_index: i64,
    pub title: String,
    pub slug: String,
    pub event_slug: String,
    pub outcome: String,
}

/// Terminal-ish fill state of a single order, fetched from `/data/order/<id>`.
/// Used by the StopLossExecutor to confirm an IOC sell actually filled (in full
/// or in part) before recording the position as exited.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct OrderFillStatus {
    pub status: OrderStatus,
    pub size_matched: f64,
    pub original_size: f64,
}

// ── Order Type ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Default)]
pub enum OrderType {
    #[default]
    /// Good-til-cancelled limit order
    Gtc,
    /// Fill-or-kill (market-style)
    Fok,
    /// Immediate-or-cancel
    Ioc,
}

impl std::fmt::Display for OrderType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OrderType::Gtc => write!(f, "GTC"),
            OrderType::Fok => write!(f, "FOK"),
            OrderType::Ioc => write!(f, "IOC"),
        }
    }
}

/// A single (timestamp_ms, price) data point from the price-history API.
pub type PricePoint = (u64, f64);

/// One named outcome series: `(outcome_name, data_points)`.
pub type OutcomeSeries = (String, Vec<PricePoint>);

/// Parameters for placing a single order, passed to `PolyClient::place_order`
/// and `spawn_place_order`.
#[derive(Debug, Clone)]
pub struct PlaceOrderParams {
    pub token_id: String,
    pub price: f64,
    pub size: f64,
    pub side: Side,
    pub order_type: OrderType,
    pub expiry: Option<u64>,
    pub neg_risk: bool,
}
