use super::*;
use crate::tui::screens::order as form;

pub(super) fn handle_positions_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => {} // already here
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Strategies, client, tx),
        KeyCode::Tab => {
            app.positions_focus_orders = !app.positions_focus_orders;
        }
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        KeyCode::Char('r') => {
            app.loading = true;
            tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
            tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
            tasks::spawn_load_history(client, tx.clone());
        }
        // l — show or hide settled losses; the cursor stays on its position
        KeyCode::Char('l') => {
            let selected = app.selected_position();
            app.show_settled_losses = !app.show_settled_losses;
            app.select_position(selected);
            app.save_ui_state();
        }
        // h — bottom panel: open orders ↔ trade history
        KeyCode::Char('h') => {
            app.positions_show_history = !app.positions_show_history;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if app.positions_focus_orders && app.positions_show_history {
                let len = app.fills.len();
                if len > 0 {
                    let i = app.fills_list_state.selected().unwrap_or(0);
                    app.fills_list_state.select(Some((i + 1).min(len - 1)));
                }
            } else if app.positions_focus_orders {
                let len = app.orders.len();
                if len > 0 {
                    let i = app.orders_list_state.selected().unwrap_or(0);
                    app.orders_list_state.select(Some((i + 1).min(len - 1)));
                }
            } else {
                let len = app.visible_positions().len();
                if len > 0 {
                    let i = app.positions_list_state.selected().unwrap_or(0);
                    app.positions_list_state.select(Some((i + 1).min(len - 1)));
                }
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if app.positions_focus_orders && app.positions_show_history {
                if !app.fills.is_empty() {
                    let i = app.fills_list_state.selected().unwrap_or(0);
                    app.fills_list_state.select(Some(i.saturating_sub(1)));
                }
            } else if app.positions_focus_orders {
                let i = app.orders_list_state.selected().unwrap_or(0);
                app.orders_list_state.select(Some(i.saturating_sub(1)));
            } else {
                let i = app.positions_list_state.selected().unwrap_or(0);
                app.positions_list_state.select(Some(i.saturating_sub(1)));
            }
        }
        // Order actions need the orders on screen: not while History covers them.
        KeyCode::Char('c') | KeyCode::Char('C')
            if app.positions_focus_orders && app.positions_show_history => {}
        KeyCode::Char('c') if app.positions_focus_orders => {
            if let Some(idx) = app.orders_list_state.selected() {
                if let Some(order) = app.orders.get(idx) {
                    // By id: the list may refresh under the dialog.
                    app.cancel_confirm_order_id = Some(order.id.clone());
                    app.screen_stack.push(Screen::CancelOrderConfirm);
                }
            }
        }
        KeyCode::Char('C') if app.positions_focus_orders => {
            app.screen_stack.push(Screen::CancelAllConfirm);
        }
        // e — amend the highlighted order (cancel it and place the edited one)
        KeyCode::Char('e') if app.positions_focus_orders && !app.positions_show_history => {
            open_amend_from_order(app, &client, tx);
        }
        KeyCode::Char('b') if !app.positions_focus_orders => {
            if let Some(idx) = app.selected_position() {
                open_order_from_position(app, &client, tx, idx, Side::Buy, false);
            }
        }
        KeyCode::Char('s') if !app.positions_focus_orders => {
            if let Some(idx) = app.selected_position() {
                open_order_from_position(app, &client, tx, idx, Side::Sell, false);
            }
        }
        KeyCode::Char('x') if !app.positions_focus_orders => {
            if let Some(idx) = app.selected_position() {
                if let Some(pos) = app.positions.get(idx) {
                    if pos.protocol_v2 {
                        app.set_error_flash(V2_POSITION_REFUSED);
                        return;
                    }
                    let token_id = pos.token_id.clone();
                    app.close_confirm_pos_idx = Some(idx);
                    // A book left from an earlier visit to the market is not
                    // the one to price the close from: wait for the fetch.
                    app.order_books.retain(|(_, b)| b.token_id != token_id);
                    app.order_form = OrderForm {
                        side: Some(Side::Sell),
                        token_id: token_id.clone(),
                        outcome_name: pos.outcome.clone(),
                        size_input: format!("{:.2}", pos.size),
                        market_order: true,
                        close_position: true,
                        neg_risk: pos.neg_risk,
                        dry_run: app.order_form.dry_run,
                        ..Default::default()
                    };
                    app.screen_stack.push(Screen::CloseConfirm);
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
        // R — redeem highlighted position (only if redeemable)
        KeyCode::Char('R') if !app.positions_focus_orders => {
            if let Some(idx) = app.selected_position() {
                if let Some(pos) = app.positions.get(idx) {
                    if pos.redeemable {
                        app.redeem_confirm_pos_idx = Some(idx);
                        app.screen_stack.push(Screen::RedeemConfirm);
                    } else {
                        app.set_error_flash("Position is not redeemable (market not resolved or outcome did not win)");
                    }
                }
            }
        }
        // A — redeem all redeemable positions
        KeyCode::Char('A') if !app.positions_focus_orders => {
            let count = app.positions.iter().filter(|p| p.redeemable).count();
            if count > 0 {
                app.screen_stack.push(Screen::RedeemAllConfirm);
            } else {
                app.set_error_flash("No redeemable positions found");
            }
        }
        // Enter — open market detail for the selected position
        KeyCode::Enter if !app.positions_focus_orders => {
            if let Some(idx) = app.selected_position() {
                if let Some(pos) = app.positions.get(idx) {
                    let condition_id = pos.market_id.clone();
                    let token_id = pos.token_id.clone();
                    app.selected_market = None;
                    app.order_books.clear();
                    app.order_book_updated_at = None;
                    app.loading = true;
                    app.detail_outcome_index = 0;
                    app.screen_stack.push(Screen::MarketDetail);

                    // Try to find the market in the loaded list; otherwise fetch by ID.
                    let market = app
                        .markets
                        .iter()
                        .find(|m| m.condition_id == condition_id)
                        .cloned();

                    if let Some(market) = market {
                        let interval = app.sparkline_interval;
                        tasks::spawn_load_price_history(
                            Arc::clone(&client),
                            tx.clone(),
                            &market,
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
                        // Market not in local list — fetch from API
                        // (falls back to question search for neg-risk markets)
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

pub(super) fn handle_close_confirm_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) -> bool {
    match key.code {
        KeyCode::Char('r') => {
            app.order_form.market_price = None;
            app.order_form.market_price_failed = false;
            let token_id = app.order_form.token_id.clone();
            let side = app.order_form.side.unwrap_or(Side::Sell);
            tasks::spawn_fetch_market_price(Arc::clone(&client), tx.clone(), token_id, side);
            false
        }
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            let size: f64 = app.order_form.size_input.parse().unwrap_or(0.0);
            if size <= 0.0 {
                app.set_flash("Invalid position size");
                return false;
            }
            // Priced like the order form's market order: fill-or-kill at the
            // deepest bid the whole position needs, within the slippage cap.
            let price = match form::market_quote(app) {
                Ok(fill) => fill.worst_price,
                Err(why) => {
                    let why = if form::form_book(app).is_some() {
                        why
                    } else if app.order_form.market_price_failed {
                        "Price fetch failed — press r to retry".to_string()
                    } else {
                        "Market price still loading — wait a moment".to_string()
                    };
                    app.set_flash(why);
                    return false;
                }
            };
            let token_id = app.order_form.token_id.clone();
            let neg_risk = app.order_form.neg_risk;
            if app.order_form.dry_run {
                app.set_flash(format!(
                    "DRY RUN — CLOSE {} shares of {} @ {:.4}",
                    size, app.order_form.outcome_name, price
                ));
                app.screen_stack.pop();
                return false;
            }
            app.loading = true;
            app.screen_stack.pop();
            tasks::spawn_place_order(
                client,
                tx.clone(),
                PlaceOrderParams {
                    token_id,
                    price,
                    size,
                    side: Side::Sell,
                    order_type: OrderType::Fok,
                    expiry: None,
                    neg_risk,
                },
            );
            false
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.screen_stack.pop();
            false
        }
        _ => false,
    }
}

/// Flash shown when b/s/x is pressed on a Protocol V2 holding.
const V2_POSITION_REFUSED: &str =
    "Protocol V2 position — poly can't trade it yet; use polymarket.com";

fn open_order_from_position(
    app: &mut App,
    client: &Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
    pos_idx: usize,
    side: Side,
    close_position: bool,
) {
    let pos = match app.positions.get(pos_idx) {
        Some(p) => p,
        None => return,
    };
    if pos.protocol_v2 {
        app.set_error_flash(V2_POSITION_REFUSED);
        return;
    }
    let token_id = pos.token_id.clone();
    let outcome_name = pos.outcome.clone();
    let size = pos.size;
    let neg_risk = pos.neg_risk;

    // Pre-fill size for sell and close operations; leave blank for buy-more.
    let size_input = match side {
        Side::Sell => format!("{:.2}", size),
        Side::Buy => String::new(),
    };

    // Any book still held for this token is from an earlier visit to its
    // market: drop it so the form fetches a current one.
    app.order_books.retain(|(_, b)| b.token_id != token_id);
    let form = OrderForm {
        side: Some(side),
        token_id,
        outcome_name,
        size_input,
        close_position,
        neg_risk,
        // Cap size validation to shares held for sell/close operations.
        max_size: if matches!(side, Side::Sell) {
            Some(size)
        } else {
            None
        },
        ..Default::default()
    };
    open_order_form(app, client, tx, form);
}

/// Open the order form on the highlighted resting order.
fn open_amend_from_order(app: &mut App, client: &Arc<PolyClient>, tx: &UnboundedSender<AppEvent>) {
    let selected = app.orders_list_state.selected();
    if let Some(order) = selected.and_then(|i| app.orders.get(i)).cloned() {
        open_amend(app, client, tx, order);
    }
}

/// Open the order form on a resting order: same side, price and unfilled
/// size, marked as an amendment of it. Positions and market detail both
/// amend through here.
pub(super) fn open_amend(
    app: &mut App,
    client: &Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
    order: crate::types::Order,
) {
    let position = app.positions.iter().find(|p| p.token_id == order.asset_id);
    if position.is_some_and(|p| p.protocol_v2) {
        app.set_error_flash(V2_POSITION_REFUSED);
        return;
    }
    // Which exchange signs the replacement, from the position or the loaded
    // market as the other forms take it. Never a guess: signed for the wrong
    // one, the old order would be cancelled and the new one rejected.
    let token = |m: &&crate::types::Market| m.outcomes.iter().any(|o| o.token_id == order.asset_id);
    let neg_risk = position.map(|p| p.neg_risk).or_else(|| {
        let mut markets = app.selected_market.iter().chain(&app.markets);
        markets.find(token).map(|m| m.neg_risk)
    });
    let Some(neg_risk) = neg_risk else {
        app.set_error_flash(
            "Can't amend: this order's market is not loaded — open the market once, then retry",
        );
        return;
    };
    let remaining = order.original_size - order.size_matched;
    if remaining <= 0.0 {
        app.set_flash("Order is fully filled — nothing to amend");
        return;
    }
    let held = position.map(|p| p.size);

    // As from a position: any book held for the token is from an earlier
    // visit to its market, so the form fetches a current one.
    app.order_books
        .retain(|(_, b)| b.token_id != order.asset_id);
    let form = OrderForm {
        side: Some(order.side),
        token_id: order.asset_id.clone(),
        outcome_name: order.outcome.clone(),
        size_input: format!("{:.2}", remaining),
        price_input: crate::types::fmt_order_price(order.price),
        neg_risk,
        max_size: held.filter(|_| matches!(order.side, Side::Sell)),
        amend: Some(order),
        ..Default::default()
    };
    open_order_form(app, client, tx, form);
}

// ── Viewer key handler ───────────────────────────────────────────────────────

pub(super) fn handle_cancel_order_confirm_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            app.screen_stack.pop();
            let id = app.cancel_confirm_order_id.take();
            // Filled or cancelled elsewhere while the dialog was open.
            match id.filter(|id| app.orders.iter().any(|o| &o.id == id)) {
                Some(order_id) => {
                    app.loading = true;
                    tasks::spawn_cancel_order(client, tx.clone(), order_id);
                }
                None => app.set_error_flash("Order is no longer open"),
            }
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.screen_stack.pop();
            app.cancel_confirm_order_id = None;
        }
        _ => {}
    }
}

pub(super) fn handle_cancel_all_confirm_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            app.screen_stack.pop();
            app.loading = true;
            tasks::spawn_cancel_all(client, tx.clone());
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.screen_stack.pop();
        }
        _ => {}
    }
}

pub(super) fn handle_redeem_confirm_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            if let Some(idx) = app.redeem_confirm_pos_idx {
                if let Some(pos) = app.positions.get(idx) {
                    let condition_id = pos.market_id.clone();
                    app.loading = true;
                    app.screen_stack.pop();
                    tasks::spawn_redeem_position(client, tx.clone(), condition_id);
                } else {
                    app.screen_stack.pop();
                }
            } else {
                app.screen_stack.pop();
            }
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.screen_stack.pop();
        }
        _ => {}
    }
}

pub(super) fn handle_redeem_all_confirm_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            let condition_ids: Vec<String> = app
                .positions
                .iter()
                .filter(|p| p.redeemable)
                .map(|p| p.market_id.clone())
                .collect();
            if !condition_ids.is_empty() {
                app.loading = true;
                app.screen_stack.pop();
                tasks::spawn_redeem_all(client, tx.clone(), condition_ids);
            } else {
                app.screen_stack.pop();
            }
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.screen_stack.pop();
        }
        _ => {}
    }
}
