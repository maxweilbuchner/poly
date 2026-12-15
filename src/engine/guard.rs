//! The quote guard: watches the markets strategies quote on the market
//! WebSocket and trips a market the moment its price runs at the quotes —
//! a trade, or the midpoint, more than halfway from the anchor to a quote.
//! The run loop wakes on a trip, takes the market's buys off and leaves it
//! alone for a while, rather than learn of the move at its next tick.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use tokio::sync::Notify;

/// The public market channel.
pub const MARKET_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";

/// A market a strategy has quotes in, and where they sit — all in terms of
/// its first outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct Watch {
    pub condition_id: String,
    pub first: String,
    pub second: String,
    /// The price the quotes sit around.
    pub anchor: f64,
    pub bid: f64,
    pub ask: f64,
}

impl Watch {
    /// Why `price` (a trade, or the midpoint) is a danger to the quotes:
    /// it is more than halfway from the anchor to the quote on its side.
    /// A queue can push one quote further out than the other, so each side
    /// has its own halfway mark.
    fn danger(&self, what: &str, price: f64) -> Option<String> {
        let low = (self.anchor + self.bid) / 2.0;
        let high = (self.anchor + self.ask) / 2.0;
        (price < low - 1e-9 || price > high + 1e-9)
            .then(|| format!("{what} at {price:.3}, quoted around {:.3}", self.anchor))
    }

    /// The midpoint of `book` with the quotes in it: on paper they are not
    /// on the exchange's book, live they are and change nothing.
    fn mid(&self, book: &Book) -> Option<f64> {
        let bid = book.bids.keys().max().map(|&p| ticks_to_price(p))?;
        let ask = book.asks.keys().min().map(|&p| ticks_to_price(p))?;
        Some((bid.max(self.bid) + ask.min(self.ask)) / 2.0)
    }
}

/// A trip is not repeated for a market sooner than this.
const QUIET_SECS: i64 = 120;

#[derive(Default)]
struct State {
    /// Watched markets by condition id.
    watches: HashMap<String, Watch>,
    /// Tripped and not yet taken, with the reason.
    trips: HashMap<String, String>,
    /// Markets that tripped, until when they stay quiet.
    quiet: HashMap<String, DateTime<Utc>>,
    /// First-outcome books, by token.
    books: HashMap<String, Book>,
}

/// A book as levels keyed by price in millionths: a WebSocket
/// `price_change` sets one level's size.
#[derive(Debug, Default, Clone)]
struct Book {
    bids: HashMap<i64, f64>,
    asks: HashMap<i64, f64>,
}

fn price_to_ticks(p: f64) -> i64 {
    (p * 1e6).round() as i64
}

fn ticks_to_price(t: i64) -> f64 {
    t as f64 / 1e6
}

/// Handle shared by the run loop and the WebSocket task.
#[derive(Clone, Default)]
pub struct Guard {
    state: Arc<Mutex<State>>,
    notify: Arc<Notify>,
}

#[derive(Deserialize)]
struct Level {
    price: String,
    size: String,
}

#[derive(Deserialize)]
struct Change {
    asset_id: String,
    price: String,
    size: String,
    side: String,
}

/// Any market-channel message; which fields are set depends on its type.
#[derive(Deserialize)]
struct Message {
    #[serde(rename = "event_type", alias = "type")]
    kind: String,
    #[serde(default)]
    asset_id: String,
    #[serde(default)]
    bids: Vec<Level>,
    #[serde(default)]
    asks: Vec<Level>,
    #[serde(default)]
    price_changes: Vec<Change>,
    #[serde(default)]
    price: String,
}

impl Guard {
    /// Replaces the watched markets. A market no longer watched forgets
    /// its trip.
    pub fn set(&self, watches: Vec<Watch>) {
        let mut s = self.state.lock().unwrap();
        s.watches = watches
            .into_iter()
            .map(|w| (w.condition_id.clone(), w))
            .collect();
        let State { watches, trips, .. } = &mut *s;
        trips.retain(|cid, _| watches.contains_key(cid));
    }

    /// The tokens to subscribe to: both outcomes of every watched market.
    fn tokens(&self) -> HashSet<String> {
        let s = self.state.lock().unwrap();
        s.watches
            .values()
            .flat_map(|w| [w.first.clone(), w.second.clone()])
            .collect()
    }

    /// The markets that tripped since the last call, with the reason.
    pub fn take_trips(&self) -> Vec<(String, String)> {
        self.state.lock().unwrap().trips.drain().collect()
    }

    /// Waits until a market trips.
    pub async fn tripped(&self) {
        self.notify.notified().await;
    }

    /// Applies one frame of the market channel, tripping what it endangers.
    fn handle(&self, text: &str, now: DateTime<Utc>) {
        let messages: Vec<Message> = match serde_json::from_str::<Vec<Message>>(text) {
            Ok(v) => v,
            Err(_) => match serde_json::from_str::<Message>(text) {
                Ok(m) => vec![m],
                Err(_) => return,
            },
        };
        let mut s = self.state.lock().unwrap();
        let mut found: Vec<(String, String)> = Vec::new();
        for m in messages {
            match m.kind.as_str() {
                "book" => {
                    let levels = |ls: &[Level]| {
                        ls.iter()
                            .filter_map(|l| {
                                Some((price_to_ticks(l.price.parse().ok()?), l.size.parse().ok()?))
                            })
                            .filter(|&(_, size): &(i64, f64)| size > 0.0)
                            .collect()
                    };
                    let book = Book {
                        bids: levels(&m.bids),
                        asks: levels(&m.asks),
                    };
                    s.books.insert(m.asset_id.clone(), book);
                    found.extend(s.check_mid(&m.asset_id));
                }
                "price_change" => {
                    let mut touched = HashSet::new();
                    for c in &m.price_changes {
                        let (Ok(price), Ok(size)) = (c.price.parse::<f64>(), c.size.parse::<f64>())
                        else {
                            continue;
                        };
                        let book = s.books.entry(c.asset_id.clone()).or_default();
                        let side = if c.side == "BUY" {
                            &mut book.bids
                        } else {
                            &mut book.asks
                        };
                        if size > 0.0 {
                            side.insert(price_to_ticks(price), size);
                        } else {
                            side.remove(&price_to_ticks(price));
                        }
                        touched.insert(c.asset_id.clone());
                    }
                    for token in touched {
                        found.extend(s.check_mid(&token));
                    }
                }
                "last_trade_price" => {
                    let Ok(price) = m.price.parse::<f64>() else {
                        continue;
                    };
                    for w in s.watches.values() {
                        let p = if m.asset_id == w.first {
                            price
                        } else if m.asset_id == w.second {
                            1.0 - price
                        } else {
                            continue;
                        };
                        if let Some(reason) = w.danger("a trade", p) {
                            found.push((w.condition_id.clone(), reason));
                        }
                    }
                }
                _ => {}
            }
        }
        let mut any = false;
        for (cid, reason) in found {
            if s.quiet.get(&cid).is_some_and(|until| *until > now) {
                continue;
            }
            s.quiet
                .insert(cid.clone(), now + chrono::Duration::seconds(QUIET_SECS));
            s.trips.insert(cid, reason);
            any = true;
        }
        if any {
            self.notify.notify_one();
        }
    }

    /// Runs the WebSocket for as long as the process does: subscribed to the
    /// watched markets, reconnecting when they change or the feed drops.
    pub fn spawn(&self, url: String) {
        let guard = self.clone();
        tokio::spawn(async move {
            use futures_util::{SinkExt, StreamExt};
            use tokio_tungstenite::{connect_async, tungstenite::Message as Ws};
            loop {
                let tokens = guard.tokens();
                if tokens.is_empty() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                let Ok(Ok((stream, _))) =
                    tokio::time::timeout(Duration::from_secs(15), connect_async(url.as_str()))
                        .await
                else {
                    tracing::warn!("guard: could not connect to the market feed");
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    continue;
                };
                let (mut write, mut read) = stream.split();
                let ids: Vec<&String> = tokens.iter().collect();
                let subscribe = serde_json::json!({ "assets_ids": ids, "type": "market" });
                if write
                    .send(Ws::Text(subscribe.to_string().into()))
                    .await
                    .is_err()
                {
                    continue;
                }
                guard.state.lock().unwrap().books.clear();
                tracing::debug!("guard: watching {} tokens", tokens.len());
                // Markets come and go with the ticks: a changed set reconnects.
                let mut check = tokio::time::interval(Duration::from_secs(5));
                check.tick().await;
                loop {
                    tokio::select! {
                        msg = tokio::time::timeout(Duration::from_secs(60), read.next()) => {
                            match msg {
                                Ok(Some(Ok(Ws::Text(text)))) => {
                                    tracing::trace!("guard: {text}");
                                    guard.handle(&text, Utc::now());
                                }
                                Ok(Some(Ok(_))) => {}
                                // Closed, failed or silent a minute: connect again.
                                _ => break,
                            }
                        }
                        _ = check.tick() => {
                            if guard.tokens() != tokens {
                                break;
                            }
                            if write.send(Ws::Text("PING".into())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        });
    }
}

impl State {
    /// Trips the watched market whose first outcome is `token` when its
    /// midpoint has run at the quotes.
    fn check_mid(&self, token: &str) -> Option<(String, String)> {
        let w = self.watches.values().find(|w| w.first == token)?;
        let mid = w.mid(self.books.get(token)?)?;
        w.danger("the midpoint", mid)
            .map(|reason| (w.condition_id.clone(), reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch() -> Watch {
        Watch {
            condition_id: "m1".into(),
            first: "yes".into(),
            second: "no".into(),
            anchor: 0.50,
            bid: 0.47,
            ask: 0.53,
        }
    }

    fn guard() -> Guard {
        let g = Guard::default();
        g.set(vec![watch()]);
        g
    }

    fn trade(token: &str, price: f64) -> String {
        serde_json::json!({
            "event_type": "last_trade_price", "asset_id": token, "market": "m1",
            "price": price.to_string(), "size": "10", "side": "SELL", "timestamp": "1",
        })
        .to_string()
    }

    #[test]
    fn a_trade_more_than_halfway_to_a_quote_trips_the_market() {
        let g = guard();
        let now = Utc::now();
        // Halfway is 1.5¢: 0.49 is not past it, 0.48 is.
        g.handle(&trade("yes", 0.49), now);
        assert!(g.take_trips().is_empty());
        g.handle(&trade("yes", 0.48), now);
        let trips = g.take_trips();
        assert_eq!(trips.len(), 1);
        assert!(trips[0].1.contains("a trade at 0.480"), "{trips:?}");
        // A print on the other outcome counts at one minus its price.
        let g = guard();
        g.handle(&trade("no", 0.45), now);
        assert_eq!(g.take_trips().len(), 1);
    }

    #[test]
    fn each_side_trips_halfway_to_its_own_quote() {
        // A queue pushed the bid out: 4¢ under the anchor, the ask 1¢ over.
        let g = Guard::default();
        g.set(vec![Watch {
            anchor: 0.84,
            bid: 0.80,
            ask: 0.85,
            ..watch()
        }]);
        for (price, trips) in [(0.825, false), (0.815, true), (0.844, false), (0.846, true)] {
            g.state.lock().unwrap().quiet.clear();
            g.handle(&trade("yes", price), Utc::now());
            assert_eq!(!g.take_trips().is_empty(), trips, "a trade at {price}");
        }
    }

    #[test]
    fn a_tripped_market_stays_quiet_for_a_while() {
        let g = guard();
        let now = Utc::now();
        g.handle(&trade("yes", 0.40), now);
        assert_eq!(g.take_trips().len(), 1);
        g.handle(&trade("yes", 0.40), now + chrono::Duration::seconds(30));
        assert!(g.take_trips().is_empty());
        g.handle(
            &trade("yes", 0.40),
            now + chrono::Duration::seconds(QUIET_SECS + 1),
        );
        assert_eq!(g.take_trips().len(), 1);
    }

    #[test]
    fn the_midpoint_counts_the_quotes_and_follows_price_changes() {
        let g = guard();
        let now = Utc::now();
        // Wide book: the quotes are the best bid and ask, the mid 0.50.
        let book = serde_json::json!({
            "event_type": "book", "asset_id": "yes",
            "bids": [{ "price": "0.30", "size": "100" }],
            "asks": [{ "price": "0.70", "size": "100" }],
        });
        g.handle(&book.to_string(), now);
        assert!(g.take_trips().is_empty());
        // Someone bids 0.52 under the 0.53 ask: the mid is 0.525.
        let change = serde_json::json!({
            "event_type": "price_change", "market": "m1",
            "price_changes": [{ "asset_id": "yes", "price": "0.52", "size": "50", "side": "BUY" }],
        });
        g.handle(&change.to_string(), now);
        let trips = g.take_trips();
        assert_eq!(trips.len(), 1);
        assert!(trips[0].1.contains("the midpoint at 0.525"), "{trips:?}");
    }

    #[test]
    fn markets_no_longer_watched_forget_their_trips() {
        let g = guard();
        g.handle(&trade("yes", 0.40), Utc::now());
        g.set(Vec::new());
        assert!(g.take_trips().is_empty());
        assert!(g.tokens().is_empty());
    }
}
