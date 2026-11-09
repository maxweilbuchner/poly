use super::*;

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
        KeyCode::Char('r') if app.order_form.market_order => {
            // Refresh market price
            app.order_form.market_price = None;
            app.order_form.market_price_failed = false;
            let token_id = app.order_form.token_id.clone();
            let side = app.order_form.side.unwrap_or(Side::Buy);
            tasks::spawn_fetch_market_price(Arc::clone(&client), tx.clone(), token_id, side);
        }
        KeyCode::Char(' ') if app.order_form.focused_field == 2 => {
            if app.order_form.market_order {
                // Cycle back out of market mode to GTC
                app.order_form.market_order = false;
                app.order_form.market_price = None;
                app.order_form.order_type = OrderType::Gtc;
            } else {
                app.order_form.order_type = match app.order_form.order_type {
                    OrderType::Gtc => OrderType::Fok,
                    OrderType::Fok => OrderType::Ioc,
                    OrderType::Ioc => {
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
                };
            }
        }
        KeyCode::Backspace => match app.order_form.focused_field {
            0 => {
                app.order_form.size_input.pop();
            }
            1 => {
                app.order_form.price_input.pop();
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

fn submit_order(app: &mut App, client: Arc<PolyClient>, tx: &UnboundedSender<AppEvent>) {
    let size: f64 = match app.order_form.size_input.parse() {
        Ok(v) => v,
        Err(_) => {
            app.set_flash("Invalid size");
            return;
        }
    };

    let (price, order_type) = if app.order_form.market_order {
        match app.order_form.market_price {
            Some(p) => (p, OrderType::Fok),
            None => {
                app.set_flash("Market price still loading — wait a moment");
                return;
            }
        }
    } else {
        let p: f64 = match app.order_form.price_input.parse() {
            Ok(v) => v,
            Err(_) => {
                app.set_flash("Invalid price");
                return;
            }
        };
        if !crate::types::is_valid_order_price(p) {
            app.set_flash(crate::types::ORDER_PRICE_RULE);
            return;
        }
        (p, app.order_form.order_type)
    };

    // Reject non-finite values first: every comparison with NaN is false, so a
    // `nan`/`inf` typed into the field would slip past the checks below.
    if !price.is_finite() || !size.is_finite() {
        app.set_flash("Price and size must be finite numbers");
        return;
    }
    if size < 5.0 {
        app.set_flash("Minimum size is 5 shares");
        return;
    }
    if size * price < 1.0 {
        app.set_flash("Minimum order value is $1.00");
        return;
    }

    let side = match &app.order_form.side {
        Some(s) => *s,
        None => {
            app.set_flash("No side selected");
            return;
        }
    };

    // A sell can never exceed the shares actually held. `max_size` is set when
    // the order form is opened from a position; guard against a fat-finger size.
    if matches!(side, Side::Sell) {
        if let Some(max) = app.order_form.max_size {
            if size > max + 1e-9 {
                app.set_flash(format!("Size {:.2} exceeds held {:.2} shares", size, max));
                return;
            }
        }
    }

    if app.order_form.dry_run {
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
    tasks::spawn_place_order(
        client,
        tx.clone(),
        PlaceOrderParams {
            token_id: app.order_form.token_id.clone(),
            price,
            size,
            side,
            order_type,
            expiry: None,
            neg_risk: app.order_form.neg_risk,
        },
    );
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
