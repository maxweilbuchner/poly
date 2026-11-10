//! The market snapshot pass — one sweep of Gamma's active markets into the
//! `snapshots` table plus the resolution update — shared by the TUI's hourly
//! task and `poly collect`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::client::PolyClient;
use crate::persist::{self, SnapshotMeta};
use crate::tui::market_category;
use crate::types::MarketStatus;

/// Seconds between scheduled snapshots.
pub const SNAPSHOT_INTERVAL_SECS: i64 = 3600;

/// What one completed pass did.
pub struct SnapshotPass {
    /// Markets written to `snapshots`.
    pub markets: usize,
    /// Condition IDs of the resolutions recorded by this pass.
    pub new_resolved_ids: Vec<String>,
    /// The resolutions fetch failed part-way; the snapshot itself was written.
    pub resolution_error: Option<String>,
}

/// Runs one snapshot pass. Snapshot rows are accumulated and written in a
/// single transaction once every page has arrived, so a pass that fails or is
/// interrupted while fetching leaves the database untouched.
pub async fn snapshot_pass(
    client: Arc<PolyClient>,
    db_path: PathBuf,
    known_resolved_ids: &HashSet<String>,
    on_progress: impl Fn(usize),
) -> Result<SnapshotPass, String> {
    tracing::info!("starting market snapshot");
    use crate::db::{ResolutionRow, SnapshotRow};
    use futures_util::future::join_all;

    const PAGE: usize = 100;
    const CONCURRENCY: usize = 8;

    let snapshot_at = chrono::Utc::now().to_rfc3339();
    let mut offset = 0usize;
    let mut total_markets = 0usize;
    let mut snapshot_rows: Vec<SnapshotRow> = Vec::new();

    // ── Snapshot fetch loop ───────────────────────────────────────────────
    loop {
        let futs: Vec<_> = (0..CONCURRENCY)
            .map(|i| {
                let c = Arc::clone(&client);
                let off = offset + i * PAGE;
                async move { c.get_markets_page_snapshot(off, PAGE).await }
            })
            .collect();

        let results = join_all(futs).await;
        let mut reached_end = false;

        for result in results {
            match result {
                Ok(page) => {
                    let short = page.len() < PAGE;
                    offset += page.len();

                    for market in &page {
                        let cat = market_category(market).unwrap_or("").to_string();
                        let status = match market.status {
                            MarketStatus::Active => "Active",
                            MarketStatus::Closed => "Closed",
                            MarketStatus::Unknown => "Unknown",
                        };
                        let end_date = market.end_date.as_deref().unwrap_or("").to_string();
                        for outcome in &market.outcomes {
                            snapshot_rows.push(SnapshotRow {
                                snapshot_at: snapshot_at.clone(),
                                condition_id: market.condition_id.clone(),
                                question: market.question.clone(),
                                slug: market.slug.clone(),
                                category: cat.clone(),
                                status: status.to_string(),
                                end_date: end_date.clone(),
                                volume: market.volume,
                                liquidity: market.liquidity,
                                outcome: outcome.name.clone(),
                                price: outcome.price,
                            });
                        }
                    }

                    total_markets += page.len();
                    on_progress(total_markets);

                    if short {
                        reached_end = true;
                        break;
                    }
                }
                Err(crate::error::AppError::Api { status: 422, .. }) => {
                    // Gamma caps `offset` for markets list queries (~10k).
                    // Past that it returns 422; treat as end-of-data so the
                    // snapshot completes with whatever we've collected.
                    reached_end = true;
                    break;
                }
                Err(e) => {
                    return Err(format!("Fetch error: {}", e));
                }
            }
        }

        if reached_end {
            break;
        }
    }

    // ── Persist snapshot rows to DB ───────────────────────────────────────
    let db_p = db_path.clone();
    match tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
        let mut conn = crate::db::open(&db_p)?;
        crate::db::insert_snapshots(&mut conn, &snapshot_rows)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            return Err(format!("DB write error: {}", e));
        }
        Err(_) => {
            tracing::error!("snapshot DB task panicked");
            return Err("DB task panicked".to_string());
        }
    }

    // ── Resolutions pass ──────────────────────────────────────────────────
    // Fetch recently-resolved markets from the API and buffer any we haven't
    // seen yet.  Deduplication against the full history is done via the DB's
    // PRIMARY KEY once we batch-insert below.
    let mut res_rows: Vec<ResolutionRow> = Vec::new();
    let mut seen_in_run: HashSet<String> = HashSet::new();
    let mut resolution_error = None;

    // One-time backfill: if any resolved markets are missing their CLOB token ID
    // (e.g. they were stored before that column existed), we disable the early-stop
    // and include those known rows so insert_resolutions can UPDATE them via COALESCE.
    let needs_token_backfill = {
        let db_p = db_path.clone();
        tokio::task::spawn_blocking(move || -> bool {
            crate::db::open(&db_p)
                .and_then(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM resolutions WHERE clob_token_id IS NULL \
                     AND LOWER(resolution) IN ('yes','no')",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                })
                .map(|n| n > 0)
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    };

    const RES_PAGE: usize = 500;
    const RES_MAX_PAGES: usize = 20; // up to 10 000 most-recently-resolved markets

    'res_loop: for page_idx in 0..RES_MAX_PAGES {
        let res_offset = page_idx * RES_PAGE;
        match client.get_resolved_markets_page(res_offset, RES_PAGE).await {
            Ok(page) => {
                let is_last = page.len() < RES_PAGE;
                let mut new_this_page = 0usize;
                let mut backfill_this_page = 0usize;
                for r in &page {
                    let is_new = !known_resolved_ids.contains(&r.condition_id)
                        && !seen_in_run.contains(&r.condition_id);
                    if is_new {
                        res_rows.push(ResolutionRow {
                            condition_id: r.condition_id.clone(),
                            question: r.question.clone(),
                            slug: r.slug.clone(),
                            end_date: r.end_date.as_deref().unwrap_or("").to_string(),
                            resolution: r.resolution.clone(),
                            last_trade_price: r.last_trade_price,
                            clob_token_id: r.clob_token_id.clone(),
                            group_slug: r.group_slug.clone(),
                        });
                        seen_in_run.insert(r.condition_id.clone());
                        new_this_page += 1;
                    } else if needs_token_backfill && r.clob_token_id.is_some() {
                        // Known market but its clob_token_id may be NULL in the DB.
                        // INSERT OR IGNORE will skip the duplicate; the UPDATE COALESCE
                        // will fill in the token ID without touching other columns.
                        res_rows.push(ResolutionRow {
                            condition_id: r.condition_id.clone(),
                            question: r.question.clone(),
                            slug: r.slug.clone(),
                            end_date: r.end_date.as_deref().unwrap_or("").to_string(),
                            resolution: r.resolution.clone(),
                            last_trade_price: r.last_trade_price,
                            clob_token_id: r.clob_token_id.clone(),
                            group_slug: r.group_slug.clone(),
                        });
                        backfill_this_page += 1;
                    }
                }
                // Early stop: a full page with no new data and no backfill work means
                // we've caught up. When needs_token_backfill is true we keep paging
                // until we've seen every market that might need its token ID filled in.
                if is_last || (new_this_page == 0 && backfill_this_page == 0) {
                    break 'res_loop;
                }
            }
            Err(e) => {
                // Non-fatal — log but continue.
                resolution_error = Some(format!("Resolution fetch error: {}", e));
                break 'res_loop;
            }
        }
    }

    // Collect IDs before moving res_rows into spawn_blocking.
    let new_api_ids: Vec<String> = res_rows.iter().map(|r| r.condition_id.clone()).collect();
    let db_p = db_path.clone();
    let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<usize> {
        let mut conn = crate::db::open(&db_p)?;
        crate::db::insert_resolutions(&mut conn, &res_rows)
    })
    .await;

    // ── Cross-reference pass ──────────────────────────────────────────────
    // Query the DB for Closed markets that still lack a resolution — these
    // fell outside the 10 000-entry API window above.
    let db_p = db_path.clone();
    let now_rfc3339 = chrono::Utc::now().to_rfc3339();
    let mut candidates = tokio::task::spawn_blocking(move || -> rusqlite::Result<Vec<_>> {
        let conn = crate::db::open(&db_p)?;
        crate::db::query_unresolved_closed(&conn, &now_rfc3339)
    })
    .await
    .unwrap_or(Ok(vec![]))
    .unwrap_or_default();

    const XREF_CAP: usize = 2_000;
    const XREF_CONCURRENCY: usize = 16;

    candidates.sort_unstable_by(|a, b| {
        b.3.as_deref()
            .unwrap_or("")
            .cmp(a.3.as_deref().unwrap_or(""))
    });
    candidates.truncate(XREF_CAP);

    let mut xref_rows: Vec<ResolutionRow> = Vec::new();
    for chunk in candidates.chunks(XREF_CONCURRENCY) {
        let futs: Vec<_> = chunk
            .iter()
            .map(|(cid, _, _, _)| {
                let c = Arc::clone(&client);
                let cid = cid.clone();
                async move { c.get_market_resolution(&cid).await }
            })
            .collect();

        for mr in join_all(futs).await.into_iter().flatten().flatten() {
            xref_rows.push(ResolutionRow {
                condition_id: mr.condition_id.clone(),
                question: mr.question.clone(),
                slug: mr.slug.clone(),
                end_date: mr.end_date.as_deref().unwrap_or("").to_string(),
                resolution: mr.resolution.clone(),
                last_trade_price: mr.last_trade_price,
                clob_token_id: mr.clob_token_id.clone(),
                group_slug: mr.group_slug.clone(),
            });
        }
    }

    let mut all_new_ids = new_api_ids;
    all_new_ids.extend(xref_rows.iter().map(|r| r.condition_id.clone()));

    let db_p = db_path.clone();
    let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<usize> {
        let mut conn = crate::db::open(&db_p)?;
        crate::db::insert_resolutions(&mut conn, &xref_rows)
    })
    .await;

    tracing::info!(total_markets, "market snapshot complete");
    Ok(SnapshotPass {
        markets: total_markets,
        new_resolved_ids: all_new_ids,
        resolution_error,
    })
}

/// One `poly collect` run. Returns `Ok(None)` when no pass was due: one
/// finished less than `interval_secs` ago, or another process (the TUI, a
/// second collector) is running one right now.
pub async fn collect_once(
    client: Arc<PolyClient>,
    db_path: PathBuf,
    interval_secs: i64,
) -> Result<Option<SnapshotPass>, String> {
    if persist::claim_snapshot(Some(interval_secs)).is_err() {
        return Ok(None);
    }
    let db_p = db_path.clone();
    let known = tokio::task::spawn_blocking(move || {
        crate::db::open(&db_p)
            .and_then(|c| crate::db::load_resolved_ids(&c))
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();

    match snapshot_pass(client, db_path, &known, |_| {}).await {
        Ok(pass) => {
            persist::save_snapshot_meta(&SnapshotMeta {
                last_snapshot_at: Some(chrono::Utc::now().to_rfc3339()),
                last_snapshot_count: pass.markets,
                started_at: None,
            });
            Ok(Some(pass))
        }
        Err(e) => {
            persist::release_snapshot_claim();
            Err(e)
        }
    }
}
