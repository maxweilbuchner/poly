use super::positions::open_order_from_position;
use super::*;
use crate::tui::ListRow;
use crate::types::Position;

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
        KeyCode::Tab => switch_tab(app, Tab::Portfolio, client, tx),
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
        KeyCode::Char('A') => open_alerts(app),
        KeyCode::Char('b') => match app.selected_row_lead() {
            Some((market, idx)) => {
                if let Some(outcome) = market.outcomes.get(idx) {
                    let form = OrderForm {
                        side: Some(Side::Buy),
                        token_id: outcome.token_id.clone(),
                        outcome_name: outcome.name.clone(),
                        neg_risk: market.neg_risk,
                        ..Default::default()
                    };
                    // Any book still held for this token is from an earlier
                    // visit to its market.
                    app.order_books.retain(|(_, b)| b.token_id != form.token_id);
                    open_order_form(app, &client, tx, form);
                }
            }
            None if app.selected_row().is_some() => {
                app.set_flash("Open the event with Enter to buy in one of its markets")
            }
            None => {}
        },
        // S — sell what is held here; `s` sorts.
        KeyCode::Char('S') => {
            let id = app.selected_row_lead().map(|(m, _)| m.condition_id.clone());
            let held = |p: &Position| {
                p.size > 0.0 && !p.market_closed && Some(&p.market_id) == id.as_ref()
            };
            match app.positions.iter().position(held) {
                Some(i) => open_order_from_position(app, &client, tx, i, Side::Sell, false),
                None if id.is_some() => app.set_flash("You hold no shares in this market"),
                None if app.selected_row().is_some() => {
                    app.set_flash("Open the event with Enter to sell in one of its markets")
                }
                None => {}
            }
        }
        KeyCode::Esc if app.list_filtered() => {
            app.clear_filters();
            app.market_list_state.select(Some(0));
            app.save_ui_state();
        }
        KeyCode::Char('a') => app.open_list_alert_prompt(),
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
            if let Some(ListRow::Event(_)) = app.selected_row() {
                app.set_flash("Open the event with Enter to star one of its markets");
            }
            if let Some(cid) = app.selected_row_market().map(|m| m.condition_id.clone()) {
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
        KeyCode::Char('g') => {
            app.group_events = !app.group_events;
            app.rebuild_filter();
            app.market_list_state.select(Some(0));
            app.save_ui_state();
        }
        // → opens the event row; ← closes it, also from a row under it.
        KeyCode::Right => {
            if let Some(ListRow::Event(_)) = app.selected_row() {
                set_selected_event_expanded(app, true, client, tx);
            }
        }
        KeyCode::Left => set_selected_event_expanded(app, false, client, tx),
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
            app.list_nav_at = Some(std::time::Instant::now());
            let filtered_len = app.list_rows.len();
            if filtered_len > 0 {
                let i = app.market_list_state.selected().unwrap_or(0);
                app.market_list_state
                    .select(Some((i + 1).min(filtered_len - 1)));
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.list_nav_at = Some(std::time::Instant::now());
            let i = app.market_list_state.selected().unwrap_or(0);
            app.market_list_state.select(Some(i.saturating_sub(1)));
        }
        KeyCode::Enter => match app.selected_row().cloned() {
            Some(ListRow::Event(members)) => {
                let open = app
                    .markets
                    .get(members[0])
                    .is_some_and(|m| app.expanded_events.contains(&m.event_id));
                set_selected_event_expanded(app, !open, client, tx);
            }
            Some(ListRow::Market(idx) | ListRow::Member(idx)) => {
                if let Some(market) = app.markets.get(idx).cloned() {
                    app.selected_market = None;
                    app.order_books.clear();
                    app.order_book_updated_at = None;
                    app.loading = true;
                    app.detail_outcome_index = 0;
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
            None => {}
        },
        _ => {}
    }
}

/// Show or hide the markets of the event on the selected row (or the event
/// the selected row sits under). Opening one also fetches the event's own
/// market list, which is what tells us every market of it is loaded.
fn set_selected_event_expanded(
    app: &mut App,
    expanded: bool,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    let Some((id, slug)) = app.selected_row_event() else {
        return;
    };
    app.set_event_expanded(&id, expanded);
    if expanded && !slug.is_empty() {
        tasks::spawn_load_event(client, tx.clone(), id, slug);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{test_app, test_market};
    use crossterm::event::KeyModifiers;
    use tokio::sync::mpsc::UnboundedReceiver;

    /// Sorted by volume the flat list is s1, e1, s2, e2. e1 and e2 belong to
    /// event E, whose combined volume (1,300) sits between s1 and s2, so
    /// grouped it is s1, E, s2 and with E open s1, E, e1, e2, s2: rows 1 to 4
    /// no longer line up with the flat list. No token ids and no event slug,
    /// so nothing here goes to the network.
    fn grouped_app() -> App {
        let mut app = test_app();
        app.markets = [("s1", 1500.0), ("e1", 800.0), ("s2", 600.0), ("e2", 500.0)]
            .into_iter()
            .map(|(id, volume)| {
                let mut m = test_market(id, id, volume);
                m.outcomes.iter_mut().for_each(|o| o.token_id.clear());
                if id.starts_with('e') {
                    m.event_id = "E".into();
                    m.event_title = "Event".into();
                }
                m
            })
            .collect();
        app.market_id_set = app.markets.iter().map(|m| m.condition_id.clone()).collect();
        app.group_events = true;
        app.rebuild_filter();
        app
    }

    fn press(app: &mut App, code: KeyCode, tx: &UnboundedSender<AppEvent>) {
        let client = Arc::new(PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ));
        handle_markets_key(app, KeyEvent::new(code, KeyModifiers::NONE), client, tx);
    }

    /// Press Enter on `row` and return the market whose detail it opened.
    async fn open_row(
        app: &mut App,
        row: usize,
        tx: &UnboundedSender<AppEvent>,
        rx: &mut UnboundedReceiver<AppEvent>,
    ) -> String {
        app.market_list_state.select(Some(row));
        press(app, KeyCode::Enter, tx);
        assert_eq!(app.screen_stack.pop(), Some(Screen::MarketDetail));
        loop {
            if let Some(AppEvent::MarketDetailLoaded(m, _)) = rx.recv().await {
                return m.condition_id;
            }
        }
    }

    fn rows(app: &App) -> Vec<String> {
        app.list_rows
            .iter()
            .map(|r| match r {
                ListRow::Market(i) => app.markets[*i].condition_id.clone(),
                ListRow::Member(i) => format!("  {}", app.markets[*i].condition_id),
                ListRow::Event(ms) => format!("{} x{}", app.markets[ms[0]].event_id, ms.len()),
            })
            .collect()
    }

    #[tokio::test]
    async fn enter_acts_on_the_selected_row_when_grouped() {
        let mut app = grouped_app();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(rows(&app), ["s1", "E x2", "s2"]);

        // Collapsed: the event takes row 1, s2 follows it.
        assert_eq!(open_row(&mut app, 2, &tx, &mut rx).await, "s2");

        // Enter on the event row opens it in place instead of a detail screen.
        app.market_list_state.select(Some(1));
        press(&mut app, KeyCode::Enter, &tx);
        assert_eq!(app.screen_stack, vec![Screen::MarketList]);
        assert_eq!(rows(&app), ["s1", "E x2", "  e1", "  e2", "s2"]);
        assert_eq!(app.market_list_state.selected(), Some(1));

        // Expanded: every row opens the market it shows.
        assert_eq!(open_row(&mut app, 0, &tx, &mut rx).await, "s1");
        assert_eq!(open_row(&mut app, 2, &tx, &mut rx).await, "e1");
        assert_eq!(open_row(&mut app, 3, &tx, &mut rx).await, "e2");
        assert_eq!(open_row(&mut app, 4, &tx, &mut rx).await, "s2");

        // Enter on the event row again closes it.
        app.market_list_state.select(Some(1));
        press(&mut app, KeyCode::Enter, &tx);
        assert_eq!(rows(&app), ["s1", "E x2", "s2"]);
    }

    #[tokio::test]
    async fn arrows_open_and_close_the_event() {
        let mut app = grouped_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        // → on a plain market row does nothing.
        app.market_list_state.select(Some(0));
        press(&mut app, KeyCode::Right, &tx);
        assert_eq!(rows(&app).len(), 3);

        app.market_list_state.select(Some(1));
        press(&mut app, KeyCode::Right, &tx);
        assert_eq!(rows(&app), ["s1", "E x2", "  e1", "  e2", "s2"]);

        // ← from a row under the event closes it and lands on the event row.
        app.market_list_state.select(Some(3));
        press(&mut app, KeyCode::Left, &tx);
        assert_eq!(rows(&app), ["s1", "E x2", "s2"]);
        assert_eq!(app.market_list_state.selected(), Some(1));

        // ↓ stops on the last row, not on the last market of the flat list.
        for _ in 0..10 {
            press(&mut app, KeyCode::Down, &tx);
        }
        assert_eq!(app.market_list_state.selected(), Some(2));
    }

    #[tokio::test]
    async fn star_acts_on_the_selected_row_when_grouped() {
        let mut app = grouped_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let starred = |app: &App| {
            let mut ids: Vec<String> = app.watchlist.iter().cloned().collect();
            ids.sort();
            ids
        };

        // An event row is not a market: nothing is starred, and it says why.
        app.market_list_state.select(Some(1));
        press(&mut app, KeyCode::Char('*'), &tx);
        assert!(app.watchlist.is_empty());
        assert!(app.flash.is_some());

        // Collapsed, row 2 is s2.
        app.market_list_state.select(Some(2));
        press(&mut app, KeyCode::Char('*'), &tx);
        assert_eq!(starred(&app), ["s2"]);

        // Expanded, row 2 is e1 and s2 has moved to row 4.
        app.market_list_state.select(Some(1));
        press(&mut app, KeyCode::Right, &tx);
        app.market_list_state.select(Some(2));
        press(&mut app, KeyCode::Char('*'), &tx);
        assert_eq!(starred(&app), ["e1", "s2"]);
        app.market_list_state.select(Some(4));
        press(&mut app, KeyCode::Char('*'), &tx);
        assert_eq!(starred(&app), ["e1"]);
    }

    #[tokio::test]
    async fn b_and_shift_s_trade_in_the_selected_market() {
        let mut app = grouped_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for m in &mut app.markets {
            m.outcomes[1].token_id = format!("{}-no", m.condition_id);
            (m.outcomes[0].price, m.outcomes[1].price) = (0.2, 0.8);
        }

        // An event row is not a market.
        app.market_list_state.select(Some(1));
        for c in ['b', 'S'] {
            app.flash = None;
            press(&mut app, KeyCode::Char(c), &tx);
            assert_eq!(app.screen_stack, vec![Screen::MarketList]);
            assert!(app.flash.is_some());
        }

        // Buying takes the outcome the row prices.
        app.market_list_state.select(Some(2));
        press(&mut app, KeyCode::Char('b'), &tx);
        assert_eq!(app.screen_stack.pop(), Some(Screen::OrderEntry));
        assert_eq!(app.order_form.side, Some(Side::Buy));
        assert_eq!(app.order_form.token_id, "s2-no");

        // Selling takes the shares held, whichever outcome they are on.
        app.flash = None;
        press(&mut app, KeyCode::Char('S'), &tx);
        assert_eq!(app.screen_stack, vec![Screen::MarketList]);
        assert!(app.flash.is_some(), "nothing held");
        app.positions = vec![Position {
            market_id: "s2".into(),
            market_question: "s2".into(),
            outcome: "Yes".into(),
            token_id: "s2-yes".into(),
            size: 12.0,
            avg_price: 0.3,
            current_price: 0.2,
            realized_pnl: 0.0,
            unrealized_pnl: -1.2,
            end_date: None,
            neg_risk: false,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        }];
        press(&mut app, KeyCode::Char('S'), &tx);
        assert_eq!(app.screen_stack.pop(), Some(Screen::OrderEntry));
        assert_eq!(app.order_form.side, Some(Side::Sell));
        assert_eq!(app.order_form.token_id, "s2-yes");
        assert_eq!(app.order_form.size_input, "12.00");
    }

    #[tokio::test]
    async fn esc_clears_the_search_and_the_filters() {
        let mut app = grouped_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.search_query = "s1".into();
        app.volume_custom = Some(1000.0);
        app.watchlist_only = true;
        app.rebuild_filter();
        assert!(rows(&app).is_empty());
        press(&mut app, KeyCode::Esc, &tx);
        assert!(!app.list_filtered());
        assert_eq!(rows(&app), ["s1", "E x2", "s2"], "still grouped");
    }

    #[tokio::test]
    async fn g_switches_between_the_flat_and_the_grouped_list() {
        let mut app = grouped_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.market_list_state.select(Some(2));

        press(&mut app, KeyCode::Char('g'), &tx);
        assert!(!app.group_events);
        assert_eq!(rows(&app), ["s1", "e1", "s2", "e2"]);
        assert_eq!(app.market_list_state.selected(), Some(0));

        press(&mut app, KeyCode::Char('g'), &tx);
        assert_eq!(rows(&app), ["s1", "E x2", "s2"]);
    }

    #[test]
    fn an_event_groups_only_the_markets_that_pass_the_filters() {
        let mut app = grouped_app();
        // Only e1 matches: one market is a plain row, not an event of one.
        app.search_query = "e1".into();
        app.rebuild_filter();
        assert_eq!(rows(&app), ["e1"]);

        // Sorted by volume, the event sits by its combined volume: neither
        // member outsells s1, but together (800 + 750) they do.
        app.search_query.clear();
        app.markets[3].volume = 750.0;
        app.rebuild_filter();
        assert_eq!(rows(&app), ["E x2", "s1", "s2"]);

        // Other sorts keep it where its best member sorts: e1 ends first.
        app.sort_mode = crate::tui::SortMode::EndDate;
        app.markets[0].end_date = Some("2099-03-01".into());
        app.markets[1].end_date = Some("2099-01-01".into());
        app.markets[2].end_date = Some("2099-02-01".into());
        app.markets[3].end_date = Some("2099-04-01".into());
        app.rebuild_filter();
        assert_eq!(rows(&app), ["E x2", "s2", "s1"]);
    }

    #[test]
    fn search_matches_the_event_title() {
        let mut app = grouped_app();
        app.search_query = "event".into();
        app.rebuild_filter();
        assert_eq!(rows(&app), ["E x2"]);
        app.group_events = false;
        app.rebuild_filter();
        assert_eq!(rows(&app), ["e1", "e2"]);
    }

    #[test]
    fn price_sum_needs_the_events_own_market_list() {
        let mut app = grouped_app();
        for m in app.markets.iter_mut().filter(|m| m.event_id == "E") {
            m.neg_risk = true;
            m.outcomes[0].price = 0.40;
        }
        // Two of the event's markets are loaded, but nothing says that is all.
        assert_eq!(app.event_price_sum("E"), None);

        // Its own list has a third market: it joins the list, and the
        // selection stays on the row it was on.
        app.expanded_events.insert("E".into());
        app.rebuild_filter();
        app.market_list_state.select(Some(4));
        let mut fetched = app.markets[1..].to_vec();
        fetched.remove(1); // s2 is not part of the event
        let mut e3 = fetched[0].clone();
        e3.condition_id = "e3".into();
        e3.volume = 100.0;
        e3.outcomes[0].price = 0.23;
        fetched.push(e3);
        app.apply_event_markets("E".into(), fetched);

        // Members are listed favourite first: e1 and e2 at 0.40, e3 at 0.23.
        assert_eq!(rows(&app), ["s1", "E x3", "  e1", "  e2", "  e3", "s2"]);
        assert_eq!(app.selected_row_market().unwrap().condition_id, "s2");
        assert!((app.event_price_sum("E").unwrap() - 1.03).abs() < 1e-9);

        // A list reload brings back only the paged markets; e3 is put back.
        assert_eq!(app.event_extra["E"].len(), 1);

        // Not a neg-risk event: the prices are not one distribution.
        app.markets[1].neg_risk = false;
        assert_eq!(app.event_price_sum("E"), None);
    }

    #[test]
    fn price_feed_covers_the_markets_under_a_collapsed_event() {
        let mut app = grouped_app();
        for m in &mut app.markets {
            m.outcomes[0].token_id = format!("{}-yes", m.condition_id);
        }
        app.market_list_state.select(Some(0));
        assert_eq!(
            app.list_feed_assets(),
            ["e1-yes", "e2-yes", "s1-yes", "s2-yes"]
        );
    }
}
