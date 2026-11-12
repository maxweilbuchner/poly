//! The engine's books: every intent a strategy emitted, every fill the
//! broker gave it, and how each fill settled. SQLite (`engine.db`), because
//! the runner writes while the TUI and `poly engine report` read.
//!
//! Accounting is by cashflow: a buy pays `price × size + fee` and collects
//! the payout at resolution, a sell collects `price × size − fee` and gives
//! the payout up. Summed over a token's fills that is the round trip's PnL,
//! so a position needs no lot matching.

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};

use crate::engine::risk::PortfolioState;
use crate::engine::strategy::Intent;
use crate::engine::Mode;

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
}

impl IntentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            IntentStatus::Filled => "filled",
            IntentStatus::Partial => "partial",
            IntentStatus::Unfilled => "unfilled",
            IntentStatus::Rejected => "rejected",
            IntentStatus::Unknown => "unknown",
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
/// `event_slug`. Exposure is the cash still tied up in open positions.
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

    let mut stmt = conn.prepare(&format!(
        "SELECT strategy, mode, condition_id, event_slug, SUM({CASH_OUT})
         FROM fills WHERE settled_at IS NULL
         GROUP BY strategy, mode, token_id"
    ))?;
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
        let (s, m, cond, event, cash) = row?;
        // A position sold for more than it cost ties up nothing.
        let open = cash.max(0.0);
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

    state.orders_today = conn.query_row(
        "SELECT COUNT(*) FROM intents
         WHERE strategy = ?1 AND mode = ?2 AND side = 'BUY'
           AND status IN ('filled', 'partial') AND ts >= ?3",
        params![strategy, mode.as_str(), today],
        |r| r.get(0),
    )?;
    state.realized_today = conn.query_row(
        "SELECT COALESCE(SUM(pnl), 0) FROM fills
         WHERE strategy = ?1 AND mode = ?2 AND settled_at >= ?3",
        params![strategy, mode.as_str(), today],
        |r| r.get(0),
    )?;

    let mut stmt = conn.prepare(
        "SELECT SUM(pnl) FROM fills
         WHERE strategy = ?1 AND mode = ?2 AND settled_at IS NOT NULL
         GROUP BY token_id ORDER BY MAX(settled_at) DESC, token_id LIMIT ?3",
    )?;
    let latest: Vec<f64> = stmt
        .query_map(
            params![strategy, mode.as_str(), kill_trailing_n as i64],
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    if kill_trailing_n > 0 && latest.len() >= kill_trailing_n {
        state.trailing_ev = Some(latest.iter().sum::<f64>() / latest.len() as f64);
    }
    Ok(state)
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
    /// `None` while any fill is unsettled.
    pub pnl: Option<f64>,
}

pub fn positions(conn: &Connection, strategy: &str, mode: Mode) -> rusqlite::Result<Vec<Position>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT token_id, event_slug, MIN(label),
                SUM(CASE side WHEN 'BUY' THEN price * size + fee ELSE 0 END),
                SUM({CASH_OUT}), MIN(ts), SUM(pnl), SUM(settled_at IS NULL)
         FROM fills WHERE strategy = ?1 AND mode = ?2
         GROUP BY token_id ORDER BY MIN(ts)"
    ))?;
    let rows = stmt.query_map(params![strategy, mode.as_str()], |r| {
        let open: i64 = r.get(7)?;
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
            pnl: if open > 0 { None } else { r.get(6)? },
        })
    })?;
    rows.collect()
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
        "SELECT ts, mode, side, limit_price, size, label, status, reason FROM intents
         WHERE strategy = ?1 ORDER BY id DESC LIMIT ?2",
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
