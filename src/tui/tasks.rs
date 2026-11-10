use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::client::PolyClient;
use crate::types::{Market, MarketStatus, OrderBook, PlaceOrderParams, PricePoint, Side};

use super::state::{market_category, AnalyticsStats, App, AppEvent, CALIBRATION_HOURS};

pub fn copy_to_clipboard(text: &str) {
    use std::io::Write;

    // Platform-specific clipboard commands, tried in order.
    let candidates: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["pbcopy"]]
    } else if cfg!(target_os = "windows") {
        &[&["clip.exe"]]
    } else {
        // Linux / BSD — prefer xclip, fall back to xsel, then wl-copy (Wayland)
        &[
            &["xclip", "-selection", "clipboard"],
            &["xsel", "--clipboard", "--input"],
            &["wl-copy"],
        ]
    };

    for cmd in candidates {
        let program = cmd[0];
        let args = &cmd[1..];
        if let Ok(mut child) = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            if let Some(stdin) = child.stdin.as_mut() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
            return;
        }
    }
    tracing::warn!("no clipboard command available");
}

pub fn spawn_load_markets(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>, max: usize) {
    tokio::spawn(async move {
        use futures_util::future::join_all;

        // Gamma caps `limit` at 100 server-side regardless of what we ask for,
        // so PAGE must match — otherwise a full 100-item page reads as "short"
        // and pagination terminates after one round.
        const PAGE: usize = 100;
        const CONCURRENCY: usize = 8;
        let mut offset = 0usize;
        let mut is_first = true;
        let mut sent_final = false;

        loop {
            let remaining = max.saturating_sub(offset);
            if remaining == 0 {
                break;
            }

            let n_pages = CONCURRENCY.min(remaining.div_ceil(PAGE));

            // Launch up to CONCURRENCY page fetches in parallel.
            let futs: Vec<_> = (0..n_pages)
                .map(|i| {
                    let c = Arc::clone(&client);
                    let off = offset + i * PAGE;
                    async move { c.get_markets_page(off, PAGE).await }
                })
                .collect();

            let results = join_all(futs).await;

            // Collect pages in order; stop at the first short page or error.
            let mut pages: Vec<Vec<Market>> = Vec::new();
            let mut reached_end = false;

            for result in results {
                match result {
                    Ok(page) => {
                        let short = page.len() < PAGE;
                        offset += page.len();
                        pages.push(page);
                        if short {
                            reached_end = true;
                            break;
                        }
                    }
                    Err(crate::error::AppError::Api { status: 422, .. }) => {
                        // Gamma caps `offset` for markets list queries (~10k);
                        // past that it returns 422. Treat as end-of-data.
                        reached_end = true;
                        break;
                    }
                    Err(e) => {
                        if is_first {
                            let _ = tx.send(AppEvent::Error(e));
                            return;
                        }
                        reached_end = true;
                        break;
                    }
                }
            }

            // Flatten and send.
            let batch: Vec<Market> = pages.into_iter().flatten().collect();
            let empty_batch = batch.is_empty();
            if !empty_batch {
                if is_first {
                    let _ = tx.send(AppEvent::MarketsLoaded(batch, reached_end));
                    is_first = false;
                } else {
                    let _ = tx.send(AppEvent::MarketsAppended(batch, reached_end));
                }
                if reached_end {
                    sent_final = true;
                }
            }

            if reached_end {
                break;
            }
        }

        // If pagination ended by hitting `max` (no short page seen), we never
        // flagged any batch as final — emit an empty terminal append so the UI
        // can clear `markets_loading_more`.
        if !sent_final {
            if is_first {
                let _ = tx.send(AppEvent::MarketsLoaded(Vec::new(), true));
            } else {
                let _ = tx.send(AppEvent::MarketsAppended(Vec::new(), true));
            }
        }
    });
}

pub fn spawn_load_detail(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>, market: Market) {
    tokio::spawn(async move {
        let mut books = Vec::new();
        for outcome in &market.outcomes {
            if outcome.token_id.is_empty() {
                continue;
            }
            match client.get_order_book(&outcome.token_id).await {
                Ok(book) => books.push((outcome.name.clone(), book)),
                Err(e) => {
                    let _ = tx.send(AppEvent::Error(e));
                    return;
                }
            }
        }
        let _ = tx.send(AppEvent::MarketDetailLoaded(Box::new(market), books));
    });
}

/// Fetch a market by condition ID (falling back to token ID lookup for neg-risk
/// markets) and then load its order books.
pub fn spawn_load_detail_by_id(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    condition_id: String,
    token_id: String,
    market_question: String,
) {
    tokio::spawn(async move {
        // Try condition ID first.
        // Neg-risk markets return 422 (Err) — their position asset is NOT a
        // CLOB token ID, so the clobTokenIds fallback would return the WRONG
        // market.  For those we search by question text instead.
        // Normal 404 (Ok(None)) can still try the token ID fallback safely.
        let market = match client.get_market_by_id(&condition_id).await {
            Ok(Some(m)) => m,
            Ok(None) => {
                // Normal not-found — token ID fallback is safe here
                match client.get_market_by_token_id(&token_id).await {
                    Ok(Some(m)) => m,
                    Ok(None) => {
                        let _ = tx.send(AppEvent::Error(crate::error::AppError::Api {
                            status: 404,
                            message: "Market not found".to_string(),
                        }));
                        return;
                    }
                    Err(e) => {
                        let _ = tx.send(AppEvent::Error(e));
                        return;
                    }
                }
            }
            // Protocol V2: a stub market built from position data below
            // would be tradable, so surface the refusal instead.
            Err(e) if crate::client::is_protocol_v2_error(&e) => {
                let _ = tx.send(AppEvent::Error(e));
                return;
            }
            Err(_) => {
                // Likely neg-risk (422) — search by question text
                let found = if !market_question.is_empty() {
                    client
                        .get_market_by_question(&market_question)
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                };
                match found {
                    Some(m) => m,
                    None => {
                        // Build a minimal Market from position data so we at
                        // least show the correct question instead of wrong data.
                        use crate::types::Outcome;
                        Market {
                            condition_id: condition_id.clone(),
                            question: market_question.clone(),
                            description: None,
                            slug: String::new(),
                            group_slug: String::new(),
                            status: MarketStatus::Active,
                            end_date: None,
                            volume: 0.0,
                            liquidity: 0.0,
                            outcomes: vec![Outcome {
                                name: "Yes".into(),
                                token_id: token_id.clone(),
                                price: 0.0,
                                bid: 0.0,
                                ask: 0.0,
                                bid_depth: 0.0,
                                ask_depth: 0.0,
                            }],
                            category: None,
                            tags: vec![],
                            neg_risk: true,
                            best_bid: None,
                            best_ask: None,
                            day_change: None,
                            volume_24h: 0.0,
                        }
                    }
                }
            }
        };
        let mut books = Vec::new();
        for outcome in &market.outcomes {
            if outcome.token_id.is_empty() {
                continue;
            }
            match client.get_order_book(&outcome.token_id).await {
                Ok(book) => books.push((outcome.name.clone(), book)),
                Err(e) => {
                    let _ = tx.send(AppEvent::Error(e));
                    return;
                }
            }
        }
        let _ = tx.send(AppEvent::MarketDetailLoaded(Box::new(market), books));
    });
}

pub fn spawn_load_price_history(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    market: &Market,
    interval: &'static str,
) {
    let condition_id = market.condition_id.clone();
    let outcome_names: Vec<String> = market.outcomes.iter().map(|o| o.name.clone()).collect();
    // prices-history takes token ids only: chart the first (Yes) outcome.
    let Some(token_id) = market
        .outcomes
        .first()
        .map(|o| o.token_id.clone())
        .filter(|t| !t.is_empty())
    else {
        return;
    };
    let fidelity = if interval == "1d" { 60 } else { 480 };
    tokio::spawn(async move {
        if let Ok(points) = client
            .get_price_history(&token_id, interval, fidelity)
            .await
        {
            // One token's history: binary markets derive the No series as
            // 1 − p; anything else gets a single "Price" series.
            let data = if outcome_names.len() == 2 {
                // Binary: Yes price = p, No price = 1 - p
                let yes: Vec<PricePoint> = points.clone();
                let no: Vec<PricePoint> = points.iter().map(|&(t, p)| (t, 1.0 - p)).collect();
                let yes_name = outcome_names
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Yes".to_string());
                let no_name = outcome_names
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| "No".to_string());
                vec![(yes_name, yes), (no_name, no)]
            } else {
                vec![("Price".to_string(), points)]
            };
            let _ = tx.send(AppEvent::PriceHistoryLoaded(
                condition_id,
                interval.to_string(),
                data,
            ));
        } // Err: silently ignore — sparkline is best-effort
    });
}

pub fn spawn_load_positions(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        match client.get_positions().await {
            Ok(p) => {
                let _ = tx.send(AppEvent::PositionsLoaded(p));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}

pub fn spawn_load_orders(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        match client.get_open_orders().await {
            Ok(o) => {
                let _ = tx.send(AppEvent::OrdersLoaded(o));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}

pub fn spawn_load_balance(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        let balance = client.get_balance().await.unwrap_or(0.0);
        let allowance = client.get_allowance().await.unwrap_or(0.0);
        let _ = tx.send(AppEvent::BalanceLoaded(balance, allowance));
    });
}

pub fn spawn_log_net_worth(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    db_path: std::path::PathBuf,
) {
    tokio::spawn(async move {
        // Fetch balance and positions concurrently.
        let (bal_result, pos_result) = tokio::join!(client.get_balance(), client.get_positions(),);

        // If either API call fails (e.g. no internet), skip logging to avoid
        // recording bogus $0 data points that distort the chart.
        let (balance, positions) = match (bal_result, pos_result) {
            (Ok(b), Ok(p)) => (b, p),
            _ => {
                // Network down (e.g. laptop just woke from sleep). Tell the UI
                // so net_worth_in_progress clears and the next Tick can retry.
                let _ = tx.send(AppEvent::NetWorthLogSkipped);
                return;
            }
        };
        let positions_value: f64 = positions.iter().map(|p| p.size * p.current_price).sum();
        let net_worth = balance + positions_value;

        // Insert into DB and load history.
        let history = tokio::task::spawn_blocking(move || -> Vec<(f64, f64)> {
            let conn = match crate::db::open(&db_path) {
                Ok(c) => c,
                Err(_) => return vec![],
            };
            let logged_at = chrono::Utc::now().to_rfc3339();
            let _ =
                crate::db::insert_net_worth(&conn, &logged_at, balance, positions_value, net_worth);
            crate::db::query_net_worth_history(&conn).unwrap_or_default()
        })
        .await
        .unwrap_or_default();

        let _ = tx.send(AppEvent::NetWorthLogged(
            balance,
            positions_value,
            net_worth,
            history,
        ));
    });
}

pub fn spawn_load_net_worth_history(tx: UnboundedSender<AppEvent>, db_path: std::path::PathBuf) {
    tokio::task::spawn_blocking(move || {
        let history = crate::db::open(&db_path)
            .and_then(|c| crate::db::query_net_worth_history(&c))
            .unwrap_or_default();
        if !history.is_empty() {
            let _ = tx.send(AppEvent::NetWorthHistoryLoaded(history));
        }
    });
}

pub fn spawn_load_viewer_positions(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    address: String,
) {
    tokio::spawn(async move {
        match client.get_positions_for_address(&address).await {
            Ok(p) => {
                let _ = tx.send(AppEvent::ViewerPositionsLoaded(p));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}

pub fn spawn_redeem_position(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    condition_id: String,
) {
    tokio::spawn(async move {
        match client.redeem_position(&condition_id).await {
            Ok(tx_hash) => {
                let _ = tx.send(AppEvent::Redeemed(tx_hash));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}

pub fn spawn_redeem_all(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    condition_ids: Vec<String>,
) {
    tokio::spawn(async move {
        let total = condition_ids.len();
        let mut succeeded = 0usize;
        let mut last_hash = String::new();
        for cid in &condition_ids {
            match client.redeem_position(cid).await {
                Ok(hash) => {
                    succeeded += 1;
                    last_hash = hash;
                }
                Err(e) => {
                    let _ = tx.send(AppEvent::Error(e));
                }
            }
        }
        if succeeded > 0 {
            let msg = if succeeded == total {
                format!(
                    "Redeemed {} position{} — last tx: {}",
                    succeeded,
                    if succeeded == 1 { "" } else { "s" },
                    last_hash
                )
            } else {
                format!(
                    "Redeemed {}/{} positions — last tx: {}",
                    succeeded, total, last_hash
                )
            };
            let _ = tx.send(AppEvent::Redeemed(msg));
        }
    });
}

// ── Analytics computation ─────────────────────────────────────────────────────

/// Refresh the Analytics figures. Only one compute-and-fetch task runs at a
/// time: a request made while one is running is carried out once it ends
/// (see `AppEvent::AnalyticsTaskDone`), so two tasks never fetch the same
/// calibration prices side by side.
pub fn request_analytics(app: &mut App, tx: &UnboundedSender<AppEvent>, client: &Arc<PolyClient>) {
    if app.analytics_running {
        app.analytics_rerun = true;
        return;
    }
    app.analytics_running = true;
    app.analytics_loading = true;
    let (db_path, tx, client) = (app.db_path.clone(), tx.clone(), Arc::clone(client));
    tokio::spawn(async move {
        compute_analytics(db_path, &tx, client).await;
        let _ = tx.send(AppEvent::AnalyticsTaskDone);
    });
}

async fn compute_analytics(
    db_path: std::path::PathBuf,
    tx: &UnboundedSender<AppEvent>,
    client: Arc<PolyClient>,
) {
    let calibration_hours = CALIBRATION_HOURS;
    {
        // Render whatever's already in the DB immediately so the tab stops
        // showing "Computing analytics…" before the network fetch finishes.
        match compute_analytics_stats(db_path.clone()).await {
            Ok(stats) => {
                let _ = tx.send(AppEvent::AnalyticsComputed(Box::new(stats)));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::AnalyticsError(e));
                return;
            }
        }

        // ── Calibration price fetch ───────────────────────────────────────────
        // Fetch CLOB price-history for resolved markets that don't yet have a
        // calibration price stored at the requested horizon. After the fetch
        // completes (and only if any new prices arrived), recompute and resend.
        const CAL_BATCH: usize = 5_000;
        const CAL_CONCURRENCY: usize = 32;
        let unpriced: Vec<(String, String, String)> = {
            let db = db_path.clone();
            let h = calibration_hours;
            tokio::task::spawn_blocking(move || {
                crate::db::open(&db)
                    .and_then(|c| crate::db::query_unpriced_resolutions(&c, h, CAL_BATCH))
            })
            .await
            .unwrap_or(Ok(vec![]))
            .unwrap_or_default()
        };

        if unpriced.is_empty() {
            return;
        }

        use futures_util::future::join_all;
        let total_unpriced = unpriced.len();
        let mut fetch_done = 0usize;
        let mut new_prices_total = 0usize;
        let _ = tx.send(AppEvent::CalibrationFetchProgress(0, total_unpriced));

        for chunk in unpriced.chunks(CAL_CONCURRENCY) {
            let futs: Vec<_> = chunk
                .iter()
                .map(|(cid, token_id, end_date)| {
                    let c = Arc::clone(&client);
                    let cid = cid.clone();
                    let token_id = token_id.clone();
                    let end_date = end_date.clone();
                    let hours = calibration_hours;
                    // `Some((cid, price))`: `price` is `None` when there is
                    // definitely nothing to fetch. `None`: the request failed
                    // and the row is tried again next time.
                    async move {
                        let Ok(end) = end_date.parse::<chrono::DateTime<chrono::Utc>>() else {
                            return Some((cid, None));
                        };
                        let price = c
                            .get_calibration_price(&token_id, end.timestamp(), hours)
                            .await
                            .ok()?;
                        Some((cid, price))
                    }
                })
                .collect();

            let results = join_all(futs).await;
            fetch_done += chunk.len();
            let _ = tx.send(AppEvent::CalibrationFetchProgress(
                fetch_done,
                total_unpriced,
            ));

            let db = db_path.clone();
            let h = calibration_hours;
            let written: usize = tokio::task::spawn_blocking(move || -> usize {
                let Ok(conn) = crate::db::open(&db) else {
                    return 0;
                };
                let mut written = 0usize;
                for (cid, price) in results.into_iter().flatten() {
                    match price {
                        Some(price) => {
                            if crate::db::update_calibration_price(&conn, &cid, price, h).is_ok() {
                                written += 1;
                            }
                        }
                        None => {
                            let _ = crate::db::mark_calibration_checked(&conn, &cid);
                        }
                    }
                }
                written
            })
            .await
            .unwrap_or(0);
            new_prices_total += written;
        }

        if new_prices_total > 0 {
            let _ = tx.send(match compute_analytics_stats(db_path).await {
                Ok(stats) => AppEvent::AnalyticsComputed(Box::new(stats)),
                Err(e) => AppEvent::AnalyticsError(e),
            });
        } else {
            // Still need to clear the calibration-fetch spinner.
            let _ = tx.send(AppEvent::CalibrationFetchProgress(0, 0));
        }
    }
}

async fn compute_analytics_stats(db_path: std::path::PathBuf) -> Result<AnalyticsStats, String> {
    tokio::task::spawn_blocking(move || read_analytics_stats(&db_path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Read the Analytics figures. Any failure is returned rather than read as
/// zeros: a locked database must not look like an empty one.
pub(super) fn read_analytics_stats(db_path: &std::path::Path) -> rusqlite::Result<AnalyticsStats> {
    let conn = crate::db::open(db_path)?;
    let (snapshot_rows, markets_tracked, first_snapshot) = crate::db::query_dataset_summary(&conn)?;
    let (res_yes, res_no, res_other) = crate::db::query_resolution_counts(&conn)?;
    Ok(AnalyticsStats {
        snapshot_rows,
        markets_tracked,
        first_snapshot,
        db_bytes: std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0),
        res_yes,
        res_no,
        res_other,
        calibration: crate::db::query_calibration(&conn, CALIBRATION_HOURS)?,
    })
}

pub fn spawn_snapshot_markets(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    db_path: std::path::PathBuf,
    known_resolved_ids: HashSet<String>,
) {
    tokio::spawn(async move {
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
                        let _ = tx.send(AppEvent::SnapshotProgress(total_markets));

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
                        let _ = tx.send(AppEvent::SnapshotError(format!("Fetch error: {}", e)));
                        return;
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
                let _ = tx.send(AppEvent::SnapshotError(format!("DB write error: {}", e)));
                return;
            }
            Err(_) => {
                tracing::error!("snapshot DB task panicked");
                let _ = tx.send(AppEvent::SnapshotError("DB task panicked".to_string()));
                return;
            }
        }

        // ── Resolutions pass ──────────────────────────────────────────────────
        // Fetch recently-resolved markets from the API and buffer any we haven't
        // seen yet.  Deduplication against the full history is done via the DB's
        // PRIMARY KEY once we batch-insert below.
        let mut res_rows: Vec<ResolutionRow> = Vec::new();
        let mut seen_in_run: HashSet<String> = HashSet::new();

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
                    let _ = tx.send(AppEvent::SnapshotError(format!(
                        "Resolution fetch error: {}",
                        e
                    )));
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
        let new_count = all_new_ids.len();

        let db_p = db_path.clone();
        let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<usize> {
            let mut conn = crate::db::open(&db_p)?;
            crate::db::insert_resolutions(&mut conn, &xref_rows)
        })
        .await;

        let _ = tx.send(AppEvent::ResolutionsUpdated(new_count, all_new_ids));
        tracing::info!(total_markets, "market snapshot complete");
        let _ = tx.send(AppEvent::SnapshotComplete(total_markets));
    });
}

/// Connects to the Polymarket WebSocket order book feed for the given token IDs.
/// Sends `AppEvent::OrderBookUpdated` whenever a `book` snapshot arrives.
/// Disconnects when the cancel receiver fires (or on error), then falls back to HTTP polling.
pub fn spawn_ws_order_book(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_ids: Vec<(String, String)>, // Vec<(outcome_name, token_id)>
    cancel: watch::Receiver<bool>,
) {
    spawn_ws_order_book_at_url(
        client,
        tx,
        token_ids,
        cancel,
        "wss://ws-subscriptions-clob.polymarket.com/ws/market".to_string(),
    );
}

/// Same as [`spawn_ws_order_book`] but accepts a custom WebSocket URL.
/// Exposed for integration tests so they can drive a local mock server.
pub fn spawn_ws_order_book_at_url(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_ids: Vec<(String, String)>,
    mut cancel: watch::Receiver<bool>,
    ws_url: String,
) {
    tokio::spawn(async move {
        use futures_util::{SinkExt, StreamExt};
        use serde::Deserialize;
        use tokio_tungstenite::{connect_async, tungstenite::Message};

        #[derive(Deserialize)]
        struct WsBookEntry {
            price: String,
            size: String,
        }

        #[derive(Deserialize)]
        struct WsBookMsg {
            #[serde(rename = "type")]
            msg_type: String,
            #[serde(default)]
            asset_id: String,
            #[serde(default)]
            bids: Vec<WsBookEntry>,
            #[serde(default)]
            asks: Vec<WsBookEntry>,
        }

        // Keep a cached version of each book so we can send the full list on each update.
        let mut book_cache: Vec<(String, OrderBook)> = token_ids
            .iter()
            .map(|(name, id)| {
                (
                    name.clone(),
                    OrderBook {
                        token_id: id.clone(),
                        bids: vec![],
                        asks: vec![],
                    },
                )
            })
            .collect();

        // WS phase: try to connect and stream updates until the connection drops or cancel fires.
        // Uses a labeled block so any exit (initial failure or mid-session drop) falls through
        // to the HTTP polling fallback below.
        'ws: {
            let ws_stream = match connect_async(ws_url.as_str()).await {
                Ok((stream, _)) => stream,
                Err(_) => break 'ws, // initial connect failed → go straight to HTTP fallback
            };

            let (mut write, mut read) = ws_stream.split();

            // Subscribe to all token IDs.
            let ids_json: Vec<String> = token_ids
                .iter()
                .map(|(_, id)| format!("\"{}\"", id))
                .collect();
            let subscribe = format!(
                r#"{{"assets_ids": [{}], "type": "market"}}"#,
                ids_json.join(", ")
            );
            if write.send(Message::Text(subscribe.into())).await.is_err() {
                break 'ws;
            }

            // Send a ping every 15 s so the server has a reason to reply even on
            // quiet markets.  A 30-second read timeout detects dead TCP: if nothing
            // arrives (including the expected pong) within that window we break to
            // the HTTP polling fallback.
            const PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
            const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
            let mut ping_interval = tokio::time::interval(PING_INTERVAL);
            ping_interval.tick().await; // consume the immediate first tick

            loop {
                tokio::select! {
                    result = tokio::time::timeout(READ_TIMEOUT, read.next()) => {
                        match result {
                            Err(_) => break 'ws, // 30 s silence → dead TCP → HTTP fallback
                            Ok(msg) => match msg {
                                Some(Ok(Message::Text(text))) => {
                                    let msgs: Vec<WsBookMsg> =
                                        match serde_json::from_str::<Vec<WsBookMsg>>(&text)
                                            .or_else(|_| serde_json::from_str::<WsBookMsg>(&text).map(|m| vec![m]))
                                        {
                                            Ok(v) => v,
                                            Err(_) => break 'ws, // unrecognised frame → HTTP fallback
                                        };
                                    for m in msgs {
                                        if m.msg_type != "book" { continue; }
                                        let parse_levels = |entries: Vec<WsBookEntry>| -> Vec<crate::types::PriceLevel> {
                                            let mut levels: Vec<crate::types::PriceLevel> = entries
                                                .into_iter()
                                                .filter_map(|e| {
                                                    let price = e.price.parse().ok()?;
                                                    let size = e.size.parse().ok()?;
                                                    Some(crate::types::PriceLevel { price, size })
                                                })
                                                .collect();
                                            levels.sort_by(|a, b| b.price.total_cmp(&a.price));
                                            levels
                                        };
                                        let mut bids = parse_levels(m.bids);
                                        let mut asks = parse_levels(m.asks);
                                        bids.sort_by(|a, b| b.price.total_cmp(&a.price));
                                        asks.sort_by(|a, b| a.price.total_cmp(&b.price));

                                        if let Some(entry) = book_cache.iter_mut().find(|(_, b)| b.token_id == m.asset_id) {
                                            entry.1.bids = bids;
                                            entry.1.asks = asks;
                                        }
                                        let _ = tx.send(AppEvent::OrderBookUpdated(book_cache.clone()));
                                    }
                                }
                                Some(Ok(Message::Ping(d))) => { let _ = write.send(Message::Pong(d)).await; }
                                Some(Ok(Message::Pong(_))) => {} // keepalive reply — connection is alive
                                Some(Ok(_)) => {}
                                _ => break 'ws, // connection closed or error → HTTP fallback
                            }
                        }
                    }
                    _ = ping_interval.tick() => {
                        if write.send(Message::Ping(Vec::new().into())).await.is_err() {
                            break 'ws;
                        }
                    }
                    _ = cancel.changed() => {
                        if *cancel.borrow() { return; }
                    }
                }
            }
        }

        // HTTP polling fallback — reached on initial WS connect failure or mid-session disconnect.
        loop {
            if *cancel.borrow() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            if *cancel.borrow() {
                return;
            }
            let mut books = Vec::new();
            for (name, token_id) in &token_ids {
                if let Ok(book) = client.get_order_book(token_id).await {
                    books.push((name.clone(), book));
                }
            }
            if !books.is_empty() {
                let _ = tx.send(AppEvent::OrderBookUpdated(books));
            }
        }
    });
}

/// Connects to the Polymarket market channel for the list price feed: live
/// top of book for whatever token set `assets` holds. Sends
/// `AppEvent::ListQuotes` (batched) as quotes change, re-subscribes on the open
/// connection when `assets` changes, and reconnects after a drop — the
/// periodic Gamma reload covers the gap.
pub fn spawn_ws_list_prices(
    tx: UnboundedSender<AppEvent>,
    assets: watch::Receiver<Vec<String>>,
    cancel: watch::Receiver<bool>,
) {
    spawn_ws_list_prices_at_url(
        tx,
        assets,
        cancel,
        "wss://ws-subscriptions-clob.polymarket.com/ws/market".to_string(),
    );
}

/// Same as [`spawn_ws_list_prices`] but accepts a custom WebSocket URL.
/// Exposed for integration tests so they can drive a local mock server.
pub fn spawn_ws_list_prices_at_url(
    tx: UnboundedSender<AppEvent>,
    mut assets: watch::Receiver<Vec<String>>,
    mut cancel: watch::Receiver<bool>,
    ws_url: String,
) {
    tokio::spawn(async move {
        use futures_util::{SinkExt, StreamExt};
        use serde_json::Value;
        use tokio_tungstenite::{connect_async, tungstenite::Message};

        // A price string from the feed; anything outside (0, 1) is an empty side.
        fn side(v: Option<&Value>) -> Option<f64> {
            let p: f64 = v?.as_str()?.parse().ok()?;
            (p > 0.0 && p < 1.0).then_some(p)
        }
        // Best price of one side of a `book` snapshot, whatever its order.
        fn best(levels: &Value, pick: fn(f64, f64) -> f64) -> Option<f64> {
            levels
                .as_array()?
                .iter()
                .filter_map(|l| side(l.get("price")))
                .reduce(pick)
        }

        loop {
            // Nothing to watch yet — wait for the first asset set.
            while assets.borrow().is_empty() {
                tokio::select! {
                    r = assets.changed() => { if r.is_err() { return; } }
                    r = cancel.changed() => { if r.is_err() || *cancel.borrow() { return; } }
                }
            }

            'ws: {
                let ws_stream = match connect_async(ws_url.as_str()).await {
                    Ok((stream, _)) => stream,
                    Err(_) => break 'ws,
                };

                let (mut write, mut read) = ws_stream.split();

                // `custom_feature_enabled` turns on `best_bid_ask` events.
                let mut subscribed: Vec<String> = assets.borrow_and_update().clone();
                let subscribe = serde_json::json!({
                    "assets_ids": subscribed,
                    "type": "market",
                    "custom_feature_enabled": true,
                })
                .to_string();
                if write.send(Message::Text(subscribe.into())).await.is_err() {
                    break 'ws;
                }
                let _ = tx.send(AppEvent::ListWsConnected);

                // The server answers a text `PING` with `PONG`, so 30 s without
                // any frame means the connection is dead.
                const PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
                const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
                // Busy markets send hundreds of updates a second; hand them to
                // the UI in batches, latest quote per token.
                const FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
                let mut ping_interval = tokio::time::interval(PING_INTERVAL);
                ping_interval.tick().await; // consume the immediate first tick
                let mut flush_interval = tokio::time::interval(FLUSH_INTERVAL);
                let mut last_frame = std::time::Instant::now();
                let mut pending = crate::tui::ListQuotes::new();

                loop {
                    tokio::select! {
                        msg = read.next() => {
                            last_frame = std::time::Instant::now();
                            match msg {
                                Some(Ok(Message::Text(text))) => {
                                    // `PONG` and anything else that isn't JSON is skipped.
                                    let msgs = match serde_json::from_str::<Value>(&text) {
                                        Ok(Value::Array(a)) => a,
                                        Ok(v) => vec![v],
                                        Err(_) => continue,
                                    };
                                    for m in &msgs {
                                        match m["event_type"].as_str() {
                                            Some("best_bid_ask") => {
                                                if let Some(id) = m["asset_id"].as_str() {
                                                    pending.insert(
                                                        id.to_string(),
                                                        (side(m.get("best_bid")), side(m.get("best_ask"))),
                                                    );
                                                }
                                            }
                                            Some("price_change") => {
                                                for c in m["price_changes"].as_array().into_iter().flatten() {
                                                    let (Some(id), Some(_), Some(_)) = (
                                                        c["asset_id"].as_str(),
                                                        c.get("best_bid"),
                                                        c.get("best_ask"),
                                                    ) else {
                                                        continue;
                                                    };
                                                    pending.insert(
                                                        id.to_string(),
                                                        (side(c.get("best_bid")), side(c.get("best_ask"))),
                                                    );
                                                }
                                            }
                                            // Snapshot sent for every newly subscribed token.
                                            Some("book") => {
                                                if let Some(id) = m["asset_id"].as_str() {
                                                    pending.insert(
                                                        id.to_string(),
                                                        (best(&m["bids"], f64::max), best(&m["asks"], f64::min)),
                                                    );
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(d))) => { let _ = write.send(Message::Pong(d)).await; }
                                Some(Ok(_)) => {}
                                _ => break 'ws, // connection closed or error → reconnect
                            }
                        }
                        _ = flush_interval.tick() => {
                            if !pending.is_empty() {
                                let _ = tx.send(AppEvent::ListQuotes(std::mem::take(&mut pending)));
                            }
                        }
                        _ = ping_interval.tick() => {
                            if last_frame.elapsed() >= READ_TIMEOUT
                                || write.send(Message::Text("PING".into())).await.is_err()
                            {
                                break 'ws;
                            }
                        }
                        r = assets.changed() => {
                            if r.is_err() { return; }
                            // Move the subscription on the open connection — no reconnect.
                            let next = assets.borrow_and_update().clone();
                            let diff = |a: &[String], b: &[String]| -> Vec<String> {
                                a.iter().filter(|id| !b.contains(id)).cloned().collect()
                            };
                            for (ids, operation) in [
                                (diff(&subscribed, &next), "unsubscribe"),
                                (diff(&next, &subscribed), "subscribe"),
                            ] {
                                if ids.is_empty() { continue; }
                                let frame = serde_json::json!({
                                    "assets_ids": ids,
                                    "operation": operation,
                                })
                                .to_string();
                                if write.send(Message::Text(frame.into())).await.is_err() {
                                    break 'ws;
                                }
                            }
                            subscribed = next;
                        }
                        r = cancel.changed() => {
                            if r.is_err() || *cancel.borrow() { return; }
                        }
                    }
                }
            }

            // Down: list prices stay at the last Gamma reload until we are back.
            let _ = tx.send(AppEvent::ListWsDisconnected);
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                r = cancel.changed() => {
                    if r.is_err() || *cancel.borrow() { return; }
                }
            }
        }
    });
}

/// Connects to the Polymarket user WebSocket channel for live order/trade events.
/// Sends `AppEvent::UserOrderUpdate` when an order status changes (fills, cancels).
/// Falls back to a no-op sleep loop on auth failure or disconnect — REST polling
/// in the Tick handler provides the safety net.
pub fn spawn_ws_user_channel(
    auth: crate::auth::ClobAuth,
    tx: UnboundedSender<AppEvent>,
    cancel: watch::Receiver<bool>,
) {
    spawn_ws_user_channel_at_url(
        auth,
        tx,
        cancel,
        "wss://ws-subscriptions-clob.polymarket.com/ws/user".to_string(),
    );
}

/// Same as [`spawn_ws_user_channel`] but accepts a custom WebSocket URL.
/// Exposed for integration tests so they can drive a local mock server.
pub fn spawn_ws_user_channel_at_url(
    auth: crate::auth::ClobAuth,
    tx: UnboundedSender<AppEvent>,
    mut cancel: watch::Receiver<bool>,
    ws_url: String,
) {
    tokio::spawn(async move {
        use futures_util::{SinkExt, StreamExt};
        use serde::Deserialize;
        use tokio_tungstenite::{connect_async, tungstenite::Message};

        #[derive(Deserialize)]
        struct WsUserEvent {
            #[serde(default)]
            id: String,
            #[serde(default)]
            status: String,
        }

        'ws: {
            let ws_stream = match connect_async(ws_url.as_str()).await {
                Ok((stream, _)) => stream,
                Err(e) => {
                    tracing::warn!("user WS connect failed: {}", e);
                    break 'ws;
                }
            };

            let (mut write, mut read) = ws_stream.split();

            // Authenticate with CLOB credentials.
            let auth_msg = auth.ws_auth_message().to_string();
            if write.send(Message::Text(auth_msg.into())).await.is_err() {
                break 'ws;
            }

            let _ = tx.send(AppEvent::UserWsConnected);
            tracing::info!("user WS channel connected");

            const PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
            const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
            let mut ping_interval = tokio::time::interval(PING_INTERVAL);
            ping_interval.tick().await; // consume immediate tick

            loop {
                tokio::select! {
                    result = tokio::time::timeout(READ_TIMEOUT, read.next()) => {
                        match result {
                            Err(_) => break 'ws, // 30s silence → dead connection
                            Ok(msg) => match msg {
                                Some(Ok(Message::Text(text))) => {
                                    // Parse as array or single event.
                                    let events: Vec<WsUserEvent> =
                                        match serde_json::from_str::<Vec<WsUserEvent>>(&text)
                                            .or_else(|_| serde_json::from_str::<WsUserEvent>(&text).map(|e| vec![e]))
                                        {
                                            Ok(v) => v,
                                            Err(_) => continue, // unrecognised frame — skip
                                        };
                                    for ev in events {
                                        if ev.id.is_empty() || ev.status.is_empty() { continue; }
                                        let _ = tx.send(AppEvent::UserOrderUpdate(ev.id, ev.status));
                                    }
                                }
                                Some(Ok(Message::Ping(d))) => { let _ = write.send(Message::Pong(d)).await; }
                                Some(Ok(Message::Pong(_))) => {}
                                Some(Ok(_)) => {}
                                _ => break 'ws, // closed or error
                            }
                        }
                    }
                    _ = ping_interval.tick() => {
                        if write.send(Message::Ping(Vec::new().into())).await.is_err() {
                            break 'ws;
                        }
                    }
                    _ = cancel.changed() => {
                        if *cancel.borrow() { return; }
                    }
                }
            }
        }

        // Disconnected — notify and keep the task alive so the cancel watch stays valid.
        let _ = tx.send(AppEvent::UserWsDisconnected);
        tracing::info!("user WS disconnected, positions fall back to REST polling");

        // Sleep until cancelled (REST polling in the Tick handler is the fallback).
        loop {
            tokio::select! {
                _ = cancel.changed() => {
                    if *cancel.borrow() { return; }
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
            }
        }
    });
}

pub fn spawn_place_order(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    params: PlaceOrderParams,
) {
    tokio::spawn(async move {
        match client.place_order(&params).await {
            Ok(id) => {
                tracing::info!(order_id = %id, "order placed");
                let _ = tx.send(AppEvent::OrderPlaced(id));
            }
            Err(e) => {
                // Polymarket's CLOB sometimes returns 400 validation errors but still
                // executes the order. Wait briefly then do a precise match on
                // token_id + side + price + size to avoid false-positives.
                tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
                if let Ok(id) = client
                    .find_recent_order(&params.token_id, &params.side, params.price, params.size)
                    .await
                {
                    let _ = tx.send(AppEvent::OrderPlaced(id));
                } else {
                    copy_to_clipboard(&e.to_string());
                    let _ = tx.send(AppEvent::Error(e));
                }
            }
        }
    });
}

pub fn spawn_cancel_order(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    order_id: String,
) {
    tokio::spawn(async move {
        match client.cancel_order(&order_id).await {
            Ok(()) => {
                tracing::info!(order_id = %order_id, "order cancelled");
                let _ = tx.send(AppEvent::OrderCancelled(order_id));
            }
            Err(e) => {
                tracing::error!(order_id = %order_id, error = %e, "cancel failed");
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}

pub(super) fn spawn_fetch_fee_rate(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_id: String,
) {
    tokio::spawn(async move {
        // Default to 0: most active markets return 404 (no fee), only special
        // markets return a non-zero base_fee. This matches py-clob-client behaviour.
        let bps = client.get_fee_rate(&token_id).await.unwrap_or(0);
        let _ = tx.send(AppEvent::FeeRateFetched(bps));
    });
}

pub(super) fn spawn_fetch_market_price(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_id: String,
    side: Side,
) {
    tokio::spawn(async move {
        match client.get_order_book(&token_id).await {
            Ok(book) => {
                let best = match side {
                    Side::Buy => book.asks.first().map(|l| l.price),
                    Side::Sell => book.bids.first().map(|l| l.price),
                };
                match best {
                    Some(p) => {
                        let _ = tx.send(AppEvent::MarketPriceFetched(p));
                    }
                    None => {
                        let _ = tx.send(AppEvent::Error(crate::error::AppError::Other(
                            "Order book empty — no market price available".into(),
                        )));
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}

pub fn spawn_cancel_all(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        match client.cancel_all_orders().await {
            Ok(()) => {
                let _ = tx.send(AppEvent::OrderCancelled("all".into()));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
    });
}
