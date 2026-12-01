//! `follow` — copies the conviction buys of chosen wallets.
//!
//! A signal is a wallet buying one outcome for at least `min_usd` within
//! `window_mins`, at an average price inside `[min_price, max_price]`. The
//! strategy then buys that outcome once, at the ask, if the ask is no more
//! than `max_chase` above what the wallet paid and still inside the price
//! band, and holds to resolution. With `rest_mins` set it bids instead: an
//! order at the wallet's own price that takes whatever is offered at or
//! below it and rests the remainder for that long, with no chase limit.
//! With `copy_exits` it also sells: when a wallet sells an outcome the book
//! holds for at least `min_usd` within the window, the book sells its whole
//! position at the bid, withdraws a bid still resting there, and does not
//! enter an outcome the wallet is already selling.
//! Which wallets, and every threshold, come from the instance's `params`.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use crate::engine::strategy::{BoxFuture, Intent, Strategy, TickContext};
use crate::types::{Fill, MarketStatus, OrderType, Side};

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Params {
    /// Proxy-wallet addresses to follow.
    wallets: Vec<String>,
    /// Smallest buy, summed over the window, that counts as a signal.
    min_usd: f64,
    /// How far back a wallet's buys of one outcome are summed.
    window_mins: i64,
    /// The wallet's average price must be inside this band.
    min_price: f64,
    max_price: f64,
    /// Furthest above the wallet's average price the ask may be.
    max_chase: f64,
    /// Skip markets that end sooner than this many days from now.
    min_days_to_end: f64,
    /// Wallets polled per tick, in rotation, to bound the request rate.
    wallets_per_tick: usize,
    /// Minutes a bid at the wallet's price rests before it is withdrawn.
    /// Zero takes the ask instead, within `max_chase`.
    rest_mins: i64,
    /// Sell a held outcome when a wallet sells at least `min_usd` of it
    /// within the window. Off, every position is held to resolution.
    copy_exits: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            wallets: Vec::new(),
            min_usd: 200.0,
            window_mins: 30,
            min_price: 0.70,
            max_price: 0.97,
            max_chase: 0.03,
            min_days_to_end: 0.0,
            wallets_per_tick: 20,
            rest_mins: 0,
            copy_exits: false,
        }
    }
}

impl Params {
    fn validate(&self) -> Result<(), String> {
        if self.wallets.is_empty() {
            return Err("params.wallets is empty".into());
        }
        for w in &self.wallets {
            let hex = w.strip_prefix("0x").unwrap_or("");
            if hex.len() != 40 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("params.wallets: '{w}' is not a wallet address"));
            }
        }
        if !self.min_usd.is_finite() || self.min_usd <= 0.0 {
            return Err("params.min_usd must be positive".into());
        }
        if self.window_mins < 1 {
            return Err("params.window_mins must be at least 1".into());
        }
        let band = 0.0 < self.min_price && self.min_price <= self.max_price && self.max_price < 1.0;
        if !band {
            return Err("params.min_price and max_price must satisfy 0 < min ≤ max < 1".into());
        }
        if !self.max_chase.is_finite() || self.max_chase < 0.0 {
            return Err("params.max_chase must be zero or more".into());
        }
        if !self.min_days_to_end.is_finite() || self.min_days_to_end < 0.0 {
            return Err("params.min_days_to_end must be zero or more".into());
        }
        if self.wallets_per_tick == 0 {
            return Err("params.wallets_per_tick must be at least 1".into());
        }
        // A bid that outlived its signal's window is never placed twice.
        if self.rest_mins != 0 && self.rest_mins < self.window_mins {
            return Err("params.rest_mins must be zero, or at least window_mins".into());
        }
        Ok(())
    }
}

/// One wallet's buys, or its sells, of one outcome inside the window, summed.
#[derive(Debug, Clone, PartialEq)]
struct Signal {
    token_id: String,
    condition_id: String,
    event_slug: String,
    outcome: String,
    market: String,
    usd: f64,
    shares: f64,
    fills: usize,
}

impl Signal {
    fn vwap(&self) -> f64 {
        self.usd / self.shares
    }
}

/// One wallet's `fills` on `side` inside the window at `now` (epoch
/// seconds), summed by outcome where they come to `min_usd`, in the order
/// the outcomes first appear.
fn sums(fills: &[Fill], side: Side, now: i64, p: &Params) -> Vec<Signal> {
    let since = now - p.window_mins * 60;
    let mut found: Vec<Signal> = Vec::new();
    for f in fills {
        let fresh = f.timestamp >= since && f.timestamp <= now;
        if f.side != side || !fresh || f.token_id.is_empty() || f.size <= 0.0 {
            continue;
        }
        match found.iter_mut().find(|s| s.token_id == f.token_id) {
            Some(s) => {
                s.usd += f.price * f.size;
                s.shares += f.size;
                s.fills += 1;
            }
            None => found.push(Signal {
                token_id: f.token_id.clone(),
                condition_id: f.condition_id.clone(),
                event_slug: f.event_slug.clone(),
                outcome: f.outcome.clone(),
                market: f.market.clone(),
                usd: f.price * f.size,
                shares: f.size,
                fills: 1,
            }),
        }
    }
    // Sums of cent amounts land a hair off the threshold they equal.
    found.retain(|s| s.usd >= p.min_usd - 1e-9);
    found
}

/// The buy signals in one wallet's `fills`: its large buys at an average
/// price inside the band.
fn signals(fills: &[Fill], now: i64, p: &Params) -> Vec<Signal> {
    let mut found = sums(fills, Side::Buy, now, p);
    found.retain(|s| s.vwap() >= p.min_price - 1e-9 && s.vwap() <= p.max_price + 1e-9);
    found
}

/// Days from `now` until a Gamma end date (RFC 3339, or a bare date read as
/// its midnight UTC). `None` when it can't be read.
pub(super) fn days_to_end(end_date: &str, now: chrono::DateTime<chrono::Utc>) -> Option<f64> {
    let end = chrono::DateTime::parse_from_rfc3339(end_date)
        .map(|d| d.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDate::parse_from_str(end_date, "%Y-%m-%d")
                .map(|d| d.and_time(chrono::NaiveTime::MIN).and_utc())
        })
        .ok()?;
    Some((end - now).num_seconds() as f64 / 86_400.0)
}

struct Follow {
    params: Params,
    /// Index of the next wallet to poll.
    cursor: usize,
    /// Tokens an order was already asked for in this run, or whose market
    /// was ruled out. With the ledger's `entered` set it makes one attempt
    /// per signal, filled or not.
    attempted: HashSet<String>,
    /// Per condition id: the market's end date, for markets found open.
    ends: HashMap<String, Option<String>>,
    /// Tokens whose signal was recorded as skipped in this run: once each,
    /// though the signal is looked at again while it stays in the window.
    skipped: HashSet<String>,
    /// Skipped since the engine last asked.
    pending: Vec<(Intent, String)>,
    /// Tokens a wallet was seen selling in this run (`copy_exits`): sold
    /// once if held, not bid for and not entered.
    exited: HashSet<String>,
}

pub fn construct(params: &toml::Value) -> Result<Box<dyn Strategy>, String> {
    let params: Params = params
        .clone()
        .try_into()
        .map_err(|e| format!("params: {e}"))?;
    params.validate()?;
    Ok(Box::new(Follow {
        params,
        cursor: 0,
        attempted: HashSet::new(),
        ends: HashMap::new(),
        skipped: HashSet::new(),
        pending: Vec::new(),
        exited: HashSet::new(),
    }))
}

impl Follow {
    /// Whether the signal's market is open and far enough from its end.
    /// `Err` is a reason to look again next time, not to give up on it.
    async fn market_ok(&mut self, ctx: &TickContext, s: &Signal) -> Result<bool, String> {
        if !self.ends.contains_key(&s.condition_id) {
            let market = ctx
                .client
                .get_market_by_id(&s.condition_id)
                .await
                .map_err(|e| e.to_string())?;
            match market {
                Some(m) if m.status == MarketStatus::Active => {
                    self.ends.insert(s.condition_id.clone(), m.end_date);
                }
                _ => return Ok(false),
            }
        }
        if self.params.min_days_to_end <= 0.0 {
            return Ok(true);
        }
        // A market that does not say when it ends can't pass a horizon rule.
        Ok(self.ends[&s.condition_id]
            .as_deref()
            .and_then(|end| days_to_end(end, ctx.now))
            .is_some_and(|days| days >= self.params.min_days_to_end))
    }

    /// The order for `s` at the ask: `Ok` if the ask is still close to what
    /// the wallet paid, `Err` with why when it has run past `max_chase`.
    /// `None` when there is no ask or it has left the price band.
    async fn intent(
        &self,
        ctx: &TickContext,
        wallet: &str,
        s: &Signal,
    ) -> Option<Result<Intent, (Intent, String)>> {
        let book = ctx.client.get_order_book(&s.token_id).await.ok()?;
        if self.params.rest_mins > 0 {
            let tick = ctx.client.get_tick_size(&s.token_id).await.unwrap_or(0.01);
            // The wallet's price, down to the market's tick.
            let bid = ((s.vwap() / tick + 1e-9).floor() * tick * 1e6).round() / 1e6;
            if bid < tick - 1e-9 {
                return None;
            }
            let mut intent = self.order(ctx, wallet, s, bid);
            intent.order_type = OrderType::Gtc;
            intent.context["ask"] = serde_json::json!(book.asks.first().map(|l| l.price));
            intent.context["bid"] = serde_json::json!(bid);
            return Some(Ok(intent));
        }
        // The ask itself: a price on the market's tick, and no worse than
        // the chase limit.
        let ask = book.asks.first()?.price;
        let intent = self.order(ctx, wallet, s, ask);
        if ask > s.vwap() + self.params.max_chase + 1e-9 {
            let reason = format!(
                "ask {ask:.3} is {:.1}¢ above the wallet's {:.3}, past the {:.1}¢ chase limit",
                (ask - s.vwap()) * 100.0,
                s.vwap(),
                self.params.max_chase * 100.0
            );
            return Some(Err((intent, reason)));
        }
        // The band holds for our own entry too: an ask that has left it
        // since the wallet bought is a different bet from the one copied.
        if ask < self.params.min_price - 1e-9 || ask > self.params.max_price + 1e-9 {
            return None;
        }
        Some(Ok(intent))
    }

    /// The bids placed on earlier ticks that are still inside `rest_mins`,
    /// asked for again so they stay on the book; an older one is left out,
    /// which withdraws it. Read from the ledger's orders, so a restart
    /// neither drops a bid nor restarts its clock.
    fn standing(&self, ctx: &TickContext) -> Vec<Intent> {
        let since = ctx.now.timestamp() - self.params.rest_mins * 60;
        ctx.resting
            .iter()
            .filter(|o| o.placed > since && !self.exited.contains(&o.token_id))
            .map(|o| Intent {
                token_id: o.token_id.clone(),
                condition_id: o.condition_id.clone(),
                // The engine matches this to the order it stands for by
                // token, side, price and size, and records nothing new.
                event_slug: String::new(),
                outcome: String::new(),
                side: o.side,
                limit_price: o.price,
                size: o.size,
                order_type: OrderType::Gtc,
                label: o.label.clone(),
                context: serde_json::Value::Null,
            })
            .collect()
    }

    /// The sale of the `held` shares of an outcome the wallet is selling, at
    /// the bid. `None` when nobody bids.
    async fn exit(&self, ctx: &TickContext, wallet: &str, s: &Signal, held: f64) -> Option<Intent> {
        let book = ctx.client.get_order_book(&s.token_id).await.ok()?;
        let bid = book.bids.first()?.price;
        Some(Intent {
            token_id: s.token_id.clone(),
            condition_id: s.condition_id.clone(),
            event_slug: s.event_slug.clone(),
            outcome: s.outcome.clone(),
            side: Side::Sell,
            limit_price: bid,
            size: (held * 100.0).round() / 100.0,
            order_type: OrderType::Ioc,
            label: format!("{} — {}", s.market, s.outcome),
            context: serde_json::json!({
                "wallet": wallet,
                "wallet_sold_usd": (s.usd * 100.0).round() / 100.0,
                "wallet_vwap": (s.vwap() * 10_000.0).round() / 10_000.0,
                "wallet_fills": s.fills,
                "bid": bid,
            }),
        })
    }

    /// The order copying `s` at `price`, to be filled at once or not at all.
    fn order(&self, ctx: &TickContext, wallet: &str, s: &Signal, price: f64) -> Intent {
        Intent {
            token_id: s.token_id.clone(),
            condition_id: s.condition_id.clone(),
            event_slug: s.event_slug.clone(),
            outcome: s.outcome.clone(),
            side: Side::Buy,
            limit_price: price,
            size: (ctx.stake_usd / price * 100.0).floor() / 100.0,
            order_type: OrderType::Ioc,
            label: format!("{} — {}", s.market, s.outcome),
            context: serde_json::json!({
                "wallet": wallet,
                "wallet_usd": (s.usd * 100.0).round() / 100.0,
                "wallet_vwap": (s.vwap() * 10_000.0).round() / 10_000.0,
                "wallet_fills": s.fills,
                "ask": price,
            }),
        }
    }
}

impl Strategy for Follow {
    fn evaluate<'a>(
        &'a mut self,
        ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>> {
        Box::pin(async move {
            let n = self.params.wallets.len();
            let polled = self.params.wallets_per_tick.min(n);
            let mut intents = Vec::new();
            let mut failures: Vec<String> = Vec::new();
            for i in 0..polled {
                let wallet = self.params.wallets[(self.cursor + i) % n].clone();
                let fills = match ctx.client.get_fills_for_address(&wallet, 100).await {
                    Ok(fills) => fills,
                    Err(e) => {
                        failures.push(format!("{wallet}: {e}"));
                        continue;
                    }
                };
                if self.params.copy_exits {
                    for s in sums(&fills, Side::Sell, ctx.now.timestamp(), &self.params) {
                        let held = ctx.held.get(&s.token_id).copied().unwrap_or(0.0);
                        if held <= 0.0 {
                            self.exited.insert(s.token_id);
                        } else if !self.exited.contains(&s.token_id) {
                            // Without a bid the sale waits for the next look.
                            if let Some(intent) = self.exit(ctx, &wallet, &s, held).await {
                                self.exited.insert(s.token_id);
                                intents.push(intent);
                            }
                        }
                    }
                }
                for s in signals(&fills, ctx.now.timestamp(), &self.params) {
                    if self.exited.contains(&s.token_id) {
                        continue;
                    }
                    if ctx.entered.contains(&s.token_id)
                        || self.attempted.contains(&s.token_id)
                        || ctx.resting.iter().any(|o| o.token_id == s.token_id)
                    {
                        continue;
                    }
                    match self.market_ok(ctx, &s).await {
                        Ok(true) => {}
                        Ok(false) => {
                            // Closed, or too close to its end: never.
                            self.attempted.insert(s.token_id.clone());
                            continue;
                        }
                        Err(e) => {
                            tracing::warn!("follow: market {} lookup failed: {e}", s.condition_id);
                            continue;
                        }
                    }
                    match self.intent(ctx, &wallet, &s).await {
                        Some(Ok(intent)) => {
                            self.attempted.insert(s.token_id.clone());
                            intents.push(intent);
                        }
                        // Still in the window: tried again next time round.
                        Some(Err(skip)) => {
                            if self.skipped.insert(s.token_id.clone()) {
                                self.pending.push(skip);
                            }
                        }
                        None => {}
                    }
                }
            }
            self.cursor = (self.cursor + polled) % n;
            if failures.len() == polled {
                return Err(format!(
                    "all {polled} wallet lookups failed, first: {}",
                    failures[0]
                ));
            }
            // After the wallets were read: a bid on an outcome one of them
            // has just sold is not asked for again.
            intents.extend(self.standing(ctx));
            Ok(intents)
        })
    }

    fn rejections(&mut self) -> Vec<(Intent, String)> {
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn buy(token: &str, mins_ago: i64, price: f64, size: f64) -> Fill {
        Fill {
            timestamp: NOW - mins_ago * 60,
            market: "Q?".into(),
            outcome: "Yes".into(),
            side: Side::Buy,
            price,
            size,
            token_id: token.into(),
            condition_id: format!("0x{token}"),
            event_slug: "ev".into(),
        }
    }

    fn found(fills: &[Fill]) -> Vec<(String, f64)> {
        signals(fills, NOW, &Params::default())
            .into_iter()
            .map(|s| (s.token_id.clone(), (s.usd * 100.0).round() / 100.0))
            .collect()
    }

    #[test]
    fn buys_of_one_outcome_inside_the_window_are_summed() {
        // $80 + $160 at an average of 0.80.
        let fills = [buy("a", 5, 0.80, 100.0), buy("a", 20, 0.80, 200.0)];
        assert_eq!(found(&fills), [("a".to_string(), 240.0)]);
        let s = &signals(&fills, NOW, &Params::default())[0];
        assert_eq!((s.fills, s.condition_id.as_str()), (2, "0xa"));
        assert!((s.vwap() - 0.80).abs() < 1e-12);
    }

    #[test]
    fn size_window_side_and_price_band_each_filter() {
        // $199.98 is short of $200; $200 is a signal.
        assert!(found(&[buy("a", 1, 0.80, 249.98)]).is_empty());
        assert_eq!(found(&[buy("a", 1, 0.80, 250.0)]).len(), 1);
        // The older half is outside the 30-minute window.
        assert!(found(&[buy("a", 5, 0.80, 150.0), buy("a", 31, 0.80, 150.0)]).is_empty());
        assert_eq!(
            found(&[buy("a", 5, 0.80, 150.0), buy("a", 30, 0.80, 150.0)]).len(),
            1
        );
        // Sells never count.
        let mut sell = buy("a", 1, 0.80, 500.0);
        sell.side = Side::Sell;
        assert!(found(&[sell]).is_empty());
        // The average price must be inside 0.70–0.97, bounds included.
        assert!(found(&[buy("a", 1, 0.69, 1000.0)]).is_empty());
        assert_eq!(found(&[buy("a", 1, 0.70, 1000.0)]).len(), 1);
        assert_eq!(found(&[buy("a", 1, 0.97, 1000.0)]).len(), 1);
        assert!(found(&[buy("a", 1, 0.98, 1000.0)]).is_empty());
        // Outcomes are judged apart.
        let two = [buy("a", 1, 0.80, 300.0), buy("b", 1, 0.80, 100.0)];
        assert_eq!(found(&two), [("a".to_string(), 240.0)]);
    }

    #[test]
    fn days_to_end_reads_timestamps_and_bare_dates() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-12T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(days_to_end("2026-11-15T12:00:00Z", now), Some(3.0));
        assert_eq!(days_to_end("2026-11-13", now), Some(0.5));
        assert_eq!(days_to_end("soon", now), None);
    }

    fn params(toml_text: &str) -> Result<(), String> {
        construct(&toml_text.parse::<toml::Value>().unwrap()).map(|_| ())
    }

    #[test]
    fn params_are_validated_with_the_field_named() {
        let wallet = "wallets = [\"0xf2aa8381a08ec33467fbcdd0843aa31cb8d521fb\"]";
        assert_eq!(params(wallet), Ok(()));
        assert_eq!(params("").unwrap_err(), "params.wallets is empty");
        assert!(params("wallets = [\"rabbit007\"]")
            .unwrap_err()
            .contains("'rabbit007' is not a wallet address"));
        assert!(
            params(&format!("{wallet}\nmin_price = 0.9\nmax_price = 0.8"))
                .unwrap_err()
                .contains("min_price")
        );
        assert!(params(&format!("{wallet}\nmin_usd = 0"))
            .unwrap_err()
            .contains("min_usd"));
        // A bid may not lapse while its signal is still in the window.
        assert_eq!(params(&format!("{wallet}\nrest_mins = 60")), Ok(()));
        assert!(params(&format!("{wallet}\nrest_mins = 10"))
            .unwrap_err()
            .contains("rest_mins"));
        // A typo is an error, not a silently ignored setting.
        assert!(params(&format!("{wallet}\nmin_usdd = 100"))
            .unwrap_err()
            .starts_with("params: "));
    }
}
