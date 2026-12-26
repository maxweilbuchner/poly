use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crossterm::event::{KeyEvent, MouseEvent};

use crate::types::{
    Market, Order, OrderBook, OrderStatus, OrderType, OutcomeSeries, Position, Side,
};

use super::screens;

// ── TUI configuration (from config file [tui] section) ───────────────────────

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct TuiConfig {
    /// Auto-refresh interval for positions/orders (seconds). Default: 30.
    pub refresh_interval_secs: Option<u64>,
    /// Cap on total markets loaded. Default: 2500.
    pub max_markets: Option<usize>,
    /// Open order forms in dry-run mode by default. Default: false.
    pub default_dry_run: Option<bool>,
    /// Ring the terminal bell when a price alert fires. Default: true.
    pub alert_bell: Option<bool>,
    /// Furthest a market order may reach past the best price, in price
    /// units. Default: 0.02 (2¢).
    pub market_max_slippage: Option<f64>,
    /// Take the hourly market snapshot while the TUI is open. Default: true.
    pub snapshots: Option<bool>,
}

/// `[tui] market_max_slippage` when the config leaves it out.
pub const DEFAULT_MARKET_MAX_SLIPPAGE: f64 = 0.02;

// ── Domain enums ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub enum Tab {
    Markets,
    Portfolio,
    Strategies,
    Research,
}

/// What the Research tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ResearchView {
    /// Any wallet's portfolio, by address.
    #[default]
    Wallets,
    /// What the hourly market snapshots have collected.
    Snapshots,
}

impl ResearchView {
    pub fn next(self) -> Self {
        match self {
            ResearchView::Wallets => ResearchView::Snapshots,
            ResearchView::Snapshots => ResearchView::Wallets,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ResearchView::Wallets => "Wallets",
            ResearchView::Snapshots => "Snapshots",
        }
    }
}

impl Tab {
    /// Every tab with its label, in the order of the tab bar. A tab's digit
    /// is its place in it.
    pub const ALL: [(Tab, &str); 4] = [
        (Tab::Markets, "Markets"),
        (Tab::Portfolio, "Portfolio"),
        (Tab::Strategies, "Strategies"),
        (Tab::Research, "Research"),
    ];
}

/// Ranges of the detail price chart, in the order `t` cycles them. Each is
/// an `interval` of Data API v2 `/v2/prices-history`.
pub const CHART_RANGES: [&str; 6] = ["1h", "6h", "1d", "1w", "1m", "all"];

#[derive(Debug, Clone, PartialEq)]
pub enum Screen {
    MarketList,
    MarketDetail,
    MarketRules, // scrollable full description over market detail
    OrderEntry,
    OrderConfirm, // confirm an order that executes at once (market, or a limit that crosses)
    CloseConfirm, // fast-path: confirm closing a full position without the order form
    CancelOrderConfirm, // confirm cancelling the highlighted open order
    CancelAllConfirm, // confirm cancelling all open orders
    RedeemConfirm, // confirm on-chain redemption of a single resolved position
    RedeemAllConfirm, // confirm on-chain redemption of all redeemable positions
    StrategyLiveConfirm, // confirm setting a strategy live, over the Strategies tab
    Help,
    QuitConfirm,
    Setup,
    Alerts,      // price alerts list over the Markets tab or market detail
    AmendPicker, // choose which of the market's resting orders to amend, over market detail
}

// ── Sort / filter modes ───────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum SortMode {
    #[default]
    Volume,
    Volume24h,
    /// Largest 24h price move first, in either direction.
    Change24h,
    EndDate,
    Probability,
}

impl SortMode {
    pub fn next(&self) -> Self {
        match self {
            SortMode::Volume => SortMode::Volume24h,
            SortMode::Volume24h => SortMode::Change24h,
            SortMode::Change24h => SortMode::EndDate,
            SortMode::EndDate => SortMode::Probability,
            SortMode::Probability => SortMode::Volume,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            SortMode::Volume => "vol",
            SortMode::Volume24h => "24h vol",
            SortMode::Change24h => "24h chg",
            SortMode::EndDate => "end date",
            SortMode::Probability => "prob",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum DateFilter {
    #[default]
    All,
    Hours3,
    Hours6,
    Hours9,
    Hours12,
    Hours24,
    Week,
    Month,
}

impl DateFilter {
    pub fn next(&self) -> Self {
        match self {
            DateFilter::All => DateFilter::Hours3,
            DateFilter::Hours3 => DateFilter::Hours6,
            DateFilter::Hours6 => DateFilter::Hours9,
            DateFilter::Hours9 => DateFilter::Hours12,
            DateFilter::Hours12 => DateFilter::Hours24,
            DateFilter::Hours24 => DateFilter::Week,
            DateFilter::Week => DateFilter::Month,
            DateFilter::Month => DateFilter::All,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            DateFilter::All => "all",
            DateFilter::Hours3 => "3h",
            DateFilter::Hours6 => "6h",
            DateFilter::Hours9 => "9h",
            DateFilter::Hours12 => "12h",
            DateFilter::Hours24 => "24h",
            DateFilter::Week => "7d",
            DateFilter::Month => "30d",
        }
    }
    /// Width of the "ends within" window in hours; `None` when off.
    pub fn hours(&self) -> Option<i64> {
        match self {
            DateFilter::All => None,
            DateFilter::Hours3 => Some(3),
            DateFilter::Hours6 => Some(6),
            DateFilter::Hours9 => Some(9),
            DateFilter::Hours12 => Some(12),
            DateFilter::Hours24 => Some(24),
            DateFilter::Week => Some(24 * 7),
            DateFilter::Month => Some(24 * 30),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum ProbFilter {
    #[default]
    All,
    Prob5_95,
    // The aliases are presets that no longer exist but may still be in a
    // saved ui_state.json; this is the closest one.
    #[serde(alias = "Prob90_98", alias = "Prob85_98")]
    Prob80_98,
    Prob2_20,
}

impl ProbFilter {
    pub fn next(&self) -> Self {
        match self {
            ProbFilter::All => ProbFilter::Prob5_95,
            ProbFilter::Prob5_95 => ProbFilter::Prob80_98,
            ProbFilter::Prob80_98 => ProbFilter::Prob2_20,
            ProbFilter::Prob2_20 => ProbFilter::All,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            ProbFilter::All => "all",
            ProbFilter::Prob5_95 => "5-95%",
            ProbFilter::Prob80_98 => "80-98%",
            ProbFilter::Prob2_20 => "2-20%",
        }
    }
    /// Inclusive price range as fractions; `None` when off.
    pub fn range(&self) -> Option<(f64, f64)> {
        match self {
            ProbFilter::All => None,
            ProbFilter::Prob5_95 => Some((0.05, 0.95)),
            ProbFilter::Prob80_98 => Some((0.80, 0.98)),
            ProbFilter::Prob2_20 => Some((0.02, 0.20)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum VolumeFilter {
    #[default]
    All,
    K1,
    K10,
    K100,
}

impl VolumeFilter {
    pub fn next(&self) -> Self {
        match self {
            VolumeFilter::All => VolumeFilter::K1,
            VolumeFilter::K1 => VolumeFilter::K10,
            VolumeFilter::K10 => VolumeFilter::K100,
            VolumeFilter::K100 => VolumeFilter::All,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            VolumeFilter::All => "all",
            VolumeFilter::K1 => ">1K",
            VolumeFilter::K10 => ">10K",
            VolumeFilter::K100 => ">100K",
        }
    }
    pub fn min_volume(&self) -> f64 {
        match self {
            VolumeFilter::All => 0.0,
            VolumeFilter::K1 => 1_000.0,
            VolumeFilter::K10 => 10_000.0,
            VolumeFilter::K100 => 100_000.0,
        }
    }
}

// ── Typed filter values ───────────────────────────────────────────────────────

/// Which filter the typed-value prompt (`D` / `P` / `V`) is editing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FilterKind {
    Date,
    Prob,
    Volume,
}

impl FilterKind {
    pub fn title(&self) -> &'static str {
        match self {
            FilterKind::Date => "Ends within",
            FilterKind::Prob => "Probability %",
            FilterKind::Volume => "Minimum volume",
        }
    }
    /// Example input, shown as the prompt's hint and after a rejected entry.
    pub fn example(&self) -> &'static str {
        match self {
            FilterKind::Date => "36h, 2d, 1w",
            FilterKind::Prob => "20-60",
            FilterKind::Volume => "50k, 2m, 1500",
        }
    }
}

/// One-line prompt for typing a filter value, shown where the search bar goes.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterPrompt {
    pub kind: FilterKind,
    pub input: String,
    /// Set when Enter was pressed on input that does not parse.
    pub invalid: bool,
}

/// Longest "ends within" window accepted, in hours (ten years).
const MAX_DATE_WINDOW_HOURS: u32 = 24 * 366 * 10;

/// `36h` / `2d` / `1w` → hours.
pub fn parse_date_window(text: &str) -> Option<u32> {
    let s = text.trim().to_lowercase();
    let (num, per_unit) = if let Some(n) = s.strip_suffix('h') {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('d') {
        (n, 24)
    } else if let Some(n) = s.strip_suffix('w') {
        (n, 24 * 7)
    } else {
        return None;
    };
    let n: u32 = num.trim().parse().ok()?;
    n.checked_mul(per_unit)
        .filter(|h| (1..=MAX_DATE_WINDOW_HOURS).contains(h))
}

/// `20-60` → percent bounds, low below high, both within 0–100.
pub fn parse_prob_range(text: &str) -> Option<(f64, f64)> {
    let (lo, hi) = text.split_once('-')?;
    let pct = |s: &str| {
        s.trim()
            .trim_end_matches('%')
            .trim_end()
            .parse::<f64>()
            .ok()
    };
    let (lo, hi) = (pct(lo)?, pct(hi)?);
    (0.0 <= lo && lo < hi && hi <= 100.0).then_some((lo, hi))
}

/// `50k` / `2m` / `1500` → dollars.
pub fn parse_min_volume(text: &str) -> Option<f64> {
    let s = text.trim().trim_start_matches('$').to_lowercase();
    let (num, scale) = if let Some(n) = s.strip_suffix('k') {
        (n, 1e3)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 1e6)
    } else {
        (s.as_str(), 1.0)
    };
    let v = num.trim().parse::<f64>().ok()? * scale;
    (v.is_finite() && v > 0.0).then_some(v)
}

/// Empty input means "clear the filter"; anything else has to parse.
fn parse_or_clear<T>(text: &str, parse: fn(&str) -> Option<T>) -> Option<Option<T>> {
    if text.trim().is_empty() {
        Some(None)
    } else {
        parse(text).map(Some)
    }
}

/// Progress of the Polymarket-wide search that Enter starts from the search bar.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum RemoteSearch {
    #[default]
    Idle,
    Searching,
    /// Finished — how many more markets the list shows because of it.
    Added(usize),
    Failed,
}

/// Time window of the Portfolio tab's net-worth chart.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ChartRange {
    Day,
    Week,
    Month,
    #[default]
    All,
}

impl ChartRange {
    pub const ALL: [ChartRange; 4] = [
        ChartRange::Day,
        ChartRange::Week,
        ChartRange::Month,
        ChartRange::All,
    ];

    pub fn next(&self) -> Self {
        match self {
            ChartRange::Day => ChartRange::Week,
            ChartRange::Week => ChartRange::Month,
            ChartRange::Month => ChartRange::All,
            ChartRange::All => ChartRange::Day,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            ChartRange::Day => "1d",
            ChartRange::Week => "1w",
            ChartRange::Month => "1m",
            ChartRange::All => "all",
        }
    }
    /// Window length in seconds; `None` for the whole history.
    pub fn secs(&self) -> Option<f64> {
        match self {
            ChartRange::Day => Some(86_400.0),
            ChartRange::Week => Some(7.0 * 86_400.0),
            ChartRange::Month => Some(30.0 * 86_400.0),
            ChartRange::All => None,
        }
    }
}

// ── Order form ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct OrderForm {
    pub side: Option<Side>,
    pub token_id: String,
    pub outcome_name: String,
    pub size_input: String,
    pub price_input: String,
    pub order_type: OrderType,
    pub dry_run: bool,
    /// 0 = size, 1 = price, 2 = order_type
    pub focused_field: u8,
    /// True when the user has selected "Market" order mode.
    pub market_order: bool,
    /// Best ask (buy) or best bid (sell) fetched from the order book.
    pub market_price: Option<f64>,
    /// True when the market price fetch failed — lets the form show "failed [r retry]".
    pub market_price_failed: bool,
    /// Fee rate in basis points fetched from the CLOB API.
    pub fee_rate_bps: Option<u64>,
    /// Whether this token uses the Neg Risk CTF Exchange for signing.
    pub neg_risk: bool,
    /// True when opened via "close position" shortcut — changes form title.
    pub close_position: bool,
    /// When set, the size field is capped at this value (shares held).
    /// Used for sell/close-from-position so we can warn before submit.
    pub max_size: Option<f64>,
    /// The market's price tick (0.01, 0.001 or 0.0025) fetched from the CLOB.
    pub tick_size: Option<f64>,
    /// True until the limit price is pre-filled from the book or edited.
    pub prefill_pending: bool,
    /// The market order's limit shown on the confirmation the user last saw.
    pub confirm_price: Option<f64>,
    /// The resting order this form amends, as it was when the form opened:
    /// submitting cancels it and places the form's order in its place.
    pub amend: Option<Order>,
}

impl OrderForm {
    /// Pre-fill an untouched, empty limit price with the touch on the order's
    /// own side — best bid for a buy, best ask for a sell — so it joins the
    /// queue instead of crossing. With that side empty, focus the price field.
    pub fn prefill_price(&mut self, book: &OrderBook) {
        if !self.prefill_pending || !self.price_input.is_empty() {
            return;
        }
        self.prefill_pending = false;
        let touch = match self.side {
            Some(Side::Buy) => book.bids.first(),
            Some(Side::Sell) => book.asks.first(),
            None => None,
        };
        match touch {
            Some(l) => self.price_input = crate::types::fmt_order_price(l.price),
            None => self.focused_field = 1,
        }
    }

    pub fn cost(&self) -> Option<f64> {
        let size: f64 = self.size_input.parse().ok()?;
        let price = if self.market_order {
            self.market_price?
        } else {
            self.price_input.parse().ok()?
        };
        Some(size * price)
    }
}

// ── Analytics stats ───────────────────────────────────────────────────────────

/// Hours before close at which a resolved market's price is read for
/// calibration. Fixed so stored `calibration_price` rows stay comparable.
pub const CALIBRATION_HOURS: u64 = 3;

/// What Research's snapshots show: the collected dataset and how well market
/// prices predicted outcomes.
#[derive(Debug, Clone, Default)]
pub struct AnalyticsStats {
    /// Snapshot rows (approximate — see `db::query_dataset_summary`).
    pub snapshot_rows: u64,
    pub markets_tracked: u64,
    pub first_snapshot: Option<String>,
    pub db_bytes: u64,
    pub res_yes: usize,
    pub res_no: usize,
    pub res_other: usize,
    /// Per 10% price bucket `CALIBRATION_HOURS` before close: (resolved YES, total).
    pub calibration: [(usize, usize); 10],
}

/// One row of the Markets list. `list_rows` is the only place that maps a
/// selected row to markets: with events grouped, a row index is not an index
/// into `filtered_indices`. The values are indices into `App::markets`.
#[derive(Debug, Clone, PartialEq)]
pub enum ListRow {
    /// A market on its own row.
    Market(usize),
    /// An event with two or more listed markets, in sort order.
    Event(Vec<usize>),
    /// A market under its expanded event.
    Member(usize),
}

// ── App state ─────────────────────────────────────────────────────────────────

pub struct App {
    pub active_tab: Tab,
    pub research_view: ResearchView,
    pub screen_stack: Vec<Screen>,

    // Markets
    pub markets: Vec<Market>,
    pub search_query: String,
    pub search_mode: bool,
    pub remote_search: RemoteSearch,
    /// Markets a remote search added for the current query. They sit outside
    /// the paged list, so a list reload puts them back until the query is cleared.
    pub search_extra: Vec<Market>,
    pub market_list_state: ratatui::widgets::ListState,
    pub sort_mode: SortMode,
    pub date_filter: DateFilter,
    pub prob_filter: ProbFilter,
    pub volume_filter: VolumeFilter,
    // Typed values (`D` / `P` / `V`). One that is set takes the place of its
    // preset above, which is reset to `All` when the value is applied.
    /// Ends within this many hours.
    pub date_custom: Option<u32>,
    /// Probability range in percent, (low, high).
    pub prob_custom: Option<(f64, f64)>,
    /// Minimum volume in dollars.
    pub volume_custom: Option<f64>,
    pub filter_prompt: Option<FilterPrompt>,
    pub category_filter: Option<String>,
    /// Show one row per event instead of one per market (`g`).
    pub group_events: bool,
    /// Event ids whose member rows are showing.
    pub expanded_events: HashSet<String>,
    /// Events whose own market list was fetched from Gamma, by event id, with
    /// the markets that fetch added to `markets`. Only for these is every
    /// open market of the event known to be loaded. A list reload puts the
    /// added markets back, as it does for `search_extra`.
    pub event_extra: HashMap<String, Vec<Market>>,

    // Market detail
    pub selected_market: Option<Market>,
    pub order_books: Vec<(String, OrderBook)>,

    // Positions & orders
    pub positions: Vec<crate::types::Position>,
    pub orders: Vec<crate::types::Order>,
    pub positions_focus_orders: bool, // false = positions panel, true = orders panel
    pub positions_list_state: ratatui::widgets::ListState,
    pub orders_list_state: ratatui::widgets::ListState,
    /// List settled losses (resolved against the held outcome) on the
    /// Portfolio tab. Off by default; persisted in `ui_state.json`.
    pub show_settled_losses: bool,

    // Trade history — the Portfolio tab's lower list shows it in place of
    // open orders while `positions_show_history` is set.
    pub positions_show_history: bool,
    pub fills: Vec<crate::types::Fill>,
    /// A history load has finished (with fills or an error) at least once.
    pub fills_loaded: bool,
    /// Why the last history load failed; cleared by the next good one.
    pub fills_error: Option<String>,
    pub fills_list_state: ratatui::widgets::ListState,
    /// Realized P&L of positions no longer held; `None` until loaded.
    pub closed_realized_pnl: Option<f64>,

    // Balance
    pub balance: Option<f64>,
    pub allowance: Option<f64>,

    // Net worth tracking
    /// Cached net worth history for chart: Vec<(epoch_secs, net_worth)>
    pub net_worth_history: Vec<(f64, f64)>,
    /// Wall-clock time of the last net worth log — used for 10-minute scheduling
    pub net_worth_last_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Whether a net worth log task is currently in-flight
    pub net_worth_in_progress: bool,
    /// How far back the net-worth chart looks.
    pub net_worth_range: ChartRange,
    /// Best bid per held token at the last net worth log: net worth
    /// values positions at it, as the logged history does.
    pub position_bids: HashMap<String, f64>,

    // Flash message — (text, shown_at, is_error). Errors stay 5s; others 3s.
    pub flash: Option<(String, Instant, bool)>,

    // Order form
    pub order_form: OrderForm,

    // Loading / error
    pub loading: bool,
    pub markets_loading_more: bool,
    pub last_error: Option<crate::error::AppError>,

    // Cached result of filtered_markets() — indices into self.markets.
    // Rebuilt eagerly whenever markets or any filter changes.
    pub filtered_indices: Vec<usize>,
    /// The rows the Markets list shows, rebuilt with `filtered_indices`.
    pub list_rows: Vec<ListRow>,

    // O(1) dedup set — condition_ids of every market currently in `self.markets`.
    pub market_id_set: HashSet<String>,

    // Cached sorted category list, recomputed inside rebuild_filter().
    pub cached_categories: Vec<String>,

    // Watchlist — starred condition_ids, persisted across sessions
    pub watchlist: HashSet<String>,
    pub watchlist_only: bool,

    /// Price alerts, persisted across sessions (`alerts.rs`).
    pub alerts: super::alerts::AlertState,

    // Price history for the detail chart — keyed by condition_id + range
    // Value: Vec<(outcome_name, prices)>
    pub price_history: HashMap<String, Vec<OutcomeSeries>>,
    /// Recent public trades per condition id, newest first, for the detail
    /// tape: loaded when a market opens, then extended by the live feed.
    pub trades: HashMap<String, Vec<crate::types::Trade>>,
    /// Condition ids whose last trades load failed.
    pub trades_failed: HashSet<String>,
    /// Keys of `price_history` whose last load failed.
    pub price_history_failed: HashSet<String>,
    /// Current range of the detail price chart: one of `CHART_RANGES`.
    pub sparkline_interval: &'static str,

    // WebSocket order book feed — cancel signal for the active WS task
    pub ws_cancel: Option<tokio::sync::watch::Sender<bool>>,
    /// Timestamp of the last received order book update (WS or HTTP fallback).
    pub order_book_updated_at: Option<Instant>,

    // User WebSocket channel — cancel signal and connection state
    pub user_ws_cancel: Option<tokio::sync::watch::Sender<bool>>,
    pub user_ws_connected: bool,

    // List price feed — live top of book for visible, starred and held markets.
    pub list_ws_cancel: Option<tokio::sync::watch::Sender<bool>>,
    /// The asset set the feed should be subscribed to; the task re-subscribes on change.
    pub list_ws_assets: Option<tokio::sync::watch::Sender<Vec<String>>>,
    /// `None` until the feed first connects or fails. `Some(false)` = down:
    /// list prices are from the last Gamma reload.
    pub list_ws_connected: Option<bool>,
    /// The feed's latest quote per token and when it arrived. A Gamma reload
    /// puts back the ones younger than `LIVE_QUOTE_KEEP` (`keep_live_quotes`).
    pub live_quotes: HashMap<String, (Instant, Quote)>,
    /// The feed has moved prices since the list was last sorted by them.
    pub list_order_stale: bool,
    /// The row the cursor was on when a multi-page reload began, and the index
    /// it was left at, so the later pages can put the cursor back on it.
    pub reload_anchor: Option<(usize, (bool, String))>,
    /// When the Markets list was last re-sorted for live prices.
    pub list_resorted_at: Option<Instant>,
    /// When a key last moved the Markets selection.
    pub list_nav_at: Option<Instant>,
    /// Whether the window has room for the preview beside the Markets list;
    /// set when the list is drawn.
    pub preview_shown: bool,
    /// The selected row's outcome as the preview shows it.
    pub preview: Option<Preview>,

    // Cursor of the open menu: the root menu or the amend picker
    pub menu_index: usize,

    // Which position is being closed (set when CloseConfirm is pushed)
    pub close_confirm_pos_idx: Option<usize>,
    // Which position is being redeemed (set when RedeemConfirm is pushed)
    pub redeem_confirm_pos_idx: Option<usize>,
    // Which open order is being cancelled (set when CancelOrderConfirm is pushed)
    pub cancel_confirm_order_id: Option<String>,
    /// `[tui] market_max_slippage`: how far past the best price a market
    /// order may reach, in price units.
    pub market_max_slippage: f64,
    /// Whether trading credentials are configured; without them no cash
    /// balance is ever loaded.
    pub has_credentials: bool,

    // Selected outcome index in the detail screen
    pub detail_outcome_index: usize,
    /// First visible line of the rules overlay on market detail.
    pub rules_scroll: u16,
    /// First visible row of the help overlay.
    pub help_scroll: u16,
    /// The command palette, while open. An overlay rather than a `Screen`:
    /// the screen under it stays current, so it keeps rendering and updating.
    pub palette: Option<super::commands::Palette>,
    /// Select mode on the market detail screen: while true, the run loop
    /// releases terminal mouse reporting so the terminal's own text selection
    /// and copy work (e.g. over the description). Any navigation away from the
    /// detail screen drops it, and the run loop re-arms the mouse.
    pub mouse_select_mode: bool,

    // Spinner frame counter (incremented on each Tick)
    pub tick: u64,

    // When positions data last arrived — used for auto-refresh timer and "Xs ago" display
    pub positions_refreshed_at: Option<Instant>,

    // When balance data last arrived — paces the refresh
    pub balance_refreshed_at: Option<Instant>,

    // When the last full markets page arrived — used for Tick auto-refresh + Weather header freshness
    pub markets_refreshed_at: Option<Instant>,

    // Runtime config (from ~/.config/poly/config.toml [tui] section)
    pub refresh_interval_secs: u64,
    pub max_markets: usize,

    // Hourly market snapshot state
    pub db_path: std::path::PathBuf,
    /// Whether the scheduler takes them at all (`[tui] snapshots`).
    pub hourly_snapshots: bool,
    pub snapshot_in_progress: bool,
    /// Wall-clock time of the last completed snapshot — loaded from disk at startup
    /// so the hourly schedule and "X ago" display survive restarts.
    pub snapshot_last_at: Option<chrono::DateTime<chrono::Utc>>,
    pub snapshot_last_count: usize,
    pub snapshot_fetched_so_far: usize,
    pub snapshot_error: Option<String>,
    /// Earliest time the scheduler may try again after a failed snapshot.
    pub snapshot_retry_at: Option<Instant>,
    pub known_resolved_ids: HashSet<String>,
    pub resolutions_new_last_run: usize,

    // Analytics dashboard
    pub analytics_stats: Option<AnalyticsStats>,
    pub analytics_loading: bool,
    /// Progress of the in-flight calibration price fetch (done, total). Both 0 when idle.
    /// An analytics task is alive (it outlives `analytics_loading`, which only
    /// covers the first database read).
    pub analytics_running: bool,
    /// A refresh was asked for while a task was running; start one when it ends.
    pub analytics_rerun: bool,
    /// Why the last database read for this tab failed; cleared by the next good one.
    pub analytics_error: Option<String>,
    pub calibration_fetch_done: usize,
    pub calibration_fetch_total: usize,

    /// Persistent warning set by the startup credential probe.
    /// Shown in the status bar until cleared (currently never cleared — restart to re-check).
    pub auth_warning: Option<String>,

    /// IDs of orders that were live on the last refresh — used to detect fills.
    pub prev_live_order_ids: HashSet<String>,

    // Setup wizard form state
    pub setup_form: screens::setup::SetupForm,
    /// Set to true after setup completes — signals the event loop to exit for restart.
    pub setup_complete: bool,

    // Research, wallets — browse any user's portfolio by address
    pub viewer_address_input: String,
    pub viewer_address_editing: bool,
    pub viewer_address: Option<String>,
    pub viewer_positions: Vec<crate::types::Position>,
    pub viewer_list_state: ratatui::widgets::ListState,
    /// Most-recently-used wallet addresses (most recent first).
    pub viewer_recent: Vec<String>,
    /// Selection index into `viewer_recent` while the input bar is open. `None`
    /// means the user is typing freely; `Some(i)` means an MRU entry is highlighted.
    pub viewer_recent_selected: Option<usize>,

    /// Strategies tab — the engine's strategies, their modes and records.
    pub strategies: StrategiesState,
}

/// Liquidity rewards paid, by the UTC day they were earned on.
pub struct RewardsPaid {
    pub by_day: std::collections::BTreeMap<chrono::NaiveDate, f64>,
    /// When they were read: a payout missing then may have come since.
    pub read_at: chrono::DateTime<chrono::Utc>,
}

/// What the Strategies tab shows and acts on.
#[derive(Default)]
pub struct StrategiesState {
    /// Where the engine keeps its config, ledger and modes.
    pub paths: crate::engine::EnginePaths,
    pub reports: Vec<crate::engine::StrategyReport>,
    /// False until the first load answers.
    pub loaded: bool,
    /// Why the config or the ledger could not be read.
    pub error: Option<String>,
    /// Whether an engine — this TUI's or `poly engine run` — is running.
    pub running: bool,
    /// The machine `[engine] host` names, when that is not this one.
    pub runs_on: Option<String>,
    pub refreshed_at: Option<Instant>,
    /// Row of `reports` the keys act on.
    pub selected: usize,
    /// Id of the strategy the live confirmation is open for.
    pub confirm: Option<String>,
    /// List strategies that are off too. Off by default: they trade nothing.
    pub show_off: bool,
    /// Liquidity rewards the wallet has actually been paid, once read, and
    /// when they were last asked for.
    pub rewards_paid: Option<RewardsPaid>,
    pub rewards_paid_at: Option<Instant>,
    /// Whether the last attempt to read them failed.
    pub rewards_paid_failed: bool,
    /// What the exchange counted for the wallet in liquidity rewards, by UTC
    /// day, and when that was last asked for: it is what gets paid, where a
    /// strategy's own figure is an estimate.
    pub rewards_counted: std::collections::BTreeMap<chrono::NaiveDate, f64>,
    pub rewards_counted_at: Option<Instant>,
    /// What the shares a live rewards strategy holds would sell for now, by
    /// token — `None` where nobody bids — and when that was last asked for.
    pub exits: HashMap<String, Option<crate::engine::broker::Fill>>,
    pub exits_at: Option<Instant>,
}

impl StrategiesState {
    /// The listed rows, as indices into `reports`: the live strategies
    /// first, then the paper ones, then those that are off.
    pub fn visible(&self) -> Vec<usize> {
        use crate::engine::Mode;
        [Mode::Live, Mode::Paper, Mode::Off]
            .into_iter()
            .filter(|&mode| self.show_off || mode != Mode::Off)
            .flat_map(|mode| (0..self.reports.len()).filter(move |&i| self.reports[i].mode == mode))
            .collect()
    }

    /// What `day` earned in liquidity rewards, and whether the exchange says
    /// so: until its count is read, it is the strategy's `estimate`.
    pub fn earned_on(&self, day: chrono::NaiveDate, estimate: f64) -> (f64, bool) {
        match self.rewards_counted.get(&day) {
            Some(usd) => (*usd, true),
            None => (estimate, false),
        }
    }

    /// The strategy quoting live for liquidity rewards, if there is one: the
    /// wallet earns them for one at a time.
    pub fn earning(
        &self,
    ) -> Option<(
        &crate::engine::StrategyReport,
        &crate::engine::live_rewards::LiveRewards,
    )> {
        self.reports
            .iter()
            .filter(|r| r.mode == crate::engine::Mode::Live)
            .find_map(|r| Some((r, r.live_rewards.as_ref()?)))
    }

    /// The selected strategy, if its row is listed.
    pub fn selected(&self) -> Option<&crate::engine::StrategyReport> {
        self.visible()
            .contains(&self.selected)
            .then(|| &self.reports[self.selected])
    }

    /// Moves the selection to the next listed row below (`down`) or above.
    pub fn step(&mut self, down: bool) {
        let visible = self.visible();
        let Some(at) = visible.iter().position(|&i| i == self.selected) else {
            return;
        };
        let next = if down { at + 1 } else { at.wrapping_sub(1) };
        if let Some(&i) = visible.get(next) {
            self.selected = i;
        }
    }

    /// Keeps the selection on a listed row after rows were hidden: the
    /// nearest one below, else above.
    pub fn select_visible(&mut self) {
        let visible = self.visible();
        if visible.contains(&self.selected) {
            return;
        }
        if let Some(&i) = visible
            .iter()
            .find(|&&i| i > self.selected)
            .or(visible.last())
        {
            self.selected = i;
        }
    }

    /// The strategy the live confirmation is open for.
    pub fn confirming(&self) -> Option<&crate::engine::StrategyReport> {
        let id = self.confirm.as_ref()?;
        self.reports.iter().find(|r| r.id == *id)
    }
}

/// Maximum number of markets to load in total. Keeps memory bounded and
/// prevents O(n²) dedup + repeated O(n log n) rebuilds from degrading over time.
/// Gamma's keyset pages arrive one at a time, about 500 markets a second, so
/// this is also a ten-second load.
pub const MAX_MARKETS: usize = 5000;

/// Markets loaded when `[tui] max_markets` is not set.
pub const DEFAULT_MAX_MARKETS: usize = 2500;

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    /// What the shares held would sell for, at the best bid where it is known.
    pub fn positions_value(&self) -> f64 {
        self.positions
            .iter()
            // Folded from +0: an empty f64 sum is -0.
            .fold(0.0, |sum, p| {
                sum + p.value_at(self.position_bids.get(&p.token_id).copied())
            })
    }

    /// The user's live orders in the market open on detail: what its
    /// position strip counts and `E` amends.
    pub fn market_orders(&self) -> Vec<&Order> {
        let Some(market) = self.selected_market.as_ref() else {
            return Vec::new();
        };
        let in_market =
            |token: &str| !token.is_empty() && market.outcomes.iter().any(|o| o.token_id == token);
        self.orders
            .iter()
            .filter(|o| o.status == OrderStatus::Live && in_market(&o.asset_id))
            .collect()
    }

    /// Whether the scheduler should start a market snapshot now.
    /// First run: ~30 s after startup (if never run before in any session).
    /// Subsequent runs: 1 h after the last completed snapshot (wall-clock).
    /// A failed snapshot holds the next attempt back until `snapshot_retry_at`.
    /// Never, with `[tui] snapshots = false`.
    pub fn snapshot_due(&self) -> bool {
        if !self.hourly_snapshots
            || self.snapshot_in_progress
            || self.snapshot_retry_at.is_some_and(|t| Instant::now() < t)
        {
            return false;
        }
        match self.snapshot_last_at {
            None => self.tick >= 600, // ~30 s at 50 ms/tick
            Some(last) => {
                (chrono::Utc::now() - last).num_seconds() >= crate::collect::SNAPSHOT_INTERVAL_SECS
            }
        }
    }

    pub fn new() -> Self {
        Self {
            active_tab: Tab::Markets,
            research_view: ResearchView::default(),
            screen_stack: vec![Screen::MarketList],

            markets: Vec::new(),
            search_query: String::new(),
            search_mode: false,
            remote_search: RemoteSearch::default(),
            search_extra: Vec::new(),
            market_list_state: ratatui::widgets::ListState::default(),
            sort_mode: SortMode::default(),
            date_filter: DateFilter::default(),
            prob_filter: ProbFilter::default(),
            volume_filter: VolumeFilter::default(),
            date_custom: None,
            prob_custom: None,
            volume_custom: None,
            filter_prompt: None,
            category_filter: None,
            group_events: false,
            expanded_events: HashSet::new(),
            event_extra: HashMap::new(),

            selected_market: None,
            order_books: Vec::new(),

            positions: Vec::new(),
            orders: Vec::new(),
            positions_focus_orders: false,
            positions_list_state: ratatui::widgets::ListState::default(),
            orders_list_state: ratatui::widgets::ListState::default(),
            show_settled_losses: false,

            positions_show_history: false,
            fills: Vec::new(),
            fills_loaded: false,
            fills_error: None,
            fills_list_state: ratatui::widgets::ListState::default(),
            closed_realized_pnl: None,

            balance: None,
            allowance: None,

            net_worth_history: Vec::new(),
            net_worth_last_at: None,
            net_worth_in_progress: false,
            net_worth_range: ChartRange::default(),
            position_bids: HashMap::new(),

            flash: None,

            order_form: OrderForm::default(),

            filtered_indices: Vec::new(),
            list_rows: Vec::new(),
            market_id_set: HashSet::new(),
            cached_categories: Vec::new(),

            watchlist: crate::persist::load_watchlist(),
            watchlist_only: false,

            alerts: super::alerts::AlertState::load(),

            price_history: HashMap::new(),
            trades: HashMap::new(),
            trades_failed: HashSet::new(),
            price_history_failed: HashSet::new(),
            sparkline_interval: "1d",

            ws_cancel: None,
            order_book_updated_at: None,
            user_ws_cancel: None,
            user_ws_connected: false,
            list_ws_cancel: None,
            list_ws_assets: None,
            list_ws_connected: None,
            live_quotes: HashMap::new(),
            list_order_stale: false,
            reload_anchor: None,
            list_resorted_at: None,
            list_nav_at: None,
            preview_shown: false,
            preview: None,

            loading: false,
            markets_loading_more: false,
            last_error: None,

            menu_index: 0,
            close_confirm_pos_idx: None,
            redeem_confirm_pos_idx: None,
            cancel_confirm_order_id: None,
            market_max_slippage: DEFAULT_MARKET_MAX_SLIPPAGE,
            has_credentials: false,
            detail_outcome_index: 0,
            rules_scroll: 0,
            help_scroll: 0,
            palette: None,
            mouse_select_mode: false,
            tick: 0,
            positions_refreshed_at: None,
            balance_refreshed_at: None,
            markets_refreshed_at: None,
            refresh_interval_secs: 30,
            max_markets: MAX_MARKETS,

            db_path: crate::persist::db_path(),
            hourly_snapshots: true,
            snapshot_in_progress: false,
            snapshot_last_at: None,
            snapshot_last_count: 0,
            snapshot_fetched_so_far: 0,
            snapshot_error: None,
            snapshot_retry_at: None,
            known_resolved_ids: HashSet::new(),
            resolutions_new_last_run: 0,

            analytics_stats: None,
            analytics_loading: false,
            analytics_running: false,
            analytics_rerun: false,
            analytics_error: None,
            calibration_fetch_done: 0,
            calibration_fetch_total: 0,

            auth_warning: None,

            prev_live_order_ids: HashSet::new(),

            setup_form: screens::setup::SetupForm::default(),
            setup_complete: false,

            viewer_address_input: String::new(),
            viewer_address_editing: false,
            viewer_address: None,
            viewer_positions: Vec::new(),
            viewer_list_state: ratatui::widgets::ListState::default(),
            viewer_recent: crate::persist::load_viewer_recent(),
            viewer_recent_selected: None,

            strategies: StrategiesState::default(),
        }
    }

    pub fn set_flash(&mut self, msg: impl Into<String>) {
        self.flash = Some((msg.into(), Instant::now(), false));
    }

    pub fn set_error_flash(&mut self, msg: impl Into<String>) {
        self.flash = Some((msg.into(), Instant::now(), true));
    }

    /// An error that must not scroll past unread: it stays in the status bar
    /// for ten minutes, or until the next message replaces it.
    pub fn set_sticky_error(&mut self, msg: impl Into<String>) {
        let shown_at = Instant::now() + std::time::Duration::from_secs(600);
        self.flash = Some((msg.into(), shown_at, true));
    }

    pub fn save_ui_state(&self) {
        crate::persist::save_ui_state(&crate::persist::UiState {
            sort_mode: self.sort_mode.clone(),
            date_filter: self.date_filter.clone(),
            prob_filter: self.prob_filter.clone(),
            volume_filter: self.volume_filter.clone(),
            category_filter: self.category_filter.clone(),
            date_custom: self.date_custom,
            prob_custom: self.prob_custom,
            volume_custom: self.volume_custom,
            show_settled_losses: self.show_settled_losses,
            group_events: self.group_events,
        });
    }

    /// The active "ends within" window in hours — typed value or preset.
    pub fn date_hours(&self) -> Option<i64> {
        match self.date_custom {
            Some(h) => Some(i64::from(h)),
            None => self.date_filter.hours(),
        }
    }

    /// The active probability range as fractions — typed value or preset.
    pub fn prob_range(&self) -> Option<(f64, f64)> {
        match self.prob_custom {
            Some((lo, hi)) => Some((lo / 100.0, hi / 100.0)),
            None => self.prob_filter.range(),
        }
    }

    /// The active minimum volume — typed value or preset; 0 when off.
    pub fn min_volume(&self) -> f64 {
        self.volume_custom
            .unwrap_or_else(|| self.volume_filter.min_volume())
    }

    pub fn date_label(&self) -> String {
        match self.date_custom {
            Some(h) if h % (24 * 7) == 0 => format!("{}w", h / (24 * 7)),
            Some(h) if h % 24 == 0 => format!("{}d", h / 24),
            Some(h) => format!("{}h", h),
            None => self.date_filter.label().to_string(),
        }
    }

    pub fn prob_label(&self) -> String {
        match self.prob_custom {
            Some((lo, hi)) => format!("{}-{}%", lo, hi),
            None => self.prob_filter.label().to_string(),
        }
    }

    pub fn volume_label(&self) -> String {
        match self.volume_custom {
            Some(v) if v >= 1e6 => format!(">{}M", v / 1e6),
            Some(v) if v >= 1e3 => format!(">{}K", v / 1e3),
            Some(v) => format!(">{}", v),
            None => self.volume_filter.label().to_string(),
        }
    }

    /// Apply the open filter prompt and close it. Empty input clears that
    /// filter; input that does not parse keeps the prompt open, marked
    /// invalid. Returns whether the prompt was applied.
    pub fn submit_filter_prompt(&mut self) -> bool {
        let Some(prompt) = &mut self.filter_prompt else {
            return false;
        };
        let applied = match prompt.kind {
            FilterKind::Date => parse_or_clear(&prompt.input, parse_date_window).map(|v| {
                self.date_custom = v;
                self.date_filter = DateFilter::All;
            }),
            FilterKind::Prob => parse_or_clear(&prompt.input, parse_prob_range).map(|v| {
                self.prob_custom = v;
                self.prob_filter = ProbFilter::All;
            }),
            FilterKind::Volume => parse_or_clear(&prompt.input, parse_min_volume).map(|v| {
                self.volume_custom = v;
                self.volume_filter = VolumeFilter::All;
            }),
        };
        if applied.is_none() {
            prompt.invalid = true;
            return false;
        }
        self.filter_prompt = None;
        self.rebuild_filter();
        self.market_list_state.select(Some(0));
        true
    }

    /// The rows the Portfolio tab lists, as indices into `positions`: all of
    /// them, minus settled losses and leftovers unless `show_settled_losses`. The list
    /// cursor (`positions_list_state`) counts these rows, not `positions`.
    pub fn visible_positions(&self) -> Vec<usize> {
        (0..self.positions.len())
            .filter(|&i| {
                let p = &self.positions[i];
                self.show_settled_losses || !(p.is_settled_loss() || p.is_leftover())
            })
            .collect()
    }

    /// The position under the list cursor, as an index into `positions`.
    pub fn selected_position(&self) -> Option<usize> {
        let row = self.positions_list_state.selected()?;
        self.visible_positions().get(row).copied()
    }

    /// Put the list cursor on `positions[idx]` if that row is listed, else
    /// keep it where it was, clamped to the rows there are.
    pub fn select_position(&mut self, idx: Option<usize>) {
        let visible = self.visible_positions();
        let row = idx
            .and_then(|i| visible.iter().position(|&v| v == i))
            .or(self.positions_list_state.selected())
            .unwrap_or(0);
        self.positions_list_state
            .select(visible.len().checked_sub(1).map(|last| row.min(last)));
    }

    pub fn current_screen(&self) -> Option<&Screen> {
        self.screen_stack.last()
    }

    /// Whether terminal mouse reporting should currently be armed.
    pub fn mouse_reporting_wanted(&self) -> bool {
        !self.mouse_select_mode
    }

    /// End select mode once market detail is no longer topmost. Select mode is
    /// transient: any navigation away (back, a tab switch, a modal on top)
    /// ends it, and it does not come back on return. Navigation mutates
    /// `screen_stack` from many handlers, so the run loop calls this after
    /// every event instead of each handler clearing the flag.
    pub fn end_select_mode_off_detail(&mut self) {
        if self.mouse_select_mode && !matches!(self.current_screen(), Some(Screen::MarketDetail)) {
            self.mouse_select_mode = false;
        }
    }

    /// Start a fresh search: empty query, nothing carried over from the last one.
    pub fn begin_search(&mut self) {
        self.search_mode = true;
        self.search_query.clear();
        self.remote_search = RemoteSearch::Idle;
        self.search_extra.clear();
    }

    /// Add markets that are not in `markets` yet (dedup via `market_id_set`).
    pub fn merge_markets(&mut self, more: Vec<Market>) {
        for m in more {
            // O(1) dedup via HashSet instead of O(n) linear scan.
            if self.market_id_set.insert(m.condition_id.clone()) {
                self.markets.push(m);
            }
        }
    }

    /// Rebuild `filtered_indices` from the current markets + filter state.
    /// Call this whenever `markets`, `search_query`, `sort_mode`, `date_filter`,
    /// `prob_filter`, or `category_filter` changes.
    pub fn rebuild_filter(&mut self) {
        use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};

        let now = Local::now();
        let q_lower = self.search_query.to_lowercase();
        let date_hours = self.date_hours();
        let prob_range = self.prob_range();

        let mut indices: Vec<usize> = self
            .markets
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                // Drop markets whose close time has already passed — they're
                // awaiting resolution and don't belong in the live list. The
                // Markets screen also skips these visually, so excluding them
                // here keeps `filtered_indices` aligned with what the user sees
                // (otherwise Enter opens the wrong row).
                if let Some(end) = &m.end_date {
                    let past = DateTime::parse_from_rfc3339(end)
                        .map(|dt| dt.with_timezone(&Utc) <= Utc::now())
                        .ok()
                        .or_else(|| {
                            NaiveDate::parse_from_str(end.get(..10).unwrap_or(""), "%Y-%m-%d")
                                .ok()
                                .and_then(|d| d.and_hms_opt(0, 0, 0))
                                .map(|ndt| Utc.from_utc_datetime(&ndt) <= Utc::now())
                        })
                        .unwrap_or(false);
                    if past {
                        return None;
                    }
                }
                // text search
                if !q_lower.is_empty() && !matches_search(m, &q_lower) {
                    return None;
                }
                // date filter
                if let Some(hours) = date_hours {
                    let cutoff: DateTime<Local> = now + Duration::hours(hours);
                    match &m.end_date {
                        Some(end) => {
                            // Try full ISO datetime first, fall back to date-only (treat as midnight UTC)
                            let market_dt: Option<DateTime<Local>> =
                                DateTime::parse_from_rfc3339(end)
                                    .map(|dt| dt.with_timezone(&Local))
                                    .ok()
                                    .or_else(|| {
                                        NaiveDate::parse_from_str(
                                            end.get(..10).unwrap_or(""),
                                            "%Y-%m-%d",
                                        )
                                        .ok()
                                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                                        .map(|ndt| {
                                            Utc.from_utc_datetime(&ndt).with_timezone(&Local)
                                        })
                                    });
                            match market_dt {
                                Some(dt) if dt > now && dt <= cutoff => {}
                                _ => return None,
                            }
                        }
                        None => return None,
                    }
                }
                // category filter
                if let Some(cat) = &self.category_filter {
                    if market_category(m) != Some(cat.as_str()) {
                        return None;
                    }
                }
                // prob filter — on the first outcome's price ("Yes" on a
                // binary market), so 80-98% and 2-20% are different lists.
                if let Some((lo, hi)) = prob_range {
                    match m.outcomes.first() {
                        Some(o) if o.price >= lo && o.price <= hi => {}
                        _ => return None,
                    }
                }
                // volume filter
                let min_vol = self.min_volume();
                if min_vol > 0.0 && m.volume < min_vol {
                    return None;
                }
                // watchlist filter
                if self.watchlist_only && !self.watchlist.contains(&m.condition_id) {
                    return None;
                }
                Some(i)
            })
            .collect();

        match &self.sort_mode {
            SortMode::Volume => {
                indices.sort_by(|&a, &b| self.markets[b].volume.total_cmp(&self.markets[a].volume));
            }
            SortMode::Volume24h => {
                indices.sort_by(|&a, &b| {
                    self.markets[b]
                        .volume_24h
                        .total_cmp(&self.markets[a].volume_24h)
                });
            }
            SortMode::Change24h => {
                let mv = |i: usize| self.markets[i].day_change.map_or(0.0, f64::abs);
                indices.sort_by(|&a, &b| mv(b).total_cmp(&mv(a)));
            }
            SortMode::EndDate => {
                indices.sort_by(|&a, &b| {
                    let a_d = self.markets[a].end_date.as_deref().unwrap_or("9999");
                    let b_d = self.markets[b].end_date.as_deref().unwrap_or("9999");
                    a_d.cmp(b_d)
                });
            }
            SortMode::Probability => {
                indices.sort_by(|&a, &b| {
                    let pa = self.markets[a]
                        .outcomes
                        .iter()
                        .map(|o| o.price)
                        .fold(f64::NEG_INFINITY, f64::max);
                    let pb = self.markets[b]
                        .outcomes
                        .iter()
                        .map(|o| o.price)
                        .fold(f64::NEG_INFINITY, f64::max);
                    pb.total_cmp(&pa)
                });
            }
        }

        self.filtered_indices = indices;

        // An event with two or more listed markets takes one row; the others
        // move under it when expanded, favourite (highest Yes price) first.
        // Under a volume sort the event sits by the combined volume its row
        // shows; otherwise where its best-sorted market would be.
        let mut rows = Vec::with_capacity(self.filtered_indices.len());
        if self.group_events {
            let mut members: HashMap<&str, Vec<usize>> = HashMap::new();
            for &i in &self.filtered_indices {
                let id = self.markets[i].event_id.as_str();
                if !id.is_empty() {
                    members.entry(id).or_default().push(i);
                }
            }
            let mut top: Vec<&[usize]> = Vec::new();
            for i in &self.filtered_indices {
                match members.get(self.markets[*i].event_id.as_str()) {
                    Some(ms) if ms.len() >= 2 => {
                        if ms[0] == *i {
                            top.push(ms);
                        }
                    }
                    _ => top.push(std::slice::from_ref(i)),
                }
            }
            let vol_of: Option<fn(&Market) -> f64> = match self.sort_mode {
                SortMode::Volume => Some(|m| m.volume),
                SortMode::Volume24h => Some(|m| m.volume_24h),
                _ => None,
            };
            if let Some(vol_of) = vol_of {
                // Stable: markets of equal volume keep the order sorted above.
                let sum = |ms: &[usize]| ms.iter().map(|&i| vol_of(&self.markets[i])).sum::<f64>();
                top.sort_by(|a, b| sum(b).total_cmp(&sum(a)));
            }
            let yes = |i: usize| self.markets[i].outcomes.first().map_or(0.0, |o| o.price);
            for ms in top {
                if let [i] = ms {
                    rows.push(ListRow::Market(*i));
                    continue;
                }
                rows.push(ListRow::Event(ms.to_vec()));
                if self
                    .expanded_events
                    .contains(self.markets[ms[0]].event_id.as_str())
                {
                    let mut by_yes = ms.to_vec();
                    by_yes.sort_by(|&a, &b| yes(b).total_cmp(&yes(a)));
                    rows.extend(by_yes.into_iter().map(ListRow::Member));
                }
            }
        } else {
            rows.extend(self.filtered_indices.iter().map(|&i| ListRow::Market(i)));
        }
        self.list_rows = rows;

        // Recompute categories while we already touched every market.
        let mut seen = HashSet::new();
        for m in &self.markets {
            if let Some(cat) = market_category(m) {
                seen.insert(cat);
            }
        }
        let mut cats: Vec<String> = seen.into_iter().map(|s| s.to_string()).collect();
        cats.sort();
        self.cached_categories = cats;
    }

    /// Tokens the list price feed should cover, sorted: open positions,
    /// untriggered price alerts and, on the Markets tab, the first outcome of
    /// the markets around the selected row, then starred markets — in that
    /// priority, up to `LIST_FEED_MAX_ASSETS`. The list's rows can take
    /// megabytes a minute, which no other tab shows.
    pub fn list_feed_assets(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |id: &str| {
            if !id.is_empty() && out.len() < LIST_FEED_MAX_ASSETS && !out.iter().any(|o| o == id) {
                out.push(id.to_string());
            }
        };
        for p in self.positions.iter().filter(|p| !p.market_closed) {
            push(&p.token_id);
        }
        for a in self
            .alerts
            .items
            .iter()
            .filter(|a| a.triggered_at.is_none())
        {
            push(&a.token_id);
        }
        if self.active_tab != Tab::Markets {
            out.sort();
            return out;
        }
        let sel = self.market_list_state.selected().unwrap_or(0);
        let lo = sel.saturating_sub(LIST_FEED_WINDOW);
        let hi = (sel + LIST_FEED_WINDOW + 1).min(self.list_rows.len());
        let window = self.list_rows.get(lo..hi).unwrap_or(&[]);
        // An event row shows its leading market and price sum, so it needs
        // every market under it.
        let visible = window
            .iter()
            .flat_map(|row| match row {
                ListRow::Market(i) | ListRow::Member(i) => std::slice::from_ref(i),
                ListRow::Event(members) => members.as_slice(),
            })
            .filter_map(|&i| self.markets.get(i));
        let starred = self
            .markets
            .iter()
            .filter(|m| self.watchlist.contains(&m.condition_id));
        for m in visible.chain(starred) {
            if let Some(o) = m.outcomes.first() {
                push(&o.token_id);
            }
        }
        out.sort();
        out
    }

    /// Applies live top-of-book quotes from the feed and remembers them, so
    /// a list reload does not set them back (`keep_live_quotes`). Under the
    /// probability sort the list is then out of order (`resort_list_if_due`).
    pub fn apply_list_quotes(&mut self, quotes: &ListQuotes) {
        let now = Instant::now();
        for (token, &q) in quotes {
            self.live_quotes.insert(token.clone(), (now, q));
        }
        self.set_list_quotes(quotes);
        if self.sort_mode == SortMode::Probability && !quotes.is_empty() {
            self.list_order_stale = true;
        }
    }

    /// After a Gamma reload replaced markets: put back the feed's quotes
    /// younger than `LIVE_QUOTE_KEEP`, which are newer than the reload's.
    /// Older ones are dropped, and the reload's values stand.
    pub fn keep_live_quotes(&mut self) {
        self.live_quotes
            .retain(|_, (at, _)| at.elapsed() < LIVE_QUOTE_KEEP);
        let fresh: ListQuotes = self
            .live_quotes
            .iter()
            .map(|(token, &(_, q))| (token.clone(), q))
            .collect();
        if !fresh.is_empty() {
            self.set_list_quotes(&fresh);
        }
    }

    /// Re-sort the list for live prices, at most every `LIST_RESORT_EVERY`
    /// and not within `LIST_NAV_QUIET` of a selection move, so rows do not
    /// shift under the cursor. The selection stays on the same row.
    pub fn resort_list_if_due(&mut self, now: Instant) {
        let since =
            |t: Option<Instant>| t.map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        if !self.list_order_stale
            || self.sort_mode != SortMode::Probability
            || since(self.list_resorted_at) < LIST_RESORT_EVERY
            || since(self.list_nav_at) < LIST_NAV_QUIET
        {
            return;
        }
        self.list_order_stale = false;
        self.list_resorted_at = Some(now);
        self.rebuild_keeping_selection();
    }

    /// Writes quotes (token id → best bid, best ask) into the matching
    /// markets and positions. `Market` quotes its first outcome, so in a
    /// two-outcome market a quote for the second token is complemented.
    fn set_list_quotes(&mut self, quotes: &ListQuotes) {
        for m in &mut self.markets {
            let two = m.outcomes.len() == 2;
            let first = m.outcomes.first().and_then(|o| quotes.get(&o.token_id));
            let quote = match first {
                Some(&q) => q,
                None if two => match quotes.get(&m.outcomes[1].token_id) {
                    Some(&(bid, ask)) => (ask.map(|a| 1.0 - a), bid.map(|b| 1.0 - b)),
                    None => continue,
                },
                None => continue,
            };
            (m.best_bid, m.best_ask) = quote;
            if let Some(price) = live_price(quote) {
                m.outcomes[0].price = price;
                if two {
                    m.outcomes[1].price = 1.0 - price;
                }
            }
        }
        for p in self.positions.iter_mut().filter(|p| !p.market_closed) {
            if let Some(price) = quotes.get(&p.token_id).and_then(|&q| live_price(q)) {
                p.current_price = price;
                p.unrealized_pnl = (price - p.avg_price) * p.size;
            }
        }
    }

    /// The selected row of the Markets list.
    pub fn selected_row(&self) -> Option<&ListRow> {
        self.list_rows.get(self.market_list_state.selected()?)
    }

    /// The market on the selected row; `None` on an event row.
    pub fn selected_row_market(&self) -> Option<&Market> {
        match self.selected_row()? {
            ListRow::Market(i) | ListRow::Member(i) => self.markets.get(*i),
            ListRow::Event(_) => None,
        }
    }

    /// The market on the selected row and the outcome the row prices: the
    /// likeliest, or Yes under an opened event. `None` on an event row.
    pub fn selected_row_lead(&self) -> Option<(&Market, usize)> {
        let (i, lead) = match self.selected_row()? {
            ListRow::Market(i) => (*i, None),
            ListRow::Member(i) => (*i, Some(0)),
            ListRow::Event(_) => return None,
        };
        let market = self.markets.get(i)?;
        let lead = lead.or_else(|| super::screens::markets::lead_index(market));
        Some((market, lead.unwrap_or(0)))
    }

    /// Keeps the preview on the selected row. Returns the market and token to
    /// load once the selection has rested on it, and again every
    /// `PREVIEW_EVERY` while it stays; the flag says it is the first time.
    pub fn preview_due(&mut self, now: Instant) -> Option<(Market, String, bool)> {
        if !self.preview_shown
            || self.active_tab != Tab::Markets
            || self.current_screen() != Some(&Screen::MarketList)
        {
            return None;
        }
        let token = self
            .selected_row_lead()
            .and_then(|(m, i)| m.outcomes.get(i))
            .map(|o| o.token_id.clone())
            .filter(|t| !t.is_empty());
        let Some(token) = token else {
            self.preview = None;
            return None;
        };
        if self.preview.as_ref().is_none_or(|p| p.token_id != token) {
            self.preview = Some(Preview {
                token_id: token,
                since: now,
                asked_at: None,
                book: None,
                failed: false,
            });
            return None;
        }
        let preview = self.preview.as_mut()?;
        let (last, wait) = match preview.asked_at {
            None => (preview.since, PREVIEW_REST),
            Some(at) => (at, PREVIEW_EVERY),
        };
        if now.saturating_duration_since(last) < wait {
            return None;
        }
        let first = preview.asked_at.replace(now).is_none();
        let market = self.selected_row_lead()?.0.clone();
        Some((market, token, first))
    }

    /// Whether anything narrows the Markets list.
    pub fn list_filtered(&self) -> bool {
        !self.search_query.is_empty()
            || self.date_hours().is_some()
            || self.prob_range().is_some()
            || self.min_volume() > 0.0
            || self.category_filter.is_some()
            || self.watchlist_only
    }

    /// Drops the search and every filter of the Markets list. The sort and
    /// the grouping stay.
    pub fn clear_filters(&mut self) {
        self.search_query.clear();
        self.remote_search = RemoteSearch::Idle;
        self.search_extra.clear();
        self.date_filter = DateFilter::All;
        self.prob_filter = ProbFilter::All;
        self.volume_filter = VolumeFilter::All;
        self.date_custom = None;
        self.prob_custom = None;
        self.volume_custom = None;
        self.category_filter = None;
        self.watchlist_only = false;
        self.rebuild_filter();
    }

    /// Id and slug of the event the selected row is, or sits under.
    pub fn selected_row_event(&self) -> Option<(String, String)> {
        let i = match self.selected_row()? {
            ListRow::Event(members) => members.first()?,
            ListRow::Member(i) => i,
            ListRow::Market(_) => return None,
        };
        let m = self.markets.get(*i)?;
        Some((m.event_id.clone(), m.event_slug.clone()))
    }

    /// What a row shows, so the selection can follow it across a rebuild:
    /// (is an event row, event id or condition id).
    fn row_key(&self, row: &ListRow) -> (bool, &str) {
        match row {
            ListRow::Event(ms) => (true, self.markets[ms[0]].event_id.as_str()),
            ListRow::Market(i) | ListRow::Member(i) => {
                (false, self.markets[*i].condition_id.as_str())
            }
        }
    }

    /// Show or hide the member rows of event `id`, leaving the selection on
    /// the event row.
    pub fn set_event_expanded(&mut self, id: &str, expanded: bool) {
        if expanded {
            self.expanded_events.insert(id.to_string());
        } else {
            self.expanded_events.remove(id);
        }
        self.rebuild_filter();
        let row = self
            .list_rows
            .iter()
            .position(|r| self.row_key(r) == (true, id));
        if row.is_some() {
            self.market_list_state.select(row);
        }
    }

    /// `rebuild_filter`, with the selection kept on the row it was on (the
    /// same market, or the same event) rather than at the same index.
    fn rebuild_keeping_selection(&mut self) {
        let selected = self.selected_key();
        self.rebuild_filter();
        self.select_key(selected.as_ref());
    }

    /// Key of the selected row (see `row_key`), owned so it outlives a rebuild.
    fn selected_key(&self) -> Option<(bool, String)> {
        self.selected_row().map(|r| {
            let (event, key) = self.row_key(r);
            (event, key.to_string())
        })
    }

    /// Move the selection to the row with `key`; stays put when it is gone.
    fn select_key(&mut self, key: Option<&(bool, String)>) {
        let row = key.and_then(|(event, key)| {
            self.list_rows
                .iter()
                .position(|r| self.row_key(r) == (*event, key.as_str()))
        });
        if row.is_some() {
            self.market_list_state.select(row);
        }
    }

    /// The row to hold the cursor on across a list reload: the one an earlier
    /// page of this reload anchored, unless the cursor has moved since.
    /// Call before the reload replaces or extends `markets`.
    pub fn reload_anchor(&mut self) -> Option<(bool, String)> {
        match self.reload_anchor.take() {
            Some((idx, key)) if self.market_list_state.selected() == Some(idx) => Some(key),
            _ => self.selected_key(),
        }
    }

    /// `rebuild_filter` for a reload batch, with the cursor back on `anchor`.
    /// A market the batch lacks keeps the old index; `more` pages still to come
    /// may bring it, so the anchor is kept for them.
    pub fn rebuild_at_anchor(&mut self, anchor: Option<(bool, String)>, more: bool) {
        self.rebuild_filter();
        self.select_key(anchor.as_ref());
        if more {
            let at = self.market_list_state.selected().unwrap_or(0);
            self.reload_anchor = anchor.map(|key| (at, key));
        }
    }

    /// Apply an event's own market list, fetched when it was expanded: new
    /// markets join the list, loaded ones take the fresher data, and the
    /// event counts as fully loaded from here on.
    pub fn apply_event_markets(&mut self, id: String, markets: Vec<Market>) {
        let before = self.event_extra.remove(&id).unwrap_or_default();
        let mut extra = Vec::new();
        for m in markets {
            let was_extra = before.iter().any(|b| b.condition_id == m.condition_id);
            if was_extra || !self.market_id_set.contains(&m.condition_id) {
                extra.push(m.clone());
            }
            match self
                .markets
                .iter_mut()
                .find(|x| x.condition_id == m.condition_id)
            {
                Some(loaded) => *loaded = m,
                None => self.merge_markets(vec![m]),
            }
        }
        self.event_extra.insert(id, extra);
        self.keep_live_quotes();
        // The new rows may sit above the selection: keep it on the same row.
        self.rebuild_keeping_selection();
    }

    /// Sum of the Yes prices across a neg-risk event — the overround, 1.0
    /// when the book is fair. `None` unless the event is neg-risk and its own
    /// market list was fetched (`event_extra`): the paged list is cut off by
    /// volume, so on its own it cannot show that no market is missing.
    pub fn event_price_sum(&self, id: &str) -> Option<f64> {
        if !self.event_extra.contains_key(id) {
            return None;
        }
        let mut members = self.markets.iter().filter(|m| m.event_id == id).peekable();
        members.peek()?;
        members.try_fold(0.0, |sum, m| {
            Some(sum + m.outcomes.first().filter(|_| m.neg_risk)?.price)
        })
    }

    /// Returns the cached filtered+sorted market list. O(n) on indices only.
    #[cfg(test)]
    pub fn filtered_markets(&self) -> Vec<&Market> {
        self.filtered_indices
            .iter()
            .map(|&i| &self.markets[i])
            .collect()
    }
}

/// Live top of book per token id: (best bid, best ask); `None` = empty side.
pub type ListQuotes = HashMap<String, Quote>;

/// (best bid, best ask) of one token; `None` = empty side.
pub type Quote = (Option<f64>, Option<f64>);

/// Most tokens the list price feed subscribes to. Polymarket documents no
/// limit, but a 2,000-token subscription was closed by the server within
/// seconds ("slow consumer: send buffer full").
pub const LIST_FEED_MAX_ASSETS: usize = 200;

/// Rows either side of the selected one that the list price feed covers.
const LIST_FEED_WINDOW: usize = 50;

/// How long a feed quote outranks a Gamma reload. A quote this young is
/// taken to be at least as new as the reload's, which Gamma may serve from
/// cache; an older one may belong to a token that has since left the
/// subscription or to a feed that dropped, so the reload's value wins. One
/// default auto-reload period (`refresh_interval_secs` × 2): a quote outlives
/// the next reload, not the one after.
pub const LIVE_QUOTE_KEEP: Duration = Duration::from_secs(60);

/// Live prices re-sort the probability-sorted list at most this often.
pub const LIST_RESORT_EVERY: Duration = Duration::from_secs(2);

/// No live re-sort for this long after a key moved the selection.
pub const LIST_NAV_QUIET: Duration = Duration::from_millis(1500);

/// How long the selection rests on a row before its preview loads, so that
/// scrolling past rows loads nothing.
pub const PREVIEW_REST: Duration = Duration::from_millis(250);

/// How often the previewed order book is read again.
pub const PREVIEW_EVERY: Duration = Duration::from_secs(5);

/// What the pane beside the Markets list has loaded for the selected row.
#[derive(Debug, Clone)]
pub struct Preview {
    pub token_id: String,
    /// When the selection came to this row.
    pub since: Instant,
    pub asked_at: Option<Instant>,
    pub book: Option<OrderBook>,
    /// The last read of the book failed.
    pub failed: bool,
}

/// The price Polymarket displays for a quote: the midpoint, unless a side is
/// empty or the spread is wider than 10¢ (then the last trade stands).
pub(super) fn live_price((bid, ask): (Option<f64>, Option<f64>)) -> Option<f64> {
    let (bid, ask) = (bid?, ask?);
    (ask - bid <= 0.10 + 1e-9).then_some((bid + ask) / 2.0)
}

/// Infers a display category for a market from its question + slug.
/// The Gamma API no longer populates `category`/`tags` on market list endpoints.
/// Format a signed PnL amount with 4 decimals. Values that round to zero
/// render as `±0.0000` so a tiny-negative number doesn't display as the
/// confusing `+-0.0000` (which happens when sign is computed on the raw
/// value but `{:.4}` then prints `-0.0000`).
pub(crate) fn format_signed_pnl(v: f64) -> String {
    if v.abs() < 0.00005 {
        "±0.0000".to_string()
    } else if v >= 0.0 {
        format!("+{:.4}", v)
    } else {
        format!("{:.4}", v)
    }
}

pub(crate) fn market_category(m: &crate::types::Market) -> Option<&'static str> {
    market_category_from_parts(&m.question, &m.slug)
}

pub(crate) fn market_category_from_parts(question: &str, slug: &str) -> Option<&'static str> {
    let q = question.to_lowercase();
    let s = slug.to_lowercase();

    // Sports: slug prefix is the most reliable signal for league markets
    let sports_slug_kw = [
        "nba-",
        "nfl-",
        "mlb-",
        "nhl-",
        "mls-",
        "pga-",
        "ufc-",
        "epl-",
        "elc-",
        "efl-",
        "ucl-",
        "uel-",
        "aus-",
        "ligue1-",
        "bundesliga-",
        "laliga-",
        "seriea-",
        "a-league-",
    ];
    if sports_slug_kw.iter().any(|k| s.starts_with(k)) {
        return Some("Sports");
    }

    // Weather
    if q.contains("highest temperature")
        || q.contains("temperature in ")
        || q.contains("weather in ")
    {
        return Some("Weather");
    }

    // Crypto
    let crypto_kw = [
        "bitcoin",
        " btc ",
        "ethereum",
        " eth ",
        "solana",
        "dogecoin",
        " doge",
        " xrp",
        "crypto",
        "blockchain",
        " defi",
        " nft",
        "stablecoin",
        "market cap",
        "usdt",
        "usdc",
        "altcoin",
        "layer 2",
        "layer2",
        " fdv ",
        "fdv above",
        "launch a token",
        "token by ",
    ];
    if crypto_kw.iter().any(|k| q.contains(k) || s.contains(k)) {
        return Some("Crypto");
    }

    // Finance
    let finance_kw = [
        "nasdaq",
        "s&p 500",
        " spy ",
        "dow jones",
        "interest rate",
        " gdp",
        "inflation",
        "federal reserve",
        "bank of ",
        "treasury",
        "bond yield",
        "crude oil",
        " silver ",
        "gold price",
        "natural gas",
        "stock market",
        "ipo ",
        "earnings",
        "recession",
        "tariff",
    ];
    if finance_kw.iter().any(|k| q.contains(k) || s.contains(k)) {
        return Some("Finance");
    }

    // Politics: electoral contests, checked ahead of Sports because its generic
    // "win the 202…" phrasing also matches "win the 2028 … nomination". The
    // leading space/hyphen keeps "selection" (drafts) out. Everything else
    // political stays below Sports so "Will Ukraine win the World Cup?" is Sports.
    let electoral_kw = [
        "presidential",
        " election",
        "-election",
        "democratic nomin",
        "republican nomin",
    ];
    if electoral_kw.iter().any(|k| q.contains(k) || s.contains(k)) {
        return Some("Politics");
    }

    // Sports: question-level keywords for leagues/sports not caught by slug
    let sports_q_kw = [
        "nba",
        "nfl",
        "mlb",
        "nhl",
        "mls",
        "premier league",
        "la liga",
        "bundesliga",
        "serie a",
        "ligue 1",
        "champions league",
        "europa league",
        "conference league",
        "world cup",
        "super bowl",
        "pga tour",
        "ufc",
        "formula 1",
        " f1 ",
        "wimbledon",
        " golf",
        "tennis",
        "nascar",
        "exact score:",
        "moneyline",
        "top 5 at",
        "top 10 at",
        "top 20 at",
        "finish in the top",
        " fc ",
        "united fc",
        "city fc",
        "town fc",
        " o/u ",
        "handicap:",
        "both teams to score",
        "spread:",
        "valero",
        "masters 20",
        "open championship",
        "the open",
        "esports",
        "dota 2",
        "counter-strike",
        " lcs",
        " lpl",
        " lec ",
        "valorant",
        "win on 202",
        "win the 202",
        "end in a draw",
        // LoL / esports match prop markets
        "game 1:",
        "game 2:",
        "game 3:",
        "any player quadra kill",
        "destroy inhibitors",
        "slay a dragon",
        "slay baron",
        "baron nashor",
        "first blood in game",
        "leviatan",
        "pain gaming",
        "league of legends",
        // Boxing / MMA
        "boxing",
        "fight night",
        "pbc fight",
        "title fight",
        "knockout",
        // Common O/U / spread phrasing
        "total kills over/under",
    ];
    if sports_q_kw.iter().any(|k| q.contains(k) || s.contains(k)) {
        return Some("Sports");
    }

    // Politics
    let politics_kw = [
        "trump",
        "election",
        " senate",
        " congress",
        "president",
        "democrat",
        "republican",
        " ballot",
        "prime minister",
        "parliament",
        "government",
        "sanction",
        " vote ",
        "military",
        "nato",
        "ceasefire",
        "legislation",
        "invade",
        "invasion",
        "blockade",
        "taiwan",
        "ukraine",
        "russia",
        "le pen",
        "macron",
        "zelensky",
        "recognize israel",
        "recognize ",
        "guilty of",
        "out of custody",
        "in custody",
        "criminal trial",
        "mayor of",
        "governor of",
        "bernie sanders",
        " maduro",
        "nyt front-page",
        "front-page headlines",
        "supreme court",
        "white house",
        "executive order",
        "impeach",
    ];
    if politics_kw.iter().any(|k| q.contains(k) || s.contains(k)) {
        return Some("Politics");
    }

    None
}

/// Whether `m` matches the lowercased search text, in its question, its
/// event's title or an outcome name. "Yes"/"No" are skipped: they would match
/// nearly every market.
fn matches_search(m: &Market, q_lower: &str) -> bool {
    m.question.to_lowercase().contains(q_lower)
        || m.event_title.to_lowercase().contains(q_lower)
        || m.outcomes.iter().any(|o| {
            let name = o.name.to_lowercase();
            name != "yes" && name != "no" && name.contains(q_lower)
        })
}

// ── TUI event enum ───────────────────────────────────────────────────────────

pub enum AppEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Tick,
    MarketsLoaded(Vec<Market>, bool),   // (markets, is_final_page)
    MarketsAppended(Vec<Market>, bool), // (markets, is_final_page)
    /// Remote keyword search finished: (query it ran for, matching markets).
    MarketSearchLoaded(String, Vec<Market>),
    MarketSearchFailed(String, crate::error::AppError),
    /// An event's own market list arrived: (event id, its open markets).
    EventMarketsLoaded(String, Vec<Market>),
    MarketDetailLoaded(Box<Market>, Vec<(String, OrderBook)>),
    OrderBookUpdated(Vec<(String, OrderBook)>),
    PositionsLoaded(Vec<Position>),
    OrdersLoaded(Vec<Order>),
    /// Trade history loaded: (fills newest first, realized P&L of closed positions).
    HistoryLoaded(Vec<crate::types::Fill>, Option<f64>),
    HistoryError(String),
    BalanceLoaded(Option<f64>, Option<f64>),
    OrderPlaced(String),
    OrderCancelled(String),
    /// An amendment went through: (cancelled order id, new order id).
    OrderReplaced(String, String),
    /// An amendment failed. `cancelled` tells which half: false — the old
    /// order was not cancelled and nothing was placed; true — the old order
    /// is gone and nothing replaced it.
    OrderReplaceFailed {
        order_id: String,
        cancelled: bool,
        error: crate::error::AppError,
    },
    /// On-chain redemption completed — payload is the tx hash.
    Redeemed(String),
    MarketPriceFetched(f64),
    FeeRateFetched(u64),
    /// A token's price tick: (token_id, tick).
    TickSizeFetched(String, f64),
    /// The previewed outcome's order book by token id; `None` when the read
    /// failed.
    PreviewBook(String, Option<OrderBook>),
    /// The book fetched for an order form opened without one on screen.
    OrderFormBookLoaded(OrderBook),
    Error(crate::error::AppError),
    /// Price history loaded: (condition_id, interval_label, prices_per_outcome)
    /// Each outcome entry is (outcome_name, Vec<(timestamp, price)>)
    PriceHistoryLoaded(String, String, Vec<OutcomeSeries>),
    /// A market's recent public trades, newest first: condition_id, trades.
    TradesLoaded(String, Vec<crate::types::Trade>),
    TradesFailed(String),
    /// One live fill from the market WebSocket: condition_id, trade.
    TradeReceived(String, crate::types::Trade),
    /// Price history could not be loaded: condition_id, range.
    PriceHistoryFailed(String, String),

    /// Hourly market snapshot events.
    SnapshotProgress(usize),
    SnapshotComplete(usize),
    ResolutionsUpdated(usize, Vec<String>),
    SnapshotError(String),
    /// A scheduled snapshot did not start: another process already ran it.
    /// Another process holds or already ran this pass; `true` when the pull
    /// was asked for by hand.
    SnapshotSkipped(bool),

    /// Analytics computation finished.
    AnalyticsComputed(Box<AnalyticsStats>),
    AnalyticsError(String),
    /// The analytics task has ended, calibration fetch included.
    AnalyticsTaskDone,

    /// Calibration price fetch progress: (fetched_so_far, total_pending).
    CalibrationFetchProgress(usize, usize),

    /// Startup credential probe result.
    /// `None` = credentials absent or valid; `Some(msg)` = present but rejected by API.
    AuthChecked(Option<String>),

    /// Background-loaded startup data (avoids blocking App::new on disk I/O).
    SnapshotMetaLoaded(crate::persist::SnapshotMeta),
    ResolvedIdsLoaded(HashSet<String>),

    /// User WebSocket channel: an order status changed (order_id, new_status).
    UserOrderUpdate(String, String),
    /// User WebSocket channel connected.
    UserWsConnected,
    /// User WebSocket channel disconnected (fell back to REST polling).
    UserWsDisconnected,

    /// List price feed: live top-of-book quotes for subscribed tokens.
    ListQuotes(ListQuotes),
    /// List price feed connected.
    ListWsConnected,
    /// List price feed down — list prices stay at the last reload until it reconnects.
    ListWsDisconnected,

    /// Net worth logged: (balance, best bid per open position's token,
    /// full_history). Tokens whose book could not be read are missing.
    NetWorthLogged(f64, HashMap<String, f64>, Vec<(f64, f64)>),
    /// Net worth log attempt skipped (API error, e.g. network down). Clears the
    /// in-progress flag so the next Tick can retry.
    NetWorthLogSkipped,
    /// Startup-only: net worth history loaded from DB (no new data point written).
    NetWorthHistoryLoaded(Vec<(f64, f64)>),

    /// Research: positions loaded for an arbitrary address.
    ViewerPositionsLoaded(Vec<Position>),
    /// The Strategies tab's data: whether an engine runs, the other machine
    /// it is pinned to if any, why the config or ledger could not be read,
    /// and one report per strategy.
    StrategiesLoaded {
        running: bool,
        runs_on: Option<String>,
        error: Option<String>,
        reports: Vec<crate::engine::StrategyReport>,
    },
    /// The engine this TUI was running stopped with an error.
    EngineStopped(String),
    /// Liquidity rewards the wallet has been paid; `None` when they could
    /// not be read.
    RewardsPaidLoaded(Option<RewardsPaid>),
    /// What the exchange counted in liquidity rewards, by UTC day; days that
    /// could not be read are left out.
    RewardsCountedLoaded(std::collections::BTreeMap<chrono::NaiveDate, f64>),
    /// What held shares would sell for now, by token (`StrategiesState::exits`).
    ExitsLoaded(HashMap<String, Option<crate::engine::broker::Fill>>),
}
