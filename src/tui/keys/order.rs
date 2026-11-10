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
        app.screen_stack.push(Screen::OrderConfirm);
        return;
    }
    place_order(app, params, client, tx);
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
        match app.order_form.market_price {
            Some(p) => (p, OrderType::Fok),
            None => {
                app.set_flash("Market price still loading — wait a moment");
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

    Some(PlaceOrderParams {
        token_id: app.order_form.token_id.clone(),
        price,
        size,
        side,
        order_type,
        expiry: None,
        neg_risk: app.order_form.neg_risk,
    })
}

/// Close the form and send `params` — or, on a dry run, only report them.
fn place_order(
    app: &mut App,
    params: PlaceOrderParams,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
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
        app.set_flash(format!(
            "DRY RUN — {}{} {} @ {:.4} (cost: ${:.4})",
            mode, side, size, price, cost
        ));
        app.screen_stack.pop();
        return;
    }

    app.loading = true;
    app.screen_stack.pop();
    tasks::spawn_place_order(client, tx.clone(), params);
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
