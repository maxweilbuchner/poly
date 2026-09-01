use super::*;

pub(super) fn handle_viewer_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    if app.viewer_address_editing {
        match key.code {
            KeyCode::Esc => {
                app.viewer_address_editing = false;
                app.viewer_recent_selected = None;
                if let Some(addr) = &app.viewer_address {
                    app.viewer_address_input = addr.clone();
                }
            }
            KeyCode::Enter => {
                let addr = if let Some(i) = app.viewer_recent_selected {
                    app.viewer_recent.get(i).cloned().unwrap_or_default()
                } else {
                    app.viewer_address_input.trim().to_string()
                };
                if addr.starts_with("0x") && addr.len() == 42 {
                    app.viewer_address_editing = false;
                    app.viewer_recent_selected = None;
                    app.viewer_address = Some(addr.clone());
                    app.viewer_positions.clear();
                    app.viewer_list_state = ratatui::widgets::ListState::default();
                    app.loading = true;

                    app.viewer_recent.retain(|a| !a.eq_ignore_ascii_case(&addr));
                    app.viewer_recent.insert(0, addr.clone());
                    app.viewer_recent
                        .truncate(crate::persist::VIEWER_RECENT_MAX);
                    crate::persist::save_viewer_recent(&app.viewer_recent);

                    tasks::spawn_load_viewer_positions(Arc::clone(&client), tx.clone(), addr);
                } else {
                    app.set_error_flash("Invalid address — must be 0x followed by 40 hex chars");
                }
            }
            KeyCode::Up => {
                if !app.viewer_recent.is_empty() {
                    let next = match app.viewer_recent_selected {
                        None => 0,
                        Some(i) => (i + 1).min(app.viewer_recent.len() - 1),
                    };
                    app.viewer_recent_selected = Some(next);
                    app.viewer_address_input = app.viewer_recent[next].clone();
                }
            }
            KeyCode::Down => match app.viewer_recent_selected {
                Some(0) | None => {
                    app.viewer_recent_selected = None;
                    app.viewer_address_input.clear();
                }
                Some(i) => {
                    let new_i = i - 1;
                    app.viewer_recent_selected = Some(new_i);
                    app.viewer_address_input = app.viewer_recent[new_i].clone();
                }
            },
            KeyCode::Backspace => {
                app.viewer_recent_selected = None;
                app.viewer_address_input.pop();
            }
            KeyCode::Char(c) => {
                app.viewer_recent_selected = None;
                app.viewer_address_input.push(c);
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
        KeyCode::Char('5') => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('6') => {} // already here
        KeyCode::Char('7') => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('8') => switch_tab(app, Tab::Engine, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        KeyCode::Char('/') => {
            app.viewer_address_editing = true;
            app.viewer_address_input.clear();
        }
        KeyCode::Char('r') => {
            if let Some(addr) = app.viewer_address.clone() {
                app.viewer_positions.clear();
                app.loading = true;
                tasks::spawn_load_viewer_positions(Arc::clone(&client), tx.clone(), addr);
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let len = app.viewer_positions.len();
            if len > 0 {
                let i = app.viewer_list_state.selected().unwrap_or(0);
                app.viewer_list_state.select(Some((i + 1).min(len - 1)));
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            let i = app.viewer_list_state.selected().unwrap_or(0);
            app.viewer_list_state.select(Some(i.saturating_sub(1)));
        }
        KeyCode::Enter => {
            // Open market detail for the selected position
            if let Some(idx) = app.viewer_list_state.selected() {
                if let Some(pos) = app.viewer_positions.get(idx) {
                    let condition_id = pos.market_id.clone();
                    let token_id = pos.token_id.clone();
                    app.selected_market = None;
                    app.order_books.clear();
                    app.order_book_updated_at = None;
                    app.loading = true;
                    app.detail_outcome_index = 0;
                    app.description_expanded = false;
                    app.screen_stack.push(Screen::MarketDetail);

                    let market = app
                        .markets
                        .iter()
                        .find(|m| m.condition_id == condition_id)
                        .cloned();

                    if let Some(market) = market {
                        let outcome_names: Vec<String> =
                            market.outcomes.iter().map(|o| o.name.clone()).collect();
                        let interval = app.sparkline_interval;
                        tasks::spawn_load_price_history(
                            Arc::clone(&client),
                            tx.clone(),
                            market.condition_id.clone(),
                            outcome_names,
                            interval,
                        );
                        tasks::spawn_load_detail(Arc::clone(&client), tx.clone(), market.clone());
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
                    } else {
                        let market_question = pos.market_question.clone();
                        tasks::spawn_load_detail_by_id(
                            Arc::clone(&client),
                            tx.clone(),
                            condition_id,
                            token_id,
                            market_question,
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

// ── Balance key handler ──────────────────────────────────────────────────────
