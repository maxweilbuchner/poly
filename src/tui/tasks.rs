use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::client::PolyClient;
use crate::engine::broker::{walk_book, FALLBACK_FEE_RATE};
use crate::engine::live_rewards::Held;
use crate::types::{Market, MarketStatus, OrderBook, OutcomeSeries, PlaceOrderParams, Side, Trade};

use super::state::{AnalyticsStats, App, AppEvent, RewardsPaid, CALIBRATION_HOURS};

/// Reads what the Strategies tab shows: the configured strategies, their
/// modes and their records in the engine's ledger.
pub fn spawn_load_strategies(tx: UnboundedSender<AppEvent>, paths: crate::engine::EnginePaths) {
    tokio::task::spawn_blocking(move || {
        // A config that no longer parses must not hide the books.
        let (configured, runs_on, mut error) = match crate::engine::load_instances(&paths) {
            Ok((cfg, instances)) => (instances, crate::engine::runs_elsewhere(&cfg), None),
            Err(e) => (Vec::new(), None, Some(e)),
        };
        let reports = match crate::engine::report(&paths, &configured, chrono::Utc::now()) {
            Ok(reports) => reports,
            Err(e) => {
                error.get_or_insert(format!("{}: {e}", paths.db.display()));
                Vec::new()
            }
        };
        let _ = tx.send(AppEvent::StrategiesLoaded {
            running: crate::engine::is_running(&paths.lock),
            runs_on,
            error,
            reports,
        });
    });
}

/// Reads what the wallet has been paid in liquidity rewards.
pub fn spawn_load_rewards_paid(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        let read_at = chrono::Utc::now();
        let paid = client
            .get_rewards_paid()
            .await
            .map(|by_day| RewardsPaid { by_day, read_at })
            .inspect_err(|e| tracing::info!("rewards paid: {e}"));
        let _ = tx.send(AppEvent::RewardsPaidLoaded(paid.ok()));
    });
}

/// Reads what the exchange counts for the wallet in liquidity rewards on each
/// of `days`. It forgets a day after about a week: a past day without any is
/// left out, like one that could not be read.
pub fn spawn_load_rewards_counted(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    days: Vec<chrono::NaiveDate>,
) {
    tokio::spawn(async move {
        let today = chrono::Utc::now().date_naive();
        let counts = days.into_iter().map(|day| {
            let client = &client;
            async move {
                let earned = client
                    .get_reward_earnings(&day.to_string())
                    .await
                    .inspect_err(|e| tracing::info!("rewards counted: {e}"))
                    .ok()?;
                (day >= today || !earned.is_empty())
                    .then(|| (day, earned.iter().fold(0.0, |sum, e| sum + e.usd)))
            }
        });
        let counts = futures_util::future::join_all(counts).await;
        let _ = tx.send(AppEvent::RewardsCountedLoaded(
            counts.into_iter().flatten().collect(),
        ));
    });
}

/// Reads what selling `held` into the book would bring right now, after the
/// taker fee. Shares whose book can't be read are left out.
pub fn spawn_load_exits(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>, held: Vec<Held>) {
    tokio::spawn(async move {
        let exits = held.into_iter().map(|h| {
            let client = &client;
            async move {
                let (book, fee_rate) = tokio::join!(
                    client.get_order_book(&h.token_id),
                    client.get_taker_fee_rate(&h.condition_id)
                );
                let fee_rate = fee_rate.ok().flatten().unwrap_or(FALLBACK_FEE_RATE);
                let fill = walk_book(&book.ok()?, Side::Sell, 0.0, h.shares, fee_rate);
                Some((h.token_id, fill))
            }
        });
        let exits = futures_util::future::join_all(exits).await;
        let _ = tx.send(AppEvent::ExitsLoaded(exits.into_iter().flatten().collect()));
    });
}

/// Runs the strategy engine for as long as the TUI is open. Does nothing
/// when no strategy is configured, `[engine] host` names another machine or
/// another engine already holds the lock; the Strategies tab says which.
pub fn spawn_engine(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    paths: crate::engine::EnginePaths,
) {
    tokio::spawn(async move {
        let Ok((cfg, instances)) = crate::engine::load_instances(&paths) else {
            return;
        };
        if instances.is_empty()
            || crate::engine::runs_elsewhere(&cfg).is_some()
            || crate::engine::is_running(&paths.lock)
        {
            return;
        }
        let log = |line: &str| tracing::info!("engine: {line}");
        match crate::engine::run(client, cfg, instances, &paths, None, &log).await {
            // Lost the race for the lock to another engine: it runs, that's all.
            Err(e) if crate::engine::is_running(&paths.lock) => {
                tracing::info!("engine: not started here: {e}")
            }
            Err(e) => {
                let _ = tx.send(AppEvent::EngineStopped(e));
            }
            Ok(()) => {}
        }
    });
}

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
        // Gamma caps `limit` at 100 server-side regardless of what we ask for.
        const PAGE: usize = 100;
        // Keyset pages come one after another: each request needs the cursor
        // the previous one returned. The first page goes out on its own so the
        // list paints at once; the rest are merged in as they arrive.
        let mut cursor: Option<String> = None;
        let mut loaded = 0usize;
        let mut is_first = true;

        loop {
            let limit = PAGE.min(max.saturating_sub(loaded));
            let (page, is_final, error) = if limit == 0 {
                (Vec::new(), true, None)
            } else {
                match client.get_markets_page(cursor.as_deref(), limit).await {
                    Ok((page, next)) => {
                        loaded += page.len();
                        cursor = next;
                        let is_final = cursor.is_none() || loaded >= max;
                        (page, is_final, None)
                    }
                    Err(e) if is_first => {
                        let _ = tx.send(AppEvent::Error(e));
                        return;
                    }
                    // A later page failed: keep the markets already shown,
                    // end the load and report why the list is short.
                    Err(e) => (Vec::new(), true, Some(e)),
                }
            };

            if is_first {
                let _ = tx.send(AppEvent::MarketsLoaded(page, is_final));
                is_first = false;
            } else {
                let _ = tx.send(AppEvent::MarketsAppended(page, is_final));
            }
            if let Some(e) = error {
                let _ = tx.send(AppEvent::Error(e));
            }
            if is_final {
                return;
            }
        }
    });
}

/// How many remote matches a search merges into the list.
const SEARCH_LIMIT: usize = 50;

/// Search all of Polymarket for `query`, beyond the markets already loaded.
pub fn spawn_search_markets(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>, query: String) {
    tokio::spawn(async move {
        let event = match client.search_markets(&query, true, SEARCH_LIMIT).await {
            Ok(found) => AppEvent::MarketSearchLoaded(query, found),
            Err(e) => AppEvent::MarketSearchFailed(query, e),
        };
        let _ = tx.send(event);
    });
}

/// Fetch an event's own market list, so every market under it is loaded.
pub fn spawn_load_event(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    event_id: String,
    slug: String,
) {
    tokio::spawn(async move {
        let event = match client.get_event_markets(&slug).await {
            Ok(markets) => AppEvent::EventMarketsLoaded(event_id, markets),
            Err(e) => AppEvent::Error(e),
        };
        let _ = tx.send(event);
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
                            event_id: String::new(),
                            event_slug: String::new(),
                            event_title: String::new(),
                            group_item_title: String::new(),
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
    let outcomes: Vec<(String, String)> = market
        .outcomes
        .iter()
        .map(|o| (o.name.clone(), o.token_id.clone()))
        .collect();
    let fidelity = chart_fidelity_minutes(interval);
    tokio::spawn(async move {
        match load_outcome_series(&client, &outcomes, interval, fidelity).await {
            Some(data) => {
                let _ = tx.send(AppEvent::PriceHistoryLoaded(
                    condition_id,
                    interval.to_string(),
                    data,
                ));
            }
            None => {
                // The chart says so; `r` retries.
                let _ = tx.send(AppEvent::PriceHistoryFailed(
                    condition_id,
                    interval.to_string(),
                ));
            }
        }
    });
}

/// One series per outcome, by name, for the detail chart. prices-history
/// takes token ids only: a binary market fetches its first token and derives
/// the second as 1 − p; any other market fetches every outcome's token, so
/// the chart can follow whichever outcome is selected. `None` when a fetch
/// fails or the market has no token to chart.
async fn load_outcome_series(
    client: &PolyClient,
    outcomes: &[(String, String)],
    interval: &str,
    fidelity: u32,
) -> Option<Vec<OutcomeSeries>> {
    use futures_util::future::join_all;

    if let [(yes_name, yes_token), (no_name, _)] = outcomes {
        if yes_token.is_empty() {
            return None;
        }
        let yes = client
            .get_price_history(yes_token, interval, fidelity)
            .await
            .ok()?;
        let no = yes.iter().map(|&(t, p)| (t, 1.0 - p)).collect();
        return Some(vec![(yes_name.clone(), yes), (no_name.clone(), no)]);
    }
    let charted: Vec<&(String, String)> = outcomes.iter().filter(|(_, t)| !t.is_empty()).collect();
    if charted.is_empty() {
        return None;
    }
    let fetches = charted
        .iter()
        .map(|(_, token)| client.get_price_history(token, interval, fidelity));
    let mut data = Vec::with_capacity(charted.len());
    for ((name, _), points) in charted.iter().zip(join_all(fetches).await) {
        data.push((name.clone(), points.ok()?));
    }
    Some(data)
}

/// Minutes per point for a chart range (`CHART_RANGES`): 60 to 250 points
/// over a full range, enough to fill a braille chart at any terminal width.
/// The API takes buckets of one minute to one day.
fn chart_fidelity_minutes(range: &str) -> u32 {
    match range {
        "1h" => 1,
        "6h" => 5,
        "1d" => 10,
        "1w" => 60,
        "1m" => 180,
        _ => 1440,
    }
}

/// Trades kept per market for the detail tape: what one page of the public
/// feed serves, and the cap on what the live feed then adds to.
pub const TAPE_TRADES: usize = 200;

/// Load a market's recent public trades for the detail tape.
pub fn spawn_load_trades(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    condition_id: String,
) {
    tokio::spawn(async move {
        let event = match client.get_trades(&condition_id, TAPE_TRADES as u32).await {
            Ok(trades) => AppEvent::TradesLoaded(condition_id, trades),
            // The tape says so; `r` retries.
            Err(_) => AppEvent::TradesFailed(condition_id),
        };
        let _ = tx.send(event);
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

/// How many of the most recent fills the History panel lists.
pub const HISTORY_FILLS: usize = 200;

/// Load the trade history shown on the Portfolio tab. Failures go to the
/// panel itself (`HistoryError`), not the shared error flash.
pub fn spawn_load_history(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        let (fills, realized) = tokio::join!(
            client.get_fills(HISTORY_FILLS),
            client.get_closed_realized_pnl()
        );
        let _ = tx.send(match fills {
            Ok(f) => AppEvent::HistoryLoaded(f, realized.ok().flatten()),
            Err(e) => AppEvent::HistoryError(e.to_string()),
        });
    });
}

pub fn spawn_load_balance(client: Arc<PolyClient>, tx: UnboundedSender<AppEvent>) {
    tokio::spawn(async move {
        let balance = client.get_balance().await.ok();
        // The lower of the two exchanges' allowances: either one too low
        // blocks buys on its markets.
        let ctf = client.get_allowance(crate::types::Exchange::Ctf).await;
        let v3 = client.get_allowance(crate::types::Exchange::V3).await;
        let allowance = ctf.ok().zip(v3.ok()).map(|(a, b)| a.min(b));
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
        // Value open positions at the best bid, not the Data API's
        // `current_price`: that one jumps to a far ask whenever a thin book
        // briefly empties, which drew one-tick spikes into the chart.
        let open: Vec<&str> = positions
            .iter()
            .filter(|p| !p.market_closed && p.size > 0.0)
            .map(|p| p.token_id.as_str())
            .collect();
        let books =
            futures_util::future::join_all(open.iter().map(|t| client.get_order_book(t))).await;
        let bids: HashMap<String, f64> = open
            .iter()
            .zip(books)
            .filter_map(|(t, b)| {
                let bid = b.ok()?.bids.first().map(|l| l.price).unwrap_or(0.0);
                Some((t.to_string(), bid))
            })
            .collect();
        let positions_value: f64 = positions
            .iter()
            .map(|p| p.value_at(bids.get(&p.token_id).copied()))
            .sum();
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

        let _ = tx.send(AppEvent::NetWorthLogged(balance, bids, history));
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
    // `poly collect` may have pulled a snapshot since this session last did.
    let _ = tx.send(AppEvent::SnapshotMetaLoaded(
        crate::persist::load_snapshot_meta(),
    ));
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
    forced: bool,
) {
    tokio::spawn(async move {
        // Re-read snapshot_meta.json right before starting: `poly collect` or
        // another TUI may have run this hour's pass, or be running it now.
        // The claim is held until this task ends or is dropped with the
        // runtime when the TUI quits.
        let interval = (!forced).then_some(crate::collect::SNAPSHOT_INTERVAL_SECS);
        let _claim = match crate::persist::claim_snapshot(interval) {
            Ok(claim) => claim,
            Err(meta) => {
                let _ = tx.send(AppEvent::SnapshotSkipped(forced));
                let _ = tx.send(AppEvent::SnapshotMetaLoaded(meta));
                return;
            }
        };
        let progress_tx = tx.clone();
        let on_progress = move |n| {
            let _ = progress_tx.send(AppEvent::SnapshotProgress(n));
        };
        match crate::collect::snapshot_pass(client, db_path, &known_resolved_ids, on_progress).await
        {
            Ok(pass) => {
                if let Some(e) = pass.resolution_error {
                    // Non-fatal — the snapshot itself was written.
                    let _ = tx.send(AppEvent::SnapshotError(e));
                }
                let _ = tx.send(AppEvent::ResolutionsUpdated(
                    pass.new_resolved_ids.len(),
                    pass.new_resolved_ids,
                ));
                let _ = tx.send(AppEvent::SnapshotComplete(pass.markets));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::SnapshotError(e));
            }
        }
    });
}

/// Connects to the Polymarket WebSocket order book feed for the given token IDs.
/// Sends `AppEvent::OrderBookUpdated` whenever a `book` snapshot or a
/// `price_change` (new resting size at one level) arrives, and
/// `AppEvent::TradeReceived` for every `last_trade_price`.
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

        /// One level's new resting size inside a `price_change`.
        #[derive(Deserialize)]
        struct WsPriceChange {
            asset_id: String,
            price: String,
            size: String,
            side: String,
        }

        /// Any market-channel message; which fields are set depends on the
        /// type. The live feed names it `event_type`.
        #[derive(Deserialize)]
        struct WsBookMsg {
            #[serde(rename = "type", alias = "event_type")]
            msg_type: String,
            #[serde(default)]
            asset_id: String,
            #[serde(default)]
            bids: Vec<WsBookEntry>,
            #[serde(default)]
            asks: Vec<WsBookEntry>,
            #[serde(default)]
            price_changes: Vec<WsPriceChange>,
            // `last_trade_price`: condition id, fill and time in milliseconds.
            #[serde(default)]
            market: String,
            #[serde(default)]
            price: String,
            #[serde(default)]
            size: String,
            #[serde(default)]
            side: String,
            #[serde(default)]
            timestamp: String,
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
                                        if m.msg_type == "last_trade_price" {
                                            if let (Ok(price), Ok(size), Ok(ms)) = (m.price.parse(), m.size.parse(), m.timestamp.parse::<u64>()) {
                                                let trade = Trade {
                                                    token_id: m.asset_id,
                                                    timestamp: ms / 1000,
                                                    price,
                                                    size,
                                                    side: match m.side.as_str() {
                                                        "BUY" => Some(Side::Buy),
                                                        "SELL" => Some(Side::Sell),
                                                        _ => None,
                                                    },
                                                };
                                                let _ = tx.send(AppEvent::TradeReceived(m.market, trade));
                                            }
                                            continue;
                                        }
                                        if m.msg_type == "price_change" {
                                            for c in m.price_changes {
                                                let (Ok(price), Ok(size)) = (c.price.parse::<f64>(), c.size.parse::<f64>()) else { continue };
                                                let Some((_, book)) = book_cache.iter_mut().find(|(_, b)| b.token_id == c.asset_id) else { continue };
                                                // BUY levels are bids (highest first), SELL levels asks (lowest first).
                                                let bid = c.side == "BUY";
                                                let levels = if bid { &mut book.bids } else { &mut book.asks };
                                                levels.retain(|l| (l.price - price).abs() > 1e-9);
                                                if size > 0.0 {
                                                    let at = levels.partition_point(|l| if bid { l.price > price } else { l.price < price });
                                                    levels.insert(at, crate::types::PriceLevel { price, size });
                                                }
                                            }
                                            let _ = tx.send(AppEvent::OrderBookUpdated(book_cache.clone()));
                                            continue;
                                        }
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
    mut params: PlaceOrderParams,
) {
    tokio::spawn(async move {
        // The exchange to sign for, from the token's market as `poly buy`
        // takes it: the form knows neg-risk but not the protocol. A failed
        // lookup keeps the form's guess; a wrong one is only rejected.
        if let Some(exchange) = client.get_exchange(&params.token_id).await {
            params.exchange = exchange;
        }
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

/// Amend a resting order: cancel `order_id`, then place `params`. Reports
/// which half failed, so the user knows whether the old order still rests.
pub fn spawn_replace_order(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    order_id: String,
    mut params: PlaceOrderParams,
) {
    use crate::client::ReplaceError;
    tokio::spawn(async move {
        // As in `spawn_place_order`, but no guessing: a replacement signed for
        // the wrong exchange would be rejected after the old order is gone.
        match client.get_exchange(&params.token_id).await {
            Some(exchange) => params.exchange = exchange,
            None => {
                let _ = tx.send(AppEvent::Error(crate::error::AppError::Other(
                    "Couldn't look up the order's market — order left as it is; retry".into(),
                )));
                return;
            }
        }
        let (cancelled, error) = match client.replace_order(&order_id, &params).await {
            Ok(id) => {
                tracing::info!(old = %order_id, new = %id, "order replaced");
                let _ = tx.send(AppEvent::OrderReplaced(order_id, id));
                return;
            }
            Err(ReplaceError::Cancel(e)) => (false, e),
            Err(ReplaceError::Place(e)) => {
                // As in `spawn_place_order`: a 400 can hide an order that
                // went through. The cancelled order itself is not a match.
                tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
                match client
                    .find_recent_order(&params.token_id, &params.side, params.price, params.size)
                    .await
                {
                    Ok(id) if id != order_id => {
                        let _ = tx.send(AppEvent::OrderReplaced(order_id, id));
                        return;
                    }
                    _ => (true, e),
                }
            }
        };
        tracing::error!(order_id = %order_id, cancelled, error = %error, "amend failed");
        let _ = tx.send(AppEvent::OrderReplaceFailed {
            order_id,
            cancelled,
            error,
        });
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
        // Default to 0: a market the lookup does not find shows no fee.
        let bps = client.get_fee_rate(&token_id).await.unwrap_or(0);
        let _ = tx.send(AppEvent::FeeRateFetched(bps));
    });
}

pub(super) fn spawn_fetch_tick_size(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_id: String,
) {
    tokio::spawn(async move {
        // No answer leaves the form on its 0.01 fallback, which every market accepts.
        if let Some(tick) = client.get_tick_size(&token_id).await {
            let _ = tx.send(AppEvent::TickSizeFetched(token_id, tick));
        }
    });
}

/// Fetch the book an order form needs when none is on screen for its token
/// (opened from Positions, or before the detail's books arrived).
/// The order book for the preview beside the Markets list.
pub(super) fn spawn_load_preview_book(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_id: String,
) {
    tokio::spawn(async move {
        let book = client.get_order_book(&token_id).await.ok();
        let _ = tx.send(AppEvent::PreviewBook(token_id, book));
    });
}

pub(super) fn spawn_fetch_form_book(
    client: Arc<PolyClient>,
    tx: UnboundedSender<AppEvent>,
    token_id: String,
) {
    tokio::spawn(async move {
        match client.get_order_book(&token_id).await {
            Ok(book) => {
                let _ = tx.send(AppEvent::OrderFormBookLoaded(book));
            }
            Err(e) => {
                let _ = tx.send(AppEvent::Error(e));
            }
        }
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
                // The book itself prices a market order past its best level.
                let _ = tx.send(AppEvent::OrderFormBookLoaded(book));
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

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn mock_history(server: &MockServer, token: &str, price: f64) {
        let body = format!(
            r#"{{"data":[{{"timestamp":1,"price":{price}}},{{"timestamp":2,"price":{price}}}],"pagination":{{"next_cursor":null}}}}"#
        );
        Mock::given(method("GET"))
            .and(path("/v2/prices-history"))
            .and(query_param("token_id", token))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(server)
            .await;
    }

    fn outcomes(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, t)| (n.to_string(), t.to_string()))
            .collect()
    }

    #[tokio::test]
    async fn three_outcome_market_loads_a_series_per_outcome_token() {
        let server = MockServer::start().await;
        mock_history(&server, "t-home", 0.5).await;
        mock_history(&server, "t-draw", 0.2).await;
        mock_history(&server, "t-away", 0.3).await;
        let client = PolyClient::new_test(&server.uri(), &server.uri(), &server.uri());
        let market = outcomes(&[("Home", "t-home"), ("Draw", "t-draw"), ("Away", "t-away")]);

        let data = load_outcome_series(&client, &market, "1d", 60)
            .await
            .unwrap();

        let names: Vec<&str> = data.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Home", "Draw", "Away"]);
        assert_eq!(data[2].1, vec![(1, 0.3), (2, 0.3)]);
    }

    #[tokio::test]
    async fn binary_market_fetches_one_token_and_derives_the_other() {
        let server = MockServer::start().await;
        mock_history(&server, "t-yes", 0.25).await;
        let client = PolyClient::new_test(&server.uri(), &server.uri(), &server.uri());
        let market = outcomes(&[("Yes", "t-yes"), ("No", "t-no")]);

        let data = load_outcome_series(&client, &market, "1d", 60)
            .await
            .unwrap();

        assert_eq!(data[1], ("No".to_string(), vec![(1, 0.75), (2, 0.75)]));
    }

    #[tokio::test]
    async fn one_failed_outcome_fails_the_load() {
        let server = MockServer::start().await;
        mock_history(&server, "t-home", 0.5).await;
        Mock::given(method("GET"))
            .and(path("/v2/prices-history"))
            .and(query_param("token_id", "t-draw"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let client = PolyClient::new_test(&server.uri(), &server.uri(), &server.uri());
        let market = outcomes(&[("Home", "t-home"), ("Draw", "t-draw"), ("Away", "")]);

        assert!(load_outcome_series(&client, &market, "1d", 60)
            .await
            .is_none());
    }
}
