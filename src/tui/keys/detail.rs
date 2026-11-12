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
            let has_rules = app
                .selected_market
                .as_ref()
                .and_then(|m| m.description.as_deref())
                .is_some_and(|d| !d.is_empty());
            if has_rules {
                app.rules_scroll = 0;
                app.screen_stack.push(Screen::MarketRules);
            } else {
                app.set_flash("This market has no rules text");
            }
        }
        // E — amend one of the user's resting orders in this market
        KeyCode::Char('E') => {
            let mut orders: Vec<_> = app.market_orders().into_iter().cloned().collect();
            match orders.len() {
                0 => app.set_flash("No resting orders in this market"),
                1 => open_amend(app, &client, tx, orders.remove(0)),
                _ => {
                    app.menu_index = 0;
                    app.screen_stack.push(Screen::AmendPicker);
                }
            }
        }
        KeyCode::Char('o') => {
            if let Some(market) = &app.selected_market {
                let url = market_url(market);
                tokio::spawn(async move {
                    #[cfg(target_os = "macos")]
                    let _ = tokio::process::Command::new("open").arg(&url).spawn();
                    #[cfg(target_os = "linux")]
                    let _ = tokio::process::Command::new("xdg-open").arg(&url).spawn();
                    #[cfg(target_os = "windows")]
                    let _ = tokio::process::Command::new("explorer").arg(&url).spawn();
                });
                app.set_flash("Opened on polymarket.com");
            }
        }
        KeyCode::Char('a') => app.open_alert_prompt(),
        KeyCode::Char('A') => open_alerts(app),
        KeyCode::Char('v') => {
            // Select mode: the run loop releases terminal mouse reporting so
            // native text selection works over the description (and the rest
            // of the screen). Cleared automatically on any navigation away.
            app.mouse_select_mode = !app.mouse_select_mode;
            if app.mouse_select_mode {
                app.set_flash("Select mode on");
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
                    let form = OrderForm {
                        side: Some(Side::Buy),
                        token_id: outcome.token_id.clone(),
                        outcome_name: outcome.name.clone(),
                        neg_risk: market.neg_risk,
                        ..Default::default()
                    };
                    open_order_form(app, &client, tx, form);
                }
            }
        }
        KeyCode::Char('s') => {
            if let Some(market) = &app.selected_market {
                let idx = app
                    .detail_outcome_index
                    .min(market.outcomes.len().saturating_sub(1));
                if let Some(outcome) = market.outcomes.get(idx) {
                    let form = OrderForm {
                        side: Some(Side::Sell),
                        token_id: outcome.token_id.clone(),
                        outcome_name: outcome.name.clone(),
                        neg_risk: market.neg_risk,
                        ..Default::default()
                    };
                    open_order_form(app, &client, tx, form);
                }
            }
        }
        KeyCode::Char('r') => {
            if let Some(market) = app.selected_market.clone() {
                app.order_books.clear();
                app.loading = true;
                let interval = app.sparkline_interval;
                // Invalidate cached price history so it re-fetches
                let key = format!("{}:{}", market.condition_id, interval);
                app.price_history.remove(&key);
                app.price_history_failed.remove(&key);
                tasks::spawn_load_price_history(Arc::clone(&client), tx.clone(), &market, interval);
                tasks::spawn_load_detail(client, tx.clone(), market);
            }
        }
        KeyCode::Char('t') => {
            // Step the chart to the next range
            if let Some(market) = app.selected_market.clone() {
                let cur = CHART_RANGES
                    .iter()
                    .position(|r| *r == app.sparkline_interval)
                    .unwrap_or(0);
                app.sparkline_interval = CHART_RANGES[(cur + 1) % CHART_RANGES.len()];
                let interval = app.sparkline_interval;
                let key = format!("{}:{}", market.condition_id, interval);
                if !app.price_history.contains_key(&key) {
                    app.price_history_failed.remove(&key);
                    tasks::spawn_load_price_history(
                        Arc::clone(&client),
                        tx.clone(),
                        &market,
                        interval,
                    );
                }
            }
        }
        KeyCode::Char('c') => {
            if let Some(market) = &app.selected_market {
                let url = market_url(market);
                tasks::copy_to_clipboard(&url);
                app.set_flash("Link copied to clipboard");
            }
        }
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Strategies, client, tx),
        _ => {}
    }
}

/// The market's page on polymarket.com: what `c` copies and `o` opens.
pub(super) fn market_url(market: &crate::types::Market) -> String {
    if !market.group_slug.is_empty() {
        // Event group market: append market slug for direct link
        format!(
            "https://polymarket.com/event/{}/{}",
            market.group_slug, market.slug
        )
    } else {
        format!("https://polymarket.com/event/{}", market.slug)
    }
}

/// Keys of the amend picker: which of the market's resting orders `E`
/// amends. The rows are read live, so an order that fills or is cancelled
/// while the picker is open drops out of it.
pub(super) fn handle_amend_picker_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    let n = app.market_orders().len();
    let i = app.menu_index.min(n.saturating_sub(1));
    match key.code {
        KeyCode::Up | KeyCode::Char('k') if n > 0 => app.menu_index = (i + n - 1) % n,
        KeyCode::Down | KeyCode::Char('j') if n > 0 => app.menu_index = (i + 1) % n,
        KeyCode::Enter => {
            app.screen_stack.pop();
            match app.market_orders().get(i).map(|o| (*o).clone()) {
                Some(order) => open_amend(app, &client, tx, order),
                None => app.set_flash("No resting orders in this market"),
            }
        }
        KeyCode::Esc | KeyCode::Char('E') | KeyCode::Char('q') => {
            app.screen_stack.pop();
        }
        _ => {}
    }
}

/// Lines `PgUp`/`PgDn` move the rules overlay by.
const RULES_PAGE: u16 = 10;

/// Keys of the rules overlay. Scrolling past the end is clamped when the
/// overlay renders, which knows how many lines fit.
pub(super) fn handle_rules_key(app: &mut App, key: KeyEvent) {
    match key.code {
        KeyCode::Esc | KeyCode::Char('e') | KeyCode::Char('q') => {
            app.screen_stack.pop();
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.rules_scroll = app.rules_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.rules_scroll = app.rules_scroll.saturating_add(1);
        }
        KeyCode::PageUp => {
            app.rules_scroll = app.rules_scroll.saturating_sub(RULES_PAGE);
        }
        KeyCode::PageDown => {
            app.rules_scroll = app.rules_scroll.saturating_add(RULES_PAGE);
        }
        _ => {}
    }
}

// ── Order entry key handler ─────────────────────────────────────────────────
