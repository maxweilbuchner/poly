use super::*;

// ── Alert prompt (market detail) ──────────────────────────────────────────────

/// Keys of the alert prompt. Returns `false` when no prompt is open; one left
/// behind by leaving the detail screen (a tab-bar click) is dropped.
pub(super) fn handle_alert_prompt_key(app: &mut App, key: KeyEvent) -> bool {
    if !matches!(app.current_screen(), Some(Screen::MarketDetail)) {
        app.alerts.prompt = None;
    }
    let Some(prompt) = &mut app.alerts.prompt else {
        return false;
    };
    match key.code {
        KeyCode::Esc => {
            app.alerts.prompt = None;
        }
        KeyCode::Enter => {
            app.submit_alert_prompt();
        }
        KeyCode::Backspace => {
            prompt.input.pop();
            prompt.error = None;
        }
        KeyCode::Char(c) => {
            prompt.input.push(c);
            prompt.error = None;
        }
        _ => {}
    }
    true
}

// ── Alerts overlay ────────────────────────────────────────────────────────────

pub(super) fn open_alerts(app: &mut App) {
    app.alerts.selected = 0;
    app.screen_stack.push(Screen::Alerts);
}

pub(super) fn handle_alerts_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    let rows = app.alert_rows();
    match key.code {
        KeyCode::Esc | KeyCode::Char('A') | KeyCode::Char('q') => {
            app.screen_stack.pop();
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.alerts.selected = (app.alerts.selected + 1).min(rows.len().saturating_sub(1));
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.alerts.selected = app.alerts.selected.saturating_sub(1);
        }
        KeyCode::Char('d') | KeyCode::Delete => {
            app.delete_selected_alert();
        }
        KeyCode::Enter => {
            let Some(alert) = rows
                .get(app.alerts.selected)
                .map(|&i| app.alerts.items[i].clone())
            else {
                return;
            };
            // Close the overlay; the detail screen underneath, if any, is reused.
            app.screen_stack.pop();
            if !matches!(app.current_screen(), Some(Screen::MarketDetail)) {
                app.screen_stack.push(Screen::MarketDetail);
            }
            stop_ws(app);
            app.selected_market = None;
            app.order_books.clear();
            app.order_book_updated_at = None;
            app.loading = true;

            // Try to find the market in the loaded list; otherwise fetch by ID.
            let market = app
                .markets
                .iter()
                .find(|m| m.condition_id == alert.condition_id)
                .cloned();
            app.detail_outcome_index = market
                .as_ref()
                .and_then(|m| m.outcomes.iter().position(|o| o.token_id == alert.token_id))
                .unwrap_or(0);

            if let Some(market) = market {
                let interval = app.sparkline_interval;
                tasks::spawn_load_price_history(Arc::clone(&client), tx.clone(), &market, interval);
                tasks::spawn_load_detail(Arc::clone(&client), tx.clone(), market.clone());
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
                tasks::spawn_load_detail_by_id(
                    Arc::clone(&client),
                    tx.clone(),
                    alert.condition_id,
                    alert.token_id,
                    alert.question,
                );
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::alerts::{Alert, Direction};
    use crate::tui::{test_app, test_market};

    fn test_client() -> Arc<PolyClient> {
        Arc::new(PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ))
    }

    fn press(app: &mut App, code: KeyCode) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(
            app,
            KeyEvent::new(code, KeyModifiers::NONE),
            test_client(),
            &tx,
        );
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn alert(cid: &str, threshold: f64) -> Alert {
        Alert {
            condition_id: cid.into(),
            token_id: format!("{cid}-yes"),
            outcome: "Yes".into(),
            question: "Will it happen?".into(),
            direction: Direction::Above,
            threshold,
            created_at: 1,
            triggered_at: None,
        }
    }

    #[tokio::test]
    async fn a_on_detail_prompts_for_an_alert_on_the_selected_outcome() {
        let mut app = test_app();
        app.screen_stack.push(Screen::MarketDetail);
        app.selected_market = Some(test_market("0xabc", "Will it happen?", 1.0));

        press(&mut app, KeyCode::Char('a'));
        assert!(app.alerts.prompt.is_some());
        // Keys of the screen underneath are typed, not acted on.
        type_text(&mut app, "bq");
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
        assert_eq!(app.alerts.prompt.as_ref().unwrap().input, "bq");

        // Invalid input keeps the prompt open with a reason; typing clears it.
        press(&mut app, KeyCode::Enter);
        let prompt = app.alerts.prompt.as_ref().unwrap();
        assert!(prompt.error.as_deref().unwrap().starts_with("not a price"));
        press(&mut app, KeyCode::Backspace);
        assert!(app.alerts.prompt.as_ref().unwrap().error.is_none());

        // Esc cancels without saving and stays on detail.
        press(&mut app, KeyCode::Esc);
        assert!(app.alerts.prompt.is_none() && app.alerts.items.is_empty());
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));

        press(&mut app, KeyCode::Char('a'));
        type_text(&mut app, ">0.7");
        press(&mut app, KeyCode::Enter);
        assert!(app.alerts.prompt.is_none());
        assert_eq!(app.alerts.items.len(), 1);
        assert_eq!(app.alerts.items[0].token_id, "0xabc-yes");
        assert_eq!(app.flash.as_ref().unwrap().0, "Alert set: Yes above 0.70");
    }

    #[tokio::test]
    async fn overlay_opens_from_the_list_and_detail_and_closes_back() {
        let mut app = test_app();
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(app.current_screen(), Some(&Screen::Alerts));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));

        app.screen_stack.push(Screen::MarketDetail);
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(app.current_screen(), Some(&Screen::Alerts));
        // Keys of the screens underneath do nothing here.
        press(&mut app, KeyCode::Char('b'));
        assert_eq!(app.current_screen(), Some(&Screen::Alerts));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
    }

    #[tokio::test]
    async fn overlay_selects_deletes_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alerts.json");
        let mut app = test_app();
        app.alerts.path = Some(path.clone());
        app.alerts.items = vec![alert("0xa", 0.6), alert("0xb", 0.7), alert("0xc", 0.8)];
        press(&mut app, KeyCode::Char('A'));

        press(&mut app, KeyCode::Up);
        assert_eq!(app.alerts.selected, 0);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.alerts.selected, 2, "stops at the last row");
        press(&mut app, KeyCode::Char('k'));

        press(&mut app, KeyCode::Char('d'));
        let ids = |app: &App| -> Vec<String> {
            app.alerts
                .items
                .iter()
                .map(|a| a.condition_id.clone())
                .collect()
        };
        assert_eq!(ids(&app), ["0xa", "0xc"]);
        assert_eq!(crate::persist::load_alerts(&path), app.alerts.items);

        // Deleting the last row pulls the cursor back onto a row.
        press(&mut app, KeyCode::Delete);
        assert_eq!(ids(&app), ["0xa"]);
        assert_eq!(app.alerts.selected, 0);
        press(&mut app, KeyCode::Delete);
        press(&mut app, KeyCode::Delete);
        assert!(app.alerts.items.is_empty());
        assert!(crate::persist::load_alerts(&path).is_empty());
    }

    #[tokio::test]
    async fn a_fired_alert_is_saved_with_its_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alerts.json");
        let mut app = test_app();
        app.alerts.path = Some(path.clone());
        app.markets = vec![test_market("0xa", "Will it happen?", 1.0)];
        app.alerts.items = vec![alert("0xa", 0.6)];
        app.check_alerts(&Default::default());
        let saved = crate::persist::load_alerts(&path);
        assert!(saved[0].triggered_at.is_some());
    }

    #[tokio::test]
    async fn enter_opens_the_alerts_market_on_its_outcome() {
        let mut app = test_app();
        app.markets = vec![test_market("0xa", "Will it happen?", 1.0)];
        let mut on_no = alert("0xa", 0.6);
        on_no.token_id = "0xa-no".into();
        app.alerts.items = vec![on_no, alert("0xgone", 0.7)];

        press(&mut app, KeyCode::Char('A'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);
        assert_eq!(app.detail_outcome_index, 1);
        assert!(app.loading);

        // From detail, a market that is not loaded: detail is reused, not stacked.
        press(&mut app, KeyCode::Char('A'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen_stack, [Screen::MarketList, Screen::MarketDetail]);
        assert_eq!(app.detail_outcome_index, 0);
        assert!(app.selected_market.is_none());
    }
}
