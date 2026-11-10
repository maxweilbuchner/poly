use poly::db::{self, ResolutionRow, SnapshotRow};
use std::path::PathBuf;

// ── helpers ───────────────────────────────────────────────────────────────────

/// Create a fresh in-memory-style temp DB and return (Connection, path).
fn temp_db() -> (rusqlite::Connection, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.keep().join("test.db");
    let conn = db::open(&path).unwrap();
    (conn, path)
}

fn snap(ts: &str, cid: &str, outcome: &str, price: f64) -> SnapshotRow {
    SnapshotRow {
        snapshot_at: ts.to_string(),
        condition_id: cid.to_string(),
        question: format!("Q for {}", cid),
        slug: format!("slug-{}", cid),
        category: "test".to_string(),
        status: "Active".to_string(),
        end_date: "2030-01-01T00:00:00Z".to_string(),
        volume: 10000.0,
        liquidity: 5000.0,
        outcome: outcome.to_string(),
        price,
    }
}

fn resolution(cid: &str, res: &str) -> ResolutionRow {
    ResolutionRow {
        condition_id: cid.to_string(),
        question: format!("Q for {}", cid),
        slug: format!("slug-{}", cid),
        end_date: "2030-01-01T00:00:00Z".to_string(),
        resolution: res.to_string(),
        last_trade_price: None,
        clob_token_id: None,
        group_slug: String::new(),
    }
}

// ── open ─────────────────────────────────────────────────────────────────────

#[test]
fn open_creates_db_and_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new.db");
    assert!(!path.exists());

    let conn = db::open(&path).unwrap();
    assert!(path.exists());

    // Tables should exist
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('snapshots','resolutions')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn open_is_idempotent() {
    let (_, path) = temp_db();

    // Open a second time — should not error
    let conn2 = db::open(&path).unwrap();
    let count: i64 = conn2
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

// ── insert_snapshots ────────────────────────────────────────────────────────

#[test]
fn insert_snapshots_basic() {
    let (mut conn, _) = temp_db();

    let rows = vec![
        snap("2025-01-01T00:00:00Z", "0xabc", "Yes", 0.75),
        snap("2025-01-01T00:00:00Z", "0xabc", "No", 0.25),
    ];
    db::insert_snapshots(&mut conn, &rows).unwrap();

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 2);
}

#[test]
fn insert_snapshots_ignores_duplicates() {
    let (mut conn, _) = temp_db();

    let row = snap("2025-01-01T00:00:00Z", "0xabc", "Yes", 0.75);
    db::insert_snapshots(&mut conn, &[row]).unwrap();

    // Insert same PK again
    let row2 = snap("2025-01-01T00:00:00Z", "0xabc", "Yes", 0.80);
    db::insert_snapshots(&mut conn, &[row2]).unwrap();

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);

    // Price should remain 0.75 (first insert wins with INSERT OR IGNORE)
    let price: f64 = conn
        .query_row("SELECT price FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert!((price - 0.75).abs() < 0.001);
}

#[test]
fn insert_snapshots_empty_is_noop() {
    let (mut conn, _) = temp_db();
    db::insert_snapshots(&mut conn, &[]).unwrap();

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

// ── insert_resolutions ──────────────────────────────────────────────────────

#[test]
fn insert_resolutions_returns_new_count() {
    let (mut conn, _) = temp_db();

    let rows = vec![resolution("0x111", "Yes"), resolution("0x222", "No")];
    let count = db::insert_resolutions(&mut conn, &rows).unwrap();
    assert_eq!(count, 2);
}

#[test]
fn insert_resolutions_ignores_duplicates() {
    let (mut conn, _) = temp_db();

    let rows = vec![resolution("0x111", "Yes")];
    let c1 = db::insert_resolutions(&mut conn, &rows).unwrap();
    assert_eq!(c1, 1);

    // Same condition_id again
    let rows2 = vec![resolution("0x111", "No")];
    let c2 = db::insert_resolutions(&mut conn, &rows2).unwrap();
    assert_eq!(c2, 0); // duplicate ignored

    // Resolution should remain "Yes" (first insert wins)
    let res: String = conn
        .query_row(
            "SELECT resolution FROM resolutions WHERE condition_id = '0x111'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(res, "Yes");
}

#[test]
fn insert_resolutions_backfills_nullable_columns() {
    let (mut conn, _) = temp_db();

    // First insert without optional fields
    let rows = vec![resolution("0x111", "Yes")];
    db::insert_resolutions(&mut conn, &rows).unwrap();

    // Second insert with optional fields — should backfill
    let rows2 = vec![ResolutionRow {
        condition_id: "0x111".to_string(),
        question: "Q".to_string(),
        slug: "s".to_string(),
        end_date: "2030-01-01T00:00:00Z".to_string(),
        resolution: "Yes".to_string(),
        last_trade_price: Some(0.95),
        clob_token_id: Some("tok123".to_string()),
        group_slug: String::new(),
    }];
    db::insert_resolutions(&mut conn, &rows2).unwrap();

    let (price, token): (Option<f64>, Option<String>) = conn
        .query_row(
            "SELECT last_trade_price, clob_token_id FROM resolutions WHERE condition_id = '0x111'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!((price.unwrap() - 0.95).abs() < 0.001);
    assert_eq!(token.unwrap(), "tok123");
}

#[test]
fn insert_resolutions_empty_is_noop() {
    let (mut conn, _) = temp_db();
    let count = db::insert_resolutions(&mut conn, &[]).unwrap();
    assert_eq!(count, 0);
}

// ── load_resolved_ids ───────────────────────────────────────────────────────

#[test]
fn load_resolved_ids_returns_all_condition_ids() {
    let (mut conn, _) = temp_db();
    let rows = vec![resolution("0xaaa", "Yes"), resolution("0xbbb", "No")];
    db::insert_resolutions(&mut conn, &rows).unwrap();

    let ids = db::load_resolved_ids(&conn).unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains("0xaaa"));
    assert!(ids.contains("0xbbb"));
}

#[test]
fn load_resolved_ids_empty_db() {
    let (conn, _) = temp_db();
    let ids = db::load_resolved_ids(&conn).unwrap();
    assert!(ids.is_empty());
}

// ── query_dataset_summary ───────────────────────────────────────────────────

#[test]
fn dataset_summary_counts_rows_markets_and_span() {
    let (mut conn, _) = temp_db();
    let rows = vec![
        snap("2025-01-01T00:00:00Z", "0xabc", "Yes", 0.60),
        snap("2025-01-01T00:00:00Z", "0xabc", "No", 0.40),
        snap("2025-01-02T00:00:00Z", "0xdef", "Yes", 0.75),
    ];
    db::insert_snapshots(&mut conn, &rows).unwrap();

    let (n, markets, first) = db::query_dataset_summary(&conn).unwrap();
    assert_eq!(n, 3);
    assert_eq!(markets, 2);
    assert_eq!(first.as_deref(), Some("2025-01-01T00:00:00Z"));
}

#[test]
fn dataset_summary_counts_markets_missing_from_the_dim_table() {
    // Legacy databases hold snapshots for markets the `markets` table never saw.
    let (mut conn, _) = temp_db();
    let rows = vec![
        snap("2025-01-01T00:00:00Z", "0xabc", "Yes", 0.60),
        snap("2025-01-02T00:00:00Z", "0xdef", "Yes", 0.75),
    ];
    db::insert_snapshots(&mut conn, &rows).unwrap();
    conn.execute("DELETE FROM markets WHERE condition_id = '0xabc'", [])
        .unwrap();

    let (_, markets, _) = db::query_dataset_summary(&conn).unwrap();
    assert_eq!(markets, 2);
}

#[test]
fn dataset_summary_row_count_drops_after_prune_and_stays_exact() {
    let (mut conn, _) = temp_db();
    let rows = vec![
        snap("2020-01-01T00:00:00Z", "0xold", "Yes", 0.60),
        snap("2020-01-01T00:00:00Z", "0xold", "No", 0.40),
        snap("2020-01-01T00:00:00Z", "0xkeep", "Yes", 0.75),
    ];
    db::insert_snapshots(&mut conn, &rows).unwrap();
    db::insert_resolutions(&mut conn, &[resolution("0xold", "Yes")]).unwrap();
    db::update_calibration_price(&conn, "0xold", 0.6, 3).unwrap();

    let pruned = db::prune_resolved_snapshots(&mut conn, 7).unwrap();
    assert_eq!(pruned.rows_deleted, 2);
    assert_eq!(db::query_dataset_summary(&conn).unwrap().0, 1);

    // One new row and one duplicate, which INSERT OR IGNORE skips.
    let more = vec![
        snap("2020-01-02T00:00:00Z", "0xkeep", "Yes", 0.80),
        snap("2020-01-01T00:00:00Z", "0xkeep", "Yes", 0.75),
    ];
    db::insert_snapshots(&mut conn, &more).unwrap();
    assert_eq!(db::query_dataset_summary(&conn).unwrap().0, 2);
}

#[test]
fn dataset_summary_empty_db() {
    let (conn, _) = temp_db();
    assert_eq!(db::query_dataset_summary(&conn).unwrap(), (0, 0, None));
}

// ── query_resolution_counts ─────────────────────────────────────────────────

#[test]
fn resolution_counts_groups_correctly() {
    let (mut conn, _) = temp_db();
    let rows = vec![
        resolution("0x1", "Yes"),
        resolution("0x2", "Yes"),
        resolution("0x3", "No"),
        resolution("0x4", "Early Resolution"),
    ];
    db::insert_resolutions(&mut conn, &rows).unwrap();

    let (yes, no, other) = db::query_resolution_counts(&conn).unwrap();
    assert_eq!(yes, 2);
    assert_eq!(no, 1);
    assert_eq!(other, 1);
}

#[test]
fn resolution_counts_empty_db() {
    let (conn, _) = temp_db();
    let (yes, no, other) = db::query_resolution_counts(&conn).unwrap();
    assert_eq!((yes, no, other), (0, 0, 0));
}

// ── calibration price helpers ───────────────────────────────────────────────

#[test]
fn update_and_query_calibration_price() {
    let (mut conn, _) = temp_db();

    let rows = vec![ResolutionRow {
        condition_id: "0xcal".to_string(),
        question: "Cal test".to_string(),
        slug: "cal-test".to_string(),
        end_date: "2025-06-01T12:00:00Z".to_string(),
        resolution: "Yes".to_string(),
        last_trade_price: None,
        clob_token_id: Some("tok999".to_string()),
        group_slug: String::new(),
    }];
    db::insert_resolutions(&mut conn, &rows).unwrap();

    // Initially unpriced
    let unpriced = db::query_unpriced_resolutions(&conn, 3, 10).unwrap();
    assert_eq!(unpriced.len(), 1);
    assert_eq!(unpriced[0].0, "0xcal");

    // Store a calibration price
    db::update_calibration_price(&conn, "0xcal", 0.72, 3).unwrap();

    // Now priced — should not appear in unpriced query for same horizon
    let unpriced2 = db::query_unpriced_resolutions(&conn, 3, 10).unwrap();
    assert!(unpriced2.is_empty());

    // But should appear for a different horizon
    let unpriced3 = db::query_unpriced_resolutions(&conn, 6, 10).unwrap();
    assert_eq!(unpriced3.len(), 1);
}

#[test]
fn unpriceable_resolution_is_not_offered_again_until_the_recheck_window() {
    let (mut conn, _) = temp_db();
    let mut rows = vec![resolution("0xnone", "Yes"), resolution("0xnew", "No")];
    for r in &mut rows {
        r.clob_token_id = Some(format!("tok-{}", r.condition_id));
    }
    db::insert_resolutions(&mut conn, &rows).unwrap();
    assert_eq!(
        db::query_unpriced_resolutions(&conn, 3, 10).unwrap().len(),
        2
    );

    // The API had no price: only the other row is still worth fetching.
    db::mark_calibration_checked(&conn, "0xnone").unwrap();
    let unpriced = db::query_unpriced_resolutions(&conn, 3, 10).unwrap();
    assert_eq!(unpriced.len(), 1);
    assert_eq!(unpriced[0].0, "0xnew");

    // Long after the check it is offered again, behind never-checked rows.
    conn.execute(
        "UPDATE resolutions SET calibration_checked_at = '2020-01-01T00:00:00+00:00'
         WHERE condition_id = '0xnone'",
        [],
    )
    .unwrap();
    let unpriced = db::query_unpriced_resolutions(&conn, 3, 10).unwrap();
    let ids: Vec<&str> = unpriced.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(ids, ["0xnew", "0xnone"]);
}

// ── cutoffs against stored RFC 3339 timestamps ──────────────────────────────

fn hours_ago(h: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::hours(h)).to_rfc3339()
}

#[test]
fn prune_deletes_rows_older_than_the_cutoff_on_the_cutoff_day() {
    let (mut conn, _) = temp_db();
    // An hour old: past a `keep_days = 0` cutoff, on the cutoff's calendar day.
    db::insert_snapshots(&mut conn, &[snap(&hours_ago(1), "0xold", "Yes", 0.6)]).unwrap();
    db::insert_resolutions(&mut conn, &[resolution("0xold", "Yes")]).unwrap();
    db::update_calibration_price(&conn, "0xold", 0.6, 3).unwrap();

    let pruned = db::prune_resolved_snapshots(&mut conn, 0).unwrap();
    assert_eq!(pruned.rows_deleted, 1);
    assert_eq!(pruned.markets_pruned, 1);
}

#[test]
fn net_worth_history_starts_at_the_cutoff_instant() {
    let (conn, _) = temp_db();
    db::insert_net_worth(&conn, &hours_ago(365 * 24 + 1), 10.0, 5.0, 15.0).unwrap();
    db::insert_net_worth(&conn, &hours_ago(364 * 24), 20.0, 5.0, 25.0).unwrap();

    let history = db::query_net_worth_history(&conn).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].1, 25.0);
}

// ── query_calibration ───────────────────────────────────────────────────────

#[test]
fn calibration_buckets_with_stored_prices() {
    let (mut conn, _) = temp_db();

    // Two markets with calibration prices at 3h
    let rows = vec![
        ResolutionRow {
            condition_id: "0xc1".to_string(),
            question: "C1".to_string(),
            slug: "c1".to_string(),
            end_date: "2025-06-01T12:00:00Z".to_string(),
            resolution: "Yes".to_string(),
            last_trade_price: None,
            clob_token_id: Some("t1".to_string()),
            group_slug: String::new(),
        },
        ResolutionRow {
            condition_id: "0xc2".to_string(),
            question: "C2".to_string(),
            slug: "c2".to_string(),
            end_date: "2025-06-01T12:00:00Z".to_string(),
            resolution: "No".to_string(),
            last_trade_price: None,
            clob_token_id: Some("t2".to_string()),
            group_slug: String::new(),
        },
    ];
    db::insert_resolutions(&mut conn, &rows).unwrap();

    // 0xc1: Yes at price 0.85 → bucket 8 (80-90%), resolved Yes → correct
    db::update_calibration_price(&conn, "0xc1", 0.85, 3).unwrap();
    // 0xc2: Yes at price 0.25 → bucket 2 (20-30%), resolved No → correct
    db::update_calibration_price(&conn, "0xc2", 0.25, 3).unwrap();

    let buckets = db::query_calibration(&conn, 3).unwrap();

    // Bucket 2 (20-30%): 0 yes out of 1 total
    assert_eq!(buckets[2], (0, 1));
    // Bucket 8 (80-90%): 1 yes out of 1 total
    assert_eq!(buckets[8], (1, 1));
    // Other buckets empty
    assert_eq!(buckets[0], (0, 0));
    assert_eq!(buckets[5], (0, 0));
}

#[test]
fn calibration_bucket_edges() {
    assert_eq!(db::calibration_bucket(0.0), None);
    assert_eq!(db::calibration_bucket(0.009), None);
    assert_eq!(db::calibration_bucket(0.01), Some(0));
    assert_eq!(db::calibration_bucket(0.0999), Some(0));
    // A bucket starts at its lower edge, for every tenth.
    for i in 1..10 {
        assert_eq!(db::calibration_bucket(i as f64 / 10.0), Some(i), "{i}");
        assert_eq!(db::calibration_bucket(1.0 - i as f64 / 10.0), Some(10 - i));
    }
    assert_eq!(db::calibration_bucket(0.7999), Some(7));
    assert_eq!(db::calibration_bucket(0.99), Some(9));
    assert_eq!(db::calibration_bucket(1.0 - 0.01), Some(9));
    assert_eq!(db::calibration_bucket(0.991), None);
    assert_eq!(db::calibration_bucket(1.0), None);
}

#[test]
fn calibration_query_buckets_edges_and_skips_uncounted_rows() {
    let (mut conn, _) = temp_db();
    let row = |cid: &str, resolution: &str| ResolutionRow {
        condition_id: cid.to_string(),
        question: cid.to_string(),
        slug: cid.to_string(),
        end_date: "2025-06-01T12:00:00Z".to_string(),
        resolution: resolution.to_string(),
        last_trade_price: None,
        clob_token_id: Some(cid.to_string()),
        group_slug: String::new(),
    };
    let priced = [
        ("0xedge", "Yes", 0.80, 3),     // exactly 80%: the 80–90% bucket
        ("0xbelow", "No", 0.7999, 3),   // just under: 70–80%
        ("0xsame", "No", 0.85, 3),      // a second market in 80–90%
        ("0xtop", "Yes", 0.99, 3),      // the last counted price
        ("0xover", "Yes", 0.995, 3),    // above 0.99: not counted
        ("0xunder", "No", 0.005, 3),    // below 0.01: not counted
        ("0xhorizon", "Yes", 0.85, 24), // another horizon: not counted
        ("0xother", "Draw", 0.85, 3),   // neither yes nor no: not counted
    ];
    let mut rows: Vec<ResolutionRow> = priced.iter().map(|p| row(p.0, p.1)).collect();
    rows.push(row("0xunpriced", "Yes"));
    db::insert_resolutions(&mut conn, &rows).unwrap();
    for (cid, _, price, hours) in priced {
        db::update_calibration_price(&conn, cid, price, hours).unwrap();
    }

    let buckets = db::query_calibration(&conn, 3).unwrap();
    assert_eq!(buckets[7], (0, 1));
    assert_eq!(buckets[8], (1, 2));
    assert_eq!(buckets[9], (1, 1));
    assert_eq!(buckets.iter().map(|b| b.1).sum::<usize>(), 4);
}

// ── query_unresolved_closed ─────────────────────────────────────────────────

#[test]
fn unresolved_closed_finds_candidates() {
    let (mut conn, _) = temp_db();

    // Closed market without a resolution
    let mut s = snap("2025-01-01T00:00:00Z", "0xclosed", "Yes", 0.90);
    s.status = "Closed".to_string();
    db::insert_snapshots(&mut conn, &[s]).unwrap();

    let candidates = db::query_unresolved_closed(&conn, "2026-06-06T00:00:00Z").unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].0, "0xclosed");
}

#[test]
fn unresolved_closed_finds_past_dated_active() {
    let (mut conn, _) = temp_db();

    // Active market (never flips to Closed in our snapshots) whose end_date has
    // already passed — e.g. a resolved daily weather market. Must be a candidate.
    let mut s = snap("2025-01-01T00:00:00Z", "0xweather", "Yes", 0.88);
    s.status = "Active".to_string();
    s.end_date = "2026-05-12T16:00:00Z".to_string();
    db::insert_snapshots(&mut conn, &[s]).unwrap();

    let candidates = db::query_unresolved_closed(&conn, "2026-06-06T00:00:00Z").unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].0, "0xweather");
}

#[test]
fn unresolved_closed_excludes_resolved() {
    let (mut conn, _) = temp_db();

    // Closed market that IS resolved
    let mut s = snap("2025-01-01T00:00:00Z", "0xresolved", "Yes", 0.95);
    s.status = "Closed".to_string();
    db::insert_snapshots(&mut conn, &[s]).unwrap();
    db::insert_resolutions(&mut conn, &[resolution("0xresolved", "Yes")]).unwrap();

    let candidates = db::query_unresolved_closed(&conn, "2026-06-06T00:00:00Z").unwrap();
    assert!(candidates.is_empty());
}

#[test]
fn unresolved_closed_excludes_active() {
    let (mut conn, _) = temp_db();

    // Active market (not closed) with a future end_date (2030) — not yet
    // resolvable, must be excluded.
    let s = snap("2025-01-01T00:00:00Z", "0xactive", "Yes", 0.60);
    db::insert_snapshots(&mut conn, &[s]).unwrap();

    let candidates = db::query_unresolved_closed(&conn, "2026-06-06T00:00:00Z").unwrap();
    assert!(candidates.is_empty());
}

// ── query_calibration: snapshot fallback ───────────────────────────────────

fn resolution_closing_june_1(cid: &str, res: &str) -> ResolutionRow {
    ResolutionRow {
        condition_id: cid.to_string(),
        question: format!("Q {}", cid),
        slug: format!("slug-{}", cid),
        end_date: "2025-06-01T12:00:00Z".to_string(),
        resolution: res.to_string(),
        last_trade_price: None,
        clob_token_id: Some(format!("tok-{}", cid)),
        group_slug: String::new(),
    }
}

#[test]
fn calibration_falls_back_to_snapshot_without_stored_price() {
    let (mut conn, _) = temp_db();

    // Five markets closing 2025-06-01 12:00, each with a snapshot taken 4 hours
    // before close (-4h ≤ -3h, so it qualifies as the 3h fallback price).
    let cids: Vec<String> = (0..5).map(|i| format!("0xs{}", i)).collect();
    let rows: Vec<_> = cids
        .iter()
        .enumerate()
        .map(|(i, cid)| {
            let mut r = resolution_closing_june_1(cid, if i % 2 == 0 { "Yes" } else { "No" });
            // Resolutions from the helper carry no calibration_price — fallback path will hit.
            r.clob_token_id = None;
            r
        })
        .collect();
    db::insert_resolutions(&mut conn, &rows).unwrap();

    // Snapshot 4h before close (end_date = 2025-06-01T12:00:00Z → snapshot at 08:00).
    // Even-indexed markets resolve YES with yes_price 0.80 (correct).
    // Odd-indexed  markets resolve NO  with yes_price 0.20 (correct).
    let snaps: Vec<_> = cids
        .iter()
        .enumerate()
        .map(|(i, cid)| {
            let price = if i % 2 == 0 { 0.80 } else { 0.20 };
            SnapshotRow {
                snapshot_at: "2025-06-01T08:00:00Z".to_string(),
                condition_id: cid.clone(),
                question: format!("Q {}", cid),
                slug: format!("slug-{}", cid),
                category: "test".to_string(),
                status: "Closed".to_string(),
                end_date: "2025-06-01T12:00:00Z".to_string(),
                volume: 10000.0,
                liquidity: 5000.0,
                outcome: "Yes".to_string(),
                price,
            }
        })
        .collect();
    db::insert_snapshots(&mut conn, &snaps).unwrap();

    let buckets = db::query_calibration(&conn, 3).unwrap();
    assert_eq!(buckets[8], (3, 3), "0.80 snapshots, all resolved YES");
    assert_eq!(buckets[2], (0, 2), "0.20 snapshots, all resolved NO");
}
