use super::*;

pub(super) fn handle_weatherbot_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    let row_count = app
        .weatherbot_snapshot
        .as_ref()
        .map(|s| s.rows.len())
        .unwrap_or(0);

    match key.code {
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('7') => {} // already here
        KeyCode::Char('8') => switch_tab(app, Tab::Engine, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::Engine, client, tx),
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        // `o` — the single live/paper switch. Armed places real buys;
        // disarmed paper-trades only. Pushes the new value to the executor's
        // shared flag.
        KeyCode::Char('o') => {
            app.weatherbot_disarmed = !app.weatherbot_disarmed;
            if let Some(flag) = &app.weatherbot_disarmed_flag {
                flag.store(
                    app.weatherbot_disarmed,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            let msg = if app.weatherbot_disarmed {
                "weather bot DISARMED — paper only, no real buys"
            } else {
                "weather bot ARMED — LIVE auto-buys will fire"
            };
            app.set_flash(msg);
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.weatherbot_unseen.clear();
            app.weatherbot_selected = app.weatherbot_selected.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.weatherbot_unseen.clear();
            if row_count > 0 {
                app.weatherbot_selected = (app.weatherbot_selected + 1).min(row_count - 1);
            }
        }
        KeyCode::Home => {
            app.weatherbot_unseen.clear();
            app.weatherbot_selected = 0;
        }
        KeyCode::End => {
            app.weatherbot_unseen.clear();
            app.weatherbot_selected = row_count.saturating_sub(1);
        }
        // Enter on a flagged row opens the pre-filled buy screen for manual
        // submission — the disarmed-mode path to taking a suggested trade.
        KeyCode::Enter => {
            let signal = app
                .weatherbot_snapshot
                .as_ref()
                .and_then(|s| s.rows.get(app.weatherbot_selected))
                .and_then(|r| r.signal.clone());
            if let Some(sig) = signal {
                let token_id = sig.token_id.clone();
                app.order_form = OrderForm {
                    side: Some(Side::Buy),
                    token_id: token_id.clone(),
                    outcome_name: sig.bracket_label.clone(),
                    order_type: OrderType::Gtc,
                    market_order: true,
                    market_price: Some(sig.price),
                    neg_risk: sig.neg_risk,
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
            } else {
                app.set_flash("No flagged trade on this row");
            }
        }
        _ => {}
    }
}
