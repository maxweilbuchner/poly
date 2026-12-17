//! Where a strategy quoting live for liquidity rewards stands: what it
//! quotes and what that earns, what keeps it from quoting, what it holds,
//! and how each UTC day went. Read from the ledger, so every reward here is
//! the strategy's estimate; what was paid is the wallet's to say
//! (`PolyClient::get_rewards_paid`).

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::engine::broker::LIVE_REST_SECS;
use crate::engine::{ledger, Mode, BROKEN_PAIR_MINS, GUARD_PAUSE_MINS};
use crate::engine::{GUARD_TRIPPED, NOT_QUOTED, PAIR_REFUSED};
use crate::types::Side;

/// UTC days listed, today included.
const DAYS: i64 = 8;
/// A reading of what a market earns is its rate now for this long: a few
/// ticks of the engine.
const RATE_SECS: i64 = 180;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LiveRewards {
    /// The markets it quotes, the first placed first: with a buy on the
    /// book, or one-sided, with shares it offers back and earns on.
    pub quoting: Vec<QuotedNow>,
    /// The cash its buys on the book have spoken for.
    pub committed: f64,
    /// When it last quoted, while it does not.
    pub idle_since: Option<DateTime<Utc>>,
    /// The last thing it had to say, or that took its orders off the book.
    pub note: Option<Reason>,
    /// The last order it was refused, unless that market has taken one since.
    pub refused: Option<Reason>,
    pub held: Vec<Held>,
    /// Losses on shares sold in markets that have not resolved: they count
    /// against the strategy's limits until those do.
    pub unsettled_loss: f64,
    /// Buys filled so far, and those whose shares are all sold or settled.
    pub fills: u64,
    pub closed_fills: u64,
    /// P&L of every share sold or settled, against its average cost.
    pub pnl: f64,
    /// Today first.
    pub days: Vec<RewardDay>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuotedNow {
    pub condition_id: String,
    pub question: String,
    /// What it earns a day at the latest reading, and how the strategy
    /// arrived at that. `None` while no share of the pool is reported.
    pub per_day: Option<f64>,
    pub note: Option<String>,
    /// When its orders leave the exchange if nothing renews them.
    pub expires: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reason {
    pub at: DateTime<Utc>,
    pub text: String,
    /// The question of the market a refused order was for.
    pub question: Option<String>,
    /// When the engine lets it quote that market again, while it does not.
    pub again: Option<DateTime<Utc>>,
}

/// Shares of one token it has not sold.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Held {
    pub token_id: String,
    pub condition_id: String,
    pub question: String,
    pub outcome: String,
    pub shares: f64,
    /// What a share cost on average.
    pub cost: f64,
    /// The price they are offered at, if they are.
    pub offered: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RewardDay {
    pub day: NaiveDate,
    /// Rewards estimated for the day, and for the day up to this time of it.
    pub estimated: f64,
    pub by_now: f64,
    /// The part of the day — of what has passed of it, today — with a buy
    /// on the book, from 0 to 1.
    pub quoted: f64,
    /// Buys filled, and P&L of the shares sold or settled, that day.
    pub fills: u64,
    pub pnl: f64,
}

/// [`LiveRewards`] for `strategy` at `now`.
pub fn read(
    conn: &Connection,
    strategy: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<LiveRewards> {
    let mut out = LiveRewards::default();
    let today = now.date_naive();
    let first = ledger::first_accrual_day(conn, strategy, Mode::Live)?
        .and_then(|day| day.parse().ok())
        .unwrap_or(today)
        .clamp(today - Duration::days(DAYS - 1), today);
    let spans = buy_spans(conn, strategy, midnight(first), now)?;
    let accrued = accrued(conn, strategy, first)?;
    let rate_of = |market: &str| {
        accrued
            .iter()
            .filter(|a| a.condition_id == market)
            .filter_map(|a| a.rate.map(|(per_day, at)| (at, per_day, &a.note)))
            .max_by_key(|(at, ..)| *at)
            .filter(|(at, ..)| now - *at <= Duration::seconds(RATE_SECS))
    };

    // What rests now.
    let mut offers: HashMap<String, f64> = HashMap::new();
    for order in ledger::open_resting(conn, strategy, Mode::Live)? {
        let expires = order.placed + LIVE_REST_SECS as i64;
        if expires <= now.timestamp() {
            continue;
        }
        let rate = rate_of(&order.condition_id);
        if order.side == Side::Buy {
            out.committed += order.price * order.remaining();
        } else {
            offers.insert(order.token_id, order.price);
            // Shares on offer are a side of the quote only where they earn.
            // In a market it has left they just wait for a buyer.
            if rate.is_none_or(|(at, ..)| at.timestamp() <= order.placed) {
                continue;
            }
        }
        let expires = DateTime::from_timestamp(expires, 0).unwrap_or(now);
        match out
            .quoting
            .iter_mut()
            .find(|q| q.condition_id == order.condition_id)
        {
            Some(q) => q.expires = q.expires.max(expires),
            None => out.quoting.push(QuotedNow {
                question: question(&order.label),
                condition_id: order.condition_id,
                per_day: rate.map(|(_, per_day, _)| per_day),
                note: rate.map(|(.., note)| note.clone()),
                expires,
            }),
        }
    }
    if out.quoting.is_empty() {
        let bid = spans.iter().map(|s| s.to).max();
        let earned = accrued.iter().filter_map(|a| a.rate).map(|(_, at)| at);
        out.idle_since = bid
            .and_then(|at| DateTime::from_timestamp(at, 0))
            .max(earned.max());
    }
    out.note = last_word(conn, strategy, &spans)?;
    out.refused = last_refusal(conn, strategy, &spans, now)?;

    let by_day = book_fills(conn, strategy, &offers, &mut out)?;
    out.days = days(first, &accrued, &spans, &by_day, now);
    Ok(out)
}

/// What one market is estimated to have earned in one UTC day.
struct Accrued {
    day: String,
    condition_id: String,
    usd: f64,
    /// How the strategy arrived at what it earns.
    note: String,
    /// What it earned a day at the latest reading, and when that was.
    rate: Option<(f64, DateTime<Utc>)>,
}

/// The live accruals of `strategy` since the UTC day `first`.
fn accrued(conn: &Connection, strategy: &str, first: NaiveDate) -> rusqlite::Result<Vec<Accrued>> {
    let mut stmt = conn.prepare(
        "SELECT day, condition_id, usd, note, per_day, per_day_at FROM accruals
         WHERE strategy = ?1 AND mode = ?2 AND day >= ?3",
    )?;
    let rows = stmt.query_map(
        params![strategy, Mode::Live.as_str(), first.to_string()],
        |r| {
            let at: Option<String> = r.get(5)?;
            Ok(Accrued {
                day: r.get(0)?,
                condition_id: r.get(1)?,
                usd: r.get(2)?,
                note: r.get(3)?,
                rate: r.get::<_, Option<f64>>(4)?.zip(at.map(|at| time(&at))),
            })
        },
    )?;
    rows.collect()
}

/// Time a buy was on the book in one market, in epoch seconds, and what took
/// it off again.
struct Span {
    condition_id: String,
    from: i64,
    to: i64,
    closed: Option<Reason>,
}

/// The live buys of `strategy` on the book since `from`, by time placed. A
/// buy left the exchange an hour after it was placed at the latest — it
/// expires there — however late the ledger noticed.
fn buy_spans(
    conn: &Connection,
    strategy: &str,
    from: i64,
    now: DateTime<Utc>,
) -> rusqlite::Result<Vec<Span>> {
    let rest = LIVE_REST_SECS as i64;
    let since = DateTime::from_timestamp(from - rest, 0).unwrap_or_default();
    let mut stmt = conn.prepare(
        "SELECT r.condition_id, r.ts, r.closed_at, i.reason
         FROM resting r JOIN intents i ON i.id = r.intent_id
         WHERE r.strategy = ?1 AND r.ts >= ?2 AND r.mode = ?3 AND r.side = 'BUY'
         ORDER BY r.ts",
    )?;
    let rows = stmt.query_map(
        params![strategy, since.to_rfc3339(), Mode::Live.as_str()],
        |r| {
            let from = time(&r.get::<_, String>(1)?).timestamp();
            let closed_at = r.get::<_, Option<String>>(2)?.map(|ts| time(&ts));
            let to = closed_at.unwrap_or(now).timestamp();
            let reason: Option<String> = r.get(3)?;
            Ok(Span {
                condition_id: r.get(0)?,
                from,
                to: to.min(from + rest).min(now.timestamp()),
                closed: closed_at.zip(reason).map(|(at, text)| Reason {
                    again: pause_mins(&text).and_then(|mins| after(at, mins, now)),
                    at,
                    text,
                    question: None,
                }),
            })
        },
    )?;
    rows.collect()
}

/// How long the engine keeps buys out of a market after it took one off for
/// `reason`.
fn pause_mins(reason: &str) -> Option<i64> {
    match reason {
        PAIR_REFUSED => Some(BROKEN_PAIR_MINS),
        _ => reason
            .starts_with(GUARD_TRIPPED)
            .then_some(GUARD_PAUSE_MINS),
    }
}

/// The time `mins` after `at`, if that is still to come.
fn after(at: DateTime<Utc>, mins: i64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    Some(at + Duration::minutes(mins)).filter(|at| *at > now)
}

/// Seconds between `from` and `to` that `spans`, in order, cover together.
fn covered<'a>(spans: impl Iterator<Item = &'a Span>, from: i64, to: i64) -> i64 {
    let (mut secs, mut end) = (0, from);
    for s in spans {
        let until = s.to.min(to);
        if until > s.from.max(end) {
            secs += until - s.from.max(end);
            end = until;
        }
    }
    secs
}

/// The last thing `strategy` had to say, or that took one of its buys off
/// the book, whichever came later. That a buy was no longer quoted, or its
/// pair refused, says nothing: the cause is in the note, or the refusal.
fn last_word(
    conn: &Connection,
    strategy: &str,
    spans: &[Span],
) -> rusqlite::Result<Option<Reason>> {
    let note = ledger::last_note(conn, strategy)?.map(|(ts, text)| Reason {
        at: time(&ts),
        text,
        question: None,
        again: None,
    });
    let closed = spans.iter().filter_map(|s| s.closed.clone());
    Ok(closed
        .filter(|r| r.text != NOT_QUOTED && r.text != PAIR_REFUSED)
        .chain(note)
        .max_by_key(|r| r.at))
}

/// The last order `strategy` was refused in the last day, unless one has
/// gone on the book in that market since — and stayed: not one taken off
/// again because its pair was refused. It asks again at the next tick, but
/// after a broken pair or a refused sell only once the market's pause ends.
fn last_refusal(
    conn: &Connection,
    strategy: &str,
    spans: &[Span],
    now: DateTime<Utc>,
) -> rusqlite::Result<Option<Reason>> {
    conn.query_row(
        "SELECT ts, reason, label, condition_id, side FROM (
             SELECT * FROM intents
             WHERE strategy = ?1 AND ts >= ?2 AND mode = ?3 AND status = ?4
             ORDER BY ts DESC LIMIT 1) AS last
         WHERE NOT EXISTS (
             SELECT 1 FROM resting r JOIN intents i ON i.id = r.intent_id
             WHERE r.strategy = ?1 AND r.ts > last.ts AND r.mode = ?3
               AND r.condition_id = last.condition_id AND i.reason IS NOT ?5)",
        params![
            strategy,
            (now - Duration::days(1)).to_rfc3339(),
            Mode::Live.as_str(),
            ledger::IntentStatus::Rejected.as_str(),
            PAIR_REFUSED,
        ],
        |r| {
            let at = time(&r.get::<_, String>(0)?);
            let market: String = r.get(3)?;
            let again = if r.get::<_, String>(4)? == "SELL" {
                after(at, BROKEN_PAIR_MINS, now)
            } else {
                let here = spans.iter().filter(|s| s.condition_id == market);
                here.filter_map(|s| s.closed.as_ref()?.again).max()
            };
            Ok(Reason {
                at,
                text: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                question: Some(question(&r.get::<_, String>(2)?)),
                again,
            })
        },
    )
    .optional()
}

/// One token's fills so far.
#[derive(Default)]
struct Book {
    condition_id: String,
    label: String,
    outcome: String,
    shares: f64,
    /// What the shares held cost, and the cash not got back over all fills.
    cost: f64,
    cash_out: f64,
    /// P&L of its sells, and — once its market has resolved — when, and
    /// what all its fills came to.
    sold_pnl: f64,
    settled: Option<(NaiveDate, f64)>,
    /// Buys whose shares are still held.
    buys: HashSet<i64>,
}

/// Walks the strategy's live fills: what is held, offered at `offers`, and
/// what the rest came to, in `out`. Returns the buys filled and the P&L of
/// each day: a sell's on the day it filled, the rest on the day the market
/// was settled.
fn book_fills(
    conn: &Connection,
    strategy: &str,
    offers: &HashMap<String, f64>,
    out: &mut LiveRewards,
) -> rusqlite::Result<BTreeMap<NaiveDate, (u64, f64)>> {
    let mut by_day: BTreeMap<NaiveDate, (u64, f64)> = BTreeMap::new();
    let mut books: BTreeMap<String, Book> = BTreeMap::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut stmt = conn.prepare(
        "SELECT token_id, condition_id, label, outcome, side, price, size, fee, ts, intent_id,
                settled_at, pnl
         FROM fills WHERE strategy = ?1 AND mode = ?2 ORDER BY ts, id",
    )?;
    let mut rows = stmt.query(params![strategy, Mode::Live.as_str()])?;
    while let Some(r) = rows.next()? {
        let book = books.entry(r.get(0)?).or_default();
        (book.condition_id, book.label, book.outcome) = (r.get(1)?, r.get(2)?, r.get(3)?);
        let (price, size, fee): (f64, f64, f64) = (r.get(5)?, r.get(6)?, r.get(7)?);
        let day = by_day
            .entry(time(&r.get::<_, String>(8)?).date_naive())
            .or_default();
        if r.get::<_, String>(4)? == "BUY" {
            let intent: i64 = r.get(9)?;
            // An order that fills in parts is one fill, on its first day.
            if seen.insert(intent) {
                out.fills += 1;
                day.0 += 1;
            }
            book.buys.insert(intent);
            book.shares += size;
            book.cost += price * size + fee;
            book.cash_out += price * size + fee;
        } else {
            let mut basis = book.cost * (size / book.shares.max(size));
            book.shares -= size;
            // What is left of a sold-out position is rounding.
            if book.shares < ledger::SOLD_OUT_SHARES {
                basis = book.cost;
                book.shares = 0.0;
                out.closed_fills += book.buys.drain().count() as u64;
            }
            book.cost -= basis;
            book.cash_out -= price * size - fee;
            let pnl = price * size - fee - basis;
            book.sold_pnl += pnl;
            day.1 += pnl;
        }
        if let Some(settled) = r.get::<_, Option<String>>(10)? {
            let pnl = book.settled.map_or(0.0, |(_, pnl)| pnl);
            let all = pnl + r.get::<_, Option<f64>>(11)?.unwrap_or(0.0);
            book.settled = Some((time(&settled).date_naive(), all));
        }
    }
    for (token_id, book) in books {
        if let Some((day, pnl)) = book.settled {
            by_day.entry(day).or_default().1 += pnl - book.sold_pnl;
            out.closed_fills += book.buys.len() as u64;
            continue;
        }
        out.unsettled_loss += book.cash_out.max(0.0) - book.cost;
        if book.shares > 0.0 {
            out.held.push(Held {
                offered: offers.get(&token_id).copied(),
                token_id,
                condition_id: book.condition_id,
                question: question(&book.label),
                outcome: book.outcome,
                shares: book.shares,
                cost: book.cost / book.shares,
            });
        }
    }
    out.pnl = by_day.values().map(|(_, pnl)| pnl).sum();
    Ok(by_day)
}

/// The days since `first`, today first. How much of a past day's estimate
/// had been earned by this time of it is not on record: each market's is
/// spread over the time it was quoted that day.
fn days(
    first: NaiveDate,
    accrued: &[Accrued],
    spans: &[Span],
    fills: &BTreeMap<NaiveDate, (u64, f64)>,
    now: DateTime<Utc>,
) -> Vec<RewardDay> {
    let today = now.date_naive();
    let into_day = now.timestamp() - midnight(today);
    let mut days = Vec::new();
    let mut day = today;
    while day >= first {
        let from = midnight(day);
        let to = (from + 86_400).min(now.timestamp());
        let (mut estimated, mut by_now) = (0.0, 0.0);
        let name = day.to_string();
        for a in accrued.iter().filter(|a| a.day == name) {
            let bids = || spans.iter().filter(|s| s.condition_id == a.condition_id);
            estimated += a.usd;
            by_now += match covered(bids(), from, to) {
                0 => a.usd,
                whole => a.usd * covered(bids(), from, from + into_day) as f64 / whole as f64,
            };
        }
        let (fills, pnl) = fills.get(&day).copied().unwrap_or_default();
        days.push(RewardDay {
            day,
            estimated,
            by_now,
            quoted: covered(spans.iter(), from, to) as f64 / (to - from).max(1) as f64,
            fills,
            pnl,
        });
        day -= Duration::days(1);
    }
    days
}

/// An order is labelled "question — outcome".
fn question(label: &str) -> String {
    label
        .rsplit_once(" — ")
        .map_or(label, |(question, _)| question)
        .to_string()
}

/// A time the ledger wrote.
fn time(ts: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(ts).map_or(DateTime::UNIX_EPOCH, |at| at.with_timezone(&Utc))
}

fn midnight(day: NaiveDate) -> i64 {
    day.and_time(NaiveTime::MIN).and_utc().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::IntentStatus;
    use crate::engine::strategy::{Accrual, Intent};
    use crate::types::OrderType;

    fn at(ts: &str) -> DateTime<Utc> {
        format!("2026-12-{ts}Z").parse().unwrap()
    }

    /// 6 hours into 2026-12-17.
    fn now() -> DateTime<Utc> {
        at("17T06:00:00")
    }

    struct Books {
        conn: Connection,
        _dir: tempfile::TempDir,
    }

    impl Books {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
            Self { conn, _dir: dir }
        }

        fn read(&self) -> LiveRewards {
            read(&self.conn, "pilot", now()).unwrap()
        }

        fn intent(market: &str, outcome: &str, side: Side, price: f64) -> Intent {
            Intent {
                token_id: format!("{market}-{outcome}"),
                condition_id: market.into(),
                event_slug: market.into(),
                outcome: outcome.into(),
                side,
                limit_price: price,
                size: 20.0,
                order_type: OrderType::Gtc,
                label: format!("Will {market} — or not? — {outcome}"),
                context: serde_json::Value::Null,
            }
        }

        /// 20 shares of `market` on the book since `from`. Returns the id of
        /// its order there.
        fn rest(&self, market: &str, outcome: &str, side: Side, price: f64, from: &str) -> i64 {
            let intent = Self::intent(market, outcome, side, price);
            let (live, resting) = (Mode::Live, IntentStatus::Resting);
            let id =
                ledger::record_intent(&self.conn, "pilot", live, &intent, at(from), resting, None);
            let id = id.unwrap();
            ledger::insert_resting(&self.conn, id, "pilot", live, &intent, at(from), 0.0, None)
                .unwrap();
            self.conn.last_insert_rowid()
        }

        fn buy(&self, market: &str, from: &str) -> i64 {
            self.rest(market, "Yes", Side::Buy, 0.4, from)
        }

        fn cancel(&mut self, order: i64, to: &str, reason: &str) {
            ledger::cancel_resting(&mut self.conn, order, reason, at(to)).unwrap();
        }

        fn fill(&mut self, order: i64, size: f64, ts: &str) {
            ledger::fill_resting(&mut self.conn, order, size, 0, at(ts)).unwrap();
        }

        fn refuse(&self, market: &str, side: Side, ts: &str, reason: &str) {
            let intent = Self::intent(market, "Yes", side, 0.4);
            let (live, refused) = (Mode::Live, IntentStatus::Rejected);
            let why = Some(reason);
            ledger::record_intent(&self.conn, "pilot", live, &intent, at(ts), refused, why)
                .unwrap();
        }

        fn accrue(&self, market: &str, usd: f64, since: Option<&str>, ts: &str) {
            let accrual = Accrual {
                condition_id: market.into(),
                usd,
                note: format!("{usd} on {ts}"),
            };
            let since = since.map(at);
            let live = Mode::Live;
            ledger::record_accruals(&self.conn, "pilot", live, &[accrual], since, at(ts)).unwrap();
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_day_is_quoted_while_a_buy_is_on_the_book() {
        let mut b = Books::new();
        b.accrue("a", 0.6, None, "16T01:00:00");
        b.accrue("b", 0.3, None, "16T21:00:00");
        // Two markets from 02:00, the second half an hour longer; then one
        // whose order left the exchange after its hour, though the books
        // noticed only at 12:00.
        let (a, also) = (b.buy("a", "16T02:00:00"), b.buy("b", "16T02:00:00"));
        b.cancel(a, "16T02:30:00", NOT_QUOTED);
        b.cancel(also, "16T03:00:00", NOT_QUOTED);
        let expired = b.buy("a", "16T08:00:00");
        b.cancel(expired, "16T12:00:00", "expired on the exchange");
        // Shares on offer are not a buy.
        b.rest("a", "Yes", Side::Sell, 0.5, "16T14:00:00");
        // Over midnight, and on the book now.
        let over = b.buy("a", "16T23:30:00");
        b.cancel(over, "17T00:15:00", NOT_QUOTED);
        b.buy("a", "17T05:15:00");

        let days = b.read().days;
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].day.to_string(), "2026-12-17");
        assert!(close(days[0].quoted, 1.0 / 6.0), "{days:?}");
        assert!(close(days[1].quoted, 2.5 / 24.0), "{days:?}");
        // By 06:00 `a` had been quoted for half an hour of its two hours
        // that day, `b` for all of its hour.
        assert!(close(days[1].estimated, 0.9), "{days:?}");
        assert!(close(days[1].by_now, 0.6 / 4.0 + 0.3), "{days:?}");
    }

    #[test]
    fn at_most_eight_days_are_listed_and_none_before_the_first() {
        let b = Books::new();
        assert_eq!(b.read().days.len(), 1, "today, before anything accrued");
        b.accrue("a", 0.5, None, "15T12:00:00");
        let days = b.read().days;
        assert_eq!(days.len(), 3, "a day without rewards is listed too");
        assert!(close(days[1].estimated, 0.0));
        b.accrue("a", 0.5, None, "01T12:00:00");
        assert_eq!(b.read().days.len(), 8);
    }

    #[test]
    fn a_market_on_the_book_is_quoted_at_its_latest_rate() {
        let b = Books::new();
        b.buy("a", "17T05:30:00");
        b.rest("a", "No", Side::Buy, 0.5, "17T05:40:00");
        b.buy("gone", "17T04:30:00");
        // A minute's accrual is a 1440th of a day's. One over a longer gap
        // is not read as a rate, and leaves the last one standing.
        b.accrue("a", 0.002, Some("17T05:57:00"), "17T05:58:00");
        b.accrue("a", 0.004, Some("17T05:50:00"), "17T05:59:00");

        let now = b.read();
        assert_eq!(now.quoting.len(), 1, "an order older than an hour is gone");
        assert!(close(now.committed, 20.0 * 0.9), "{now:?}");
        let a = &now.quoting[0];
        assert_eq!(a.question, "Will a — or not?");
        assert!(close(a.per_day.unwrap(), 2.88), "{a:?}");
        assert_eq!(a.note.as_deref(), Some("0.004 on 17T05:59:00"));
        assert_eq!(a.expires, at("17T06:40:00"));
        assert_eq!(now.idle_since, None);

        // Three minutes without a reading: it is not known to earn.
        let later = read(&b.conn, "pilot", at("17T06:01:01")).unwrap();
        assert_eq!(
            (later.quoting[0].per_day, &later.quoting[0].note),
            (None, &None)
        );

        // The guard can wake the engine seconds after a tick.
        b.accrue("a", 0.001, Some("17T05:59:00"), "17T05:59:02.5");
        assert!(close(b.read().quoting[0].per_day.unwrap(), 34.56));
    }

    #[test]
    fn shares_offered_back_quote_one_side_only_where_they_earn() {
        let mut b = Books::new();
        let bid = b.buy("a", "17T05:00:00");
        b.fill(bid, 20.0, "17T05:30:00");
        b.rest("a", "Yes", Side::Sell, 0.4, "17T05:31:00");
        // What it earned up to the fill says nothing about the sell.
        b.accrue("a", 0.002, Some("17T05:30:00"), "17T05:31:00");
        let at_the_fill = read(&b.conn, "pilot", at("17T05:31:30")).unwrap();
        assert!(at_the_fill.quoting.is_empty(), "{at_the_fill:?}");
        assert_eq!(at_the_fill.held[0].offered, Some(0.4));

        b.accrue("a", 0.001, Some("17T05:58:00"), "17T05:59:00");
        let quoted = b.read();
        assert_eq!(quoted.quoting.len(), 1, "{quoted:?}");
        assert!(close(quoted.quoting[0].per_day.unwrap(), 1.44));
        assert!(close(quoted.committed, 0.0), "a sell ties up no cash");

        // Left, the market no longer earns: it last quoted at that reading.
        let left = read(&b.conn, "pilot", at("17T06:10:00")).unwrap();
        assert!(left.quoting.is_empty());
        assert_eq!(left.idle_since, Some(at("17T05:59:00")));
        assert_eq!(left.held[0].offered, Some(0.4));
    }

    #[test]
    fn with_nothing_on_the_book_the_last_word_says_why() {
        let mut b = Books::new();
        let idle = |b: &Books| {
            let now = b.read();
            assert!(now.quoting.is_empty());
            (now.idle_since, now.note.map(|n| n.text))
        };
        assert_eq!(idle(&b), (None, None));

        // That it is no longer quoted is no cause; the note has it.
        let first = b.buy("a", "17T01:00:00");
        b.cancel(first, "17T01:30:00", NOT_QUOTED);
        let since = Some(at("17T01:30:00"));
        assert_eq!(idle(&b), (since, None));
        ledger::set_note(&b.conn, "pilot", "leaving a", at("17T01:30:00")).unwrap();
        assert_eq!(idle(&b), (since, Some("leaving a".into())));

        // What the guard pulled last counts, whichever was placed last.
        let (pulled, short) = (b.buy("a", "17T02:00:00"), b.buy("b", "17T02:10:00"));
        b.cancel(short, "17T02:20:00", NOT_QUOTED);
        b.cancel(pulled, "17T02:30:00", "guard: a trade at 0.140");
        let guard = Some("guard: a trade at 0.140".to_string());
        assert_eq!(idle(&b), (Some(at("17T02:30:00")), guard));
        ledger::set_note(&b.conn, "pilot", "no market qualifies", at("17T02:40:00")).unwrap();
        assert_eq!(idle(&b).1.as_deref(), Some("no market qualifies"));
    }

    #[test]
    fn a_market_paused_says_until_when() {
        let mut b = Books::new();
        let pulled = b.buy("a", "17T05:00:00");
        b.cancel(pulled, "17T05:59:00", "guard: a trade at 0.140");
        assert_eq!(b.read().note.unwrap().again, Some(at("17T06:01:00")));
        let later = read(&b.conn, "pilot", at("17T06:01:00")).unwrap();
        assert_eq!(later.note.unwrap().again, None, "it is over");

        // One side refused, its market is left alone for half an hour; both,
        // it asks again at the next tick.
        let again = |b: &Books| b.read().refused.unwrap().again;
        b.refuse("b", Side::Buy, "17T05:50:00", "no balance");
        assert_eq!(again(&b), None);
        let lone = b.buy("b", "17T05:50:01");
        b.cancel(lone, "17T05:50:02", PAIR_REFUSED);
        assert_eq!(again(&b), Some(at("17T06:20:02")));
        b.refuse("a", Side::Sell, "17T05:55:00", "no balance");
        assert_eq!(again(&b), Some(at("17T06:25:00")));
    }

    #[test]
    fn a_refusal_stands_until_an_order_rests_in_its_market() {
        let mut b = Books::new();
        let refused = |b: &Books| b.read().refused.map(|r| (r.text, r.question.unwrap()));
        b.refuse("a", Side::Buy, "16T05:00:00", "long ago");
        assert_eq!(refused(&b), None);

        b.refuse("a", Side::Buy, "17T03:00:00", "over the cap");
        let standing = Some(("over the cap".to_string(), "Will a — or not?".to_string()));
        assert_eq!(refused(&b), standing);
        // Neither another market's order ends it, nor one taken off again
        // because the other side was refused.
        b.buy("b", "17T03:30:00");
        let broken = b.buy("a", "17T03:30:00");
        b.cancel(broken, "17T03:30:01", PAIR_REFUSED);
        assert_eq!(refused(&b), standing);
        b.rest("a", "Yes", Side::Sell, 0.5, "17T04:00:00");
        assert_eq!(refused(&b), None);
    }

    #[test]
    fn fills_count_on_the_day_they_cost() {
        let mut b = Books::new();
        b.accrue("a", 0.5, None, "15T12:00:00");
        // Bought in two parts, half sold at a loss the next day.
        let bid = b.buy("a", "15T10:00:00");
        b.fill(bid, 5.0, "15T10:05:00");
        b.fill(bid, 15.0, "15T10:06:00");
        let ask = b.rest("a", "Yes", Side::Sell, 0.35, "16T10:00:00");
        b.fill(ask, 10.0, "16T10:30:00");
        // Bought and lost when the market resolved.
        let bid = b.buy("b", "15T11:00:00");
        b.fill(bid, 20.0, "15T11:30:00");
        ledger::settle(&b.conn, "b", "No", at("17T02:00:00")).unwrap();

        b.rest("a", "Yes", Side::Sell, 0.38, "17T05:30:00");
        let now = b.read();
        let day = |n: usize| (now.days[n].fills, now.days[n].pnl);
        assert_eq!(now.days.len(), 3);
        assert_eq!(day(2), (2, 0.0), "two orders filled, nothing sold");
        assert!(day(1).0 == 0 && close(day(1).1, -0.5), "{:?}", now.days);
        assert!(day(0).0 == 0 && close(day(0).1, -8.0), "{:?}", now.days);
        assert_eq!((now.fills, now.closed_fills), (2, 1));
        assert!(close(now.pnl, -8.5));

        let held = &now.held[0];
        assert_eq!((now.held.len(), held.outcome.as_str()), (1, "Yes"));
        assert!(
            close(held.shares, 10.0) && close(held.cost, 0.4),
            "{held:?}"
        );
        assert_eq!(held.offered, Some(0.38));

        // Sold out, its loss still counts against the limits: the market
        // has not resolved.
        assert!(close(now.unsettled_loss, 0.5), "{now:?}");
        let ask = b.rest("a", "Yes", Side::Sell, 0.3, "17T05:40:00");
        b.fill(ask, 10.0, "17T05:50:00");
        let now = b.read();
        assert!(
            now.held.is_empty() && close(now.unsettled_loss, 1.5),
            "{now:?}"
        );
        assert_eq!((now.fills, now.closed_fills), (2, 2));
    }

    #[test]
    fn quotes_shares_and_losses_add_up_to_what_risk_counts() {
        let mut b = Books::new();
        // A loss and a gain, both unresolved; shares held at part of their
        // position's cost; and two quotes, one part filled.
        for (market, sold_at) in [("loss", 0.25), ("gain", 0.6), ("part", 0.3)] {
            let bid = b.buy(market, "16T10:00:00");
            b.fill(bid, 20.0, "16T10:05:00");
            let ask = b.rest(market, "Yes", Side::Sell, sold_at, "16T11:00:00");
            b.fill(
                ask,
                if market == "part" { 8.0 } else { 20.0 },
                "16T11:30:00",
            );
        }
        b.buy("quoted", "17T05:30:00");
        let bid = b.rest("quoted", "No", Side::Buy, 0.5, "17T05:30:00");
        b.fill(bid, 4.0, "17T05:45:00");

        let live = b.read();
        let held: f64 = live.held.iter().map(|h| h.shares * h.cost).sum();
        let risk = ledger::portfolio_state(&b.conn, "pilot", Mode::Live, "x", "x", 0, now());
        let counted = risk.unwrap().total_exposure;
        let shown = live.committed + held + live.unsettled_loss;
        assert!(close(shown, counted), "{shown} {counted} {live:?}");
        assert!(close(live.unsettled_loss, 3.0 + 0.8), "{live:?}");
    }
}
