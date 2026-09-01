use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use crate::client::PolyClient;

use super::state::{App, AppEvent, Screen, Tab};
use super::tasks;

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
            if app.active_tab == Tab::Positions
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
            }

            // Balance tab: refresh balance + positions every 2s while visible.
            if app.active_tab == Tab::Balance
                && !matches!(
                    app.current_screen(),
                    Some(Screen::QuitConfirm) | Some(Screen::Help)
                )
                && app
                    .balance_refreshed_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(2))
            {
                tasks::spawn_load_balance(Arc::clone(&client), tx.clone());
                tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
                // Reset timer optimistically so we don't double-spawn before reply arrives.
                app.balance_refreshed_at = Some(Instant::now());
            }

            // Auto-refresh `app.markets` on a slow timer so prices don't go
            // stale across long-lived sessions. Skipped while a load is already
            // in-flight or while a modal screen is up.
            let markets_stale = app
                .markets_refreshed_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(app.refresh_interval_secs * 2));
            if markets_stale
                && !app.loading
                && !app.markets_loading_more
                && !matches!(
                    app.current_screen(),
                    Some(Screen::QuitConfirm) | Some(Screen::Help) | Some(Screen::OrderEntry)
                )
            {
                app.loading = true;
                tasks::spawn_load_markets(Arc::clone(&client), tx.clone(), app.max_markets);
            }

            // Hourly market snapshot.
            // First run: ~30 s after startup (if never run before in any session).
            // Subsequent runs: 1 h after the last completed snapshot (wall-clock).
            if !app.snapshot_in_progress {
                let should = match app.snapshot_last_at {
                    None => app.tick >= 600, // ~30 s at 50 ms/tick
                    Some(last) => (chrono::Utc::now() - last).num_seconds() >= 3600,
                };
                if should {
                    app.snapshot_in_progress = true;
                    app.snapshot_fetched_so_far = 0;
                    tasks::spawn_snapshot_markets(
                        Arc::clone(&client),
                        tx.clone(),
                        app.db_path.clone(),
                        app.known_resolved_ids.clone(),
                    );
                }
            }

            // Observer bootstrap — runs once, when markets + positions are both loaded.
            // Idempotent: subsequent Ticks no-op until `observer_runtime_started` flips.
            super::bootstrap_observer_runtime(app, Arc::clone(&client), tx);

            // WeatherBot entry runtime — spawned once markets load, then fed
            // fresh markets on the throttled discovery cadence.
            super::bootstrap_weatherbot_runtime(app, Arc::clone(&client), tx);

            // Engine tab: re-read the ledger + audit tail every 5 s while
            // visible. Disk-only, and the tab is read-only, so there is
            // nothing to start or cancel — just a periodic refresh.
            if app.active_tab == Tab::Engine
                && !app.engine_loading
                && !matches!(
                    app.current_screen(),
                    Some(Screen::QuitConfirm) | Some(Screen::Help)
                )
                && app
                    .engine_loaded_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            {
                app.engine_loading = true;
                tasks::spawn_engine_status(tx.clone());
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

        AppEvent::MarketsLoaded(markets, is_final) => {
            app.market_id_set = markets.iter().map(|m| m.condition_id.clone()).collect();
            app.markets = markets;
            app.rebuild_filter();
            app.loading = false;
            app.markets_loading_more = !is_final;
            app.last_error = None;
            if is_final {
                app.markets_refreshed_at = Some(Instant::now());
            }
            if app.market_list_state.selected().is_none() && !app.markets.is_empty() {
                app.market_list_state.select(Some(0));
            }
        }

        AppEvent::MarketsAppended(more, is_final) => {
            for m in more {
                // O(1) dedup via HashSet instead of O(n) linear scan.
                if app.market_id_set.insert(m.condition_id.clone()) {
                    app.markets.push(m);
                }
            }
            // Only pay the O(n log n) rebuild cost once per final batch,
            // not on every intermediate 100-market page.
            if is_final {
                app.rebuild_filter();
                app.markets_loading_more = false;
                app.markets_refreshed_at = Some(Instant::now());
            }
        }

        AppEvent::MarketDetailLoaded(market, books) => {
            // Start WS + sparklines if not already running (e.g. opened from positions tab).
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
                let outcome_names: Vec<String> =
                    market.outcomes.iter().map(|o| o.name.clone()).collect();
                let history_key = format!("{}:{}", market.condition_id, app.sparkline_interval);
                if !app.price_history.contains_key(&history_key) {
                    tasks::spawn_load_price_history(
                        Arc::clone(&client),
                        tx.clone(),
                        market.condition_id.clone(),
                        outcome_names,
                        app.sparkline_interval,
                    );
                }
            }
            app.selected_market = Some(market);
            app.order_books = books;
            app.order_book_updated_at = Some(Instant::now());
            app.loading = false;
            app.last_error = None;

            if let Some(m) = app.selected_market.clone() {
                if crate::tui::market_category(&m) == Some("Weather") {
                    handle_weather_market_open(app, tx, &m);
                }
            }
        }

        AppEvent::OrderBookUpdated(books) => {
            // Only apply if we're still on the detail/order screen
            if matches!(
                app.current_screen(),
                Some(Screen::MarketDetail) | Some(Screen::OrderEntry)
            ) {
                app.order_books = books;
                app.order_book_updated_at = Some(Instant::now());
            }
        }

        AppEvent::PositionsLoaded(mut positions) => {
            positions.sort_by(|a, b| b.current_price.total_cmp(&a.current_price));
            app.positions = positions;
            app.positions_refreshed_at = Some(Instant::now());
            app.last_error = None;
            if app.positions_list_state.selected().is_none() && !app.positions.is_empty() {
                app.positions_list_state.select(Some(0));
            }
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
            if app.active_tab == Tab::Positions {
                app.loading = false;
            }
            app.last_error = None;
            if app.orders_list_state.selected().is_none() && !app.orders.is_empty() {
                app.orders_list_state.select(Some(0));
            }
        }

        AppEvent::BalanceLoaded(balance, allowance) => {
            app.balance = Some(balance);
            app.allowance = Some(allowance);
            app.balance_refreshed_at = Some(Instant::now());
            if app.active_tab == Tab::Balance {
                app.loading = false;
            }
            app.last_error = None;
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
            app.price_history.insert(key, data);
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
            // Persist snapshot timing so the hourly schedule survives restarts.
            crate::persist::save_snapshot_meta(&crate::persist::SnapshotMeta {
                last_snapshot_at: Some(now.to_rfc3339()),
                last_snapshot_count: n,
            });
            app.set_flash(format!(
                "Snapshot complete: {} markets, {} new resolutions",
                n, app.resolutions_new_last_run
            ));
            // Re-run analytics if the dashboard has been viewed this session.
            if app.analytics_stats.is_some() || app.active_tab == Tab::Analytics {
                app.analytics_loading = true;
                tasks::spawn_compute_analytics(
                    app.db_path.clone(),
                    tx.clone(),
                    Arc::clone(&client),
                    app.calibration_hours,
                );
            }
        }

        AppEvent::AnalyticsComputed(stats) => {
            app.analytics_stats_prev = app.analytics_stats.take();
            app.analytics_stats = Some(*stats);
            app.analytics_loading = false;
            app.calibration_fetch_done = 0;
            app.calibration_fetch_total = 0;
        }

        AppEvent::CalibrationFetchProgress(done, total) => {
            app.calibration_fetch_done = done;
            app.calibration_fetch_total = total;
        }

        AppEvent::GroupSlugBackfillComplete(filled) => {
            // Only re-run analytics if we actually wrote new group_slug values —
            // a 0-filled completion means we have nothing new to surface.
            if filled > 0 && !app.analytics_loading {
                app.analytics_loading = true;
                tasks::spawn_compute_analytics(
                    app.db_path.clone(),
                    tx.clone(),
                    Arc::clone(&client),
                    app.calibration_hours,
                );
            }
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
            app.set_error_flash(format!("Snapshot error: {}", msg));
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
            } else if upper == "CANCELED" || upper == "CANCELLED" {
                app.prev_live_order_ids.remove(&order_id);
            }
        }

        AppEvent::UserWsConnected => {
            app.user_ws_connected = true;
        }

        AppEvent::UserWsDisconnected => {
            app.user_ws_connected = false;
        }

        AppEvent::NetWorthLogged(balance, _positions_value, _net_worth, history) => {
            app.net_worth_in_progress = false;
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

        AppEvent::ObserverSnapshot(snapshot) => {
            app.observer_snapshot = Some(snapshot);
        }

        AppEvent::WeatherBotSnapshot(snapshot) => {
            // Accumulate "new METAR" dots only for polls that arrived while the
            // user was on another tab. When the WeatherBot tab is focused the
            // poll counts as already-seen, so its dot never appears.
            let viewing = app.active_tab == Tab::WeatherBot;
            if !viewing {
                for row in &snapshot.rows {
                    if row.has_unseen_poll {
                        app.weatherbot_unseen.insert(row.group_key.clone());
                    }
                }
            }
            // Keep selection + scroll in range as the row set changes.
            let n = snapshot.rows.len();
            if n == 0 {
                app.weatherbot_selected = 0;
            } else if app.weatherbot_selected >= n {
                app.weatherbot_selected = n - 1;
            }
            app.weatherbot_snapshot = Some(snapshot);
        }

        AppEvent::WeatherBotAlert(alert) => {
            // The runtime already rang the bell and posted the webhook; the TUI
            // only owns the status-bar half of the alert.
            let msg = alert.message();
            if alert.kind.is_error() {
                app.set_error_flash(msg);
            } else {
                app.set_flash(msg);
            }
        }

        AppEvent::EngineStatusLoaded(snapshot) => {
            // Keep the decisions selection in range as records accumulate.
            let n = snapshot.audit.len();
            match app.engine_table_state.selected() {
                Some(_) if n == 0 => app.engine_table_state.select(None),
                Some(i) if i >= n => app.engine_table_state.select(Some(n - 1)),
                None if n > 0 => app.engine_table_state.select(Some(n - 1)),
                _ => {}
            }
            app.engine_snapshot = Some(snapshot);
            app.engine_loading = false;
            app.engine_loaded_at = Some(Instant::now());
        }

        AppEvent::ViewerPositionsLoaded(mut positions) => {
            positions.sort_by(|a, b| {
                let va = b.size * b.current_price;
                let vb = a.size * a.current_price;
                va.total_cmp(&vb)
            });
            app.viewer_positions = positions;
            if app.active_tab == Tab::Viewer {
                app.loading = false;
            }
            if app.viewer_list_state.selected().is_none() && !app.viewer_positions.is_empty() {
                app.viewer_list_state.select(Some(0));
            }
        }

        AppEvent::ForecastLoaded {
            condition_id,
            forecast,
        } => {
            // Look up the ICAO + date so we can populate the cache as well.
            if let Some(m) = app
                .selected_market
                .as_ref()
                .filter(|m| m.condition_id == condition_id)
                .cloned()
            {
                if let (Some(loc), Some(date)) = (
                    crate::weather::weather_location(&m),
                    crate::weather::resolution_date(&m),
                ) {
                    if !loc.icao.is_empty() {
                        app.forecast_cache.insert(loc.icao, date, *forecast.clone());
                        app.forecast_cache.save_to_disk();
                    }
                }
            }
            app.forecasts
                .insert(condition_id, super::state::ForecastState::Ready(*forecast));
        }

        AppEvent::ForecastFailed {
            condition_id,
            error,
        } => {
            app.forecasts
                .insert(condition_id, super::state::ForecastState::Failed(error));
        }
    }
    false
}

/// Decide whether to fetch (or restore from cache) a forecast for a freshly
/// opened weather market, and flash + log when the station/ICAO is unmappable.
fn handle_weather_market_open(
    app: &mut App,
    tx: &UnboundedSender<AppEvent>,
    market: &crate::types::Market,
) {
    use super::state::ForecastState;

    let loc = match crate::weather::weather_location(market) {
        Some(l) => l,
        None => return,
    };
    if loc.icao.is_empty() {
        tracing::warn!(question = %market.question, "weather market without ICAO — extractor needs prose pattern");
        app.flash = Some((
            "weather market without ICAO — extractor needs prose pattern".to_string(),
            Instant::now(),
            false,
        ));
        return;
    }
    let airport = match crate::weather::lookup_airport(&loc.icao) {
        Some(a) => *a,
        None => {
            tracing::warn!(icao = %loc.icao, "unknown ICAO — run scripts/gen_airports.py");
            app.flash = Some((
                format!("unknown ICAO {} — run scripts/gen_airports.py", loc.icao),
                Instant::now(),
                false,
            ));
            return;
        }
    };
    let date = match crate::weather::resolution_date(market) {
        Some(d) => d,
        None => return,
    };
    if crate::forecast::lead_days_in_window(date, chrono::Utc::now().date_naive()).is_none() {
        app.forecasts
            .insert(market.condition_id.clone(), ForecastState::OutOfWindow);
        return;
    }
    if let Some(cached) = app.forecast_cache.get(&loc.icao, date) {
        app.forecasts.insert(
            market.condition_id.clone(),
            ForecastState::Ready(cached.clone()),
        );
        return;
    }
    app.forecasts
        .insert(market.condition_id.clone(), ForecastState::Loading);
    super::tasks::spawn_load_forecast(tx.clone(), market.condition_id.clone(), airport, date);
}
