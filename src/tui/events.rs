use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::client::PolyClient;

use super::screens::order as form;
use super::state::{App, AppEvent, RemoteSearch, Screen, Tab};
use super::tasks;

/// How long the scheduler waits after a failed snapshot before trying again.
const SNAPSHOT_RETRY_DELAY: Duration = Duration::from_secs(300);

/// Returns `true` when the user has confirmed quit.
pub(super) fn handle_event(
    app: &mut App,
    event: AppEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) -> bool {
    match event {
        AppEvent::Tick => {
            app.tick = app.tick.wrapping_add(1);
            // Expire flash: 5s for errors, 3s for info messages.
            if let Some((_, t, is_err)) = &app.flash {
                let ttl = if *is_err { 5 } else { 3 };
                if t.elapsed() >= Duration::from_secs(ttl) {
                    app.flash = None;
                }
            }
            // Auto-refresh positions via REST polling.
            // When the user WebSocket is connected, fills trigger instant refreshes,
            // so we only need a slow safety-net poll (4× the configured interval).
            // Without WS, keep the normal interval.
            let poll_secs = if app.user_ws_connected {
                app.refresh_interval_secs * 4
            } else {
                app.refresh_interval_secs
            };
            if app.active_tab == Tab::Portfolio
                && !app.loading
                && !matches!(
                    app.current_screen(),
                    Some(Screen::QuitConfirm) | Some(Screen::Help)
                )
                && app
                    .positions_refreshed_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(poll_secs))
            {
                app.loading = true;
                tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
                tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
                tasks::spawn_load_history(Arc::clone(&client), tx.clone());
                tasks::spawn_load_balance(Arc::clone(&client), tx.clone());
            }

            // Elsewhere the account strip shows cash and positions: once a
            // minute.
            if app.active_tab != Tab::Portfolio
                && app.has_credentials
                && app
                    .balance_refreshed_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(60))
            {
                tasks::spawn_load_balance(Arc::clone(&client), tx.clone());
                tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
                app.balance_refreshed_at = Some(Instant::now());
            }

            // The engine's books: every 5s on the Strategies tab, and every
            // 15s elsewhere for the account strip.
            let (books_wanted, every) = if app.active_tab == Tab::Strategies {
                (app.screen_stack.len() == 1, 5)
            } else {
                (true, 15)
            };
            if books_wanted
                && app
                    .strategies
                    .refreshed_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(every))
            {
                tasks::spawn_load_strategies(tx.clone(), app.strategies.paths.clone());
                // Reset the timer so the reply isn't raced by a second load.
                app.strategies.refreshed_at = Some(Instant::now());
            }

            // Strategies tab: payouts land once a day; re-read them every 5 min.
            if app.active_tab == Tab::Strategies
                && app
                    .strategies
                    .rewards_paid_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(300))
            {
                tasks::spawn_load_rewards_paid(Arc::clone(&client), tx.clone());
                app.strategies.rewards_paid_at = Some(Instant::now());
            }

            // What the exchange counts for the days a live rewards strategy
            // shows, on every tab for the account strip: all of them once,
            // then every minute those that can still change.
            if app
                .strategies
                .rewards_counted_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
            {
                if let Some((_, live)) = app.strategies.earning() {
                    let known = match app.strategies.rewards_counted.is_empty() {
                        true => live.days.len(),
                        false => 2,
                    };
                    let days = live.days.iter().take(known).map(|d| d.day).collect();
                    tasks::spawn_load_rewards_counted(Arc::clone(&client), tx.clone(), days);
                    app.strategies.rewards_counted_at = Some(Instant::now());
                }
            }

            // Strategies tab: what a live rewards strategy holds could be
            // sold for, re-read every 30s while it holds something.
            if app.active_tab == Tab::Strategies
                && app
                    .strategies
                    .exits_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
            {
                let reports = app.strategies.reports.iter();
                let held: Vec<_> = reports
                    .filter_map(|r| r.live_rewards.as_ref())
                    .flat_map(|live| live.held.clone())
                    .collect();
                if !held.is_empty() {
                    tasks::spawn_load_exits(Arc::clone(&client), tx.clone(), held);
                    app.strategies.exits_at = Some(Instant::now());
                }
            }

            // Auto-refresh `app.markets` on a slow timer so prices don't go
            // stale across long-lived sessions. Skipped while a load is already
            // in-flight or while a modal screen is up, and on other tabs, where
            // it would download megabytes a minute for a list nobody sees —
            // unless a price alert is waiting, which falls back on its prices.
            let list_wanted = app.active_tab == Tab::Markets
                || app.alerts.items.iter().any(|a| a.triggered_at.is_none());
            let markets_stale = app
                .markets_refreshed_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(app.refresh_interval_secs * 2));
            if markets_stale
                && list_wanted
                && !app.loading
                && !app.markets_loading_more
                && !matches!(
                    app.current_screen(),
                    Some(Screen::QuitConfirm)
                        | Some(Screen::Help)
                        | Some(Screen::OrderEntry)
                        | Some(Screen::OrderConfirm)
                )
            {
                app.loading = true;
                tasks::spawn_load_markets(Arc::clone(&client), tx.clone(), app.max_markets);
            }

            // Keep the list price feed on held positions, waiting alerts and,
            // on the Markets tab, the rows in view and starred markets.
            // Checked twice a second so scrolling sends a few small
            // re-subscribes rather than one per row.
            if app.tick.is_multiple_of(10) {
                if let Some(assets) = &app.list_ws_assets {
                    let next = app.list_feed_assets();
                    assets.send_if_modified(|cur| {
                        let changed = *cur != next;
                        if changed {
                            *cur = next;
                        }
                        changed
                    });
                }
            }

            // The preview beside the Markets list follows the selection.
            if let Some((market, token, first)) = app.preview_due(Instant::now()) {
                tasks::spawn_load_preview_book(Arc::clone(&client), tx.clone(), token);
                if first {
                    let interval = app.sparkline_interval;
                    tasks::spawn_load_price_history(
                        Arc::clone(&client),
                        tx.clone(),
                        &market,
                        interval,
                    );
                }
            }

            // Live prices may have reordered a probability-sorted list.
            app.resort_list_if_due(Instant::now());

            // Hourly market snapshot.
            if app.snapshot_due() {
                app.snapshot_in_progress = true;
                app.snapshot_fetched_so_far = 0;
                tasks::spawn_snapshot_markets(
                    Arc::clone(&client),
                    tx.clone(),
                    app.db_path.clone(),
                    app.known_resolved_ids.clone(),
                    false,
                );
            }

            // 10-minute net worth logging.
            // First run: ~30 s after startup.
            // Subsequent runs: 5 min after the last completed log (wall-clock).
            if !app.net_worth_in_progress {
                let should = match app.net_worth_last_at {
                    None => app.tick >= 600, // ~30 s at 50 ms/tick
                    Some(last) => (chrono::Utc::now() - last).num_seconds() >= 300,
                };
                if should {
                    app.net_worth_in_progress = true;
                    tasks::spawn_log_net_worth(
                        Arc::clone(&client),
                        tx.clone(),
                        app.db_path.clone(),
                    );
                }
            }
        }

        AppEvent::Key(key) => {
            return super::keys::handle_key(app, key, client, tx);
        }

        AppEvent::Mouse(mouse) => {
            return super::keys::handle_mouse(app, mouse, client, tx);
        }

        AppEvent::MarketsLoaded(mut markets, is_final) => {
            // The first batch is several pages, and Gamma's volume24hr order
            // shifts between the page requests, so one market can come back on
            // two pages — dedup here as the append path does.
            app.market_id_set.clear();
            markets.retain(|m| app.market_id_set.insert(m.condition_id.clone()));
            let anchor = app.reload_anchor();
            app.markets = markets;
            // A reload replaces the list; markets found by the search that is
            // still showing are not part of it and would vanish.
            if !app.search_query.is_empty() {
                app.merge_markets(app.search_extra.clone());
            }
            // Likewise the markets an expanded event brought in.
            let event_extra = app.event_extra.values().flatten().cloned().collect();
            app.merge_markets(event_extra);
            // Gamma's quotes are older than the ones the feed just sent.
            app.keep_live_quotes();
            app.rebuild_at_anchor(anchor, !is_final);
            app.loading = false;
            app.markets_loading_more = !is_final;
            app.last_error = None;
            if is_final {
                app.markets_refreshed_at = Some(Instant::now());
            }
            if app.market_list_state.selected().is_none() && !app.markets.is_empty() {
                app.market_list_state.select(Some(0));
            }
            app.check_alerts(&Default::default());
        }

        AppEvent::MarketsAppended(more, is_final) => {
            let anchor = if is_final { app.reload_anchor() } else { None };
            app.merge_markets(more);
            app.keep_live_quotes();
            app.check_alerts(&Default::default());
            // Only pay the O(n log n) rebuild cost once per final batch,
            // not on every intermediate 100-market page.
            if is_final {
                app.rebuild_at_anchor(anchor, false);
                app.markets_loading_more = false;
                app.markets_refreshed_at = Some(Instant::now());
            }
        }

        AppEvent::MarketSearchLoaded(query, found) => {
            // Ignore the answer to a query the user has since changed or cleared.
            if app.remote_search == RemoteSearch::Searching && query == app.search_query {
                let shown = app.filtered_indices.len();
                app.search_extra = found
                    .into_iter()
                    .filter(|m| !app.market_id_set.contains(&m.condition_id))
                    .collect();
                app.merge_markets(app.search_extra.clone());
                app.rebuild_filter();
                app.remote_search =
                    RemoteSearch::Added(app.filtered_indices.len().saturating_sub(shown));
            }
        }

        AppEvent::EventMarketsLoaded(id, markets) => {
            // An empty answer says nothing about the event; leave it as it is.
            if !markets.is_empty() {
                app.apply_event_markets(id, markets);
            }
        }

        AppEvent::MarketSearchFailed(query, err) => {
            if app.remote_search == RemoteSearch::Searching && query == app.search_query {
                app.remote_search = RemoteSearch::Failed;
                app.set_error_flash(format!("Error: {}", err));
            }
        }

        AppEvent::MarketDetailLoaded(market, books) => {
            // Start WS + price history if not already running (e.g. opened from positions tab).
            if app.ws_cancel.is_none() {
                let token_pairs: Vec<(String, String)> = market
                    .outcomes
                    .iter()
                    .filter(|o| !o.token_id.is_empty())
                    .map(|o| (o.name.clone(), o.token_id.clone()))
                    .collect();
                if !token_pairs.is_empty() {
                    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
                    app.ws_cancel = Some(cancel_tx);
                    tasks::spawn_ws_order_book(
                        Arc::clone(&client),
                        tx.clone(),
                        token_pairs,
                        cancel_rx,
                    );
                }
                let history_key = format!("{}:{}", market.condition_id, app.sparkline_interval);
                if !app.price_history.contains_key(&history_key) {
                    tasks::spawn_load_price_history(
                        Arc::clone(&client),
                        tx.clone(),
                        &market,
                        app.sparkline_interval,
                    );
                }
            }
            // Every open and refresh of a market ends up here.
            app.trades_failed.remove(&market.condition_id);
            tasks::spawn_load_trades(Arc::clone(&client), tx.clone(), market.condition_id.clone());
            app.selected_market = Some(*market);
            app.order_books = books;
            app.order_book_updated_at = Some(Instant::now());
            app.loading = false;
            app.last_error = None;
        }

        AppEvent::OrderBookUpdated(books) => {
            app.check_alerts(&super::alerts::book_quotes(&books));
            // Only apply if we're still on the detail/order screen
            if matches!(
                app.current_screen(),
                Some(Screen::MarketDetail)
                    | Some(Screen::MarketRules)
                    | Some(Screen::OrderEntry)
                    | Some(Screen::OrderConfirm)
            ) {
                app.order_books = books;
                app.order_book_updated_at = Some(Instant::now());
                if let Some((_, book)) = app
                    .order_books
                    .iter()
                    .find(|(_, b)| b.token_id == app.order_form.token_id)
                {
                    app.order_form.prefill_price(book);
                }
            }
        }

        // A slow reply for a row the selection has left is dropped.
        AppEvent::PreviewBook(token_id, book) => {
            if let Some(p) = app.preview.as_mut().filter(|p| p.token_id == token_id) {
                p.failed = book.is_none();
                p.book = book;
            }
        }

        AppEvent::PositionsLoaded(mut positions) => {
            positions.sort_by(|a, b| b.current_price.total_cmp(&a.current_price));
            app.positions = positions;
            app.positions_refreshed_at = Some(Instant::now());
            // As for the balance.
            if app.active_tab == Tab::Portfolio {
                app.last_error = None;
            }
            // Keep the cursor on its row, pulled back onto the rows now listed.
            app.select_position(None);
        }

        AppEvent::OrdersLoaded(orders) => {
            // Detect fills: orders that were live last refresh but are now gone.
            // Cancels go through OrderCancelled which clears prev_live_order_ids,
            // so remaining disappearances are fills.
            if !app.prev_live_order_ids.is_empty() {
                let new_ids: HashSet<String> = orders.iter().map(|o| o.id.clone()).collect();
                let filled: Vec<&str> = app
                    .prev_live_order_ids
                    .iter()
                    .filter(|id| !new_ids.contains(id.as_str()))
                    .map(|s| s.as_str())
                    .collect();
                if !filled.is_empty() {
                    let msg = if filled.len() == 1 {
                        format!("Order filled: {}", &filled[0][..filled[0].len().min(12)])
                    } else {
                        format!("{} orders filled", filled.len())
                    };
                    app.set_flash(msg);
                    // Ring the terminal bell
                    print!("\x07");
                }
            }
            // Update tracked live order IDs for next comparison
            app.prev_live_order_ids = orders.iter().map(|o| o.id.clone()).collect();
            app.orders = orders;
            // Only clear the shared loading spinner when we're on the tab that
            // triggered this load; background preloads must not clobber it.
            if app.active_tab == Tab::Portfolio {
                app.loading = false;
            }
            app.last_error = None;
            if app.orders_list_state.selected().is_none() && !app.orders.is_empty() {
                app.orders_list_state.select(Some(0));
            }
        }

        AppEvent::HistoryLoaded(fills, closed_realized) => {
            app.fills = fills;
            app.fills_loaded = true;
            app.fills_error = None;
            app.closed_realized_pnl = closed_realized;
            let last = app.fills.len().checked_sub(1);
            let sel = app.fills_list_state.selected().unwrap_or(0);
            app.fills_list_state.select(last.map(|l| sel.min(l)));
        }

        // Fills already on screen stay; the panel marks them as stale.
        AppEvent::HistoryError(msg) => {
            app.fills_loaded = true;
            app.fills_error = Some(msg);
        }

        AppEvent::BalanceLoaded(balance, allowance) => {
            // A failed read keeps the last figure.
            app.balance = balance.or(app.balance).or(Some(0.0));
            app.allowance = allowance.or(app.allowance).or(Some(0.0));
            app.balance_refreshed_at = Some(Instant::now());
        }

        AppEvent::OrderPlaced(order_id) => {
            app.loading = false;
            app.last_error = None;
            app.set_flash(format!("Order placed: {}", order_id));
            tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
        }

        AppEvent::OrderCancelled(order_id) => {
            app.loading = false;
            // Remove cancelled orders from prev set so they don't trigger
            // a false "filled" notification on the next OrdersLoaded.
            if order_id == "all" {
                app.prev_live_order_ids.clear();
            } else {
                app.prev_live_order_ids.remove(&order_id);
            }
            app.set_flash(format!("Cancelled: {}", order_id));
            tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
        }

        AppEvent::OrderReplaced(old_id, new_id) => {
            app.loading = false;
            app.last_error = None;
            // The old order was cancelled, not filled.
            app.prev_live_order_ids.remove(&old_id);
            app.set_flash(format!(
                "Order {} replaced by {}",
                form::short_id(&old_id),
                new_id
            ));
            tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
        }

        AppEvent::OrderReplaceFailed {
            order_id,
            cancelled,
            error,
        } => {
            app.loading = false;
            let id = form::short_id(&order_id);
            if cancelled {
                app.prev_live_order_ids.remove(&order_id);
                // The user now has no order where they expect one: this stays
                // up until they have seen it.
                app.set_sticky_error(format!(
                    "Order {} is CANCELLED and nothing replaced it — placing failed: {}",
                    id, error
                ));
            } else {
                app.set_error_flash(format!(
                    "Amend failed, nothing placed — order {} was not cancelled: {}",
                    id, error
                ));
            }
            app.last_error = Some(error);
            tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
        }

        AppEvent::Redeemed(tx_hash) => {
            app.loading = false;
            app.set_flash(format!("Redeemed! tx: {}", tx_hash));
            tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
        }

        AppEvent::MarketPriceFetched(price) => {
            app.order_form.market_price = Some(price);
            app.order_form.market_price_failed = false;
        }

        AppEvent::FeeRateFetched(bps) => {
            app.order_form.fee_rate_bps = Some(bps);
        }

        AppEvent::TickSizeFetched(token_id, tick) => {
            if token_id == app.order_form.token_id {
                app.order_form.tick_size = Some(tick);
            }
        }

        AppEvent::OrderFormBookLoaded(book) => {
            if book.token_id == app.order_form.token_id
                && matches!(
                    app.current_screen(),
                    Some(Screen::OrderEntry)
                        | Some(Screen::OrderConfirm)
                        | Some(Screen::CloseConfirm)
                )
            {
                app.order_form.prefill_price(&book);
                match app
                    .order_books
                    .iter_mut()
                    .find(|(_, b)| b.token_id == book.token_id)
                {
                    Some(entry) => entry.1 = book,
                    None => app
                        .order_books
                        .push((app.order_form.outcome_name.clone(), book)),
                }
            }
        }

        AppEvent::Error(err) => {
            app.loading = false;
            // Mark the market price as failed if we were waiting for one in the order form.
            if app.order_form.market_order
                && app.order_form.market_price.is_none()
                && matches!(
                    app.current_screen(),
                    Some(Screen::OrderEntry) | Some(Screen::CloseConfirm)
                )
            {
                app.order_form.market_price_failed = true;
            }
            // Only flash non-auth errors — auth errors are shown persistently in the screen
            if !err.is_auth() {
                app.set_error_flash(format!("Error: {}", err));
            }
            app.last_error = Some(err);
        }

        AppEvent::PriceHistoryLoaded(condition_id, interval, data) => {
            let key = format!("{}:{}", condition_id, interval);
            app.price_history_failed.remove(&key);
            app.price_history.insert(key, data);
        }

        AppEvent::TradesLoaded(condition_id, mut trades) => {
            // Fills the live feed delivered while the page was in flight are
            // newer than anything on it.
            let newest = trades.first().map(|t| t.timestamp).unwrap_or(0);
            if let Some(live) = app.trades.get(&condition_id) {
                let fresh = live.iter().filter(|t| t.timestamp > newest).cloned();
                trades.splice(0..0, fresh);
            }
            app.trades_failed.remove(&condition_id);
            app.trades.insert(condition_id, trades);
        }

        AppEvent::TradesFailed(condition_id) => {
            app.trades_failed.insert(condition_id);
        }

        AppEvent::TradeReceived(condition_id, trade) => {
            // Until the first page lands the tape reads "loading": a lone
            // live fill must not pass for the market's whole recent history.
            if let Some(trades) = app.trades.get_mut(&condition_id) {
                trades.insert(0, trade);
                trades.truncate(tasks::TAPE_TRADES);
            }
        }

        AppEvent::PriceHistoryFailed(condition_id, interval) => {
            app.price_history_failed
                .insert(format!("{}:{}", condition_id, interval));
        }

        AppEvent::SnapshotProgress(n) => {
            app.snapshot_fetched_so_far = n;
        }

        AppEvent::SnapshotComplete(n) => {
            let now = chrono::Utc::now();
            app.snapshot_in_progress = false;
            app.snapshot_last_at = Some(now);
            app.snapshot_last_count = n;
            app.snapshot_fetched_so_far = 0;
            app.snapshot_error = None;
            app.snapshot_retry_at = None;
            // The pass saved the meta with its rows, under the claim.
            app.set_flash(format!(
                "Snapshot complete: {} markets, {} new resolutions",
                n, app.resolutions_new_last_run
            ));
            // Re-run analytics if the dashboard has been viewed this session.
            if app.analytics_stats.is_some() {
                tasks::request_analytics(app, tx, &client);
            }
        }

        AppEvent::AnalyticsComputed(stats) => {
            app.analytics_stats = Some(*stats);
            app.analytics_error = None;
            app.analytics_loading = false;
            app.calibration_fetch_done = 0;
            app.calibration_fetch_total = 0;
        }

        AppEvent::AnalyticsError(msg) => {
            // Keep the previous figures: a failed read says nothing about the data.
            app.analytics_error = Some(msg);
            app.analytics_loading = false;
            app.calibration_fetch_done = 0;
            app.calibration_fetch_total = 0;
        }

        AppEvent::AnalyticsTaskDone => {
            app.analytics_running = false;
            app.calibration_fetch_done = 0;
            app.calibration_fetch_total = 0;
            if std::mem::take(&mut app.analytics_rerun) {
                tasks::request_analytics(app, tx, &client);
            }
        }

        AppEvent::CalibrationFetchProgress(done, total) => {
            app.calibration_fetch_done = done;
            app.calibration_fetch_total = total;
        }

        AppEvent::ResolutionsUpdated(new_count, new_ids) => {
            app.resolutions_new_last_run = new_count;
            for id in new_ids {
                app.known_resolved_ids.insert(id);
            }
        }

        AppEvent::SnapshotError(msg) => {
            app.snapshot_in_progress = false;
            app.snapshot_fetched_so_far = 0;
            app.snapshot_error = Some(msg.clone());
            // Without this the scheduler would start another snapshot on the next tick.
            app.snapshot_retry_at = Some(Instant::now() + SNAPSHOT_RETRY_DELAY);
            app.set_error_flash(format!("Snapshot error: {}", msg));
        }

        AppEvent::SnapshotSkipped(forced) => {
            // `poly collect` or another TUI ran this pass, or is running it.
            // The meta that follows carries its time; look again in a minute.
            app.snapshot_in_progress = false;
            app.snapshot_retry_at = Some(Instant::now() + Duration::from_secs(60));
            if forced {
                app.set_flash("Another snapshot pass is already running");
            }
        }

        AppEvent::AuthChecked(warning) => {
            app.auth_warning = warning;
        }

        AppEvent::SnapshotMetaLoaded(meta) => {
            app.snapshot_last_at = meta
                .last_snapshot_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|d| d.with_timezone(&chrono::Utc));
            app.snapshot_last_count = meta.last_snapshot_count;
        }

        AppEvent::ResolvedIdsLoaded(ids) => {
            app.known_resolved_ids = ids;
        }

        AppEvent::UserOrderUpdate(order_id, status) => {
            let upper = status.to_uppercase();
            tracing::info!(order_id = %order_id, status = %upper, "user WS order event");
            if upper == "MATCHED" || upper == "FILLED" {
                app.set_flash(format!(
                    "Order filled: {}",
                    &order_id[..order_id.len().min(12)]
                ));
                // Ring the terminal bell.
                print!("\x07");
                // Remove from prev_live_order_ids so the REST-based fill detection
                // doesn't double-fire when the next OrdersLoaded arrives.
                app.prev_live_order_ids.remove(&order_id);
                // Trigger immediate refresh of orders + positions.
                tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
                tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
                tasks::spawn_load_history(Arc::clone(&client), tx.clone());
            } else if upper == "CANCELED" || upper == "CANCELLED" {
                app.prev_live_order_ids.remove(&order_id);
            }
        }

        AppEvent::UserWsConnected => {
            app.user_ws_connected = true;
        }

        AppEvent::ListQuotes(quotes) => {
            app.apply_list_quotes(&quotes);
            app.check_alerts(&quotes);
        }

        AppEvent::ListWsConnected => {
            app.list_ws_connected = Some(true);
        }

        AppEvent::ListWsDisconnected => {
            app.list_ws_connected = Some(false);
        }

        AppEvent::UserWsDisconnected => {
            app.user_ws_connected = false;
        }

        AppEvent::NetWorthLogged(balance, bids, history) => {
            app.net_worth_in_progress = false;
            app.position_bids = bids;
            app.net_worth_last_at = Some(chrono::Utc::now());
            app.net_worth_history = history;
            // Also update the live balance display as a side effect.
            app.balance = Some(balance);
        }

        AppEvent::NetWorthLogSkipped => {
            app.net_worth_in_progress = false;
        }

        AppEvent::NetWorthHistoryLoaded(history) => {
            app.net_worth_history = history;
        }

        AppEvent::RewardsPaidLoaded(paid) => {
            let s = &mut app.strategies;
            s.rewards_paid_failed = paid.is_none();
            // Payouts already read stay: the past days' do not change.
            s.rewards_paid = paid.or(s.rewards_paid.take());
        }

        AppEvent::RewardsCountedLoaded(counts) => {
            // A day that could not be read keeps its last count.
            app.strategies.rewards_counted.extend(counts);
        }

        AppEvent::ExitsLoaded(exits) => {
            app.strategies.exits = exits;
        }

        AppEvent::StrategiesLoaded {
            running,
            runs_on,
            error,
            reports,
        } => {
            let s = &mut app.strategies;
            // Keep the selection on its strategy when rows come and go.
            let selected_id = s.reports.get(s.selected).map(|r| r.id.clone());
            let selected = selected_id.and_then(|id| reports.iter().position(|r| r.id == id));
            s.reports = reports;
            // The first one listed to begin with.
            s.selected = selected.unwrap_or_else(|| s.visible().first().copied().unwrap_or(0));
            s.select_visible();
            s.running = running;
            s.runs_on = runs_on;
            s.error = error;
            s.loaded = true;
            s.refreshed_at = Some(Instant::now());
            if app.active_tab == Tab::Strategies {
                app.loading = false;
            }
        }

        AppEvent::EngineStopped(reason) => {
            app.set_error_flash(format!("Strategy engine stopped: {reason}"));
        }

        AppEvent::ViewerPositionsLoaded(mut positions) => {
            positions.sort_by(|a, b| {
                let va = b.size * b.current_price;
                let vb = a.size * a.current_price;
                va.total_cmp(&vb)
            });
            app.viewer_positions = positions;
            if app.active_tab == Tab::Research {
                app.loading = false;
            }
            if app.viewer_list_state.selected().is_none() && !app.viewer_positions.is_empty() {
                app.viewer_list_state.select(Some(0));
            }
        }
    }
    false
}
