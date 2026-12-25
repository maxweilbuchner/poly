//! The engine's books: every intent a strategy emitted, every fill the
//! broker gave it, and how each fill settled. SQLite (`engine.db`), because
//! the runner writes while the TUI and `poly engine report` read.
//!
//! Accounting is by cashflow: a buy pays `price × size + fee` and collects
//! the payout at resolution, a sell collects `price × size − fee` and gives
//! the payout up. Summed over a token's fills that is the round trip's PnL,
//! so a position needs no lot matching.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};

use crate::engine::rewards::PAYOUT_MIN_USD;
use crate::engine::risk::PortfolioState;
use crate::engine::strategy::{Accrual, Intent};
use crate::engine::Mode;
use crate::types::Side;

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS intents (
    id           INTEGER PRIMARY KEY,
    ts           TEXT NOT NULL,
    strategy     TEXT NOT NULL,
    mode         TEXT NOT NULL,
    token_id     TEXT NOT NULL,
    condition_id TEXT NOT NULL,
    event_slug   TEXT NOT NULL,
    outcome      TEXT NOT NULL,
    side         TEXT NOT NULL,
    limit_price  REAL NOT NULL,
    size         REAL NOT NULL,
    label        TEXT NOT NULL,
    context      TEXT NOT NULL,
    status       TEXT NOT NULL,
    reason       TEXT
);
CREATE INDEX IF NOT EXISTS intents_strategy_ts ON intents (strategy, ts);
CREATE TABLE IF NOT EXISTS fills (
    id           INTEGER PRIMARY KEY,
    intent_id    INTEGER NOT NULL REFERENCES intents (id),
    ts           TEXT NOT NULL,
    strategy     TEXT NOT NULL,
    mode         TEXT NOT NULL,
    token_id     TEXT NOT NULL,
    condition_id TEXT NOT NULL,
    event_slug   TEXT NOT NULL,
    outcome      TEXT NOT NULL,
    side         TEXT NOT NULL,
    price        REAL NOT NULL,
    size         REAL NOT NULL,
    fee          REAL NOT NULL,
    label        TEXT NOT NULL,
    settled_at   TEXT,
    pnl          REAL
);
CREATE INDEX IF NOT EXISTS fills_strategy ON fills (strategy, mode);
CREATE INDEX IF NOT EXISTS fills_open ON fills (condition_id) WHERE settled_at IS NULL;
CREATE TABLE IF NOT EXISTS resting (
    id           INTEGER PRIMARY KEY,
    intent_id    INTEGER NOT NULL REFERENCES intents (id),
    ts           TEXT NOT NULL,
    strategy     TEXT NOT NULL,
    mode         TEXT NOT NULL,
    token_id     TEXT NOT NULL,
    condition_id TEXT NOT NULL,
    event_slug   TEXT NOT NULL,
    outcome      TEXT NOT NULL,
    side         TEXT NOT NULL,
    price        REAL NOT NULL,
    size         REAL NOT NULL,
    filled       REAL NOT NULL,
    label        TEXT NOT NULL,
    tape_ts      INTEGER NOT NULL,
    status       TEXT NOT NULL,
    closed_at    TEXT,
    order_id     TEXT,
    tape_filled  REAL NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS resting_open ON resting (strategy, mode) WHERE status = 'open';
CREATE INDEX IF NOT EXISTS resting_strategy_ts ON resting (strategy, ts);
CREATE TABLE IF NOT EXISTS accruals (
    strategy     TEXT NOT NULL,
    mode         TEXT NOT NULL,
    condition_id TEXT NOT NULL,
    day          TEXT NOT NULL,
    usd          REAL NOT NULL,
    note         TEXT NOT NULL,
    per_day      REAL,
    per_day_at   TEXT,
    PRIMARY KEY (strategy, mode, condition_id, day)
);
CREATE TABLE IF NOT EXISTS notes (
    strategy     TEXT PRIMARY KEY,
    ts           TEXT NOT NULL,
    note         TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS upcoming (
    strategy     TEXT PRIMARY KEY,
    ts           TEXT NOT NULL,
    trades       TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS markouts (
    fill_id      INTEGER NOT NULL REFERENCES fills (id),
    horizon      INTEGER NOT NULL,
    price        REAL,
    PRIMARY KEY (fill_id, horizon)
);
";

/// What became of an intent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IntentStatus {
    Filled,
    /// The book had less than the size asked for inside the limit.
    Partial,
    /// Passed risk, but the book had nothing fillable inside the limit.
    Unfilled,
    /// Refused by risk or by the broker.
    Rejected,
    /// A live order whose fate the exchange did not report.
    Unknown,
    /// On the book, waiting. Becomes `filled`, `partial` or `cancelled`
    /// when the order closes.
    Resting,
    /// A resting order taken off the book before any of it filled.
    Cancelled,
}

impl IntentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            IntentStatus::Filled => "filled",
            IntentStatus::Partial => "partial",
            IntentStatus::Unfilled => "unfilled",
            IntentStatus::Rejected => "rejected",
            IntentStatus::Unknown => "unknown",
            IntentStatus::Resting => "resting",
            IntentStatus::Cancelled => "cancelled",
        }
    }
}

/// Open (or create) the ledger at `path`.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    // Ledgers from before live resting orders, or before accruals were read
    // as a rate, lack the columns for them.
    for (table, column, decl) in [
        ("resting", "order_id", "TEXT"),
        ("resting", "tape_filled", "REAL NOT NULL DEFAULT 0"),
        ("accruals", "per_day", "REAL"),
        ("accruals", "per_day_at", "TEXT"),
    ] {
        let has = conn
            .prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?
            .exists([table, column])?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
        }
    }
    Ok(conn)
}

pub fn record_intent(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    intent: &Intent,
    now: DateTime<Utc>,
    status: IntentStatus,
    reason: Option<&str>,
) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO intents (ts, strategy, mode, token_id, condition_id, event_slug, outcome,
                              side, limit_price, size, label, context, status, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            now.to_rfc3339(),
            strategy,
            mode.as_str(),
            intent.token_id,
            intent.condition_id,
            intent.event_slug,
            intent.outcome,
            intent.side.to_string(),
            intent.limit_price,
            intent.size,
            intent.label,
            intent.context.to_string(),
            status.as_str(),
            reason,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Whether the latest intent of `strategy` for this token, side, price and
/// size was refused for `reason`: a quote asked for again on every tick is
/// then the same refusal, not a new one.
pub fn repeats_rejection(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    intent: &Intent,
    reason: &str,
) -> rusqlite::Result<bool> {
    let last: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT status, reason FROM intents
             WHERE strategy = ?1 AND mode = ?2 AND token_id = ?3 AND side = ?4
               AND ABS(limit_price - ?5) < 1e-9 AND ABS(size - ?6) < 1e-9
             ORDER BY id DESC LIMIT 1",
            params![
                strategy,
                mode.as_str(),
                intent.token_id,
                intent.side.to_string(),
                intent.limit_price,
                intent.size,
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(last.is_some_and(|(status, last_reason)| {
        status == IntentStatus::Rejected.as_str() && last_reason.as_deref() == Some(reason)
    }))
}

#[allow(clippy::too_many_arguments)]
pub fn record_fill(
    conn: &Connection,
    intent_id: i64,
    strategy: &str,
    mode: Mode,
    intent: &Intent,
    now: DateTime<Utc>,
    price: f64,
    size: f64,
    fee: f64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO fills (intent_id, ts, strategy, mode, token_id, condition_id, event_slug,
                            outcome, side, price, size, fee, label)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            intent_id,
            now.to_rfc3339(),
            strategy,
            mode.as_str(),
            intent.token_id,
            intent.condition_id,
            intent.event_slug,
            intent.outcome,
            intent.side.to_string(),
            price,
            size,
            fee,
            intent.label,
        ],
    )?;
    Ok(())
}

/// Net cash a fill moved out of the account: positive for a buy.
const CASH_OUT: &str =
    "CASE side WHEN 'BUY' THEN price * size + fee ELSE -(price * size - fee) END";

/// Shares of `token_id` the strategy still holds in `mode`.
pub fn position(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    token_id: &str,
) -> rusqlite::Result<f64> {
    conn.query_row(
        "SELECT COALESCE(SUM(CASE side WHEN 'BUY' THEN size ELSE -size END), 0)
         FROM fills
         WHERE strategy = ?1 AND mode = ?2 AND token_id = ?3 AND settled_at IS NULL",
        params![strategy, mode.as_str(), token_id],
        |r| r.get(0),
    )
}

/// The ledger's view of `strategy` for judging an intent in `condition_id` /
/// `event_slug`. Exposure is what the shares still held cost, and the cash
/// promised to resting buys: what a sale lost is gone, not at stake.
pub fn portfolio_state(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    condition_id: &str,
    event_slug: &str,
    kill_trailing_n: usize,
    now: DateTime<Utc>,
) -> rusqlite::Result<PortfolioState> {
    let mut state = PortfolioState::default();
    let today = now.format("%Y-%m-%dT00:00:00").to_string();

    let mut stmt = conn.prepare(
        "SELECT strategy, mode, token_id, condition_id, event_slug, side, size,
                price * size + fee
         FROM fills WHERE settled_at IS NULL ORDER BY ts, id",
    )?;
    let mut positions: HashMap<(String, String, String), (String, String, CostBasis)> =
        HashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (_, _, basis) = positions
            .entry((r.get(0)?, r.get(1)?, r.get(2)?))
            .or_insert((r.get(3)?, r.get(4)?, CostBasis::default()));
        if r.get::<_, String>(5)? == "BUY" {
            basis.buy(r.get(6)?, r.get(7)?);
        } else {
            basis.sell(r.get(6)?);
        }
    }
    for ((s, m, _), (cond, event, basis)) in positions {
        let open = basis.cost;
        state.engine_exposure += open;
        if s == strategy && m == mode.as_str() {
            state.total_exposure += open;
            if cond == condition_id {
                state.market_exposure += open;
            }
            if event == event_slug {
                state.event_exposure += open;
            }
        }
    }

    // Cash promised to resting buys is as spoken for as cash already spent.
    let mut stmt = conn.prepare(
        "SELECT strategy, mode, condition_id, event_slug, price * (size - filled)
         FROM resting WHERE status = 'open' AND side = 'BUY'",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, f64>(4)?,
        ))
    })?;
    for row in rows {
        let (s, m, cond, event, committed) = row?;
        state.engine_exposure += committed;
        if s == strategy && m == mode.as_str() {
            state.total_exposure += committed;
            if cond == condition_id {
                state.market_exposure += committed;
            }
            if event == event_slug {
                state.event_exposure += committed;
            }
        }
    }

    state.orders_today = conn.query_row(
        "SELECT COUNT(*) FROM intents
         WHERE strategy = ?1 AND mode = ?2 AND side = 'BUY'
           AND status IN ('filled', 'partial') AND ts >= ?3",
        params![strategy, mode.as_str(), today],
        |r| r.get(0),
    )?;
    let by_day = realized_by_day(conn, strategy, mode)?;
    state.realized_today = by_day.get(&now.date_naive()).copied().unwrap_or(0.0);

    state.trailing_ev = trailing_ev(conn, strategy, mode, kill_trailing_n)?;
    Ok(state)
}

/// Mean PnL of the latest `n` positions `strategy` closed in `mode`, with the
/// rewards paid since the first of them closed. `None` until `n` have closed.
fn trailing_ev(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    n: usize,
) -> rusqlite::Result<Option<f64>> {
    let mut closed: Vec<(String, f64)> = positions(conn, strategy, mode)?
        .into_iter()
        .filter_map(|p| p.closed_at.zip(p.pnl))
        .collect();
    closed.sort_by(|a, b| b.0.cmp(&a.0));
    closed.truncate(n);
    let Some((first, _)) = closed.last().filter(|_| closed.len() == n) else {
        return Ok(None);
    };
    let pnl: f64 = closed.iter().map(|(_, pnl)| pnl).sum();
    let rewards = rewards_since(conn, strategy, mode, &first[..10])?;
    Ok(Some((pnl + rewards) / n as f64))
}

/// What `strategy` made or lost in `mode` on each UTC day: on a sale, the day
/// it was made and against the average cost of the shares; on shares still
/// held when their market was settled, that day.
pub fn realized_by_day(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<BTreeMap<NaiveDate, f64>> {
    let day = |ts: String| ts[..10].parse::<NaiveDate>().unwrap_or_default();
    let mut by_day: BTreeMap<NaiveDate, f64> = BTreeMap::new();
    let mut held: HashMap<String, CostBasis> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT token_id, side, size, price * size, fee, ts, settled_at, pnl
         FROM fills WHERE strategy = ?1 AND mode = ?2 ORDER BY ts, id",
    )?;
    let mut rows = stmt.query(params![strategy, mode.as_str()])?;
    while let Some(r) = rows.next()? {
        let basis = held.entry(r.get(0)?).or_default();
        let (size, cash, fee): (f64, f64, f64) = (r.get(2)?, r.get(3)?, r.get(4)?);
        let mut taken = 0.0;
        if r.get::<_, String>(1)? == "BUY" {
            basis.buy(size, cash + fee);
        } else {
            taken = cash - fee - basis.sell(size);
            *by_day.entry(day(r.get(5)?)).or_default() += taken;
        }
        // Settling books every fill of the token, its sales too: what those
        // made was taken when they were.
        if let Some(settled) = r.get::<_, Option<String>>(6)? {
            let pnl: Option<f64> = r.get(7)?;
            *by_day.entry(day(settled)).or_default() += pnl.unwrap_or(0.0) - taken;
        }
    }
    Ok(by_day)
}

/// Tokens `strategy` has a fill in, in `mode`, open or settled.
pub fn entered_tokens(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut stmt =
        conn.prepare("SELECT DISTINCT token_id FROM fills WHERE strategy = ?1 AND mode = ?2")?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| r.get(0))?;
    rows.collect()
}

/// Shares of each token `strategy` holds in `mode`: its unsettled buys less
/// its unsettled sells, where anything is left.
pub fn held_tokens(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<HashMap<String, f64>> {
    let mut stmt = conn.prepare(
        "SELECT token_id, SUM(CASE side WHEN 'BUY' THEN size ELSE -size END) AS held
         FROM fills
         WHERE strategy = ?1 AND mode = ?2 AND settled_at IS NULL
         GROUP BY token_id HAVING held > 1e-9",
    )?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })?;
    rows.collect()
}

/// Shares of one token a strategy holds, with what it needs to sell them.
#[derive(Debug, Clone, PartialEq)]
pub struct Holding {
    pub token_id: String,
    pub condition_id: String,
    pub event_slug: String,
    pub outcome: String,
    pub label: String,
    pub shares: f64,
    /// What a share cost on average, over the buys still held to settle.
    pub cost: f64,
    /// The strategy's latest buy of the token.
    pub bought_at: DateTime<Utc>,
}

/// What [`held_tokens`] counts, a [`Holding`] per token.
pub fn holdings(conn: &Connection, strategy: &str, mode: Mode) -> rusqlite::Result<Vec<Holding>> {
    let mut stmt = conn.prepare(
        "SELECT token_id, MAX(condition_id), MAX(event_slug), MAX(outcome), MAX(label),
                SUM(CASE side WHEN 'BUY' THEN size ELSE -size END) AS held,
                MAX(CASE side WHEN 'BUY' THEN ts END),
                SUM(CASE side WHEN 'BUY' THEN price * size END)
                    / SUM(CASE side WHEN 'BUY' THEN size END)
         FROM fills
         WHERE strategy = ?1 AND mode = ?2 AND settled_at IS NULL
         GROUP BY token_id HAVING held > 1e-9",
    )?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        let bought: Option<String> = r.get(6)?;
        Ok(Holding {
            token_id: r.get(0)?,
            condition_id: r.get(1)?,
            event_slug: r.get(2)?,
            outcome: r.get(3)?,
            label: r.get(4)?,
            shares: r.get(5)?,
            cost: r.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
            bought_at: bought
                .and_then(|ts| DateTime::parse_from_rfc3339(&ts).ok())
                .map_or(DateTime::UNIX_EPOCH, |ts| ts.with_timezone(&Utc)),
        })
    })?;
    rows.collect()
}

// ── Resting orders ────────────────────────────────────────────────────────────

/// An order waiting on the paper book or, live, on the exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct RestingOrder {
    pub id: i64,
    pub strategy: String,
    pub mode: Mode,
    /// The exchange's id for a live order.
    pub order_id: Option<String>,
    /// Of a live order: the shares the trade tape would have filled, as
    /// paper counts them. Counted only, never booked.
    pub tape_filled: f64,
    pub token_id: String,
    pub condition_id: String,
    pub side: Side,
    pub price: f64,
    /// The size asked for; `filled` of it has traded.
    pub size: f64,
    pub filled: f64,
    pub label: String,
    /// Time (epoch seconds) of the latest trade print already applied.
    pub tape_ts: i64,
    /// When the order was placed (epoch seconds).
    pub placed: i64,
}

impl RestingOrder {
    pub fn remaining(&self) -> f64 {
        self.size - self.filled
    }
}

const RESTING_COLUMNS: &str = "id, strategy, token_id, condition_id, side, price, size, filled, \
                               label, tape_ts, ts, mode, order_id, tape_filled";

fn resting_row(r: &rusqlite::Row) -> rusqlite::Result<RestingOrder> {
    Ok(RestingOrder {
        id: r.get(0)?,
        strategy: r.get(1)?,
        mode: if r.get::<_, String>(11)? == Mode::Live.as_str() {
            Mode::Live
        } else {
            Mode::Paper
        },
        order_id: r.get(12)?,
        tape_filled: r.get(13)?,
        token_id: r.get(2)?,
        condition_id: r.get(3)?,
        side: if r.get::<_, String>(4)? == "SELL" {
            Side::Sell
        } else {
            Side::Buy
        },
        price: r.get(5)?,
        size: r.get(6)?,
        filled: r.get(7)?,
        label: r.get(8)?,
        tape_ts: r.get(9)?,
        placed: DateTime::parse_from_rfc3339(&r.get::<_, String>(10)?)
            .map_or(0, |ts| ts.timestamp()),
    })
}

/// The open resting orders of `strategy` in `mode`, oldest first.
pub fn open_resting(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<Vec<RestingOrder>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {RESTING_COLUMNS} FROM resting
         WHERE status = 'open' AND strategy = ?1 AND mode = ?2 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], resting_row)?;
    rows.collect()
}

/// Every open resting order in `condition_id`, in any strategy and mode.
pub fn open_resting_in(
    conn: &Connection,
    condition_id: &str,
) -> rusqlite::Result<Vec<RestingOrder>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {RESTING_COLUMNS} FROM resting
         WHERE status = 'open' AND condition_id = ?1 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![condition_id], resting_row)?;
    rows.collect()
}

/// Open resting orders of `strategy` in every mode but `keep`: what is left
/// behind when a strategy changes mode or is switched off (`keep: None`).
pub fn stale_resting(
    conn: &Connection,
    strategy: &str,
    keep: Option<Mode>,
) -> rusqlite::Result<Vec<RestingOrder>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {RESTING_COLUMNS} FROM resting
         WHERE status = 'open' AND strategy = ?1 AND mode IS NOT ?2 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![strategy, keep.map(Mode::as_str)], resting_row)?;
    rows.collect()
}

/// Every open live resting order, in any strategy.
pub fn open_live_resting(conn: &Connection) -> rusqlite::Result<Vec<RestingOrder>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {RESTING_COLUMNS} FROM resting
         WHERE status = 'open' AND mode = ?1 ORDER BY id"
    ))?;
    let rows = stmt.query_map(params![Mode::Live.as_str()], resting_row)?;
    rows.collect()
}

/// Markets with an open resting order.
pub fn resting_conditions(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT DISTINCT condition_id FROM resting WHERE status = 'open' ORDER BY 1")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// Shares of `token_id` the strategy already has resting for sale.
pub fn resting_sell_size(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    token_id: &str,
) -> rusqlite::Result<f64> {
    conn.query_row(
        "SELECT COALESCE(SUM(size - filled), 0) FROM resting
         WHERE status = 'open' AND side = 'SELL'
           AND strategy = ?1 AND mode = ?2 AND token_id = ?3",
        params![strategy, mode.as_str(), token_id],
        |r| r.get(0),
    )
}

/// Puts the order of intent `intent_id` on the book. `filled` is what it
/// took from the book on the way in; `order_id` is the exchange's, live.
#[allow(clippy::too_many_arguments)]
pub fn insert_resting(
    conn: &Connection,
    intent_id: i64,
    strategy: &str,
    mode: Mode,
    intent: &Intent,
    now: DateTime<Utc>,
    filled: f64,
    order_id: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO resting (intent_id, ts, strategy, mode, token_id, condition_id, event_slug,
                              outcome, side, price, size, filled, label, tape_ts, status, order_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'open', ?15)",
        params![
            intent_id,
            now.to_rfc3339(),
            strategy,
            mode.as_str(),
            intent.token_id,
            intent.condition_id,
            intent.event_slug,
            intent.outcome,
            intent.side.to_string(),
            intent.limit_price,
            intent.size,
            filled,
            intent.label,
            now.timestamp(),
            order_id,
        ],
    )?;
    Ok(())
}

/// Books `size` shares of resting order `id` as filled at its own price —
/// a maker fill, so without a fee — and moves its tape mark to `tape_ts`.
/// The order closes, and its intent reads `filled`, once nothing remains.
pub fn fill_resting(
    conn: &mut Connection,
    id: i64,
    size: f64,
    tape_ts: i64,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO fills (intent_id, ts, strategy, mode, token_id, condition_id, event_slug,
                            outcome, side, price, size, fee, label)
         SELECT intent_id, ?1, strategy, mode, token_id, condition_id, event_slug,
                outcome, side, price, ?2, 0, label
         FROM resting WHERE id = ?3",
        params![now.to_rfc3339(), size, id],
    )?;
    tx.execute(
        "UPDATE resting SET filled = filled + ?1, tape_ts = ?2 WHERE id = ?3",
        params![size, tape_ts, id],
    )?;
    let done = tx.execute(
        "UPDATE resting SET status = 'filled', closed_at = ?1
         WHERE id = ?2 AND filled >= size - 1e-9",
        params![now.to_rfc3339(), id],
    )?;
    if done > 0 {
        tx.execute(
            "UPDATE intents SET status = ?1
             WHERE id = (SELECT intent_id FROM resting WHERE id = ?2)",
            params![IntentStatus::Filled.as_str(), id],
        )?;
    }
    tx.commit()
}

/// Counts `size` more shares the tape would have filled of live order `id`
/// and moves its tape mark to `tape_ts`.
pub fn count_tape(conn: &Connection, id: i64, size: f64, tape_ts: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE resting SET tape_filled = tape_filled + ?1, tape_ts = ?2 WHERE id = ?3",
        params![size, tape_ts, id],
    )?;
    Ok(())
}

/// Moves a resting order's tape mark without a fill.
pub fn mark_tape(conn: &Connection, id: i64, tape_ts: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE resting SET tape_ts = ?1 WHERE id = ?2",
        params![tape_ts, id],
    )?;
    Ok(())
}

/// Takes resting order `id` off the book. Its intent reads `partial` when
/// some of it had filled and `cancelled` otherwise, with `reason`.
pub fn cancel_resting(
    conn: &mut Connection,
    id: i64,
    reason: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE resting SET status = 'cancelled', closed_at = ?1 WHERE id = ?2",
        params![now.to_rfc3339(), id],
    )?;
    tx.execute(
        "UPDATE intents SET reason = ?1,
            status = (SELECT CASE WHEN filled > 0 THEN ?3 ELSE ?4 END
                      FROM resting WHERE id = ?2)
         WHERE id = (SELECT intent_id FROM resting WHERE id = ?2)",
        params![
            reason,
            id,
            IntentStatus::Partial.as_str(),
            IntentStatus::Cancelled.as_str()
        ],
    )?;
    tx.commit()
}

/// How many orders `strategy` has resting in `mode`, and the cash its
/// resting buys have spoken for.
pub fn resting_summary(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<(usize, f64)> {
    conn.query_row(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE side WHEN 'BUY' THEN price * (size - filled) ELSE 0 END), 0)
         FROM resting WHERE status = 'open' AND strategy = ?1 AND mode = ?2",
        params![strategy, mode.as_str()],
        |r| Ok((r.get::<_, i64>(0)? as usize, r.get(1)?)),
    )
}

// ── Accruals ──────────────────────────────────────────────────────────────────

/// Longest time between two ticks over which an accrual is read as a rate:
/// a strategy accrues no more than this at once, however long the gap was.
const MAX_RATE_GAP_SECS: f64 = 120.0;

/// Adds a strategy's estimated non-trade income to the day's total for each
/// market: one row per market and UTC day, with the latest note and — when
/// `since`, the strategy's previous tick, says how long the accrual took —
/// what it comes to a day.
pub fn record_accruals(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    accruals: &[Accrual],
    since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let day = now.format("%Y-%m-%d").to_string();
    let secs = since
        .map(|at| (now - at).num_milliseconds() as f64 / 1000.0)
        .filter(|s| (1.0..=MAX_RATE_GAP_SECS).contains(s));
    for a in accruals {
        conn.execute(
            "INSERT INTO accruals (strategy, mode, condition_id, day, usd, note, per_day, per_day_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (strategy, mode, condition_id, day)
             DO UPDATE SET usd = usd + excluded.usd, note = excluded.note,
                           per_day = COALESCE(excluded.per_day, per_day),
                           per_day_at = COALESCE(excluded.per_day_at, per_day_at)",
            params![
                strategy,
                mode.as_str(),
                a.condition_id,
                day,
                a.usd,
                a.note,
                secs.map(|s| a.usd * 86_400.0 / s),
                secs.map(|_| now.to_rfc3339()),
            ],
        )?;
    }
    Ok(())
}

/// Everything `strategy` has accrued in `mode`.
pub fn accrued(conn: &Connection, strategy: &str, mode: Mode) -> rusqlite::Result<f64> {
    conn.query_row(
        "SELECT COALESCE(SUM(usd), 0) FROM accruals WHERE strategy = ?1 AND mode = ?2",
        params![strategy, mode.as_str()],
        |r| r.get(0),
    )
}

/// Replaces what `strategy` expects to trade next.
pub fn set_upcoming(
    conn: &Connection,
    strategy: &str,
    trades: &[crate::engine::strategy::Upcoming],
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let json = serde_json::to_string(trades)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    conn.execute(
        "INSERT INTO upcoming (strategy, ts, trades) VALUES (?1, ?2, ?3)
         ON CONFLICT (strategy) DO UPDATE SET ts = excluded.ts, trades = excluded.trades",
        params![strategy, now.to_rfc3339(), json],
    )?;
    Ok(())
}

/// What `strategy` last said it expects to trade next, and when it said so.
pub fn upcoming(
    conn: &Connection,
    strategy: &str,
) -> rusqlite::Result<(Vec<crate::engine::strategy::Upcoming>, Option<String>)> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT ts, trades FROM upcoming WHERE strategy = ?1",
            params![strategy],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((ts, json)) => (serde_json::from_str(&json).unwrap_or_default(), Some(ts)),
        None => (Vec::new(), None),
    })
}

/// Keeps `note` as the last thing `strategy` had to say — why it quotes
/// nothing, say — for a reader that does not see the engine's log.
pub fn set_note(
    conn: &Connection,
    strategy: &str,
    note: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO notes (strategy, ts, note) VALUES (?1, ?2, ?3)
         ON CONFLICT (strategy) DO UPDATE SET ts = excluded.ts, note = excluded.note",
        params![strategy, now.to_rfc3339(), note],
    )?;
    Ok(())
}

/// When `strategy` last had something to say, and what.
pub fn last_note(conn: &Connection, strategy: &str) -> rusqlite::Result<Option<(String, String)>> {
    conn.query_row(
        "SELECT ts, note FROM notes WHERE strategy = ?1",
        params![strategy],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

/// The first UTC day `strategy` accrued anything in `mode`.
pub fn first_accrual_day(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT MIN(day) FROM accruals WHERE strategy = ?1 AND mode = ?2",
        params![strategy, mode.as_str()],
        |r| r.get(0),
    )
}

/// What `strategy` has accrued in `mode` on UTC day `day` (YYYY-MM-DD).
pub fn accrued_on(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    day: &str,
) -> rusqlite::Result<f64> {
    conn.query_row(
        "SELECT COALESCE(SUM(usd), 0) FROM accruals
         WHERE strategy = ?1 AND mode = ?2 AND day = ?3",
        params![strategy, mode.as_str(), day],
        |r| r.get(0),
    )
}

/// What `strategy` accrued in `mode` since UTC day `day` (YYYY-MM-DD), on the
/// days that reached the smallest payout: a day under it is never paid.
fn rewards_since(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    day: &str,
) -> rusqlite::Result<f64> {
    conn.query_row(
        "SELECT COALESCE(SUM(total), 0) FROM (
             SELECT SUM(usd) AS total FROM accruals
             WHERE strategy = ?1 AND mode = ?2 AND day >= ?3
             GROUP BY day HAVING SUM(usd) >= ?4)",
        params![strategy, mode.as_str(), day, PAYOUT_MIN_USD],
        |r| r.get(0),
    )
}

// ── Quoting: estimated income against fills ───────────────────────────────────

/// What every live strategy together estimates one market earned on one
/// day: the figure an actual payout is checked against.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct EstimatedReward {
    pub condition_id: String,
    /// The market's question, from its latest intent.
    pub question: String,
    pub usd: f64,
}

/// The live reward estimates of each of `days` from the ledger at `db`:
/// empty where the engine never ran or its ledger can't be read, since they
/// only stand beside what was earned.
pub fn live_estimates_for(db: &Path, days: &[String]) -> Vec<Vec<EstimatedReward>> {
    let read = || -> rusqlite::Result<Vec<_>> {
        let conn = open(db)?;
        days.iter().map(|d| live_estimates_on(&conn, d)).collect()
    };
    if db.exists() {
        match read() {
            Ok(estimates) => return estimates,
            Err(e) => tracing::warn!("rewards: engine estimates unavailable: {e}"),
        }
    }
    days.iter().map(|_| Vec::new()).collect()
}

/// The live reward estimates of UTC day `day` (YYYY-MM-DD), largest first.
pub fn live_estimates_on(conn: &Connection, day: &str) -> rusqlite::Result<Vec<EstimatedReward>> {
    let mut stmt = conn.prepare(
        "SELECT a.condition_id, SUM(a.usd),
                (SELECT label FROM intents i WHERE i.condition_id = a.condition_id
                 ORDER BY i.id DESC LIMIT 1)
         FROM accruals a WHERE a.mode = ?1 AND a.day = ?2
         GROUP BY a.condition_id ORDER BY 2 DESC",
    )?;
    let rows = stmt.query_map(params![Mode::Live.as_str(), day], |r| {
        let condition_id: String = r.get(0)?;
        // A quote's label is "question — outcome".
        let label: Option<String> = r.get(2)?;
        let question = label
            .and_then(|l| l.rsplit_once(" — ").map(|(q, _)| q.to_string()))
            .unwrap_or_else(|| condition_id.clone());
        Ok(EstimatedReward {
            condition_id,
            question,
            usd: r.get(1)?,
        })
    })?;
    rows.collect()
}

/// A live strategy's quotes on the exchange: what the exchange filled of
/// them against what the trade tape says paper would have, order by order
/// over the same time on the book.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SameQuotes {
    /// When its first live quote was placed.
    pub since: String,
    pub quotes: u64,
    pub live_shares: f64,
    pub tape_shares: f64,
}

impl SameQuotes {
    /// The comparison in short clauses, for the report and the TUI.
    pub fn parts(&self) -> Vec<String> {
        vec![
            format!("exchange {:.2} sh", self.live_shares),
            format!("tape {:.2} sh", self.tape_shares),
            format!(
                "{} quote{} since {}",
                self.quotes,
                if self.quotes == 1 { "" } else { "s" },
                self.since.get(..10).unwrap_or(&self.since)
            ),
        ]
    }
}

/// [`SameQuotes`] for `strategy`; `None` before it ever quoted live.
pub fn same_quotes(conn: &Connection, strategy: &str) -> rusqlite::Result<Option<SameQuotes>> {
    conn.query_row(
        "SELECT MIN(ts), COUNT(*), COALESCE(SUM(filled), 0), COALESCE(SUM(tape_filled), 0)
         FROM resting WHERE strategy = ?1 AND mode = ?2",
        params![strategy, Mode::Live.as_str()],
        |r| {
            let Some(since) = r.get::<_, Option<String>>(0)? else {
                return Ok(None);
            };
            Ok(Some(SameQuotes {
                since,
                quotes: r.get::<_, i64>(1)? as u64,
                live_shares: r.get(2)?,
                tape_shares: r.get(3)?,
            }))
        },
    )
}

/// One market a strategy quoted: what it estimates it earned there and
/// what its fills there came to.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct QuotedMarket {
    pub condition_id: String,
    /// The market's question, from the strategy's intents.
    pub label: String,
    /// Days on which the quotes accrued something.
    pub quote_days: u64,
    pub est_rewards: f64,
    /// Outcomes filled, and how many of those have not settled.
    pub fills: u64,
    pub open_fills: u64,
    /// P&L of the settled fills.
    pub fill_pnl: f64,
}

impl QuotedMarket {
    /// Estimated income plus settled fills. Open fills are not in it.
    pub fn net(&self) -> f64 {
        self.est_rewards + self.fill_pnl
    }
}

/// Every market `strategy` accrued or was filled in, in `mode`, worst net
/// first.
pub fn quoted_markets(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<Vec<QuotedMarket>> {
    let mut stmt = conn.prepare(
        "SELECT c.condition_id,
                COALESCE((SELECT MIN(label) FROM intents i
                          WHERE i.strategy = ?1 AND i.condition_id = c.condition_id), ''),
                COALESCE(a.days, 0), COALESCE(a.usd, 0),
                COALESCE(f.fills, 0), COALESCE(f.open, 0), COALESCE(f.pnl, 0)
         FROM (SELECT condition_id FROM accruals WHERE strategy = ?1 AND mode = ?2
               UNION
               SELECT condition_id FROM fills WHERE strategy = ?1 AND mode = ?2) c
         LEFT JOIN (SELECT condition_id, COUNT(*) AS days, SUM(usd) AS usd
                    FROM accruals WHERE strategy = ?1 AND mode = ?2
                    GROUP BY condition_id) a ON a.condition_id = c.condition_id
         LEFT JOIN (SELECT condition_id, COUNT(DISTINCT token_id) AS fills,
                           COUNT(DISTINCT CASE WHEN settled_at IS NULL THEN token_id END) AS open,
                           COALESCE(SUM(pnl), 0) AS pnl
                    FROM fills WHERE strategy = ?1 AND mode = ?2
                    GROUP BY condition_id) f ON f.condition_id = c.condition_id
         ORDER BY COALESCE(a.usd, 0) + COALESCE(f.pnl, 0), c.condition_id",
    )?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        let label: String = r.get(1)?;
        Ok(QuotedMarket {
            condition_id: r.get(0)?,
            // An intent is labelled "question — outcome".
            label: label
                .rsplit_once(" — ")
                .map_or(label.clone(), |(question, _)| question.to_string()),
            quote_days: r.get(2)?,
            est_rewards: r.get(3)?,
            fills: r.get(4)?,
            open_fills: r.get(5)?,
            fill_pnl: r.get(6)?,
        })
    })?;
    rows.collect()
}

// ── Markouts ──────────────────────────────────────────────────────────────────

/// A fill whose price `horizon` seconds on has not been looked up yet.
#[derive(Debug, Clone, PartialEq)]
pub struct DueMarkout {
    pub fill_id: i64,
    pub token_id: String,
    /// The moment to price, in epoch seconds.
    pub at: i64,
}

/// Up to `limit` fills, oldest first, that are `horizon` seconds old and
/// have no markout for it.
pub fn due_markouts(
    conn: &Connection,
    horizon: i64,
    now: DateTime<Utc>,
    limit: usize,
) -> rusqlite::Result<Vec<DueMarkout>> {
    let cutoff = (now - chrono::Duration::seconds(horizon)).to_rfc3339();
    let mut stmt = conn.prepare(
        "SELECT id, token_id, ts FROM fills f
         WHERE ts <= ?1
           AND NOT EXISTS (SELECT 1 FROM markouts m WHERE m.fill_id = f.id AND m.horizon = ?2)
         ORDER BY id LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![cutoff, horizon, limit as i64], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut due = Vec::new();
    for row in rows {
        let (fill_id, token_id, ts) = row?;
        if let Ok(ts) = DateTime::parse_from_rfc3339(&ts) {
            due.push(DueMarkout {
                fill_id,
                token_id,
                at: ts.timestamp() + horizon,
            });
        }
    }
    Ok(due)
}

/// Records the price `horizon` seconds after a fill — `None` when none was
/// on record, so it is not asked for again.
pub fn record_markout(
    conn: &Connection,
    fill_id: i64,
    horizon: i64,
    price: Option<f64>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO markouts (fill_id, horizon, price) VALUES (?1, ?2, ?3)",
        params![fill_id, horizon, price],
    )?;
    Ok(())
}

/// How a strategy's fills stood `horizon_secs` after they were made: the
/// price then against the price paid, in the fill's favour when positive.
/// A reading of positions, most of them still open — not a result.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Markout {
    pub horizon_secs: i64,
    pub fills: u64,
    /// Mean per share, weighted by size.
    pub per_share: f64,
    pub usd: f64,
}

impl Markout {
    /// "1h -1.2¢/share (-$0.48, 3 fills)".
    pub fn label(&self) -> String {
        let horizon = match self.horizon_secs {
            s if s % 86_400 == 0 => format!("{}d", s / 86_400),
            s => format!("{}h", s / 3600),
        };
        format!(
            "{horizon} {:+.1}¢/share ({}${:.2}, {} fill{})",
            100.0 * self.per_share,
            if self.usd < 0.0 { "-" } else { "+" },
            self.usd.abs(),
            self.fills,
            if self.fills == 1 { "" } else { "s" }
        )
    }
}

/// The markouts of `strategy`'s fills in `mode`, one per horizon that has
/// any, shortest first.
pub fn markouts(conn: &Connection, strategy: &str, mode: Mode) -> rusqlite::Result<Vec<Markout>> {
    let mut stmt = conn.prepare(
        "SELECT m.horizon, COUNT(*), SUM(f.size),
                SUM(CASE WHEN f.side = 'BUY' THEN m.price - f.price ELSE f.price - m.price END
                    * f.size)
         FROM markouts m JOIN fills f ON f.id = m.fill_id
         WHERE f.strategy = ?1 AND f.mode = ?2 AND m.price IS NOT NULL
         GROUP BY m.horizon ORDER BY m.horizon",
    )?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        let (shares, usd): (f64, f64) = (r.get(2)?, r.get(3)?);
        Ok(Markout {
            horizon_secs: r.get(0)?,
            fills: r.get(1)?,
            per_share: if shares > 0.0 { usd / shares } else { 0.0 },
            usd,
        })
    })?;
    rows.collect()
}

/// The worst markout of a strategy's fills in one market.
#[derive(Debug, Clone, PartialEq)]
pub struct MarketMarkout {
    pub condition_id: String,
    pub event_slug: String,
    /// Per share, in the fill's favour when positive.
    pub per_share: f64,
}

/// For each market `strategy` has fills in, in `mode`, the worst of their
/// markouts `horizon` seconds on.
pub fn worst_markouts(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    horizon: i64,
) -> rusqlite::Result<Vec<MarketMarkout>> {
    let mut stmt = conn.prepare(
        "SELECT f.condition_id, MAX(f.event_slug),
                MIN(CASE WHEN f.side = 'BUY' THEN m.price - f.price ELSE f.price - m.price END)
         FROM markouts m JOIN fills f ON f.id = m.fill_id
         WHERE f.strategy = ?1 AND f.mode = ?2 AND m.horizon = ?3 AND m.price IS NOT NULL
         GROUP BY f.condition_id",
    )?;
    let rows = stmt.query_map(params![strategy, mode.as_str(), horizon], |r| {
        Ok(MarketMarkout {
            condition_id: r.get(0)?,
            event_slug: r.get(1)?,
            per_share: r.get(2)?,
        })
    })?;
    rows.collect()
}

/// Markets that still have unsettled fills.
pub fn open_conditions(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT DISTINCT condition_id FROM fills WHERE settled_at IS NULL ORDER BY 1")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}

/// Settles every open fill of `condition_id` against the winning outcome's
/// name. Returns how many fills it closed.
pub fn settle(
    conn: &Connection,
    condition_id: &str,
    resolution: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE fills SET settled_at = ?1,
            pnl = CASE side
                WHEN 'BUY' THEN size * (outcome = ?2) - price * size - fee
                ELSE price * size - fee - size * (outcome = ?2)
            END
         WHERE condition_id = ?3 AND settled_at IS NULL",
        params![now.to_rfc3339(), resolution, condition_id],
    )
}

/// One token's fills in one strategy and mode, netted.
#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub token_id: String,
    pub event_slug: String,
    pub label: String,
    /// Cash paid for the buys, fees included.
    pub cost: f64,
    /// Cash still tied up while open.
    pub exposure: f64,
    pub opened_at: String,
    /// `None` while it is held: some fill is unsettled and its shares are
    /// not all sold.
    pub pnl: Option<f64>,
    /// When it closed: at its last sale if that sold it out, else when its
    /// market was settled.
    pub closed_at: Option<String>,
}

/// Shares below this left after the sells are rounding, not a holding: an
/// exit is cut to hundredths when it is sent and again when it is matched.
pub const SOLD_OUT_SHARES: f64 = 0.05;

/// One position's shares and what those still held cost, booked fill by
/// fill: a sale takes its part of the average cost with it, and what a sale
/// leaves under `SOLD_OUT_SHARES` is rounding, not a holding.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CostBasis {
    pub shares: f64,
    pub cost: f64,
}

impl CostBasis {
    /// `size` shares bought for `paid`, fees included.
    pub fn buy(&mut self, size: f64, paid: f64) {
        self.shares += size;
        self.cost += paid;
    }

    /// `size` shares sold. Returns what they had cost.
    pub fn sell(&mut self, size: f64) -> f64 {
        let mut basis = self.cost * (size / self.shares.max(size));
        self.shares -= size;
        if self.shares < SOLD_OUT_SHARES {
            basis = self.cost;
            self.shares = 0.0;
        }
        self.cost -= basis;
        basis
    }
}

pub fn positions(conn: &Connection, strategy: &str, mode: Mode) -> rusqlite::Result<Vec<Position>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT token_id, event_slug, MIN(label),
                SUM(CASE side WHEN 'BUY' THEN price * size + fee ELSE 0 END),
                SUM({CASH_OUT}), MIN(ts), SUM(pnl), SUM(settled_at IS NULL),
                SUM(CASE side WHEN 'BUY' THEN size ELSE -size END),
                MAX(ts), MAX(settled_at)
         FROM fills WHERE strategy = ?1 AND mode = ?2
         GROUP BY token_id ORDER BY MIN(ts)"
    ))?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        let unsettled: i64 = r.get(7)?;
        let held: f64 = r.get(8)?;
        // Sold out, a position is closed at what its sells brought in,
        // whether or not its market has resolved.
        let sold_out = unsettled > 0 && held < SOLD_OUT_SHARES;
        let open = if sold_out { 0 } else { unsettled };
        Ok(Position {
            token_id: r.get(0)?,
            event_slug: r.get(1)?,
            label: r.get(2)?,
            cost: r.get(3)?,
            exposure: if open > 0 {
                r.get::<_, f64>(4)?.max(0.0)
            } else {
                0.0
            },
            opened_at: r.get(5)?,
            pnl: if open > 0 {
                None
            } else if sold_out {
                Some(-r.get::<_, f64>(4)?)
            } else {
                r.get(6)?
            },
            closed_at: r.get(if held < SOLD_OUT_SHARES { 9 } else { 10 })?,
        })
    })?;
    rows.collect()
}

/// A bet on a game: what a `favourites` strategy bought before kick-off, and
/// what became of it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Game {
    pub mode: String,
    pub team: String,
    /// "FC Porto vs. CD Nacional"; not recorded for the first bets.
    pub game: Option<String>,
    /// Epoch seconds.
    pub kickoff: i64,
    /// Average price paid, the shares, and what they cost with the fee.
    pub price: f64,
    pub size: f64,
    pub cost: f64,
    /// The price at kick-off. `None` where the reading an hour after the buy
    /// was not taken around then: it would be a price from before the game,
    /// or from during it.
    pub at_kickoff: Option<f64>,
    /// `None` until the market is settled.
    pub pnl: Option<f64>,
}

/// How far from kick-off a price still counts as the one at kick-off.
const KICKOFF_SLACK_SECS: i64 = 300;

/// The bets on games of `strategy` in every mode, by kick-off.
pub fn games(conn: &Connection, strategy: &str) -> rusqlite::Result<Vec<Game>> {
    const HOUR: i64 = 3600;
    let mut stmt = conn.prepare(
        "SELECT f.mode, i.context, SUM(f.price * f.size), SUM(f.size), SUM(f.fee), MIN(f.ts),
                AVG(m.price), SUM(f.pnl), SUM(f.settled_at IS NULL)
         FROM fills f JOIN intents i ON i.id = f.intent_id
         LEFT JOIN markouts m ON m.fill_id = f.id AND m.horizon = ?2
         WHERE f.strategy = ?1 AND f.side = 'BUY' GROUP BY f.intent_id",
    )?;
    let mut rows = stmt.query(params![strategy, HOUR])?;
    let mut games = Vec::new();
    while let Some(r) = rows.next()? {
        let context: serde_json::Value =
            serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default();
        let (Some(team), Some(kickoff)) = (context["team"].as_str(), context["kickoff"].as_i64())
        else {
            continue;
        };
        let (paid, size, fee): (f64, f64, f64) = (r.get(2)?, r.get(3)?, r.get(4)?);
        let read_at = DateTime::parse_from_rfc3339(&r.get::<_, String>(5)?)
            .map_or(0, |at| at.timestamp() + HOUR);
        let price: Option<f64> = r.get(6)?;
        games.push(Game {
            mode: r.get(0)?,
            team: team.to_string(),
            game: context["game"].as_str().map(str::to_string),
            kickoff,
            price: paid / size,
            size,
            cost: paid + fee,
            at_kickoff: price.filter(|_| (read_at - kickoff).abs() <= KICKOFF_SLACK_SECS),
            pnl: if r.get::<_, i64>(8)? > 0 {
                None
            } else {
                r.get(7)?
            },
        });
    }
    games.sort_by_key(|g| g.kickoff);
    Ok(games)
}

/// Intents per status for one strategy and mode, and the latest intent's time.
pub fn intent_counts(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
) -> rusqlite::Result<(HashMap<String, u64>, Option<String>)> {
    let mut stmt = conn.prepare(
        "SELECT status, COUNT(*), MAX(ts) FROM intents
         WHERE strategy = ?1 AND mode = ?2 GROUP BY status",
    )?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, u64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut counts = HashMap::new();
    let mut last: Option<String> = None;
    for row in rows {
        let (status, n, ts) = row?;
        counts.insert(status, n);
        if last.as_ref().is_none_or(|l| *l < ts) {
            last = Some(ts);
        }
    }
    Ok((counts, last))
}

/// One row of a strategy's intent log.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct IntentRow {
    pub ts: String,
    pub mode: String,
    pub condition_id: String,
    pub outcome: String,
    pub side: String,
    pub limit_price: f64,
    pub size: f64,
    pub label: String,
    pub status: String,
    pub reason: Option<String>,
}

/// The strategy's latest `n` intents in any mode, newest first.
pub fn recent_intents(
    conn: &Connection,
    strategy: &str,
    n: usize,
) -> rusqlite::Result<Vec<IntentRow>> {
    let mut stmt = conn.prepare(
        "SELECT ts, mode, side, limit_price, size, label, status, reason, condition_id, outcome
         FROM intents WHERE strategy = ?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![strategy, n as i64], |r| {
        Ok(IntentRow {
            ts: r.get(0)?,
            mode: r.get(1)?,
            side: r.get(2)?,
            limit_price: r.get(3)?,
            size: r.get(4)?,
            label: r.get(5)?,
            status: r.get(6)?,
            reason: r.get(7)?,
            condition_id: r.get(8)?,
            outcome: r.get(9)?,
        })
    })?;
    rows.collect()
}

/// Strategy ids the ledger has fills or intents for, so a report still shows
/// a book whose config entry was removed.
pub fn known_strategies(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT DISTINCT strategy FROM intents ORDER BY 1")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    rows.collect()
}
