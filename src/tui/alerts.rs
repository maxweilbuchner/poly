//! Price alerts: the model, the prompt's input parser and the crossing check.
//!
//! An alert watches one outcome token for a price at or beyond a threshold.
//! It can only be set while the price is on the near side, and fires once,
//! the first time a price at or beyond the threshold is seen — in this
//! session or a later one. A fired alert is kept, marked with its time, and
//! never fires again; a new alert has to be set to watch the level again.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::state::{live_price, App, ListQuotes, ListRow, Screen, Tab};
use crate::types::{Market, OrderBook};

/// Accepted prompt input, shown as its hint and after a rejected entry.
pub const ALERT_EXAMPLE: &str = ">0.65 · <0.40 · 0.65";

/// Slack for comparing prices that went through `1.0 - x` or a midpoint.
const EPS: f64 = 1e-9;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Direction {
    Above,
    Below,
}

impl Direction {
    pub fn label(&self) -> &'static str {
        match self {
            Direction::Above => "above",
            Direction::Below => "below",
        }
    }
    /// The sign the prompt takes for this direction.
    pub fn symbol(&self) -> &'static str {
        match self {
            Direction::Above => ">",
            Direction::Below => "<",
        }
    }
    /// Whether `price` is at or beyond `threshold` in this direction.
    pub fn reached(&self, price: f64, threshold: f64) -> bool {
        match self {
            Direction::Above => price >= threshold - EPS,
            Direction::Below => price <= threshold + EPS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub condition_id: String,
    pub token_id: String,
    pub outcome: String,
    /// Kept for display when the market is not in the loaded list.
    pub question: String,
    pub direction: Direction,
    pub threshold: f64,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; set once, when the price reached the threshold.
    #[serde(default)]
    pub triggered_at: Option<i64>,
}

/// One-line prompt for a new alert, on the detail screen's selected outcome
/// or a Markets row's.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AlertPrompt {
    pub input: String,
    /// Why Enter was refused; cleared by the next keystroke.
    pub error: Option<String>,
    /// Opened from the Markets list: (condition id, outcome index) of the
    /// row. `None` = the detail screen's selected outcome.
    pub target: Option<(String, usize)>,
}

/// Everything `App` holds about alerts.
#[derive(Debug, Default)]
pub struct AlertState {
    pub items: Vec<Alert>,
    /// Where `items` is saved; `None` keeps them in memory only (tests).
    pub path: Option<PathBuf>,
    pub prompt: Option<AlertPrompt>,
    /// Cursor of the Alerts overlay, as a row of `App::alert_rows`.
    pub selected: usize,
    /// Ring the terminal bell when an alert fires (`[tui] alert_bell`).
    pub bell: bool,
}

impl AlertState {
    /// The saved alerts, with the bell on.
    pub fn load() -> Self {
        let path = crate::persist::alerts_path();
        Self {
            items: crate::persist::load_alerts(&path),
            path: Some(path),
            bell: true,
            ..Default::default()
        }
    }
}

/// A price without trailing zeros, two decimals at least: `0.65`, `0.6525`.
pub fn fmt_price(p: f64) -> String {
    let s = format!("{:.4}", p);
    let s = s.trim_end_matches('0');
    if s.len() - s.find('.').map_or(0, |i| i + 1) < 2 {
        format!("{:.2}", p)
    } else {
        s.to_string()
    }
}

/// `>0.65` / `<0.40` / `0.65` → direction and threshold. A bare price takes
/// its direction from `current`: above it → `Above`, below it → `Below`.
/// Refused when the price is already at or beyond the threshold, so a new
/// alert never fires on the price it was set at.
pub fn parse_alert(text: &str, current: Option<f64>) -> Result<(Direction, f64), String> {
    let s = text.trim();
    let (dir, num) = if let Some(n) = s.strip_prefix('>') {
        (Some(Direction::Above), n)
    } else if let Some(n) = s.strip_prefix('<') {
        (Some(Direction::Below), n)
    } else {
        (None, s)
    };
    let threshold: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("not a price — try {}", ALERT_EXAMPLE))?;
    if !(threshold > 0.0 && threshold < 1.0) {
        return Err("price must be between 0 and 1".to_string());
    }
    let dir = match (dir, current) {
        (Some(d), _) => d,
        (None, Some(c)) if threshold > c + EPS => Direction::Above,
        (None, Some(c)) if threshold < c - EPS => Direction::Below,
        (None, Some(_)) => return Err(format!("price is already {}", fmt_price(threshold))),
        (None, None) => return Err("no current price — use > or <".to_string()),
    };
    if current.is_some_and(|c| dir.reached(c, threshold)) {
        return Err(format!(
            "price is already {} {}",
            dir.label(),
            fmt_price(threshold)
        ));
    }
    Ok((dir, threshold))
}

/// Top of each book as list-feed quotes, for `App::check_alerts`.
pub fn book_quotes(books: &[(String, OrderBook)]) -> ListQuotes {
    books
        .iter()
        .map(|(_, b)| {
            let bid = b.bids.iter().map(|l| l.price).reduce(f64::max);
            let ask = b.asks.iter().map(|l| l.price).reduce(f64::min);
            (b.token_id.clone(), (bid, ask))
        })
        .collect()
}

impl App {
    /// The price alerts compare against: the token's quote in `quotes` when
    /// it has a displayable midpoint (as `apply_list_quotes` decides), else
    /// the outcome's price in the loaded list or the open market.
    pub fn alert_price(&self, token_id: &str, quotes: &ListQuotes) -> Option<f64> {
        quotes
            .get(token_id)
            .and_then(|&q| live_price(q))
            .or_else(|| {
                self.markets
                    .iter()
                    .chain(self.selected_market.as_ref())
                    .flat_map(|m| &m.outcomes)
                    .find(|o| o.token_id == token_id)
                    .map(|o| o.price)
            })
    }

    /// Fires every untriggered alert whose price has reached its threshold.
    /// Called from each place a price arrives: a list reload, the list feed
    /// (after `apply_list_quotes`) and the detail book feed.
    pub fn check_alerts(&mut self, quotes: &ListQuotes) {
        let mut fired = None;
        for i in 0..self.alerts.items.len() {
            let a = &self.alerts.items[i];
            if a.triggered_at.is_some() {
                continue;
            }
            let Some(price) = self.alert_price(&a.token_id, quotes) else {
                continue;
            };
            if a.direction.reached(price, a.threshold) {
                fired = Some(format!(
                    "Alert: {} — {} {} {} (now {})",
                    truncate(&a.question, 40),
                    a.outcome,
                    a.direction.label(),
                    fmt_price(a.threshold),
                    fmt_price(price)
                ));
                self.alerts.items[i].triggered_at = Some(chrono::Utc::now().timestamp());
            }
        }
        if let Some(msg) = fired {
            self.set_flash(msg);
            if self.alerts.bell {
                // Ring the terminal bell
                print!("\x07");
            }
            self.save_alerts();
        }
    }

    pub fn save_alerts(&self) {
        if let Some(path) = &self.alerts.path {
            crate::persist::save_alerts(path, &self.alerts.items);
        }
    }

    /// Open the prompt for the detail screen's selected outcome.
    pub fn open_alert_prompt(&mut self) {
        self.open_alert_prompt_on(None);
    }

    /// Open the prompt for the selected Markets row: the outcome the row
    /// prices — a plain row's leading outcome, an event member's Yes. An
    /// event row is several markets, so it only says to open the event.
    pub fn open_list_alert_prompt(&mut self) {
        let (i, idx) = match self.selected_row() {
            Some(ListRow::Market(i)) => {
                let lead = super::screens::markets::lead_index(&self.markets[*i]);
                (*i, lead.unwrap_or(0))
            }
            Some(ListRow::Member(i)) => (*i, 0),
            Some(ListRow::Event(_)) => {
                self.set_flash("Open the event with Enter to set an alert on one of its markets");
                return;
            }
            None => return,
        };
        let cid = self.markets[i].condition_id.clone();
        self.open_alert_prompt_on(Some((cid, idx)));
    }

    fn open_alert_prompt_on(&mut self, target: Option<(String, usize)>) {
        self.alerts.prompt = Some(AlertPrompt {
            target,
            ..Default::default()
        });
        let has_token = self
            .alert_prompt_target()
            .and_then(|(m, idx)| m.outcomes.get(idx))
            .is_some_and(|o| !o.token_id.is_empty());
        if !has_token {
            self.alerts.prompt = None;
        }
    }

    /// The market and outcome index the prompt is for: its list row's, or
    /// (with no prompt open, too) the detail screen's selected outcome.
    pub fn alert_prompt_target(&self) -> Option<(&Market, usize)> {
        let (market, idx) = match self.alerts.prompt.as_ref().and_then(|p| p.target.as_ref()) {
            Some((cid, idx)) => (self.markets.iter().find(|m| m.condition_id == *cid)?, *idx),
            None => (self.selected_market.as_ref()?, self.detail_outcome_index),
        };
        Some((market, idx.min(market.outcomes.len().saturating_sub(1))))
    }

    /// The prompt's outcome's current price, as the prompt judges input by.
    /// On detail the open book prices it; from the list, the row's price.
    pub fn alert_prompt_price(&self) -> Option<f64> {
        let (market, idx) = self.alert_prompt_target()?;
        let token_id = &market.outcomes.get(idx)?.token_id;
        let on_list = self
            .alerts
            .prompt
            .as_ref()
            .is_some_and(|p| p.target.is_some());
        let books = if on_list {
            ListQuotes::new()
        } else {
            book_quotes(&self.order_books)
        };
        self.alert_price(token_id, &books)
    }

    /// Whether the open prompt belongs to the screen showing: a list prompt
    /// to the Markets list, a detail prompt to market detail.
    pub fn alert_prompt_shown(&self) -> bool {
        match self.alerts.prompt.as_ref().map(|p| p.target.is_some()) {
            Some(true) => {
                self.active_tab == Tab::Markets
                    && matches!(self.current_screen(), Some(Screen::MarketList))
            }
            Some(false) => matches!(self.current_screen(), Some(Screen::MarketDetail)),
            None => false,
        }
    }

    /// Save the open prompt as an alert and close it. Input that is refused
    /// keeps the prompt open with the reason. Returns whether one was added.
    pub fn submit_alert_prompt(&mut self) -> bool {
        let Some(input) = self.alerts.prompt.as_ref().map(|p| p.input.clone()) else {
            return false;
        };
        let Some((market, idx)) = self.alert_prompt_target() else {
            self.alerts.prompt = None;
            return false;
        };
        let Some(outcome) = market.outcomes.get(idx) else {
            self.alerts.prompt = None;
            return false;
        };
        match parse_alert(&input, self.alert_prompt_price()) {
            Ok((direction, threshold)) => {
                let alert = Alert {
                    condition_id: market.condition_id.clone(),
                    token_id: outcome.token_id.clone(),
                    outcome: outcome.name.clone(),
                    question: market.question.clone(),
                    direction,
                    threshold,
                    created_at: chrono::Utc::now().timestamp(),
                    triggered_at: None,
                };
                self.set_flash(format!(
                    "Alert set: {} {} {}",
                    alert.outcome,
                    direction.label(),
                    fmt_price(threshold)
                ));
                self.alerts.items.push(alert);
                self.alerts.prompt = None;
                self.save_alerts();
                true
            }
            Err(reason) => {
                if let Some(prompt) = &mut self.alerts.prompt {
                    prompt.error = Some(reason);
                }
                false
            }
        }
    }

    /// Whether a market has an alert still waiting to fire.
    pub fn has_active_alert(&self, condition_id: &str) -> bool {
        self.alerts
            .items
            .iter()
            .any(|a| a.triggered_at.is_none() && a.condition_id == condition_id)
    }

    /// The rows of the Alerts overlay, as indices into `alerts.items`: active
    /// alerts in the order they were set, then triggered ones, latest first.
    pub fn alert_rows(&self) -> Vec<usize> {
        let mut rows: Vec<usize> = (0..self.alerts.items.len()).collect();
        rows.sort_by_key(|&i| std::cmp::Reverse(self.alerts.items[i].triggered_at.unwrap_or(0)));
        rows.sort_by_key(|&i| self.alerts.items[i].triggered_at.is_some());
        rows
    }

    /// Remove the alert under the overlay's cursor.
    pub fn delete_selected_alert(&mut self) {
        let rows = self.alert_rows();
        if let Some(&i) = rows.get(self.alerts.selected) {
            self.alerts.items.remove(i);
            self.alerts.selected = self.alerts.selected.min(rows.len().saturating_sub(2));
            self.save_alerts();
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::events::handle_event;
    use crate::tui::{test_app, test_market, AppEvent};
    use crate::types::PriceLevel;
    use std::sync::Arc;

    fn alert(token: &str, direction: Direction, threshold: f64) -> Alert {
        Alert {
            condition_id: "0xabc".into(),
            token_id: token.into(),
            outcome: "Yes".into(),
            question: "Will it happen?".into(),
            direction,
            threshold,
            created_at: 1,
            triggered_at: None,
        }
    }

    fn quote(token: &str, bid: f64, ask: f64) -> ListQuotes {
        ListQuotes::from([(token.to_string(), (Some(bid), Some(ask)))])
    }

    #[test]
    fn parses_each_input_form() {
        let now = Some(0.50);
        assert_eq!(parse_alert(">0.65", now), Ok((Direction::Above, 0.65)));
        assert_eq!(parse_alert(" < 0.40 ", now), Ok((Direction::Below, 0.40)));
        // A bare price takes its direction from the current price.
        assert_eq!(parse_alert("0.65", now), Ok((Direction::Above, 0.65)));
        assert_eq!(parse_alert("0.40", now), Ok((Direction::Below, 0.40)));
        assert_eq!(parse_alert(".4", now), Ok((Direction::Below, 0.4)));
        // With a sign the current price is not needed.
        assert_eq!(parse_alert(">0.65", None), Ok((Direction::Above, 0.65)));
    }

    #[test]
    fn refuses_input_that_is_not_a_reachable_price() {
        let now = Some(0.50);
        for text in ["", "abc", ">", "0.6.5", ">>0.6"] {
            let err = parse_alert(text, now).unwrap_err();
            assert!(err.starts_with("not a price"), "{text:?}: {err}");
        }
        for text in ["0", "1", "1.5", "-0.2", ">65", "nan", "inf"] {
            let err = parse_alert(text, now).unwrap_err();
            assert_eq!(err, "price must be between 0 and 1", "{text:?}");
        }
        // Already at or beyond the threshold: it would fire at once.
        assert_eq!(
            parse_alert(">0.40", now).unwrap_err(),
            "price is already above 0.40"
        );
        assert_eq!(
            parse_alert("<0.50", now).unwrap_err(),
            "price is already below 0.50"
        );
        assert_eq!(
            parse_alert("0.5", now).unwrap_err(),
            "price is already 0.50"
        );
        assert_eq!(
            parse_alert("0.65", None).unwrap_err(),
            "no current price — use > or <"
        );
    }

    #[test]
    fn formats_prices_without_trailing_zeros() {
        for (p, want) in [
            (0.65, "0.65"),
            (0.6525, "0.6525"),
            (0.4, "0.40"),
            (0.001, "0.001"),
        ] {
            assert_eq!(fmt_price(p), want);
        }
    }

    #[test]
    fn fires_once_on_crossing_in_both_directions() {
        let mut app = test_app();
        app.alerts.items = vec![
            alert("up", Direction::Above, 0.65),
            alert("down", Direction::Below, 0.40),
        ];

        // Short of both thresholds: nothing fires.
        app.check_alerts(&quote("up", 0.60, 0.62));
        app.check_alerts(&quote("down", 0.44, 0.46));
        assert!(app.alerts.items.iter().all(|a| a.triggered_at.is_none()));
        assert!(app.flash.is_none());

        app.check_alerts(&quote("up", 0.65, 0.67));
        assert!(app.alerts.items[0].triggered_at.is_some());
        assert!(app.alerts.items[1].triggered_at.is_none());
        let (msg, _, is_err) = app.flash.take().unwrap();
        assert_eq!(msg, "Alert: Will it happen? — Yes above 0.65 (now 0.66)");
        assert!(!is_err);

        app.check_alerts(&quote("down", 0.39, 0.41));
        assert!(app.alerts.items[1].triggered_at.is_some());
        assert!(app.flash.take().unwrap().0.contains("Yes below 0.40"));

        // Back across and over again: a triggered alert stays triggered and
        // silent, with the time it first fired.
        let first = app.alerts.items[0].triggered_at;
        app.alerts.items[0].triggered_at = first.map(|t| t - 60);
        app.check_alerts(&quote("up", 0.50, 0.52));
        app.check_alerts(&quote("up", 0.70, 0.72));
        assert_eq!(app.alerts.items[0].triggered_at, first.map(|t| t - 60));
        assert!(app.flash.is_none());
    }

    #[test]
    fn a_wide_or_one_sided_quote_falls_back_to_the_outcome_price() {
        let mut app = test_app();
        app.markets = vec![test_market("0xabc", "Will it happen?", 1.0)];
        app.alerts.items = vec![alert("0xabc-yes", Direction::Above, 0.70)];
        // Midpoint 0.80, but 30¢ wide: the 0.65 outcome price stands.
        app.check_alerts(&quote("0xabc-yes", 0.65, 0.95));
        app.check_alerts(&ListQuotes::from([(
            "0xabc-yes".to_string(),
            (Some(0.90), None),
        )]));
        assert!(app.alerts.items[0].triggered_at.is_none());
        // A token nothing prices is left alone.
        app.alerts.items = vec![alert("unknown", Direction::Above, 0.10)];
        app.check_alerts(&ListQuotes::new());
        assert!(app.alerts.items[0].triggered_at.is_none());
    }

    #[test]
    fn prompt_adds_an_alert_and_keeps_refused_input_open() {
        let mut app = test_app();
        app.selected_market = Some(test_market("0xabc", "Will it happen?", 1.0));
        app.detail_outcome_index = 1; // "No", priced 0.35
        app.open_alert_prompt();
        let type_in = |app: &mut App, text: &str| {
            app.alerts.prompt = Some(AlertPrompt {
                input: text.into(),
                error: None,
                target: None,
            });
            app.submit_alert_prompt()
        };

        assert!(!type_in(&mut app, "<0.50"));
        let prompt = app.alerts.prompt.as_ref().unwrap();
        assert_eq!(prompt.error.as_deref(), Some("price is already below 0.50"));
        assert!(app.alerts.items.is_empty());

        assert!(type_in(&mut app, "0.50"));
        assert!(app.alerts.prompt.is_none());
        let a = &app.alerts.items[0];
        assert_eq!(
            (
                a.token_id.as_str(),
                a.outcome.as_str(),
                a.direction,
                a.threshold
            ),
            ("0xabc-no", "No", Direction::Above, 0.50)
        );
        assert_eq!(a.question, "Will it happen?");
        assert!(a.triggered_at.is_none(), "not fired by being created");
        // The price it was set at does not fire it either.
        app.check_alerts(&ListQuotes::new());
        assert!(app.alerts.items[0].triggered_at.is_none());
    }

    #[test]
    fn the_open_book_prices_the_prompt_when_its_spread_is_tight() {
        let mut app = test_app();
        app.selected_market = Some(test_market("0xabc", "Q?", 1.0));
        assert_eq!(app.alert_prompt_price(), Some(0.65));
        app.order_books = vec![("Yes".into(), book("0xabc-yes", 0.70, 0.72))];
        assert!((app.alert_prompt_price().unwrap() - 0.71).abs() < 1e-9);
    }

    fn book(token: &str, bid: f64, ask: f64) -> OrderBook {
        let level = |price| PriceLevel { price, size: 10.0 };
        OrderBook {
            token_id: token.into(),
            // Unsorted on purpose: the top is the best price, not the first.
            bids: vec![level(bid - 0.05), level(bid)],
            asks: vec![level(ask + 0.05), level(ask)],
        }
    }

    fn client() -> Arc<crate::client::PolyClient> {
        Arc::new(crate::client::PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ))
    }

    /// An app with one alert on `0xabc-yes` above 0.70, the market listed at 0.65.
    fn app_with_listed_alert() -> App {
        let mut app = test_app();
        app.markets = vec![test_market("0xabc", "Will it happen?", 1.0)];
        app.alerts.items = vec![alert("0xabc-yes", Direction::Above, 0.70)];
        app
    }

    fn repriced(price: f64) -> crate::types::Market {
        let mut m = test_market("0xabc", "Will it happen?", 1.0);
        m.outcomes[0].price = price;
        m.outcomes[1].price = 1.0 - price;
        m
    }

    #[tokio::test]
    async fn a_list_reload_fires_alerts() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        let mut app = app_with_listed_alert();
        handle_event(
            &mut app,
            AppEvent::MarketsLoaded(vec![repriced(0.66)], true),
            client(),
            &tx,
        );
        assert!(app.alerts.items[0].triggered_at.is_none());
        handle_event(
            &mut app,
            AppEvent::MarketsLoaded(vec![repriced(0.72)], true),
            client(),
            &tx,
        );
        assert!(app.alerts.items[0].triggered_at.is_some());

        // A later page of the same reload counts too.
        let mut app = test_app();
        app.alerts.items = vec![alert("0xabc-yes", Direction::Above, 0.70)];
        handle_event(
            &mut app,
            AppEvent::MarketsAppended(vec![repriced(0.72)], false),
            client(),
            &tx,
        );
        assert!(app.alerts.items[0].triggered_at.is_some());
    }

    #[tokio::test]
    async fn the_list_feed_fires_alerts() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = app_with_listed_alert();
        // The second outcome's alert is priced through the first token's quote.
        app.alerts
            .items
            .push(alert("0xabc-no", Direction::Below, 0.30));
        // And one on a market that is not loaded, priced by its own quote.
        app.alerts
            .items
            .push(alert("elsewhere", Direction::Below, 0.20));

        let mut quotes = quote("0xabc-yes", 0.66, 0.68);
        quotes.extend(quote("elsewhere", 0.24, 0.26));
        handle_event(&mut app, AppEvent::ListQuotes(quotes), client(), &tx);
        assert!(app.alerts.items.iter().all(|a| a.triggered_at.is_none()));

        let mut quotes = quote("0xabc-yes", 0.71, 0.73);
        quotes.extend(quote("elsewhere", 0.18, 0.20));
        handle_event(&mut app, AppEvent::ListQuotes(quotes), client(), &tx);
        assert!(app.alerts.items.iter().all(|a| a.triggered_at.is_some()));
    }

    #[tokio::test]
    async fn the_detail_book_feed_fires_alerts() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = app_with_listed_alert();
        app.screen_stack.push(crate::tui::Screen::MarketDetail);
        let books = |bid, ask| vec![("Yes".to_string(), book("0xabc-yes", bid, ask))];

        handle_event(
            &mut app,
            AppEvent::OrderBookUpdated(books(0.66, 0.68)),
            client(),
            &tx,
        );
        assert!(app.alerts.items[0].triggered_at.is_none());
        handle_event(
            &mut app,
            AppEvent::OrderBookUpdated(books(0.70, 0.72)),
            client(),
            &tx,
        );
        assert!(app.alerts.items[0].triggered_at.is_some());
    }

    #[tokio::test]
    async fn the_list_reloads_off_the_markets_tab_only_for_a_waiting_alert() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = app_with_listed_alert();
        app.refresh_interval_secs = 0;
        let reloads = |app: &mut App, tab| {
            app.active_tab = tab;
            app.loading = false;
            app.markets_refreshed_at = Some(std::time::Instant::now());
            handle_event(app, AppEvent::Tick, client(), &tx);
            app.loading
        };
        assert!(reloads(&mut app, Tab::Markets));
        assert!(reloads(&mut app, Tab::Strategies), "an alert is waiting");
        app.alerts.items[0].triggered_at = Some(5);
        assert!(!reloads(&mut app, Tab::Strategies));
        assert!(reloads(&mut app, Tab::Markets), "stale on coming back");
    }

    #[test]
    fn feed_covers_untriggered_alert_tokens_ahead_of_listed_rows() {
        use crate::tui::LIST_FEED_MAX_ASSETS;
        let mut app = test_app();
        app.markets = (0..LIST_FEED_MAX_ASSETS + 50)
            .map(|i| test_market(&format!("0x{i:04}"), "Q?", 1.0))
            .collect();
        app.rebuild_filter();
        app.market_list_state.select(Some(0));
        app.watchlist = app.markets.iter().map(|m| m.condition_id.clone()).collect();
        app.alerts.items = vec![
            alert("alert-live", Direction::Above, 0.70),
            alert("alert-done", Direction::Above, 0.70),
        ];
        app.alerts.items[1].triggered_at = Some(5);

        let assets = app.list_feed_assets();
        assert_eq!(assets.len(), LIST_FEED_MAX_ASSETS, "still within the cap");
        assert!(assets.contains(&"alert-live".to_string()));
        assert!(!assets.contains(&"alert-done".to_string()));

        // No other tab shows the list, so its rows and stars are dropped.
        app.active_tab = Tab::Strategies;
        assert_eq!(app.list_feed_assets(), ["alert-live"]);
    }

    #[test]
    fn overlay_rows_list_active_alerts_then_triggered_latest_first() {
        let mut app = test_app();
        app.alerts.items = (0..4).map(|_| alert("t", Direction::Above, 0.5)).collect();
        app.alerts.items[0].triggered_at = Some(10);
        app.alerts.items[2].triggered_at = Some(20);
        assert_eq!(app.alert_rows(), vec![1, 3, 2, 0]);
        assert!(app.has_active_alert("0xabc"));
        assert!(!app.has_active_alert("0xother"));
    }
}
