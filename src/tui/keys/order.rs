use super::*;
use crate::tui::screens::order as form;

/// Open the order form as a limit order (GTC) priced at the touch on the
/// order's own side, and load what it shows: fee rate, tick size, the book
/// when none is on screen for the token, and the cash balance when unknown.
/// The dry-run setting carries over from the previous form.
pub(super) fn open_order_form(
    app: &mut App,
    client: &Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
    order_form: OrderForm,
) {
    let token_id = order_form.token_id.clone();
    app.order_form = OrderForm {
        order_type: OrderType::Gtc,
        dry_run: app.order_form.dry_run,
        prefill_pending: true,
        ..order_form
    };
    match app.order_books.iter().find(|(_, b)| b.token_id == token_id) {
        Some((_, book)) => app.order_form.prefill_price(book),
        None => tasks::spawn_fetch_form_book(Arc::clone(client), tx.clone(), token_id.clone()),
    }
    app.screen_stack.push(Screen::OrderEntry);
    tasks::spawn_fetch_fee_rate(Arc::clone(client), tx.clone(), token_id.clone());
    tasks::spawn_fetch_tick_size(Arc::clone(client), tx.clone(), token_id);
    if app.balance.is_none() {
        tasks::spawn_load_balance(Arc::clone(client), tx.clone());
    }
}

pub(super) fn handle_order_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Esc => {
            app.screen_stack.pop();
        }
        KeyCode::Tab => {
            app.order_form.focused_field = (app.order_form.focused_field + 1) % 3;
        }
        KeyCode::BackTab => {
            app.order_form.focused_field = (app.order_form.focused_field + 2) % 3;
        }
        KeyCode::Char('d') => {
            app.order_form.dry_run = !app.order_form.dry_run;
        }
        KeyCode::Char('m') => {
            fill_max_size(app);
        }
        KeyCode::Char('r') => {
            let token_id = app.order_form.token_id.clone();
            tasks::spawn_fetch_form_book(Arc::clone(&client), tx.clone(), token_id.clone());
            if app.order_form.market_order {
                // Refresh market price
                app.order_form.market_price = None;
                app.order_form.market_price_failed = false;
                let side = app.order_form.side.unwrap_or(Side::Buy);
                tasks::spawn_fetch_market_price(Arc::clone(&client), tx.clone(), token_id, side);
            }
        }
        // Space is never part of a size or price, so it cycles from any field.
        KeyCode::Char(' ') => {
            if app.order_form.market_order {
                // Cycle on out of market mode
                app.order_form.market_order = false;
                app.order_form.market_price = None;
                app.order_form.order_type = OrderType::Fok;
            } else {
                app.order_form.order_type = match app.order_form.order_type {
                    OrderType::Gtc => {
                        // Enter market mode: fetch best ask/bid
                        app.order_form.market_order = true;
                        app.order_form.market_price = None;
                        app.order_form.market_price_failed = false;
                        let token_id = app.order_form.token_id.clone();
                        let side = app.order_form.side.unwrap_or(Side::Buy);
                        tasks::spawn_fetch_market_price(
                            Arc::clone(&client),
                            tx.clone(),
                            token_id,
                            side,
                        );
                        OrderType::Gtc // placeholder; market_order flag takes precedence
                    }
                    OrderType::Fok => OrderType::Ioc,
                    OrderType::Ioc => OrderType::Gtc,
                };
            }
        }
        KeyCode::Up | KeyCode::Char('+') if price_editable(app) => nudge_price(app, true),
        KeyCode::Down | KeyCode::Char('-') if price_editable(app) => nudge_price(app, false),
        KeyCode::Char(']') if price_editable(app) => jump_to_level(app, true),
        KeyCode::Char('[') if price_editable(app) => jump_to_level(app, false),
        KeyCode::Backspace => match app.order_form.focused_field {
            0 => {
                app.order_form.size_input.pop();
            }
            1 => {
                app.order_form.price_input.pop();
                app.order_form.prefill_pending = false;
            }
            _ => {}
        },
        KeyCode::Char(c) => match app.order_form.focused_field {
            0 => {
                if c.is_ascii_digit() || c == '.' {
                    app.order_form.size_input.push(c);
                }
            }
            1 => {
                if c.is_ascii_digit() || c == '.' {
                    app.order_form.price_input.push(c);
                    app.order_form.prefill_pending = false;
                }
            }
            _ => {}
        },
        KeyCode::Enter => {
            submit_order(app, client, tx);
        }
        _ => {}
    }
}

/// The limit price is the focused field (a market order has none to edit).
fn price_editable(app: &App) -> bool {
    app.order_form.focused_field == 1 && !app.order_form.market_order
}

/// The best price on the order's own side of the form's book.
fn own_touch(app: &App) -> Option<f64> {
    let book = form::form_book(app)?;
    match app.order_form.side? {
        Side::Buy => book.bids.first().map(|l| l.price),
        Side::Sell => book.asks.first().map(|l| l.price),
    }
}

/// Move the limit price one tick. An empty price starts at the own-side touch.
fn nudge_price(app: &mut App, up: bool) {
    let tick = app.order_form.tick_size.unwrap_or(form::FALLBACK_TICK);
    let price = match app.order_form.price_input.parse::<f64>() {
        Ok(p) if p.is_finite() => form::nudge_price(p, tick, up),
        _ => match own_touch(app) {
            Some(p) => p,
            None => {
                app.set_flash("Type a price first");
                return;
            }
        },
    };
    app.order_form.price_input = format!("{:.*}", form::tick_decimals(tick), price);
    app.order_form.prefill_pending = false;
}

/// Move the limit price to the next level of the ladder, above or below it.
fn jump_to_level(app: &mut App, up: bool) {
    let Some(book) = form::form_book(app) else {
        app.set_flash("Order book not loaded");
        return;
    };
    let level = match app.order_form.price_input.parse::<f64>() {
        Ok(p) if p.is_finite() => form::next_level(book, p, up),
        _ => own_touch(app),
    };
    if let Some(p) = level {
        app.order_form.price_input = crate::types::fmt_order_price(p);
        app.order_form.prefill_pending = false;
    }
}

/// Enter on the form: validate, then place the order — or, when it would
/// execute at once, ask for confirmation first.
fn submit_order(app: &mut App, client: Arc<PolyClient>, tx: &UnboundedSender<AppEvent>) {
    let Some(params) = validated_order(app) else {
        return;
    };
    if needs_confirmation(app, &params) {
        app.order_form.confirm_price = Some(params.price);
        app.screen_stack.push(Screen::OrderConfirm);
        return;
    }
    place_order(app, params, client, tx);
}

/// Whether a market order re-priced to `now` is worse for the user than the
/// `shown` limit they confirmed: a higher buy, a lower sell.
fn priced_worse(side: Side, shown: f64, now: f64) -> bool {
    match side {
        Side::Buy => now > shown + 5e-5,
        Side::Sell => now < shown - 5e-5,
    }
}

/// Whether the order takes liquidity the moment it is sent: a market order,
/// or a limit at or through the opposite touch. With no book to tell from,
/// assume it does.
fn needs_confirmation(app: &App, params: &PlaceOrderParams) -> bool {
    app.order_form.market_order
        || form::form_book(app).is_none_or(|b| form::crosses(params.side, b, params.price))
}

pub(super) fn handle_order_confirm_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
            // Back to the form: a failed re-check leaves the user there.
            app.screen_stack.pop();
            if let Some(params) = validated_order(app) {
                // A market order is re-priced from the book as it is now. If
                // that is worse than the price confirmed, show it and ask again.
                let shown = app.order_form.confirm_price.unwrap_or(params.price);
                if app.order_form.market_order && priced_worse(params.side, shown, params.price) {
                    app.order_form.confirm_price = Some(params.price);
                    app.screen_stack.push(Screen::OrderConfirm);
                    app.set_flash(format!(
                        "Book moved: worst price is now {:.4} — confirm again",
                        params.price
                    ));
                    return;
                }
                place_order(app, params, client, tx);
            }
        }
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.screen_stack.pop();
        }
        _ => {}
    }
}

/// The order the form describes, or `None` (with a flash saying why) when it
/// can't be sent.
fn validated_order(app: &mut App) -> Option<PlaceOrderParams> {
    let size: f64 = match app.order_form.size_input.parse() {
        Ok(v) => v,
        Err(_) => {
            app.set_flash("Invalid size");
            return None;
        }
    };

    let (price, order_type) = if app.order_form.market_order {
        // Fill-or-kill at the deepest level the whole size needs, on the
        // book as it is now.
        match form::market_quote(app) {
            Ok(fill) => (fill.worst_price, OrderType::Fok),
            Err(why) => {
                app.set_flash(why);
                return None;
            }
        }
    } else {
        let p: f64 = match app.order_form.price_input.parse() {
            Ok(v) => v,
            Err(_) => {
                app.set_flash("Invalid price");
                return None;
            }
        };
        if !crate::types::is_valid_order_price(p) {
            app.set_flash(crate::types::ORDER_PRICE_RULE);
            return None;
        }
        // The CLOB rejects a price off the market's tick; say so here.
        if let Some(tick) = app.order_form.tick_size {
            if !form::on_tick(p, tick) {
                app.set_flash(form::off_tick_message(p, tick));
                return None;
            }
        }
        (p, app.order_form.order_type)
    };

    // Reject non-finite values first: every comparison with NaN is false, so a
    // `nan`/`inf` typed into the field would slip past the checks below.
    if !price.is_finite() || !size.is_finite() {
        app.set_flash("Price and size must be finite numbers");
        return None;
    }
    if size < 5.0 {
        app.set_flash("Minimum size is 5 shares");
        return None;
    }
    if size * price < 1.0 {
        app.set_flash("Minimum order value is $1.00");
        return None;
    }

    let side = match &app.order_form.side {
        Some(s) => *s,
        None => {
            app.set_flash("No side selected");
            return None;
        }
    };

    // A sell can never exceed the shares actually held. `max_size` is set when
    // the order form is opened from a position; guard against a fat-finger size.
    if matches!(side, Side::Sell) {
        if let Some(max) = app.order_form.max_size {
            if size > max + 1e-9 {
                app.set_flash(format!("Size {:.2} exceeds held {:.2} shares", size, max));
                return None;
            }
        }
    }

    // An amendment replaces the order the form was opened on, as it was then.
    if let Some(old) = app.order_form.amend.clone() {
        let id = form::short_id(&old.id);
        let Some(now) = app.orders.iter().find(|o| o.id == old.id) else {
            app.set_flash(format!("Order {} is no longer open — nothing to amend", id));
            return None;
        };
        // Filled further since: the size on the form is no longer what rests.
        if (now.size_matched - old.size_matched).abs() > 1e-9 {
            app.set_flash(format!(
                "Order {} filled further ({:.2} left) — reopen it to amend",
                id,
                now.original_size - now.size_matched
            ));
            return None;
        }
        let unchanged = !app.order_form.market_order
            && order_type == OrderType::Gtc
            && (price - old.price).abs() < 5e-5
            && (size - (old.original_size - old.size_matched)).abs() < 0.005;
        if unchanged {
            app.set_flash("Price and size unchanged — order left as it is");
            return None;
        }
    }

    Some(PlaceOrderParams {
        token_id: app.order_form.token_id.clone(),
        price,
        size,
        side,
        order_type,
        expiry: None,
        // Protocol V2 is settled from the token's market before signing.
        exchange: Exchange::of(app.order_form.neg_risk, false),
    })
}

/// Close the form and send `params` — or, on a dry run, only report them.
/// An amendment cancels the order it replaces first; a dry run does neither.
fn place_order(
    app: &mut App,
    params: PlaceOrderParams,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    let replaces = app.order_form.amend.as_ref().map(|old| old.id.clone());
    if app.order_form.dry_run {
        let PlaceOrderParams {
            size, price, side, ..
        } = params;
        let cost = size * price;
        let mode = if app.order_form.market_order {
            "MARKET "
        } else {
            ""
        };
        let cancel = match &replaces {
            Some(id) => format!("would cancel {} and place ", form::short_id(id)),
            None => String::new(),
        };
        app.set_flash(format!(
            "DRY RUN — {}{}{} {} @ {:.4} (cost: ${:.4})",
            cancel, mode, side, size, price, cost
        ));
        app.screen_stack.pop();
        return;
    }

    app.loading = true;
    app.screen_stack.pop();
    match replaces {
        Some(order_id) => tasks::spawn_replace_order(client, tx.clone(), order_id, params),
        None => tasks::spawn_place_order(client, tx.clone(), params),
    }
}

/// Fill the size field with the maximum placeable order size.
/// Buy: cash balance ÷ (price × fee factor), floored to 2 decimals with a small margin.
/// Sell: the held-shares cap (max_size) set when opening from a position.
fn fill_max_size(app: &mut App) {
    let max_shares: Option<f64> = match app.order_form.side {
        Some(Side::Sell) => match app.order_form.max_size {
            Some(m) => Some((m * 100.0).floor() / 100.0),
            None => {
                app.set_flash("Max size unknown for this sell");
                return;
            }
        },
        Some(Side::Buy) => {
            let balance = match app.balance {
                Some(b) if b > 0.0 => b,
                _ => {
                    app.set_flash("Balance not loaded");
                    return;
                }
            };
            let price = if app.order_form.market_order {
                match app.order_form.market_price {
                    Some(p) => p,
                    None => {
                        app.set_flash("Market price still loading");
                        return;
                    }
                }
            } else {
                match app.order_form.price_input.parse::<f64>() {
                    Ok(p) if crate::types::is_valid_order_price(p) => p,
                    _ => {
                        app.set_flash("Enter a valid price first");
                        return;
                    }
                }
            };
            let rate = app.order_form.fee_rate_bps.unwrap_or(0) as f64 / 10_000.0;
            let effective_price = price * (1.0 + rate * (1.0 - price));
            // Leave ~0.1% headroom for fee rounding on the exchange side.
            Some((balance / effective_price * 0.999 * 100.0).floor() / 100.0)
        }
        None => {
            app.set_flash("No side selected");
            return;
        }
    };

    match max_shares {
        Some(size) if size >= 5.0 => {
            app.order_form.size_input = format!("{:.2}", size);
        }
        Some(_) => {
            app.set_flash("Max size below 5-share minimum");
        }
        None => {
            app.set_flash("Max size unavailable");
        }
    }
}

// ── Positions key handler ─────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::test_app;
    use crate::types::{OrderBook, PriceLevel};

    fn test_client() -> Arc<PolyClient> {
        Arc::new(PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ))
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn book(bids: &[f64], asks: &[f64]) -> OrderBook {
        let levels = |prices: &[f64]| -> Vec<PriceLevel> {
            prices
                .iter()
                .map(|&price| PriceLevel { price, size: 100.0 })
                .collect()
        };
        OrderBook {
            token_id: "tok".into(),
            bids: levels(bids),
            asks: levels(asks),
        }
    }

    /// The form opened for `side` on token `tok` against `book`.
    fn opened(side: Side, book: OrderBook) -> App {
        let mut app = test_app();
        app.balance = Some(1_000.0);
        app.order_books = vec![("Yes".into(), book)];
        app.screen_stack.push(Screen::MarketDetail);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let order_form = OrderForm {
            side: Some(side),
            token_id: "tok".into(),
            outcome_name: "Yes".into(),
            ..Default::default()
        };
        open_order_form(&mut app, &test_client(), &tx, order_form);
        app
    }

    fn press(app: &mut App, codes: &[KeyCode]) -> tokio::sync::mpsc::UnboundedReceiver<AppEvent> {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for code in codes {
            handle_key(app, key(*code), test_client(), &tx);
        }
        rx
    }

    fn type_size(app: &mut App, size: &str) {
        app.order_form.focused_field = 0;
        let codes: Vec<KeyCode> = size.chars().map(KeyCode::Char).collect();
        press(app, &codes);
    }

    #[tokio::test]
    async fn form_opens_as_a_limit_order_at_the_own_side_touch() {
        let app = opened(Side::Buy, book(&[0.64, 0.63], &[0.66, 0.67]));
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert!(!app.order_form.market_order);
        assert_eq!(app.order_form.order_type, OrderType::Gtc);
        assert_eq!(app.order_form.price_input, "0.64");
        assert_eq!(app.order_form.focused_field, 0);

        let app = opened(Side::Sell, book(&[0.64, 0.63], &[0.66, 0.67]));
        assert!(!app.order_form.market_order);
        assert_eq!(app.order_form.price_input, "0.66");

        // Finer ticks keep their decimals.
        let app = opened(Side::Buy, book(&[0.043], &[0.9975]));
        assert_eq!(app.order_form.price_input, "0.043");
        let app = opened(Side::Sell, book(&[0.043], &[0.9975]));
        assert_eq!(app.order_form.price_input, "0.9975");
    }

    #[tokio::test]
    async fn an_empty_own_side_leaves_the_price_empty_and_focused() {
        let app = opened(Side::Buy, book(&[], &[0.66]));
        assert_eq!(app.order_form.price_input, "");
        assert_eq!(app.order_form.focused_field, 1);
        assert!(!app.order_form.market_order);

        let app = opened(Side::Sell, book(&[0.64], &[]));
        assert_eq!(app.order_form.price_input, "");
        assert_eq!(app.order_form.focused_field, 1);
    }

    #[tokio::test]
    async fn detail_and_positions_keys_open_a_limit_order() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = test_app();
        app.balance = Some(1_000.0);
        app.order_form.dry_run = true; // as `[tui] default_dry_run` sets it
        let market = crate::tui::test_market("0xabc", "Will it happen?", 1000.0);
        let mut yes = book(&[0.64], &[0.66]);
        yes.token_id = market.outcomes[0].token_id.clone();
        app.order_books = vec![("Yes".into(), yes.clone())];
        app.selected_market = Some(market);
        app.screen_stack.push(Screen::MarketDetail);
        for (c, price) in [('b', "0.64"), ('s', "0.66")] {
            handle_key(&mut app, key(KeyCode::Char(c)), test_client(), &tx);
            assert_eq!(app.current_screen(), Some(&Screen::OrderEntry), "'{c}'");
            assert!(!app.order_form.market_order, "'{c}'");
            assert_eq!(app.order_form.price_input, price, "'{c}'");
            assert!(app.order_form.dry_run, "'{c}' dropped the dry-run default");
            app.screen_stack.pop();
        }

        // From Positions there is no book on screen: the form waits for the
        // one it fetches, and a book left over for the token is not trusted.
        let mut app = test_app();
        app.balance = Some(1_000.0);
        app.active_tab = Tab::Positions;
        app.order_books = vec![("Yes".into(), yes.clone())];
        app.positions = vec![crate::types::Position {
            market_id: "0xabc".into(),
            market_question: "q".into(),
            outcome: "Yes".into(),
            token_id: yes.token_id.clone(),
            size: 10.0,
            avg_price: 0.5,
            current_price: 0.65,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        }];
        app.positions_list_state.select(Some(0));
        handle_key(&mut app, key(KeyCode::Char('s')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert!(!app.order_form.market_order);
        assert_eq!(app.order_form.price_input, "");
        assert_eq!(app.order_form.size_input, "10.00");
        yes.asks[0].price = 0.67;
        crate::tui::events::handle_event(
            &mut app,
            AppEvent::OrderFormBookLoaded(yes),
            test_client(),
            &tx,
        );
        assert_eq!(app.order_form.price_input, "0.67");

        // `x` keeps its close-at-market fast path.
        app.screen_stack.pop();
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::CloseConfirm));
        assert!(app.order_form.market_order);
    }

    #[tokio::test]
    async fn a_fetched_book_does_not_overwrite_a_typed_price() {
        let mut app = opened(Side::Buy, book(&[], &[]));
        press(
            &mut app,
            &[KeyCode::Char('0'), KeyCode::Char('.'), KeyCode::Char('5')],
        );
        app.order_form.prefill_price(&book(&[0.64], &[0.66]));
        assert_eq!(app.order_form.price_input, "0.5");
        // Nor a price the user cleared on purpose.
        press(
            &mut app,
            &[KeyCode::Backspace, KeyCode::Backspace, KeyCode::Backspace],
        );
        app.order_form.prefill_price(&book(&[0.64], &[0.66]));
        assert_eq!(app.order_form.price_input, "");
    }

    #[tokio::test]
    async fn arrows_and_plus_minus_move_the_price_one_tick() {
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        // Not while the size field has the focus.
        press(&mut app, &[KeyCode::Up, KeyCode::Char('+')]);
        assert_eq!(app.order_form.price_input, "0.64");
        assert_eq!(app.order_form.size_input, "");

        app.order_form.focused_field = 1;
        // Until the market's tick arrives the keys step by 0.01.
        press(&mut app, &[KeyCode::Up]);
        assert_eq!(app.order_form.price_input, "0.65");
        press(&mut app, &[KeyCode::Char('-'), KeyCode::Down]);
        assert_eq!(app.order_form.price_input, "0.63");

        app.order_form.tick_size = Some(0.001);
        press(&mut app, &[KeyCode::Char('+')]);
        assert_eq!(app.order_form.price_input, "0.631");
        app.order_form.price_input = "0.999".into();
        press(&mut app, &[KeyCode::Up]);
        assert_eq!(app.order_form.price_input, "0.999");
        app.order_form.price_input = "0.001".into();
        press(&mut app, &[KeyCode::Down]);
        assert_eq!(app.order_form.price_input, "0.001");

        app.order_form.tick_size = Some(0.0025);
        app.order_form.price_input = "0.9950".into();
        press(&mut app, &[KeyCode::Up, KeyCode::Up]);
        assert_eq!(app.order_form.price_input, "0.9975");
        // A typed off-tick price snaps to the grid.
        app.order_form.price_input = "0.501".into();
        press(&mut app, &[KeyCode::Down]);
        assert_eq!(app.order_form.price_input, "0.5000");

        // An empty price starts from the touch.
        app.order_form.price_input.clear();
        press(&mut app, &[KeyCode::Up]);
        assert_eq!(app.order_form.price_input, "0.6400");
    }

    #[tokio::test]
    async fn brackets_jump_between_book_levels() {
        let mut app = opened(Side::Buy, book(&[0.64, 0.61], &[0.66, 0.70]));
        app.order_form.focused_field = 1;
        press(&mut app, &[KeyCode::Char(']')]);
        assert_eq!(app.order_form.price_input, "0.66");
        press(&mut app, &[KeyCode::Char(']'), KeyCode::Char(']')]);
        assert_eq!(app.order_form.price_input, "0.70");
        press(
            &mut app,
            &[KeyCode::Char('['), KeyCode::Char('['), KeyCode::Char('[')],
        );
        assert_eq!(app.order_form.price_input, "0.61");
        press(&mut app, &[KeyCode::Char('[')]);
        assert_eq!(app.order_form.price_input, "0.61");
    }

    #[tokio::test]
    async fn space_reaches_market_in_one_press_from_any_field() {
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        assert_eq!(app.order_form.focused_field, 0);
        press(&mut app, &[KeyCode::Char(' ')]);
        assert!(app.order_form.market_order);
        assert_eq!(app.order_form.size_input, "");
        let mut seen = vec![];
        for _ in 0..3 {
            press(&mut app, &[KeyCode::Char(' ')]);
            assert!(!app.order_form.market_order);
            seen.push(app.order_form.order_type);
        }
        assert_eq!(seen, [OrderType::Fok, OrderType::Ioc, OrderType::Gtc]);
        // The limit price survived the round trip.
        assert_eq!(app.order_form.price_input, "0.64");
    }

    #[tokio::test]
    async fn a_passive_limit_order_needs_no_confirmation() {
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        type_size(&mut app, "50");
        let params = validated_order(&mut app).expect("valid order");
        assert_eq!(params.token_id, "tok");
        assert_eq!((params.size, params.price), (50.0, 0.64));
        assert_eq!(params.side, Side::Buy);
        assert_eq!(params.order_type, OrderType::Gtc);
        assert!(!needs_confirmation(&app, &params));
        // One tick inside the spread still rests.
        app.order_form.price_input = "0.65".into();
        let params = validated_order(&mut app).unwrap();
        assert!(!needs_confirmation(&app, &params));

        // Dry run: Enter reports the order and closes the form, as before.
        app.order_form.dry_run = true;
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
        let (msg, _, _) = app.flash.as_ref().expect("flash");
        assert_eq!(msg, "DRY RUN — BUY 50 @ 0.6500 (cost: $32.5000)");
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn market_and_crossing_orders_stop_at_the_confirm_screen() {
        // A market order.
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        type_size(&mut app, "50");
        app.order_form.market_order = true;
        app.order_form.market_price = Some(0.66);
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        assert!(!app.loading, "a placement was started");
        assert!(rx.try_recv().is_err());

        // A buy at the ask, a sell at the bid, and through them.
        for (side, price) in [
            (Side::Buy, "0.66"),
            (Side::Buy, "0.70"),
            (Side::Sell, "0.64"),
            (Side::Sell, "0.60"),
        ] {
            let mut app = opened(side, book(&[0.64], &[0.66]));
            type_size(&mut app, "50");
            app.order_form.price_input = price.into();
            let mut rx = press(&mut app, &[KeyCode::Enter]);
            assert_eq!(
                app.current_screen(),
                Some(&Screen::OrderConfirm),
                "{side} @ {price}"
            );
            assert!(!app.loading, "{side} @ {price} started a placement");
            assert!(rx.try_recv().is_err());
        }

        // No book to judge from: confirm rather than guess.
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        type_size(&mut app, "50");
        app.order_books.clear();
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));

        // An order that fails validation never gets that far.
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        type_size(&mut app, "4");
        app.order_form.price_input = "0.66".into();
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(app.flash.as_ref().unwrap().0, "Minimum size is 5 shares");
    }

    /// A book with sized levels: `(price, size)`, best first.
    fn sized(bids: &[(f64, f64)], asks: &[(f64, f64)]) -> OrderBook {
        let levels = |l: &[(f64, f64)]| -> Vec<PriceLevel> {
            l.iter()
                .map(|&(price, size)| PriceLevel { price, size })
                .collect()
        };
        OrderBook {
            token_id: "tok".into(),
            bids: levels(bids),
            asks: levels(asks),
        }
    }

    fn flash(app: &App) -> &str {
        &app.flash.as_ref().expect("flash").0
    }

    #[tokio::test]
    async fn an_off_tick_limit_price_is_refused_with_the_nearest_prices() {
        for (tick, price, want) in [
            (
                0.01,
                "0.645",
                "Price 0.645 is off the 0.01 tick — nearest: 0.64 or 0.65",
            ),
            (
                0.001,
                "0.6405",
                "Price 0.6405 is off the 0.001 tick — nearest: 0.640 or 0.641",
            ),
            (
                0.0025,
                "0.641",
                "Price 0.641 is off the 0.0025 tick — nearest: 0.6400 or 0.6425",
            ),
        ] {
            let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
            app.order_form.tick_size = Some(tick);
            type_size(&mut app, "50");
            app.order_form.price_input = price.into();
            let mut rx = press(&mut app, &[KeyCode::Enter]);
            assert_eq!(app.current_screen(), Some(&Screen::OrderEntry), "{price}");
            assert_eq!(flash(&app), want);
            assert!(!app.loading && rx.try_recv().is_err(), "{price} was sent");
        }

        // Prices on the grid pass, float noise and all.
        for (tick, price) in [
            (0.01, "0.3"),
            (0.01, "0.07"),
            (0.001, "0.3"),
            (0.001, "0.641"),
            (0.0025, "0.3"),
            (0.0025, "0.6425"),
            (0.0025, "0.0075"),
        ] {
            let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
            app.order_form.tick_size = Some(tick);
            type_size(&mut app, "500");
            app.order_form.price_input = price.into();
            let params = validated_order(&mut app);
            assert!(params.is_some(), "{price} on {tick}: {:?}", app.flash);
        }

        // Until the tick is known the price is left to the exchange, as before.
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        assert_eq!(app.order_form.tick_size, None);
        type_size(&mut app, "50");
        app.order_form.price_input = "0.645".into();
        assert_eq!(validated_order(&mut app).unwrap().price, 0.645);
    }

    #[tokio::test]
    async fn a_market_order_sweeps_to_the_level_that_fills_it() {
        // 150 against 100 at the best ask: limited at the second level.
        let asks = [(0.66, 100.0), (0.67, 100.0)];
        let mut app = opened(Side::Buy, sized(&[(0.64, 100.0)], &asks));
        type_size(&mut app, "150");
        app.order_form.market_order = true;
        let params = validated_order(&mut app).expect("fills within the cap");
        assert_eq!((params.price, params.size), (0.67, 150.0));
        assert_eq!(params.order_type, OrderType::Fok);
        // Whatever the best-price fetch reported is not what is sent.
        app.order_form.market_price = Some(0.66);
        assert_eq!(validated_order(&mut app).unwrap().price, 0.67);

        // A sell walks the bids down.
        let bids = [(0.64, 100.0), (0.63, 100.0)];
        let mut app = opened(Side::Sell, sized(&bids, &[(0.66, 100.0)]));
        type_size(&mut app, "150");
        app.order_form.market_order = true;
        assert_eq!(validated_order(&mut app).unwrap().price, 0.63);

        // Worst price past the cap: refused on the form, nothing sent.
        let asks = [(0.66, 100.0), (0.70, 100.0)];
        let mut app = opened(Side::Buy, sized(&[], &asks));
        type_size(&mut app, "150");
        app.order_form.market_order = true;
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(
            flash(&app),
            "Worst price 0.7000 is 0.0400 past best 0.6600 (cap 0.0200)"
        );
        assert!(!app.loading && rx.try_recv().is_err());
        // The cap is `[tui] market_max_slippage`.
        app.market_max_slippage = 0.05;
        assert_eq!(validated_order(&mut app).unwrap().price, 0.70);

        // A book too thin for the size.
        type_size(&mut app, "0");
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(
            flash(&app),
            "Book fills only 200.00 of 1500.00 — market order refused"
        );
        assert!(!app.loading && rx.try_recv().is_err());

        // No book at all.
        app.order_books.clear();
        assert!(validated_order(&mut app).is_none());
        assert_eq!(flash(&app), "Order book not loaded — r reloads it");
    }

    #[tokio::test]
    async fn confirming_re_prices_a_market_order_from_the_book_as_it_is_now() {
        let before = sized(&[], &[(0.66, 100.0), (0.67, 100.0)]);
        let ready = |book: OrderBook| {
            let mut app = opened(Side::Buy, before.clone());
            type_size(&mut app, "150");
            app.order_form.market_order = true;
            app.order_form.dry_run = true;
            press(&mut app, &[KeyCode::Enter]);
            assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
            assert_eq!(app.order_form.confirm_price, Some(0.67));
            app.order_books[0].1 = book;
            app
        };

        // The second level moved away: the first `y` shows the new price
        // and sends nothing; the second confirms it.
        let mut app = ready(sized(&[], &[(0.66, 100.0), (0.68, 100.0)]));
        let mut rx = press(&mut app, &[KeyCode::Char('y')]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        assert_eq!(
            flash(&app),
            "Book moved: worst price is now 0.6800 — confirm again"
        );
        assert!(!app.loading && rx.try_recv().is_err());
        press(&mut app, &[KeyCode::Char('y')]);
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
        assert_eq!(
            flash(&app),
            "DRY RUN — MARKET BUY 150 @ 0.6800 (cost: $102.0000)"
        );

        // It moved in the buyer's favour: sent at the better limit.
        let mut app = ready(sized(&[], &[(0.66, 200.0)]));
        press(&mut app, &[KeyCode::Char('y')]);
        assert_eq!(
            flash(&app),
            "DRY RUN — MARKET BUY 150 @ 0.6600 (cost: $99.0000)"
        );

        // It moved past the cap, or thinned out: back on the form, unsent.
        for (book, why) in [
            (
                sized(&[], &[(0.66, 100.0), (0.70, 100.0)]),
                "Worst price 0.7000 is 0.0400 past best 0.6600 (cap 0.0200)",
            ),
            (
                sized(&[], &[(0.66, 100.0)]),
                "Book fills only 100.00 of 150.00 — market order refused",
            ),
        ] {
            let mut app = ready(book);
            app.order_form.dry_run = false;
            let mut rx = press(&mut app, &[KeyCode::Char('y')]);
            assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
            assert_eq!(flash(&app), why);
            assert!(!app.loading && rx.try_recv().is_err());
        }
    }

    /// `x` on a 250-share position, with `bids` as the book it fetched.
    fn closing(bids: &[(f64, f64)]) -> App {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.order_form.dry_run = true;
        // Left from an earlier visit to the market: not to be priced from.
        app.order_books = vec![("Yes".into(), sized(&[(0.99, 1000.0)], &[]))];
        app.positions = vec![crate::types::Position {
            market_id: "0xabc".into(),
            market_question: "q".into(),
            outcome: "Yes".into(),
            token_id: "tok".into(),
            size: 250.0,
            avg_price: 0.5,
            current_price: 0.65,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        }];
        app.positions_list_state.select(Some(0));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::CloseConfirm));
        assert!(app.order_books.is_empty(), "priced from a stale book");
        press(&mut app, &[KeyCode::Char('y')]);
        assert_eq!(flash(&app), "Market price still loading — wait a moment");
        crate::tui::events::handle_event(
            &mut app,
            AppEvent::OrderFormBookLoaded(sized(bids, &[(0.70, 100.0)])),
            test_client(),
            &tx,
        );
        app
    }

    #[tokio::test]
    async fn closing_a_position_uses_the_market_order_pricing_and_cap() {
        // 250 shares against 100 at the best bid: limited two levels down.
        let mut app = closing(&[(0.65, 100.0), (0.64, 100.0), (0.63, 100.0)]);
        press(&mut app, &[KeyCode::Char('y')]);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert_eq!(flash(&app), "DRY RUN — CLOSE 250 shares of Yes @ 0.6300");

        // Past the cap, and too thin: the dialog stays and nothing is sent.
        for (bids, why) in [
            (
                vec![(0.65, 100.0), (0.64, 100.0), (0.60, 100.0)],
                "Worst price 0.6000 is 0.0500 past best 0.6500 (cap 0.0200)",
            ),
            (
                vec![(0.65, 100.0), (0.64, 100.0)],
                "Book fills only 200.00 of 250.00 — market order refused",
            ),
            (vec![], "No bids on the book — market order refused"),
        ] {
            let mut app = closing(&bids);
            app.order_form.dry_run = false;
            let mut rx = press(&mut app, &[KeyCode::Char('y')]);
            assert_eq!(app.current_screen(), Some(&Screen::CloseConfirm));
            assert_eq!(flash(&app), why);
            assert!(!app.loading && rx.try_recv().is_err());
        }
    }

    fn resting(id: &str, side: Side, price: f64, size: f64, matched: f64) -> crate::types::Order {
        crate::types::Order {
            id: id.into(),
            asset_id: "tok".into(),
            side,
            price,
            original_size: size,
            size_matched: matched,
            status: crate::types::OrderStatus::Live,
            outcome: "Yes".into(),
            market: "0xabc".into(),
            created_at: String::new(),
        }
    }

    /// The Positions tab with the orders panel focused on `order`, whose
    /// token is held in a neg-risk market; `e` pressed, book arrived.
    fn amending(order: crate::types::Order) -> App {
        let mut app = test_app();
        app.balance = Some(1_000.0);
        app.active_tab = Tab::Positions;
        app.positions_focus_orders = true;
        app.positions = vec![crate::types::Position {
            market_id: "0xabc".into(),
            market_question: "q".into(),
            outcome: "Yes".into(),
            token_id: "tok".into(),
            size: 300.0,
            avg_price: 0.5,
            current_price: 0.65,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: true,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        }];
        app.orders = vec![resting("other", Side::Buy, 0.10, 5.0, 0.0), order];
        app.orders_list_state.select(Some(1));
        press(&mut app, &[KeyCode::Char('e')]);
        if app.current_screen() == Some(&Screen::OrderEntry) {
            app.order_books = vec![("Yes".into(), book(&[0.64, 0.63], &[0.66, 0.67]))];
            app.order_form.tick_size = Some(0.01);
        }
        app
    }

    #[tokio::test]
    async fn e_on_an_open_order_prefills_the_form_as_an_amendment() {
        // 100 at 0.64, 40 of them filled: 60 rest.
        let app = amending(resting("0xfeedbeef00112233", Side::Buy, 0.64, 100.0, 40.0));
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        let form = &app.order_form;
        assert_eq!(form.side, Some(Side::Buy));
        assert_eq!(form.token_id, "tok");
        assert_eq!(form.outcome_name, "Yes");
        assert_eq!(
            (form.size_input.as_str(), form.price_input.as_str()),
            ("60.00", "0.64")
        );
        assert_eq!(form.order_type, OrderType::Gtc);
        assert!(form.neg_risk && !form.market_order && form.max_size.is_none());
        assert_eq!(form.amend.as_ref().unwrap().id, "0xfeedbeef00112233");

        // A sell is capped at the shares held; a finer price keeps its decimals.
        let app = amending(resting("s", Side::Sell, 0.9975, 20.0, 0.0));
        assert_eq!(app.order_form.price_input, "0.9975");
        assert_eq!(app.order_form.max_size, Some(300.0));

        // Not while History covers the orders.
        let mut app = amending(resting("o", Side::Buy, 0.64, 100.0, 0.0));
        app.screen_stack.pop();
        app.positions_show_history = true;
        press(&mut app, &[KeyCode::Char('e')]);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
    }

    /// Market detail of neg-risk market `0xabc` (tokens `0xabc-yes` and
    /// `0xabc-no`) with `orders` resting, plus one in another market.
    fn detail_with(orders: Vec<crate::types::Order>) -> App {
        let mut app = test_app();
        app.balance = Some(1_000.0);
        let mut market = crate::tui::test_market("0xabc", "Will it happen?", 1.0);
        market.neg_risk = true;
        app.selected_market = Some(market);
        app.screen_stack.push(Screen::MarketDetail);
        app.orders = vec![resting("elsewhere", Side::Buy, 0.10, 5.0, 0.0)];
        app.orders.extend(orders);
        app
    }

    fn on(token: &str, order: crate::types::Order) -> crate::types::Order {
        crate::types::Order {
            asset_id: token.into(),
            ..order
        }
    }

    #[tokio::test]
    async fn shift_e_on_detail_amends_the_markets_one_order() {
        let order = on(
            "0xabc-no",
            resting("0xfeedbeef00112233", Side::Sell, 0.71, 50.0, 12.5),
        );
        let mut app = detail_with(vec![order]);
        app.order_form.dry_run = true;
        press(&mut app, &[KeyCode::Char('E')]);
        // Straight to the form, prefilled as from the Positions tab.
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        let form = &app.order_form;
        assert_eq!(form.side, Some(Side::Sell));
        assert_eq!(form.token_id, "0xabc-no");
        assert_eq!(
            (form.size_input.as_str(), form.price_input.as_str()),
            ("37.50", "0.71")
        );
        assert!(form.neg_risk && form.dry_run);
        assert_eq!(form.amend.as_ref().unwrap().id, "0xfeedbeef00112233");

        // Esc goes back to detail.
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);

        // And so does the amendment: a dry run reports the cancel-and-place.
        press(&mut app, &[KeyCode::Char('E')]);
        let no_book = OrderBook {
            token_id: "0xabc-no".into(),
            ..book(&[0.64], &[0.80])
        };
        app.order_books = vec![("No".into(), no_book)];
        app.order_form.tick_size = Some(0.01);
        app.order_form.price_input = "0.72".into();
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);
        assert!(
            flash(&app)
                .starts_with("DRY RUN — would cancel 0xfeedbeef00 and place SELL 37.5 @ 0.7200"),
            "{}",
            flash(&app)
        );
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(
                ev,
                AppEvent::OrderPlaced(_) | AppEvent::OrderReplaced(..)
            ));
        }
    }

    #[tokio::test]
    async fn shift_e_on_detail_with_several_orders_asks_which() {
        let mut app = detail_with(vec![
            on("0xabc-yes", resting("a", Side::Buy, 0.40, 20.0, 0.0)),
            on("0xabc-no", resting("b", Side::Sell, 0.80, 30.0, 5.0)),
            on("0xabc-yes", resting("c", Side::Buy, 0.35, 10.0, 0.0)),
        ]);
        press(&mut app, &[KeyCode::Char('E')]);
        assert_eq!(app.current_screen(), Some(&Screen::AmendPicker));
        assert_eq!(app.menu_index, 0);
        // ↑ wraps to the last; ↓ / j move down.
        press(&mut app, &[KeyCode::Up]);
        assert_eq!(app.menu_index, 2);
        press(&mut app, &[KeyCode::Down, KeyCode::Char('j')]);
        assert_eq!(app.menu_index, 1);

        // Enter opens the form on the highlighted order, picker gone.
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(
            app.screen_stack,
            [Screen::MarketList, Screen::MarketDetail, Screen::OrderEntry]
        );
        let form = &app.order_form;
        assert_eq!(form.amend.as_ref().unwrap().id, "b");
        assert_eq!(
            (form.side, form.token_id.as_str(), form.size_input.as_str()),
            (Some(Side::Sell), "0xabc-no", "25.00")
        );
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));

        // Esc, E and q close the picker and change nothing.
        for close in [KeyCode::Esc, KeyCode::Char('E'), KeyCode::Char('q')] {
            press(&mut app, &[KeyCode::Char('E'), close]);
            assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);
        }

        // Orders gone while it was open: Enter says so and stays on detail.
        press(&mut app, &[KeyCode::Char('E')]);
        app.orders.retain(|o| o.id == "elsewhere");
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);
        assert_eq!(flash(&app), "No resting orders in this market");
    }

    #[tokio::test]
    async fn shift_e_on_detail_without_orders_only_says_so() {
        // Only an order in another market, and one no longer live here.
        let mut gone = on("0xabc-yes", resting("x", Side::Buy, 0.40, 20.0, 20.0));
        gone.status = crate::types::OrderStatus::Filled;
        let mut app = detail_with(vec![gone]);
        press(&mut app, &[KeyCode::Char('E')]);
        assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);
        assert_eq!(flash(&app), "No resting orders in this market");
        assert!(app.order_form.amend.is_none());
    }

    #[tokio::test]
    async fn an_order_whose_exchange_is_unknown_is_not_amended() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.positions_focus_orders = true;
        app.orders = vec![resting("o", Side::Buy, 0.64, 100.0, 0.0)];
        app.orders_list_state.select(Some(0));
        handle_key(&mut app, key(KeyCode::Char('e')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        let (msg, _, is_err) = app.flash.as_ref().expect("flash");
        assert!(*is_err && msg.starts_with("Can't amend"), "{msg}");

        // The loaded market answers it when no position does.
        let mut market = crate::tui::test_market("0xabc", "Will it happen?", 1000.0);
        market.outcomes[0].token_id = "tok".into();
        market.neg_risk = true;
        app.markets = vec![market];
        handle_key(&mut app, key(KeyCode::Char('e')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert!(app.order_form.neg_risk);
    }

    #[tokio::test]
    async fn an_unchanged_amendment_does_nothing_and_says_so() {
        let mut app = amending(resting("o", Side::Buy, 0.64, 100.0, 40.0));
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(
            flash(&app),
            "Price and size unchanged — order left as it is"
        );
        assert!(!app.loading && rx.try_recv().is_err());
        // The same numbers written differently are still unchanged.
        app.order_form.price_input = "0.640".into();
        app.order_form.size_input = "60".into();
        app.order_form.dry_run = true;
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
    }

    #[tokio::test]
    async fn a_dry_run_amendment_cancels_and_places_nothing() {
        let mut app = amending(resting("0xfeedbeef00112233", Side::Buy, 0.64, 100.0, 40.0));
        app.order_form.dry_run = true;
        app.order_form.price_input = "0.63".into();
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert_eq!(
            flash(&app),
            "DRY RUN — would cancel 0xfeedbeef00 and place BUY 60 @ 0.6300 (cost: $37.8000)"
        );
        assert!(!app.loading && rx.try_recv().is_err());
        assert_eq!(app.orders.len(), 2);
    }

    #[tokio::test]
    async fn an_amendment_that_would_fill_at_once_asks_first() {
        // Raised to the ask.
        let mut app = amending(resting("o", Side::Buy, 0.64, 100.0, 40.0));
        app.order_form.price_input = "0.66".into();
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        assert!(!app.loading && rx.try_recv().is_err());
        // Declined: the form is back and the order untouched.
        let mut rx = press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert!(app.order_form.amend.is_some() && rx.try_recv().is_err());

        // Turned into a market order.
        app.order_form.price_input = "0.64".into();
        press(&mut app, &[KeyCode::Char(' ')]);
        assert!(app.order_form.market_order);
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, AppEvent::OrderReplaced(..)));
        }
        assert!(!app.loading);
    }

    #[tokio::test]
    async fn an_order_that_changed_under_the_form_is_not_replaced() {
        // It filled further: 60 no longer rest.
        let mut app = amending(resting("o", Side::Buy, 0.64, 100.0, 40.0));
        app.order_form.price_input = "0.63".into();
        app.orders[1].size_matched = 70.0;
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(
            flash(&app),
            "Order o filled further (30.00 left) — reopen it to amend"
        );
        assert!(!app.loading && rx.try_recv().is_err());

        // It is gone — filled or cancelled elsewhere — when the confirmation
        // of a crossing amendment is answered.
        let mut app = amending(resting("o", Side::Buy, 0.64, 100.0, 40.0));
        app.order_form.price_input = "0.66".into();
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        app.orders.truncate(1);
        let mut rx = press(&mut app, &[KeyCode::Char('y')]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(flash(&app), "Order o is no longer open — nothing to amend");
        assert!(!app.loading && rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_amend_whose_market_cannot_be_looked_up_leaves_the_order() {
        // Which exchange signs the replacement is unknown: nothing is cancelled.
        let mut app = amending(resting("o", Side::Buy, 0.64, 100.0, 40.0));
        app.order_form.price_input = "0.63".into();
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        match rx.recv().await {
            Some(AppEvent::Error(e)) => {
                assert!(e.to_string().contains("order left as it is"), "{e}")
            }
            _ => panic!("expected the refusal"),
        }
    }

    #[tokio::test]
    async fn a_failed_cancel_places_nothing_and_leaves_a_plain_error() {
        use wiremock::{matchers::path, Mock, MockServer, ResponseTemplate};
        // The token's market answers; without credentials the cancel is then
        // refused before any exchange request.
        let gamma = MockServer::start().await;
        Mock::given(path("/markets"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"[{"negRisk":false}]"#))
            .mount(&gamma)
            .await;
        let client = Arc::new(PolyClient::new_test(
            &gamma.uri(),
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ));
        let mut app = amending(resting("0xfeedbeef00112233", Side::Buy, 0.64, 100.0, 40.0));
        app.prev_live_order_ids.insert("0xfeedbeef00112233".into());
        app.order_form.price_input = "0.63".into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Enter), client, &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert!(app.loading);
        let event = rx.recv().await.expect("the amend task reports back");
        assert!(
            matches!(
                &event,
                AppEvent::OrderReplaceFailed { order_id, cancelled: false, error }
                    if order_id == "0xfeedbeef00112233" && error.is_auth()
            ),
            "the cancel did not fail first"
        );
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        crate::tui::events::handle_event(&mut app, event, test_client(), &tx);
        assert!(!app.loading);
        let (msg, shown_at, is_err) = app.flash.as_ref().expect("flash");
        assert!(*is_err, "{msg}");
        assert!(
            msg.starts_with("Amend failed, nothing placed — order 0xfeedbeef00 was not cancelled"),
            "{msg}"
        );
        // An ordinary error flash: the order is still there.
        assert!(*shown_at <= std::time::Instant::now());
        assert!(app.prev_live_order_ids.contains("0xfeedbeef00112233"));
    }

    #[tokio::test]
    async fn a_failed_placement_after_the_cancel_stays_on_screen() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = test_app();
        app.loading = true;
        app.prev_live_order_ids.insert("0xfeedbeef00112233".into());
        crate::tui::events::handle_event(
            &mut app,
            AppEvent::OrderReplaceFailed {
                order_id: "0xfeedbeef00112233".into(),
                cancelled: true,
                error: crate::error::AppError::Api {
                    status: 400,
                    message: "not enough balance".into(),
                },
            },
            test_client(),
            &tx,
        );
        assert!(!app.loading);
        let (msg, shown_at, is_err) = app.flash.clone().expect("flash");
        assert!(is_err, "{msg}");
        assert!(
            msg.starts_with(
                "Order 0xfeedbeef00 is CANCELLED and nothing replaced it — placing failed:"
            ) && msg.contains("not enough balance"),
            "{msg}"
        );
        // Not gone after the five seconds of an ordinary error: neither the
        // tick nor the status bar expire it.
        assert!(shown_at > std::time::Instant::now() + std::time::Duration::from_secs(300));
        crate::tui::events::handle_event(&mut app, AppEvent::Tick, test_client(), &tx);
        assert_eq!(app.flash.as_ref().map(|f| f.0.as_str()), Some(msg.as_str()));
        // Its disappearance from the open orders is not reported as a fill.
        assert!(!app.prev_live_order_ids.contains("0xfeedbeef00112233"));

        // And the amendment that went through.
        app.prev_live_order_ids.insert("old".into());
        crate::tui::events::handle_event(
            &mut app,
            AppEvent::OrderReplaced("old".into(), "0xnew".into()),
            test_client(),
            &tx,
        );
        assert_eq!(flash(&app), "Order old replaced by 0xnew");
        assert!(!app.prev_live_order_ids.contains("old"));
    }

    #[tokio::test]
    async fn esc_on_the_confirm_screen_returns_to_the_form_untouched() {
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        type_size(&mut app, "50");
        app.order_form.price_input = "0.66".into();
        for back in [KeyCode::Esc, KeyCode::Char('n')] {
            let mut rx = press(&mut app, &[KeyCode::Enter, back]);
            assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
            assert_eq!(app.order_form.size_input, "50");
            assert_eq!(app.order_form.price_input, "0.66");
            assert_eq!(app.order_form.order_type, OrderType::Gtc);
            assert!(!app.order_form.market_order && !app.loading);
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn confirming_a_dry_run_reports_the_order_without_placing_it() {
        let mut app = opened(Side::Buy, book(&[0.64], &[0.66]));
        type_size(&mut app, "50");
        press(&mut app, &[KeyCode::Char(' ')]);
        app.order_form.market_price = Some(0.66);
        app.order_form.dry_run = true;
        let mut rx = press(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.current_screen(), Some(&Screen::OrderConfirm));
        assert!(app.flash.is_none());
        handle_key(
            &mut app,
            key(KeyCode::Char('y')),
            test_client(),
            &tokio::sync::mpsc::unbounded_channel().0,
        );
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
        assert!(!app.loading);
        let (msg, _, _) = app.flash.as_ref().expect("flash");
        assert_eq!(msg, "DRY RUN — MARKET BUY 50 @ 0.6600 (cost: $33.0000)");
        // Only the market-price fetch Space started may have reported back.
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, AppEvent::OrderPlaced(_)));
        }
    }
}
