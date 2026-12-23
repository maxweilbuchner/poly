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
    /// Parent event, from the first entry of Gamma's `events`. Empty when
    /// Gamma sent none.
    pub event_id: String,
    pub event_slug: String,
    pub event_title: String,
    /// This market's label within its event (Gamma `groupItemTitle`), e.g.
    /// "25 bps increase". Empty when Gamma sent none.
    pub group_item_title: String,
    pub status: MarketStatus,
    pub end_date: Option<String>,
    pub volume: f64,
    pub liquidity: f64,
    pub outcomes: Vec<Outcome>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub neg_risk: bool,
    /// Gamma's top of book for the first outcome. `None` when Gamma sent none.
    pub best_bid: Option<f64>,
    pub best_ask: Option<f64>,
    /// 24h price change of the first outcome, in price units (0.03 = 3 points).
    pub day_change: Option<f64>,
    pub volume_24h: f64,
}

impl Market {
    /// Gamma's best bid and ask for outcome `idx`. Gamma quotes the first
    /// outcome only; in a two-outcome market the second is its complement
    /// (buying No at 1 − p is the other side of selling Yes at p).
    pub fn quote(&self, idx: usize) -> Option<(f64, f64)> {
        let (bid, ask) = (self.best_bid?, self.best_ask?);
        match (idx, self.outcomes.len()) {
            (0, _) => Some((bid, ask)),
            (1, 2) => Some((1.0 - ask, 1.0 - bid)),
            _ => None,
        }
    }

    /// 24h price change for outcome `idx`, same complement rule as `quote`.
    pub fn day_change_for(&self, idx: usize) -> Option<f64> {
        let change = self.day_change?;
        match (idx, self.outcomes.len()) {
            (0, _) => Some(change),
            (1, 2) => Some(-change),
            _ => None,
        }
    }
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
    /// Held on Polymarket Protocol V2: orders go to ExchangeV3, and winnings
    /// are redeemed by Polymarket's AutoRedeemer, not by poly.
    pub protocol_v2: bool,
}

impl Position {
    /// Resolved against this outcome: worth nothing, nothing to redeem. The
    /// tokens stay in the wallet, so the API keeps listing the position.
    pub fn is_settled_loss(&self) -> bool {
        self.market_closed && self.won == Some(false)
    }

    /// What a sale left behind: fewer shares than an order can sell, worth
    /// less than a cent.
    pub fn is_leftover(&self) -> bool {
        !self.market_closed && self.size < 5.0 && self.size * self.current_price < 0.01
    }

    /// A won Protocol V2 holding. Polymarket's AutoRedeemer pays these out;
    /// poly sends no redemption for them.
    pub fn auto_redeems(&self) -> bool {
        self.protocol_v2 && self.won == Some(true)
    }

    /// What the holding would sell for now: its size at the best bid (0 with
    /// no bids). `current_price` jumps to a far ask whenever a thin book
    /// briefly empties, so it is used only for a closed market (no book; it
    /// settles at 0 or 1) or when the book could not be read (`best_bid`
    /// `None`).
    pub fn value_at(&self, best_bid: Option<f64>) -> f64 {
        if self.market_closed {
            return self.size * self.current_price;
        }
        self.size * best_bid.unwrap_or(self.current_price)
    }
}

/// One executed trade of a wallet, from Data API v2 `/v2/trades`.
#[derive(Debug, Clone, Serialize)]
pub struct Fill {
    /// Block timestamp of the fill, epoch seconds.
    pub timestamp: i64,
    pub market: String,
    pub outcome: String,
    pub side: Side,
    pub price: f64,
    pub size: f64,
    /// The outcome token traded, its market and the market's event.
    pub token_id: String,
    pub condition_id: String,
    pub event_slug: String,
}

/// Terminal-ish fill state of a single order, fetched from `/data/order/<id>`.
/// Shown by `poly order`.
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

/// Decimal places of `price` on the finest CLOB grid (0.0001, which also
/// holds the 0.01, 0.001 and 0.0025 ticks), or `None` when it has more.
pub fn price_decimals(price: f64) -> Option<u32> {
    (2..=4).find(|&d| {
        let scaled = price * 10f64.powi(d as i32);
        (scaled - scaled.round()).abs() < 1e-6
    })
}

/// `price` written with the decimals it has on the CLOB grid: 0.64, 0.043,
/// 0.9975.
pub fn fmt_order_price(price: f64) -> String {
    format!("{:.*}", price_decimals(price).unwrap_or(4) as usize, price)
}

/// Whether `price` can be sent as an order price: strictly between 0 and 1
/// and on the 0.0001 grid. Whether it sits on the market's own tick is left
/// to the CLOB, which rejects off-tick prices.
pub fn is_valid_order_price(price: f64) -> bool {
    price.is_finite() && price > 0.0 && price < 1.0 && price_decimals(price).is_some()
}

pub const ORDER_PRICE_RULE: &str = "Price must be above 0 and below 1, at most 4 decimals";

/// A single (timestamp_ms, price) data point from the price-history API.
pub type PricePoint = (u64, f64);

/// One named outcome series: `(outcome_name, data_points)`.
pub type OutcomeSeries = (String, Vec<PricePoint>);

/// One fill on a market's public trade feed.
#[derive(Debug, Clone, PartialEq)]
pub struct Trade {
    pub token_id: String,
    /// Unix seconds.
    pub timestamp: u64,
    pub price: f64,
    pub size: f64,
    /// The taker's side; `None` when the feed did not say.
    pub side: Option<Side>,
}

/// A match-result market of a scheduled game (a team to win, or the draw),
/// from Gamma's event list.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchMarket {
    pub condition_id: String,
    pub question: String,
    pub event_slug: String,
    /// The Yes token.
    pub token_id: String,
    /// Scheduled start of the game, epoch seconds.
    pub kickoff: i64,
    /// The game, as Gamma titles its event: "FC Köln vs. RB Leipzig".
    pub game: String,
    /// Gamma's best ask for the Yes when the league was read.
    pub ask: Option<f64>,
}

/// A market with a liquidity-reward pool, from the CLOB's reward list.
#[derive(Debug, Clone, PartialEq)]
pub struct RewardMarket {
    pub condition_id: String,
    pub question: String,
    pub event_slug: String,
    /// RFC 3339.
    pub end_date: Option<String>,
    /// Smallest order, in shares, that scores.
    pub min_size: f64,
    /// Furthest from the midpoint, in price units, an order may be to score.
    pub max_spread: f64,
    /// The pool, in USD per day.
    pub rate_per_day: f64,
    /// (token id, outcome name), first outcome first.
    pub tokens: Vec<(String, String)>,
}

/// What a wallet earned in liquidity rewards in one market on one day.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RewardEarning {
    pub condition_id: String,
    /// Empty until looked up: the earnings endpoint has ids only.
    pub question: String,
    pub usd: f64,
}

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
    pub exchange: Exchange,
}

/// The exchange contract an order is signed for. A market's Gamma `version`
/// picks it: Protocol V2 markets (`"v2"`) settle on ExchangeV3 whether or not
/// they are neg-risk; CTF markets (`"v1"`) on the CTF or Neg Risk CTF Exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Exchange {
    #[default]
    Ctf,
    NegRiskCtf,
    V3,
}

impl Exchange {
    pub fn of(neg_risk: bool, protocol_v2: bool) -> Self {
        match (protocol_v2, neg_risk) {
            (true, _) => Exchange::V3,
            (false, true) => Exchange::NegRiskCtf,
            (false, false) => Exchange::Ctf,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_price_accepts_every_clob_tick_grid() {
        for p in [0.01, 0.65, 0.99, 0.995, 0.001, 0.9975, 0.0025] {
            assert!(is_valid_order_price(p), "{p}");
        }
        for p in [0.0, 1.0, -0.5, 0.12345, f64::NAN] {
            assert!(!is_valid_order_price(p), "{p}");
        }
        assert_eq!(price_decimals(0.98), Some(2));
        assert_eq!(price_decimals(0.995), Some(3));
        assert_eq!(price_decimals(0.9975), Some(4));
    }

    #[test]
    fn position_is_valued_at_the_best_bid_while_its_market_is_open() {
        let mut p = Position {
            market_id: "c".into(),
            market_question: "q".into(),
            outcome: "Yes".into(),
            token_id: "t".into(),
            size: 20.0,
            avg_price: 0.069,
            current_price: 0.459, // a far ask while the book was briefly empty
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        };
        assert!((p.value_at(Some(0.006)) - 0.12).abs() < 1e-9);
        assert_eq!(p.value_at(Some(0.0)), 0.0);
        // Book unreadable: fall back to the Data API's price.
        assert!((p.value_at(None) - 9.18).abs() < 1e-9);
        // Closed: no book; it settles at its current price whatever bid is passed.
        p.market_closed = true;
        p.current_price = 1.0;
        assert_eq!(p.value_at(Some(0.5)), 20.0);
    }
}
