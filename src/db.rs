//! SQLite-backed storage for market snapshots and resolutions.
//!
//! One database at `$XDG_DATA_HOME/poly/poly.db` holds two tables:
//!
//! ```text
//! snapshots(snapshot_at, condition_id, question, slug, category, status,
//!           end_date, volume, liquidity, outcome, price)
//!           PRIMARY KEY (snapshot_at, condition_id, outcome)
//!
//! resolutions(condition_id, question, slug, end_date, resolution, last_trade_price)
//!             PRIMARY KEY condition_id
//! ```

use std::collections::HashSet;
use std::path::Path;

use rusqlite::{params, Connection};

// ── Schema ─────────────────────────────────────────────────────────────────────

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;

-- Static per-market metadata (populated incrementally by insert_snapshots).
-- Replaces redundant per-snapshot question/slug/category/end_date columns.
CREATE TABLE IF NOT EXISTS markets (
    condition_id TEXT NOT NULL PRIMARY KEY,
    question     TEXT NOT NULL DEFAULT '',
    slug         TEXT NOT NULL DEFAULT '',
    category     TEXT NOT NULL DEFAULT '',
    end_date     TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS snapshots (
    snapshot_at  TEXT NOT NULL,
    condition_id TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT '',
    volume       REAL NOT NULL DEFAULT 0,
    liquidity    REAL NOT NULL DEFAULT 0,
    outcome      TEXT NOT NULL,
    price        REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (snapshot_at, condition_id, outcome)
);
CREATE INDEX IF NOT EXISTS idx_snap_ts  ON snapshots(snapshot_at);
CREATE INDEX IF NOT EXISTS idx_snap_cid_out ON snapshots(condition_id, outcome, snapshot_at);

CREATE TABLE IF NOT EXISTS resolutions (
    condition_id      TEXT NOT NULL PRIMARY KEY,
    question          TEXT NOT NULL DEFAULT '',
    slug              TEXT NOT NULL DEFAULT '',
    end_date          TEXT NOT NULL DEFAULT '',
    resolution        TEXT NOT NULL,
    last_trade_price  REAL,
    clob_token_id     TEXT,
    calibration_price REAL,
    calibration_hours INTEGER,
    group_slug        TEXT NOT NULL DEFAULT '',
    calibration_checked_at TEXT
);

CREATE TABLE IF NOT EXISTS net_worth_log (
    logged_at TEXT NOT NULL PRIMARY KEY,
    balance   REAL NOT NULL,
    positions REAL NOT NULL,
    net_worth REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS market_peak_vol (
    condition_id TEXT NOT NULL PRIMARY KEY,
    volume       REAL NOT NULL DEFAULT 0
);

-- Exact number of snapshots rows, so nothing has to COUNT(*) a multi-GB
-- table. Empty until `poly prune` or `poly compact` counts once; kept exact
-- by insert_snapshots after that.
CREATE TABLE IF NOT EXISTS snapshot_count (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    n  INTEGER NOT NULL
);
";

/// The instant `days` days ago, in the RFC 3339 form every timestamp column
/// is written in, so the two compare correctly as text. SQLite's own
/// `datetime()` separates date and time with a space, which sorts before the
/// stored `T` and makes the whole cutoff day compare as newer.
fn rfc3339_days_ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339()
}

// ── Open / initialise ─────────────────────────────────────────────────────────

/// Open (or create) the database at `path`, applying the schema if needed.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    conn.execute_batch(SCHEMA)?;
    // Migrate existing databases: add new columns if absent.
    // Each statement fails silently when the column already exists (fresh DB).
    let _ = conn.execute(
        "ALTER TABLE resolutions ADD COLUMN last_trade_price REAL",
        [],
    );
    let _ = conn.execute("ALTER TABLE resolutions ADD COLUMN clob_token_id TEXT", []);
    let _ = conn.execute(
        "ALTER TABLE resolutions ADD COLUMN calibration_price REAL",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE resolutions ADD COLUMN calibration_hours INTEGER",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE resolutions ADD COLUMN group_slug TEXT NOT NULL DEFAULT ''",
        [],
    );
    let _ = conn.execute(
        "ALTER TABLE resolutions ADD COLUMN calibration_checked_at TEXT",
        [],
    );

    // Backfill market_peak_vol from snapshots once. After this, insert_snapshots
    // keeps it incrementally up-to-date via UPSERT, so the full GROUP BY scan
    // never has to run again.
    let has_peaks: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM market_peak_vol)", [], |r| {
            r.get(0)
        })
        .unwrap_or(true);
    if !has_peaks {
        let _ = conn.execute(
            "INSERT INTO market_peak_vol (condition_id, volume)
             SELECT condition_id, MAX(volume) FROM snapshots GROUP BY condition_id",
            [],
        );
    }

    Ok(conn)
}

// ── Data types ─────────────────────────────────────────────────────────────────

pub struct SnapshotRow {
    pub snapshot_at: String,
    pub condition_id: String,
    pub question: String,
    pub slug: String,
    pub category: String,
    pub status: String,
    pub end_date: String,
    pub volume: f64,
    pub liquidity: f64,
    pub outcome: String,
    pub price: f64,
}

pub struct ResolutionRow {
    pub condition_id: String,
    pub question: String,
    pub slug: String,
    pub end_date: String,
    pub resolution: String,
    /// Last traded YES-outcome price at market close (Gamma API `lastTradePrice`).
    pub last_trade_price: Option<f64>,
    /// CLOB Yes-token ID; used to fetch `prices-history` for calibration.
    pub clob_token_id: Option<String>,
    /// Polymarket recurring-series identifier; empty for one-off markets.
    pub group_slug: String,
}

// ── Writes ─────────────────────────────────────────────────────────────────────

/// Insert a batch of snapshot rows in a single transaction. Ignores duplicates.
pub fn insert_snapshots(conn: &mut Connection, rows: &[SnapshotRow]) -> rusqlite::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare_cached(
            "INSERT OR IGNORE INTO snapshots
             (snapshot_at,condition_id,status,volume,liquidity,outcome,price)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
        )?;
        // Per-market metadata: empty incoming values never overwrite existing
        // populated ones, but a populated value refreshes any stale entry
        // (e.g. when Polymarket updates an end_date on an open market).
        let mut stmt_dim = tx.prepare_cached(
            "INSERT INTO markets (condition_id, question, slug, category, end_date)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(condition_id) DO UPDATE SET
               question = CASE WHEN excluded.question != '' THEN excluded.question ELSE markets.question END,
               slug     = CASE WHEN excluded.slug     != '' THEN excluded.slug     ELSE markets.slug     END,
               category = CASE WHEN excluded.category != '' THEN excluded.category ELSE markets.category END,
               end_date = CASE WHEN excluded.end_date != '' THEN excluded.end_date ELSE markets.end_date END",
        )?;
        let mut stmt_peak = tx.prepare_cached(
            "INSERT INTO market_peak_vol (condition_id, volume) VALUES (?1, ?2)
             ON CONFLICT(condition_id) DO UPDATE SET volume = MAX(volume, excluded.volume)",
        )?;
        let mut inserted = 0usize;
        for r in rows {
            inserted += stmt.execute(params![
                r.snapshot_at,
                r.condition_id,
                r.status,
                r.volume,
                r.liquidity,
                r.outcome,
                r.price
            ])?;
            stmt_dim.execute(params![
                r.condition_id,
                r.question,
                r.slug,
                r.category,
                r.end_date,
            ])?;
            stmt_peak.execute(params![r.condition_id, r.volume])?;
        }
        // No-op until the count has been seeded.
        tx.execute(
            "UPDATE snapshot_count SET n = n + ?1",
            params![inserted as i64],
        )?;
    }
    tx.commit()
}

/// Insert resolution rows in a single transaction.
/// Returns the number of rows that were newly inserted (duplicates ignored).
pub fn insert_resolutions(
    conn: &mut Connection,
    rows: &[ResolutionRow],
) -> rusqlite::Result<usize> {
    if rows.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let mut new_count = 0usize;
    {
        let mut stmt_insert = tx.prepare_cached(
            "INSERT OR IGNORE INTO resolutions
             (condition_id,question,slug,end_date,resolution,last_trade_price,clob_token_id,group_slug)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )?;
        // Backfill nullable / defaulted columns on rows that pre-date these fields.
        // group_slug uses NULLIF so an empty incoming value never overwrites a previously
        // populated one, but a populated incoming value fills in old rows.
        let mut stmt_backfill = tx.prepare_cached(
            "UPDATE resolutions SET
               last_trade_price = COALESCE(last_trade_price, ?1),
               clob_token_id    = COALESCE(clob_token_id,    ?2),
               group_slug       = CASE WHEN group_slug = '' THEN COALESCE(NULLIF(?3, ''), '') ELSE group_slug END
             WHERE condition_id = ?4",
        )?;
        for r in rows {
            new_count += stmt_insert.execute(params![
                r.condition_id,
                r.question,
                r.slug,
                r.end_date,
                r.resolution,
                r.last_trade_price,
                r.clob_token_id,
                r.group_slug
            ])?;
            if r.last_trade_price.is_some() || r.clob_token_id.is_some() || !r.group_slug.is_empty()
            {
                let _ = stmt_backfill.execute(params![
                    r.last_trade_price,
                    r.clob_token_id,
                    r.group_slug,
                    r.condition_id
                ]);
            }
        }
    }
    tx.commit()?;
    Ok(new_count)
}

// ── Reads ──────────────────────────────────────────────────────────────────────

/// All condition_ids that have a resolution recorded.
pub fn load_resolved_ids(conn: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT condition_id FROM resolutions")?;
    let ids = stmt
        .query_map([], |r| r.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(ids)
}

/// `(condition_id, question, slug, end_date)` — candidates for cross-reference.
type UnresolvedRow = (String, String, String, Option<String>);

/// What the database holds, cheap enough to run on a multi-GB file:
/// `(approx_snapshot_rows, markets, first_snapshot_at)`.
/// The row count comes from `snapshot_count` once `poly prune` or `poly
/// compact` has seeded it. Before that it is the highest rowid, which nothing
/// has made stale yet, because `COUNT(*)` scans the whole table.
pub fn query_dataset_summary(conn: &Connection) -> rusqlite::Result<(u64, u64, Option<String>)> {
    let rows: Option<i64> = conn.query_row(
        "SELECT COALESCE((SELECT n FROM snapshot_count), (SELECT MAX(rowid) FROM snapshots))",
        [],
        |r| r.get(0),
    )?;
    // market_peak_vol has a row for every market ever snapshotted; the
    // `markets` dim table misses those only present in legacy snapshot rows.
    let markets: i64 = conn.query_row("SELECT COUNT(*) FROM market_peak_vol", [], |r| r.get(0))?;
    // MIN on its own is a single index seek; MIN and MAX in one statement
    // scan the whole index.
    let first = conn.query_row("SELECT MIN(snapshot_at) FROM snapshots", [], |r| r.get(0))?;
    Ok((rows.unwrap_or(0) as u64, markets as u64, first))
}

/// Resolution outcome counts: `(yes, no, other)`.
pub fn query_resolution_counts(conn: &Connection) -> rusqlite::Result<(usize, usize, usize)> {
    let mut stmt = conn.prepare(
        "SELECT LOWER(resolution), COUNT(*) FROM resolutions GROUP BY LOWER(resolution)",
    )?;
    let (mut yes, mut no, mut other) = (0usize, 0usize, 0usize);
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, usize>(1)?)))?;
    for (res, count) in rows.filter_map(|r| r.ok()) {
        match res.as_str() {
            "yes" => yes += count,
            "no" => no += count,
            _ => other += count,
        }
    }
    Ok((yes, no, other))
}

// ── Calibration price helpers ─────────────────────────────────────────────────

/// Days before a resolution the API had no price for is asked about again.
const CALIBRATION_RECHECK_DAYS: i64 = 30;

/// Markets with a CLOB token ID but no stored calibration price at `hours_before`.
/// Returns `(condition_id, clob_token_id, end_date)` up to `limit` rows,
/// never-checked ones first. Rows the API recently had no price for (see
/// [`mark_calibration_checked`]) are left out.
pub fn query_unpriced_resolutions(
    conn: &Connection,
    hours_before: u64,
    limit: usize,
) -> rusqlite::Result<Vec<(String, String, String)>> {
    let mut stmt = conn.prepare(
        "SELECT condition_id, clob_token_id, end_date
         FROM resolutions
         WHERE clob_token_id IS NOT NULL AND clob_token_id != ''
           AND (calibration_price IS NULL OR calibration_hours != ?1)
           AND LOWER(resolution) IN ('yes','no')
           AND (calibration_checked_at IS NULL OR calibration_checked_at < ?3)
         ORDER BY calibration_checked_at IS NOT NULL
         LIMIT ?2",
    )?;
    let recheck_before = rfc3339_days_ago(CALIBRATION_RECHECK_DAYS);
    let rows = stmt
        .query_map(
            params![hours_before as i64, limit as i64, recheck_before],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

/// Record that the API had no calibration price for this resolution, so
/// [`query_unpriced_resolutions`] stops returning it on every run.
pub fn mark_calibration_checked(conn: &Connection, condition_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE resolutions SET calibration_checked_at = ?1 WHERE condition_id = ?2",
        params![chrono::Utc::now().to_rfc3339(), condition_id],
    )?;
    Ok(())
}

/// Persist a calibration price for a single resolution.
pub fn update_calibration_price(
    conn: &Connection,
    condition_id: &str,
    price: f64,
    hours_before: u64,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE resolutions SET calibration_price = ?1, calibration_hours = ?2
         WHERE condition_id = ?3",
        params![price, hours_before as i64, condition_id],
    )?;
    Ok(())
}

/// The calibration bucket of a first-outcome (YES) price: bucket `i` holds
/// prices from `i * 10`% up to, not including, `(i + 1) * 10`%, and the last
/// one takes 90% and above. `None` outside the 0.01–0.99 the table counts.
/// The one definition, shared by [`query_calibration`] and market detail.
pub fn calibration_bucket(yes_price: f64) -> Option<usize> {
    // The tolerance keeps a price derived as `1 - other side` (0.19999…)
    // in the bucket its exact value belongs to.
    const EPS: f64 = 1e-9;
    if !(0.01 - EPS..=0.99 + EPS).contains(&yes_price) {
        return None;
    }
    Some(((yes_price * 10.0 + EPS) as usize).min(9))
}

/// Calibration: how often markets priced in each 10% bucket resolved YES.
///
/// For each 10% probability bucket (0 = 0–10%, …, 9 = 90–100%), looks up the
/// YES probability `hours_before` hours before market close and checks how often
/// that market actually resolved YES.
///
/// Price priority per market:
///   1. `calibration_price` stored on the resolution row (fetched from the CLOB
///      `prices-history` API at exactly `hours_before` hours before close).
///   2. Fallback: latest hourly snapshot taken at least `hours_before` hours
///      before the market's `end_date`.
///
/// Returns `[(yes_count, total_count); 10]`.
pub fn query_calibration(
    conn: &Connection,
    hours_before: u64,
) -> rusqlite::Result<[(usize, usize); 10]> {
    // Build the datetime modifier string once in Rust.
    let modifier = format!("-{} hours", hours_before);
    let sql = "
        WITH candidates AS (
            SELECT r.condition_id,
                   COALESCE(
                       -- Primary: CLOB price history at the requested horizon.
                       CASE WHEN r.calibration_hours = ?1 THEN r.calibration_price END,
                       -- Fallback: latest snapshot at least N hours before end_date.
                       (SELECT s.price FROM snapshots s
                        WHERE s.condition_id = r.condition_id
                          AND s.outcome = 'Yes'
                          AND r.end_date != ''
                          AND s.snapshot_at <= strftime('%Y-%m-%dT%H:%M:%S', r.end_date, ?2)
                        ORDER BY s.snapshot_at DESC LIMIT 1)
                   ) AS yes_price,
                   LOWER(r.resolution) AS res
            FROM resolutions r
            WHERE LOWER(r.resolution) IN ('yes','no')
        )
        SELECT yes_price, res
        FROM candidates
        WHERE yes_price IS NOT NULL
    ";
    let mut stmt = conn.prepare(sql)?;
    let mut buckets = [(0usize, 0usize); 10];
    let rows = stmt.query_map(params![hours_before as i64, modifier], |r| {
        Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?))
    })?;
    for (price, res) in rows.filter_map(|r| r.ok()) {
        let Some(b) = calibration_bucket(price) else {
            continue;
        };
        buckets[b].1 += 1;
        if res == "yes" {
            buckets[b].0 += 1;
        }
    }
    Ok(buckets)
}

/// Markets that should be probed for a resolution but have none recorded yet:
/// either their most-recent snapshot is `status = 'Closed'`, **or** their
/// `end_date` is already in the past (`now`).  The latter is essential for fast
/// daily markets (e.g. weather) that are only ever snapshotted while `Active` —
/// they vanish from the active feed the moment they resolve, so they never flip
/// to `Closed` in our snapshots and would otherwise never be looked up.
///
/// `now` is an RFC3339 timestamp; markets ending on/after it are excluded.
/// Returns `(condition_id, question, slug, end_date)`.
pub fn query_unresolved_closed(
    conn: &Connection,
    now: &str,
) -> rusqlite::Result<Vec<UnresolvedRow>> {
    let sql = "
        SELECT s.condition_id,
               COALESCE(m.question, '') AS question,
               COALESCE(m.slug, '')     AS slug,
               NULLIF(COALESCE(m.end_date, ''), '') AS end_date
        FROM snapshots s
        LEFT JOIN markets m ON m.condition_id = s.condition_id
        WHERE s.snapshot_at = (
            SELECT MAX(s2.snapshot_at)
            FROM snapshots s2
            WHERE s2.condition_id = s.condition_id
        )
        AND (
            LOWER(s.status) = 'closed'
            OR NULLIF(COALESCE(m.end_date, ''), '') < ?1
        )
        AND s.condition_id NOT IN (SELECT condition_id FROM resolutions)
        GROUP BY s.condition_id
    ";
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

// ── Net worth log ─────────────────────────────────────────────────────────────

/// Insert a single net worth data point. Ignores duplicates (same timestamp).
pub fn insert_net_worth(
    conn: &Connection,
    logged_at: &str,
    balance: f64,
    positions_value: f64,
    net_worth: f64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO net_worth_log (logged_at, balance, positions, net_worth)
         VALUES (?1, ?2, ?3, ?4)",
        params![logged_at, balance, positions_value, net_worth],
    )?;
    Ok(())
}

/// Load net worth history as `(epoch_secs, net_worth)` in chronological order.
/// Returns the last 365 days (capped at 50k rows to bound rendering).
pub fn query_net_worth_history(conn: &Connection) -> rusqlite::Result<Vec<(f64, f64)>> {
    let mut stmt = conn.prepare(
        "SELECT logged_at, net_worth FROM net_worth_log
         WHERE net_worth > 1.0
           AND logged_at >= ?1
         ORDER BY logged_at DESC LIMIT 50000",
    )?;
    let mut rows: Vec<(f64, f64)> = stmt
        .query_map(params![rfc3339_days_ago(365)], |r| {
            let ts: String = r.get(0)?;
            let nw: f64 = r.get(1)?;
            Ok((ts, nw))
        })?
        .filter_map(|r| r.ok())
        .filter_map(|(ts, nw)| {
            chrono::DateTime::parse_from_rfc3339(&ts)
                .ok()
                .map(|dt| (dt.timestamp() as f64, nw))
        })
        .collect();
    rows.reverse(); // chronological order (oldest first)
    Ok(rows)
}

// ── Maintenance: prune + compact ──────────────────────────────────────────────

/// Stats returned by [`prune_resolved_snapshots`].
#[derive(Debug, Default, Clone, Copy)]
pub struct PruneStats {
    /// Snapshots rows deleted.
    pub rows_deleted: i64,
    /// Distinct condition_ids whose history was pruned.
    pub markets_pruned: i64,
}

/// Delete pre-resolution snapshot history for resolved markets that already
/// have a stored `calibration_price`.
///
/// Only deletes snapshots older than `keep_days` to leave a recent buffer for
/// debugging or re-running calibration at a different horizon. Markets without
/// a stored calibration price are never touched (the snapshot fallback may
/// still be the only source of the calibration data point).
///
/// Idempotent — running again with the same `keep_days` deletes nothing new.
pub fn prune_resolved_snapshots(
    conn: &mut Connection,
    keep_days: u64,
) -> rusqlite::Result<PruneStats> {
    let cutoff = rfc3339_days_ago(keep_days as i64);
    let tx = conn.transaction()?;
    // Count distinct cids that will lose rows (for the report).
    let markets_pruned: i64 = tx
        .query_row(
            "SELECT COUNT(DISTINCT s.condition_id)
             FROM snapshots s
             JOIN resolutions r ON r.condition_id = s.condition_id
             WHERE r.calibration_price IS NOT NULL
               AND s.snapshot_at < ?1",
            params![cutoff],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let rows_deleted = tx.execute(
        "DELETE FROM snapshots
         WHERE condition_id IN (
             SELECT condition_id FROM resolutions WHERE calibration_price IS NOT NULL
         )
         AND snapshot_at < ?1",
        params![cutoff],
    )? as i64;
    recount_snapshots(&tx)?;
    tx.commit()?;
    Ok(PruneStats {
        rows_deleted,
        markets_pruned,
    })
}

/// Stats returned by [`compact_database`].
#[derive(Debug, Default, Clone, Copy)]
pub struct CompactStats {
    /// File size before VACUUM, in bytes.
    pub bytes_before: u64,
    /// File size after VACUUM, in bytes.
    pub bytes_after: u64,
    /// Whether the redundant `idx_snap_cid` index was dropped this run.
    pub dropped_redundant_index: bool,
    /// Number of `markets` dim rows backfilled from snapshot history this run.
    pub dim_rows_backfilled: i64,
    /// Whether the legacy text columns were dropped from `snapshots` this run.
    pub dropped_legacy_columns: bool,
}

/// Reclaim disk space:
///   1. Backfill the `markets` dim table from snapshot history (idempotent).
///   2. Drop legacy `question`/`slug`/`category`/`end_date` columns from
///      `snapshots` if they still exist (one-time, on legacy databases).
///   3. Drop the redundant `idx_snap_cid` index.
///   4. `VACUUM` the database to rewrite the file at minimum size.
///
/// VACUUM rewrites the entire DB; it needs ~equal free disk space and locks
/// the database for the duration. Caller should run this from a blocking task.
pub fn compact_database(conn: &Connection, db_path: &Path) -> rusqlite::Result<CompactStats> {
    let bytes_before = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);

    // ── 1. Backfill markets dim from any legacy snapshots metadata + resolutions ──
    let had_legacy_cols = snapshot_has_legacy_columns(conn)?;
    let dim_rows_backfilled = if had_legacy_cols {
        // GROUP BY: if a market has multiple metadata variants across snapshots,
        // pick the lexicographically max (biases toward non-empty values since
        // '' sorts before any printable char).
        conn.execute(
            "INSERT INTO markets (condition_id, question, slug, category, end_date)
             SELECT condition_id,
                    MAX(question), MAX(slug), MAX(category), MAX(end_date)
             FROM snapshots GROUP BY condition_id
             ON CONFLICT(condition_id) DO UPDATE SET
               question = CASE WHEN excluded.question != '' THEN excluded.question ELSE markets.question END,
               slug     = CASE WHEN excluded.slug     != '' THEN excluded.slug     ELSE markets.slug     END,
               category = CASE WHEN excluded.category != '' THEN excluded.category ELSE markets.category END,
               end_date = CASE WHEN excluded.end_date != '' THEN excluded.end_date ELSE markets.end_date END",
            [],
        )? as i64
    } else {
        0
    };
    // Also fold in any per-market metadata recorded only on resolutions (e.g.
    // for resolved markets whose snapshots were already pruned).
    let _ = conn.execute(
        "INSERT INTO markets (condition_id, question, slug, end_date)
         SELECT condition_id, question, slug, end_date FROM resolutions
         ON CONFLICT(condition_id) DO UPDATE SET
           question = CASE WHEN excluded.question != '' THEN excluded.question ELSE markets.question END,
           slug     = CASE WHEN excluded.slug     != '' THEN excluded.slug     ELSE markets.slug     END,
           end_date = CASE WHEN excluded.end_date != '' THEN excluded.end_date ELSE markets.end_date END",
        [],
    );

    // ── 2. Drop legacy text columns (rewrites the table — slow on big DBs) ──
    if had_legacy_cols {
        for col in ["question", "slug", "category", "end_date"] {
            conn.execute(&format!("ALTER TABLE snapshots DROP COLUMN {}", col), [])?;
        }
    }

    // ── 3. Drop the redundant secondary index ──
    let had_index: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_snap_cid'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if had_index > 0 {
        conn.execute("DROP INDEX idx_snap_cid", [])?;
    }

    recount_snapshots(conn)?;

    // ── 4. VACUUM (cannot run inside a transaction) ──
    conn.execute_batch("VACUUM")?;

    let bytes_after = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    Ok(CompactStats {
        bytes_before,
        bytes_after,
        dropped_redundant_index: had_index > 0,
        dim_rows_backfilled,
        dropped_legacy_columns: had_legacy_cols,
    })
}

/// Store the exact snapshots row count. A full scan, so only the maintenance
/// commands call it; deletes are what make the rowid estimate drift.
fn recount_snapshots(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO snapshot_count (id, n) SELECT 1, COUNT(*) FROM snapshots",
        [],
    )?;
    Ok(())
}

/// True if the legacy `question`/`slug`/`category`/`end_date` columns are
/// still present on the `snapshots` table (pre-compact databases).
fn snapshot_has_legacy_columns(conn: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare("PRAGMA table_info('snapshots')")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(cols.iter().any(|c| c == "question"))
}
