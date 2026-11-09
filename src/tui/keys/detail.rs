use super::*;

pub(super) fn handle_detail_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('h') => {
            stop_ws(app);
            app.screen_stack.pop();
        }
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        KeyCode::Char('e') => {
            app.description_expanded = !app.description_expanded;
        }
        KeyCode::Char('v') => {
            // Select mode: the run loop releases terminal mouse reporting so
            // native text selection works over the description (and the rest
            // of the screen). Cleared automatically on any navigation away.
            app.mouse_select_mode = !app.mouse_select_mode;
            if app.mouse_select_mode {
                app.set_flash("Select mode — drag to select, copy with the terminal; v to exit");
            } else {
                app.set_flash("Select mode off — mouse restored");
            }
        }
        // In select mode terminals turn wheel/trackpad scrolling into arrow
        // keys (alternate scroll); a sideways swipe must not cycle outcomes.
        KeyCode::Left | KeyCode::Right if app.mouse_select_mode => {}
        KeyCode::Tab | KeyCode::Left | KeyCode::Right => {
            if let Some(market) = &app.selected_market {
                let n = market.outcomes.len();
                if n > 1 {
                    if key.code == KeyCode::Left {
                        app.detail_outcome_index = (app.detail_outcome_index + n - 1) % n;
                    } else {
                        app.detail_outcome_index = (app.detail_outcome_index + 1) % n;
                    }
                }
            }
        }
        KeyCode::Char('b') => {
            if let Some(market) = &app.selected_market {
                let idx = app
                    .detail_outcome_index
                    .min(market.outcomes.len().saturating_sub(1));
                if let Some(outcome) = market.outcomes.get(idx) {
                    let token_id = outcome.token_id.clone();
                    app.order_form = OrderForm {
                        side: Some(Side::Buy),
                        token_id: token_id.clone(),
                        outcome_name: outcome.name.clone(),
                        order_type: OrderType::Gtc,
                        market_order: true,
                        neg_risk: market.neg_risk,
                        ..Default::default()
                    };
                    app.screen_stack.push(Screen::OrderEntry);
                    tasks::spawn_fetch_market_price(
                        Arc::clone(&client),
                        tx.clone(),
                        token_id.clone(),
                        Side::Buy,
                    );
                    tasks::spawn_fetch_fee_rate(Arc::clone(&client), tx.clone(), token_id);
                }
            }
        }
        KeyCode::Char('s') => {
            if let Some(market) = &app.selected_market {
                let idx = app
                    .detail_outcome_index
                    .min(market.outcomes.len().saturating_sub(1));
                if let Some(outcome) = market.outcomes.get(idx) {
                    let token_id = outcome.token_id.clone();
                    app.order_form = OrderForm {
                        side: Some(Side::Sell),
                        token_id: token_id.clone(),
                        outcome_name: outcome.name.clone(),
                        order_type: OrderType::Gtc,
                        market_order: true,
                        neg_risk: market.neg_risk,
                        ..Default::default()
                    };
                    app.screen_stack.push(Screen::OrderEntry);
                    tasks::spawn_fetch_market_price(
                        Arc::clone(&client),
                        tx.clone(),
                        token_id.clone(),
                        Side::Sell,
                    );
                    tasks::spawn_fetch_fee_rate(Arc::clone(&client), tx.clone(), token_id);
                }
            }
        }
        KeyCode::Char('r') => {
            if let Some(market) = app.selected_market.clone() {
                app.order_books.clear();
                app.loading = true;
                let outcome_names: Vec<String> =
                    market.outcomes.iter().map(|o| o.name.clone()).collect();
                let interval = app.sparkline_interval;
                // Invalidate cached price history so it re-fetches
                let key = format!("{}:{}", market.condition_id, interval);
                app.price_history.remove(&key);
                tasks::spawn_load_price_history(
                    Arc::clone(&client),
                    tx.clone(),
                    market.condition_id.clone(),
                    outcome_names,
                    interval,
                );
                tasks::spawn_load_detail(client, tx.clone(), market);
            }
        }
        KeyCode::Char('t') => {
            // Toggle sparkline interval between 1d and 1w
            if let Some(market) = app.selected_market.clone() {
                app.sparkline_interval = if app.sparkline_interval == "1d" {
                    "1w"
                } else {
                    "1d"
                };
                let interval = app.sparkline_interval;
                let key = format!("{}:{}", market.condition_id, interval);
                if !app.price_history.contains_key(&key) {
                    let outcome_names: Vec<String> =
                        market.outcomes.iter().map(|o| o.name.clone()).collect();
                    tasks::spawn_load_price_history(
                        Arc::clone(&client),
                        tx.clone(),
                        market.condition_id.clone(),
                        outcome_names,
                        interval,
                    );
                }
            }
        }
        KeyCode::Char('c') => {
            if let Some(market) = &app.selected_market {
                let url = if !market.group_slug.is_empty() {
                    // Event group market: append market slug for direct link
                    format!(
                        "https://polymarket.com/event/{}/{}",
                        market.group_slug, market.slug
                    )
                } else {
                    format!("https://polymarket.com/event/{}", market.slug)
                };
                tasks::copy_to_clipboard(&url);
                app.set_flash("Link copied to clipboard");
            }
        }
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('7') => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('8') => switch_tab(app, Tab::Engine, client, tx),
        _ => {}
    }
}

// ── Order entry key handler ─────────────────────────────────────────────────
