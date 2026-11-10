use super::*;

// ── Markets screen key handler ────────────────────────────────────────────────

pub(super) fn handle_markets_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    if let Some(prompt) = &mut app.filter_prompt {
        match key.code {
            KeyCode::Esc => {
                app.filter_prompt = None;
            }
            KeyCode::Enter => {
                if app.submit_filter_prompt() {
                    app.save_ui_state();
                }
            }
            KeyCode::Backspace => {
                prompt.input.pop();
                prompt.invalid = false;
            }
            KeyCode::Char(c) => {
                prompt.input.push(c);
                prompt.invalid = false;
            }
            _ => {}
        }
        return;
    }

    if app.search_mode {
        match key.code {
            KeyCode::Esc => {
                app.search_mode = false;
            }
            KeyCode::Enter => {
                app.search_mode = false;
                app.market_list_state.select(Some(0));
                // The local filter only sees loaded markets; ask Polymarket too.
                if !app.search_query.is_empty() {
                    app.remote_search = RemoteSearch::Searching;
                    tasks::spawn_search_markets(client, tx.clone(), app.search_query.clone());
                }
            }
            KeyCode::Backspace => {
                app.search_query.pop();
                app.rebuild_filter();
            }
            KeyCode::Char(c) => {
                app.search_query.push(c);
                app.rebuild_filter();
                app.market_list_state.select(Some(0));
            }
            _ => {}
        }
        return;
    }

    match key.code {
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        KeyCode::Char('/') => {
            app.begin_search();
            app.rebuild_filter();
        }
        KeyCode::Char('r') => {
            app.loading = true;
            app.markets_loading_more = false;
            tasks::spawn_load_markets(client, tx.clone(), app.max_markets);
        }
        KeyCode::Char('s') => {
            app.sort_mode = app.sort_mode.next();
            app.rebuild_filter();
            app.market_list_state.select(Some(0));
            app.save_ui_state();
        }
        KeyCode::Char('d') => {
            app.date_custom = None;
            app.date_filter = app.date_filter.next();
            app.rebuild_filter();
            app.market_list_state.select(Some(0));
            app.save_ui_state();
        }
        KeyCode::Char('p') => {
            app.prob_custom = None;
            app.prob_filter = app.prob_filter.next();
            app.rebuild_filter();
            app.market_list_state.select(Some(0));
            app.save_ui_state();
        }
        KeyCode::Char('v') => {
            app.volume_custom = None;
            app.volume_filter = app.volume_filter.next();
            app.rebuild_filter();
            app.market_list_state.select(Some(0));
            app.save_ui_state();
        }
        KeyCode::Char(c @ ('D' | 'P' | 'V')) => {
            app.filter_prompt = Some(FilterPrompt {
                kind: match c {
                    'D' => FilterKind::Date,
                    'P' => FilterKind::Prob,
                    _ => FilterKind::Volume,
                },
                input: String::new(),
                invalid: false,
            });
        }
        KeyCode::Char('c') => {
            let cats = app.cached_categories.clone();
            if !cats.is_empty() {
                app.category_filter = match &app.category_filter {
                    None => cats.into_iter().next(),
                    Some(current) => {
                        let idx = cats.iter().position(|c| c == current);
                        match idx {
                            Some(i) if i + 1 < cats.len() => Some(cats[i + 1].clone()),
                            _ => None,
                        }
                    }
                };
                app.rebuild_filter();
                app.market_list_state.select(Some(0));
                app.save_ui_state();
            }
        }
        KeyCode::Char('*') => {
            let filtered = app.filtered_markets();
            if let Some(idx) = app.market_list_state.selected() {
                if let Some(market) = filtered.get(idx) {
                    let cid = market.condition_id.clone();
                    if app.watchlist.contains(&cid) {
                        app.watchlist.remove(&cid);
                    } else {
                        app.watchlist.insert(cid);
                    }
                    crate::persist::save_watchlist(&app.watchlist);
                    // Rebuild so watchlist_only filter stays consistent
                    app.rebuild_filter();
                }
            }
        }
        KeyCode::Char('w') => {
            app.watchlist_only = !app.watchlist_only;
            app.rebuild_filter();
            app.market_list_state.select(Some(0));
        }
        KeyCode::Char('e') => {
            if app.watchlist.is_empty() {
                app.flash = Some((
                    "Watchlist is empty — star markets with *".to_string(),
                    std::time::Instant::now(),
                    false,
                ));
            } else {
                match crate::persist::export_watchlist(&app.watchlist, &app.markets) {
                    Ok(path) => {
                        app.flash = Some((
                            format!("Watchlist exported → {}", path.display()),
                            std::time::Instant::now(),
                            false,
                        ));
                    }
                    Err(e) => {
                        app.flash = Some((
                            format!("Export failed: {}", e),
                            std::time::Instant::now(),
                            true,
                        ));
                    }
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let filtered_len = app.filtered_markets().len();
            if filtered_len > 0 {
                let i = app.market_list_state.selected().unwrap_or(0);
                app.market_list_state
                    .select(Some((i + 1).min(filtered_len - 1)));
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            let i = app.market_list_state.selected().unwrap_or(0);
            app.market_list_state.select(Some(i.saturating_sub(1)));
        }
        KeyCode::Enter => {
            let filtered = app.filtered_markets();
            if let Some(idx) = app.market_list_state.selected() {
                if let Some(market) = filtered.get(idx) {
                    let market = (*market).clone();
                    app.selected_market = None;
                    app.order_books.clear();
                    app.order_book_updated_at = None;
                    app.loading = true;
                    app.detail_outcome_index = 0;
                    app.description_expanded = false;
                    app.screen_stack.push(Screen::MarketDetail);
                    let interval = app.sparkline_interval;
                    tasks::spawn_load_price_history(
                        Arc::clone(&client),
                        tx.clone(),
                        &market,
                        interval,
                    );
                    tasks::spawn_load_detail(Arc::clone(&client), tx.clone(), market.clone());
                    // Start WebSocket feed for live order book updates.
                    stop_ws(app);
                    let token_pairs: Vec<(String, String)> = market
                        .outcomes
                        .iter()
                        .filter(|o| !o.token_id.is_empty())
                        .map(|o| (o.name.clone(), o.token_id.clone()))
                        .collect();
                    if !token_pairs.is_empty() {
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        app.ws_cancel = Some(cancel_tx);
                        tasks::spawn_ws_order_book(
                            Arc::clone(&client),
                            tx.clone(),
                            token_pairs,
                            cancel_rx,
                        );
                    }
                }
            }
        }
        _ => {}
    }
}
