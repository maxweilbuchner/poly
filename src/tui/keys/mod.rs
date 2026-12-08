use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::client::PolyClient;
use crate::types::{Exchange, OrderType, PlaceOrderParams, Side};

use super::commands;
use super::screens;
use super::state::{
    App, AppEvent, FilterKind, FilterPrompt, OrderForm, RemoteSearch, Screen, Tab, CHART_RANGES,
};
use super::tasks;
use super::theme;

mod alerts;
mod analytics;
mod balance;
mod detail;
mod markets;
mod modals;
mod order;
mod palette;
mod positions;
mod strategies;
mod viewer;

pub use modals::root_menu_items;

use alerts::{handle_alert_prompt_key, handle_alerts_key, open_alerts};
use analytics::handle_analytics_key;
use balance::handle_balance_key;
use detail::{handle_amend_picker_key, handle_detail_key, handle_rules_key};
use markets::handle_markets_key;
use modals::{handle_help_key, handle_quit_confirm_key, handle_setup_key};
use order::{handle_order_confirm_key, handle_order_key, open_order_form};
use palette::handle_palette_key;
use positions::{
    handle_cancel_all_confirm_key, handle_cancel_order_confirm_key, handle_close_confirm_key,
    handle_positions_key, handle_redeem_all_confirm_key, handle_redeem_confirm_key, open_amend,
};
use strategies::{handle_live_confirm_key, handle_strategies_key};
use viewer::handle_viewer_key;

pub(super) fn handle_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) -> bool {
    // Ctrl+C always quits immediately.
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return true;
    }

    // The command palette takes every key while open, and opens from any
    // state where keys are commands rather than text.
    if app.palette.is_some() {
        return handle_palette_key(app, key, client, tx);
    }
    if commands::is_open_key(&key) && commands::can_open(app) {
        app.palette = Some(commands::Palette::default());
        return false;
    }

    // c copies the visible error message to clipboard (no modifiers, error
    // flash showing) — unless keys are being typed, where it is the letter.
    if key.code == KeyCode::Char('c') && key.modifiers.is_empty() && !commands::keys_are_text(app) {
        if let Some((msg, _, true)) = &app.flash {
            let text = msg.strip_prefix("Error: ").unwrap_or(msg).to_string();
            tasks::copy_to_clipboard(&text);
            app.set_flash("Error copied to clipboard");
            return false;
        }
    }

    // Check for overlays first regardless of active tab
    if let Some(Screen::Setup) = app.current_screen() {
        return handle_setup_key(app, key);
    }
    if let Some(Screen::QuitConfirm) = app.current_screen() {
        return handle_quit_confirm_key(app, key);
    }
    if let Some(Screen::Help) = app.current_screen() {
        return handle_help_key(app, key);
    }
    if let Some(Screen::MarketRules) = app.current_screen() {
        handle_rules_key(app, key);
        return false;
    }
    if let Some(Screen::AmendPicker) = app.current_screen() {
        handle_amend_picker_key(app, key, client, tx);
        return false;
    }
    // OrderEntry and CloseConfirm can be pushed from any tab.
    if let Some(Screen::OrderEntry) = app.current_screen() {
        handle_order_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::OrderConfirm) = app.current_screen() {
        handle_order_confirm_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::CloseConfirm) = app.current_screen() {
        return handle_close_confirm_key(app, key, client, tx);
    }
    if let Some(Screen::CancelOrderConfirm) = app.current_screen() {
        handle_cancel_order_confirm_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::CancelAllConfirm) = app.current_screen() {
        handle_cancel_all_confirm_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::RedeemConfirm) = app.current_screen() {
        handle_redeem_confirm_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::RedeemAllConfirm) = app.current_screen() {
        handle_redeem_all_confirm_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::StrategyLiveConfirm) = app.current_screen() {
        handle_live_confirm_key(app, key);
        return false;
    }
    if let Some(Screen::Alerts) = app.current_screen() {
        handle_alerts_key(app, key, client, tx);
        return false;
    }
    if handle_alert_prompt_key(app, key) {
        return false;
    }

    // Global `/` — jump to Markets search from market detail and from every
    // tab but Markets (searches itself) and Viewer (`/` enters an address).
    if key.code == KeyCode::Char('/')
        && (matches!(app.current_screen(), Some(Screen::MarketDetail))
            || (app.active_tab != Tab::Markets && app.active_tab != Tab::Viewer))
    {
        switch_tab(app, Tab::Markets, Arc::clone(&client), tx);
        app.begin_search();
        return false;
    }

    // MarketDetail can be pushed from any tab (Markets or Positions).
    if let Some(Screen::MarketDetail) = app.current_screen() {
        handle_detail_key(app, key, client, tx);
        return false;
    }

    match &app.active_tab.clone() {
        Tab::Positions => {
            handle_positions_key(app, key, client, tx);
            false
        }
        Tab::Balance => {
            handle_balance_key(app, key, client, tx);
            false
        }
        Tab::Analytics => {
            handle_analytics_key(app, key, client, tx);
            false
        }
        Tab::Markets => {
            handle_markets_key(app, key, client, tx);
            false
        }
        Tab::Viewer => {
            handle_viewer_key(app, key, client, tx);
            false
        }
        Tab::Strategies => {
            handle_strategies_key(app, key, client, tx);
            false
        }
    }
}

// ── Global tab / navigation helpers ──────────────────────────────────────────

/// Returns true when an error originates from a missing-credentials condition.
/// Used to decide whether to show a persistent error panel vs. a transient flash.
pub fn is_auth_error(err: &crate::error::AppError) -> bool {
    err.is_auth()
}

fn switch_tab(app: &mut App, tab: Tab, client: Arc<PolyClient>, tx: &UnboundedSender<AppEvent>) {
    if app.active_tab == tab {
        // Already on it: from a screen pushed over the tab, back to its root.
        if app.screen_stack.len() > 1 {
            stop_ws(app);
            app.screen_stack.truncate(1);
        }
        return;
    }
    stop_ws(app); // disconnect WS when leaving detail screen via tab switch
    app.last_error = None; // clear stale errors from previous tab
                           // Refresh balance + positions when leaving the Balance tab so other tabs see fresh values.
    if app.active_tab == Tab::Balance {
        tasks::spawn_load_balance(Arc::clone(&client), tx.clone());
        tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
    }
    app.active_tab = tab.clone();
    app.screen_stack = match &tab {
        Tab::Markets => vec![Screen::MarketList],
        Tab::Positions => vec![Screen::MarketList], // reuse stack slot; render uses active_tab
        Tab::Balance => vec![Screen::MarketList],
        Tab::Analytics => vec![Screen::MarketList],
        Tab::Viewer => vec![Screen::MarketList],
        Tab::Strategies => vec![Screen::MarketList],
    };

    match tab {
        Tab::Markets => {
            if app.markets.is_empty() {
                app.loading = true;
                tasks::spawn_load_markets(client, tx.clone(), app.max_markets);
            }
        }
        Tab::Positions => {
            // Skip reload if already preloaded; auto-refresh will keep it fresh.
            if app.positions_refreshed_at.is_none() {
                app.loading = true;
                tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
                tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
                tasks::spawn_load_history(client, tx.clone());
            }
        }
        Tab::Balance => {
            if app.balance.is_none() {
                app.loading = true;
            }
            tasks::spawn_load_balance(Arc::clone(&client), tx.clone());
            tasks::spawn_load_positions(client, tx.clone());
        }
        Tab::Analytics => {
            // Only compute on first visit; cached stats are shown instantly on
            // subsequent switches.  User can press 'r' to force a refresh.
            if app.analytics_stats.is_none() && !app.analytics_running {
                tasks::request_analytics(app, tx, &client);
            }
        }
        Tab::Viewer => {}
        Tab::Strategies => {
            if !app.strategies.loaded {
                app.loading = true;
            }
            tasks::spawn_load_strategies(tx.clone(), app.strategies.paths.clone());
        }
    }
}

// ── Market detail key handler ─────────────────────────────────────────────────

/// Signal the active WebSocket task to stop (if any).
pub(super) fn stop_ws(app: &mut App) {
    if let Some(cancel) = app.ws_cancel.take() {
        let _ = cancel.send(true);
    }
}

pub(super) fn handle_mouse(
    app: &mut App,
    mouse: MouseEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) -> bool {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            return handle_key(
                app,
                KeyEvent::new(KeyCode::Up, KeyModifiers::empty()),
                Arc::clone(&client),
                tx,
            );
        }
        MouseEventKind::ScrollDown => {
            return handle_key(
                app,
                KeyEvent::new(KeyCode::Down, KeyModifiers::empty()),
                Arc::clone(&client),
                tx,
            );
        }
        MouseEventKind::Up(MouseButton::Left) | MouseEventKind::Down(MouseButton::Left) => {
            if mouse.row == 0 && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left)) {
                // Tab bar clicked. Layout (each labelled span includes its
                // own leading + trailing space, separators take 1 col):
                // " 1 Markets │ 2 Positions │ 3 Balance │ 4 Analytics │ 5 Viewer │ 6 Strategies "
                //  0         1         2         3         4         5         6         7
                //  012345678901234567890123456789012345678901234567890123456789012345678901234567
                let c = mouse.column;
                let new_tab = if (1..=11).contains(&c) {
                    Some(Tab::Markets)
                } else if (13..=25).contains(&c) {
                    Some(Tab::Positions)
                } else if (27..=37).contains(&c) {
                    Some(Tab::Balance)
                } else if (39..=51).contains(&c) {
                    Some(Tab::Analytics)
                } else if (53..=62).contains(&c) {
                    Some(Tab::Viewer)
                } else if (64..=77).contains(&c) {
                    Some(Tab::Strategies)
                } else {
                    None
                };

                if let Some(t) = new_tab {
                    switch_tab(app, t, client, tx);
                    return false;
                }
            }
        }
        _ => {}
    }
    false
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::test_app;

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

    #[tokio::test]
    async fn ctrl_c_quits_immediately() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let quit = handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            test_client(),
            &tx,
        );
        assert!(quit);
    }

    #[tokio::test]
    async fn e_opens_scrollable_rules_and_esc_returns_to_detail() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.screen_stack.push(Screen::MarketDetail);
        let mut market = crate::tui::test_market("0xabc", "Q?", 1.0);
        app.selected_market = Some(market.clone());
        let press = |app: &mut App, code| handle_key(app, key(code), test_client(), &tx);

        // Nothing to show: stay on detail and say so.
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
        assert!(app.flash.is_some());

        market.description = Some("Resolves Yes if it happens.".into());
        app.selected_market = Some(market);
        app.rules_scroll = 7;
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.current_screen(), Some(&Screen::MarketRules));
        assert_eq!(app.rules_scroll, 0, "opens at the top");

        for (code, want) in [
            (KeyCode::Down, 1),
            (KeyCode::Char('j'), 2),
            (KeyCode::PageDown, 12),
            (KeyCode::Up, 11),
            (KeyCode::Char('k'), 10),
            (KeyCode::PageUp, 0),
            (KeyCode::Up, 0),
        ] {
            press(&mut app, code);
            assert_eq!(app.rules_scroll, want, "after {code:?}");
        }
        // Keys of the screen underneath do nothing here.
        press(&mut app, KeyCode::Char('b'));
        press(&mut app, KeyCode::Right);
        assert_eq!(app.current_screen(), Some(&Screen::MarketRules));
        assert_eq!(app.detail_outcome_index, 0);

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.current_screen(), Some(&Screen::MarketDetail));
    }

    #[test]
    fn market_url_points_at_the_event_page() {
        let mut market = crate::tui::test_market("0xabc", "Q?", 1.0);
        market.slug = "will-it-happen".into();
        assert_eq!(
            detail::market_url(&market),
            "https://polymarket.com/event/will-it-happen"
        );
        market.group_slug = "the-event".into();
        assert_eq!(
            detail::market_url(&market),
            "https://polymarket.com/event/the-event/will-it-happen"
        );
    }

    #[tokio::test]
    async fn arrows_do_not_cycle_outcomes_in_select_mode() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.screen_stack.push(Screen::MarketDetail);
        app.selected_market = Some(crate::tui::test_market("0xabc", "Q?", 1.0));

        app.mouse_select_mode = true;
        for code in [KeyCode::Left, KeyCode::Right] {
            handle_key(&mut app, key(code), test_client(), &tx);
            assert_eq!(app.detail_outcome_index, 0, "{code:?} is scroll here");
        }

        app.mouse_select_mode = false;
        handle_key(&mut app, key(KeyCode::Right), test_client(), &tx);
        assert_eq!(app.detail_outcome_index, 1);
    }

    #[tokio::test]
    async fn q_on_markets_opens_quit_confirm() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let quit = handle_key(&mut app, key(KeyCode::Char('q')), test_client(), &tx);
        assert!(!quit);
        assert_eq!(app.current_screen(), Some(&Screen::QuitConfirm));
    }

    #[tokio::test]
    async fn question_mark_pushes_help_overlay() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('?')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::Help));
    }

    #[tokio::test]
    async fn digit_switches_tab_and_resets_screen_stack() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('5')), test_client(), &tx);
        assert_eq!(app.active_tab, Tab::Viewer);
        assert_eq!(app.screen_stack, vec![Screen::MarketList]);
    }

    #[tokio::test]
    async fn protocol_v2_position_opens_trade_forms() {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.positions = vec![crate::types::Position {
            market_id: "0xv2".into(),
            market_question: "q".into(),
            outcome: "Yes".into(),
            token_id: "3".into(),
            size: 10.0,
            avg_price: 0.5,
            current_price: 0.5,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: true,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: true,
        }];
        app.positions_list_state.select(Some(0));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for (c, screen) in [
            ('x', Screen::CloseConfirm),
            ('s', Screen::OrderEntry),
            ('b', Screen::OrderEntry),
        ] {
            handle_key(&mut app, key(KeyCode::Char(c)), test_client(), &tx);
            assert_eq!(app.current_screen(), Some(&screen), "'{c}'");
            app.screen_stack.truncate(1);
        }
    }

    #[tokio::test]
    async fn redeem_on_a_won_protocol_v2_position_says_it_redeems_itself() {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.positions = vec![crate::types::Position {
            market_id: "0xv2".into(),
            market_question: "q".into(),
            outcome: "Yes".into(),
            token_id: "3".into(),
            size: 10.0,
            avg_price: 0.5,
            current_price: 1.0,
            realized_pnl: 0.0,
            unrealized_pnl: 5.0,
            end_date: None,
            neg_risk: false,
            market_closed: true,
            won: Some(true),
            redeemable: false,
            protocol_v2: true,
        }];
        app.positions_list_state.select(Some(0));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('R')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        let (msg, _, is_err) = app.flash.as_ref().expect("flash");
        assert!(!is_err && msg.contains("automatically"), "{msg}");
    }

    /// Four positions, the first and third settled losses: with those hidden
    /// the list shows `open` (row 0) and `won` (row 1).
    fn app_with_hidden_losses() -> App {
        let p = |token: &str, closed: bool, won: Option<bool>| crate::types::Position {
            market_id: format!("0x{token}"),
            market_question: "q".into(),
            outcome: token.into(),
            token_id: token.into(),
            size: 10.0,
            avg_price: 0.5,
            current_price: 0.5,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed: closed,
            won,
            redeemable: won == Some(true),
            protocol_v2: false,
        };
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.positions = vec![
            p("lost1", true, Some(false)),
            p("open", false, None),
            p("lost2", true, Some(false)),
            p("won", true, Some(true)),
        ];
        app.positions_list_state.select(Some(0));
        app
    }

    #[tokio::test]
    async fn position_keys_act_on_the_row_shown_when_losses_are_hidden() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        // Row 0 on screen is `open`, which is positions[1].
        let mut app = app_with_hidden_losses();
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::CloseConfirm));
        assert_eq!(app.close_confirm_pos_idx, Some(1));
        assert_eq!(app.order_form.token_id, "open");

        let mut app = app_with_hidden_losses();
        handle_key(&mut app, key(KeyCode::Char('s')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::OrderEntry));
        assert_eq!(app.order_form.token_id, "open");

        // R on row 0 must refuse: `open` is not redeemable. Reading
        // positions[0] or [1] by mistake would also refuse, so go on to row 1.
        let mut app = app_with_hidden_losses();
        handle_key(&mut app, key(KeyCode::Char('R')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));

        // Row 1 on screen is `won`, positions[3]; positions[1] is not
        // redeemable, so R only opens the dialog if the row was mapped.
        handle_key(&mut app, key(KeyCode::Char('j')), test_client(), &tx);
        handle_key(&mut app, key(KeyCode::Char('R')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::RedeemConfirm));
        assert_eq!(app.redeem_confirm_pos_idx, Some(3));

        // The cursor stops at the last row shown, not the last position held.
        let mut app = app_with_hidden_losses();
        for _ in 0..5 {
            handle_key(&mut app, key(KeyCode::Char('j')), test_client(), &tx);
        }
        assert_eq!(app.positions_list_state.selected(), Some(1));
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        assert_eq!(app.order_form.token_id, "won");
    }

    #[tokio::test]
    async fn position_keys_act_on_the_row_shown_when_losses_are_listed() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = app_with_hidden_losses();
        app.show_settled_losses = true;
        // Row 1 is `open` again, row 3 `won`.
        app.positions_list_state.select(Some(1));
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        assert_eq!(app.order_form.token_id, "open");
        app.screen_stack.pop();
        app.positions_list_state.select(Some(3));
        handle_key(&mut app, key(KeyCode::Char('R')), test_client(), &tx);
        assert_eq!(app.redeem_confirm_pos_idx, Some(3));
    }

    // The `l` key itself also writes ui_state.json, so the cursor logic it
    // runs is exercised here without the key.
    #[test]
    fn toggling_settled_losses_keeps_the_cursor_on_its_position() {
        let mut app = app_with_hidden_losses();
        app.positions_list_state.select(Some(1)); // `won`
        let selected = app.selected_position();
        assert_eq!(selected, Some(3));

        app.show_settled_losses = true;
        app.select_position(selected);
        assert_eq!(app.positions_list_state.selected(), Some(3));

        // Cursor on a loss, then hide them: it falls back onto a listed row.
        app.positions_list_state.select(Some(2)); // `lost2`
        let selected = app.selected_position();
        app.show_settled_losses = false;
        app.select_position(selected);
        assert_eq!(app.positions_list_state.selected(), Some(1));
        assert_eq!(app.selected_position(), Some(3));

        // Nothing listed: no cursor, and no position for a key to act on.
        app.positions.retain(|p| p.is_settled_loss());
        app.select_position(None);
        assert_eq!(app.positions_list_state.selected(), None);
        assert_eq!(app.selected_position(), None);
    }

    #[tokio::test]
    async fn t_on_balance_cycles_the_chart_range() {
        use crate::tui::ChartRange;
        let mut app = test_app();
        app.active_tab = Tab::Balance;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(app.net_worth_range, ChartRange::All);
        for expected in [
            ChartRange::Day,
            ChartRange::Week,
            ChartRange::Month,
            ChartRange::All,
        ] {
            handle_key(&mut app, key(KeyCode::Char('t')), test_client(), &tx);
            assert_eq!(app.net_worth_range, expected);
        }
    }

    #[tokio::test]
    async fn h_swaps_orders_for_history_and_scrolls_it() {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.fills = (0..3)
            .map(|i| crate::types::Fill {
                timestamp: i,
                market: "m".into(),
                outcome: "Yes".into(),
                side: Side::Buy,
                price: 0.5,
                size: 5.0,
                token_id: String::new(),
                condition_id: String::new(),
                event_slug: String::new(),
            })
            .collect();
        app.fills_list_state.select(Some(0));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();

        handle_key(&mut app, key(KeyCode::Char('h')), test_client(), &tx);
        assert!(app.positions_show_history);

        // Focus the bottom panel: j/k now walk the fills, clamped at both ends.
        handle_key(&mut app, key(KeyCode::Tab), test_client(), &tx);
        for _ in 0..5 {
            handle_key(&mut app, key(KeyCode::Char('j')), test_client(), &tx);
        }
        assert_eq!(app.fills_list_state.selected(), Some(2));
        handle_key(&mut app, key(KeyCode::Char('k')), test_client(), &tx);
        assert_eq!(app.fills_list_state.selected(), Some(1));

        // Orders are off screen, so the cancel keys must not reach them.
        handle_key(&mut app, key(KeyCode::Char('C')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));

        handle_key(&mut app, key(KeyCode::Char('h')), test_client(), &tx);
        assert!(!app.positions_show_history);
        handle_key(&mut app, key(KeyCode::Char('C')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::CancelAllConfirm));
    }

    #[tokio::test]
    async fn global_slash_jumps_to_markets_search_from_other_tab() {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('/')), test_client(), &tx);
        assert_eq!(app.active_tab, Tab::Markets);
        assert!(app.search_mode);
        assert!(app.search_query.is_empty());
    }

    #[tokio::test]
    async fn search_mode_consumes_chars_into_query() {
        let mut app = test_app();
        app.search_mode = true;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        assert_eq!(app.search_query, "x");
        // 'q' must extend the query, not open the quit menu, while searching.
        handle_key(&mut app, key(KeyCode::Char('q')), test_client(), &tx);
        assert_eq!(app.search_query, "xq");
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
    }

    #[tokio::test]
    async fn enter_in_search_starts_a_remote_search_unless_the_query_is_empty() {
        let mut app = test_app();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        handle_key(&mut app, key(KeyCode::Char('/')), test_client(), &tx);
        handle_key(&mut app, key(KeyCode::Enter), test_client(), &tx);
        assert!(!app.search_mode);
        assert_eq!(app.remote_search, RemoteSearch::Idle);

        handle_key(&mut app, key(KeyCode::Char('/')), test_client(), &tx);
        handle_key(&mut app, key(KeyCode::Char('x')), test_client(), &tx);
        handle_key(&mut app, key(KeyCode::Enter), test_client(), &tx);
        assert!(!app.search_mode);
        assert_eq!(app.remote_search, RemoteSearch::Searching);
    }

    #[tokio::test]
    async fn shift_filter_keys_open_a_prompt_that_takes_text() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for (c, kind) in [
            ('D', FilterKind::Date),
            ('P', FilterKind::Prob),
            ('V', FilterKind::Volume),
        ] {
            let mut app = test_app();
            let shifted = KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT);
            handle_key(&mut app, shifted, test_client(), &tx);
            assert_eq!(app.filter_prompt.as_ref().map(|p| p.kind), Some(kind));

            // Keys are text here: 'q' must not open the menu, 'd' must not cycle.
            for typed in ['q', 'd'] {
                handle_key(&mut app, key(KeyCode::Char(typed)), test_client(), &tx);
            }
            assert_eq!(app.filter_prompt.as_ref().unwrap().input, "qd");
            assert_eq!(app.current_screen(), Some(&Screen::MarketList));
            assert_eq!(app.date_filter, crate::tui::DateFilter::All);

            // Not a value: Enter flags it and stays; typing clears the flag.
            handle_key(&mut app, key(KeyCode::Enter), test_client(), &tx);
            assert!(app.filter_prompt.as_ref().unwrap().invalid);
            handle_key(&mut app, key(KeyCode::Backspace), test_client(), &tx);
            assert!(!app.filter_prompt.as_ref().unwrap().invalid);

            handle_key(&mut app, key(KeyCode::Esc), test_client(), &tx);
            assert_eq!(app.filter_prompt, None);
        }
    }

    #[tokio::test]
    async fn quit_confirm_q_quits_and_esc_dismisses() {
        let mut app = test_app();
        app.screen_stack.push(Screen::QuitConfirm);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let quit = handle_key(&mut app, key(KeyCode::Char('q')), test_client(), &tx);
        assert!(quit);

        let mut app = test_app();
        app.screen_stack.push(Screen::QuitConfirm);
        let quit = handle_key(&mut app, key(KeyCode::Esc), test_client(), &tx);
        assert!(!quit);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
    }

    #[tokio::test]
    async fn quit_menu_y_quits_as_the_status_bar_says() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        for c in ['y', 'Y'] {
            let mut app = test_app();
            app.screen_stack.push(Screen::QuitConfirm);
            assert!(handle_key(
                &mut app,
                key(KeyCode::Char(c)),
                test_client(),
                &tx
            ));
        }
    }

    fn app_with_open_order() -> App {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.positions_focus_orders = true;
        app.orders = vec![crate::types::Order {
            id: "order-1".into(),
            asset_id: "tok".into(),
            side: Side::Buy,
            price: 0.5,
            original_size: 10.0,
            size_matched: 0.0,
            status: crate::types::OrderStatus::Live,
            outcome: "Yes".into(),
            market: "m".into(),
            created_at: String::new(),
        }];
        app.orders_list_state.select(Some(0));
        app
    }

    #[tokio::test]
    async fn c_on_orders_asks_before_cancelling() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = app_with_open_order();
        handle_key(&mut app, key(KeyCode::Char('c')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::CancelOrderConfirm));
        assert_eq!(app.cancel_confirm_order_id.as_deref(), Some("order-1"));
        assert!(!app.loading, "nothing sent before confirming");

        // Esc keeps the order.
        handle_key(&mut app, key(KeyCode::Esc), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert!(!app.loading);
        assert_eq!(app.cancel_confirm_order_id, None);

        // The order went away under the dialog: y says so and sends nothing.
        handle_key(&mut app, key(KeyCode::Char('c')), test_client(), &tx);
        app.orders.clear();
        handle_key(&mut app, key(KeyCode::Char('y')), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert!(!app.loading);
        assert!(matches!(&app.flash, Some((m, _, true)) if m.contains("no longer open")));

        // Enter confirms (the test client has no credentials and no server).
        let mut app = app_with_open_order();
        handle_key(&mut app, key(KeyCode::Char('c')), test_client(), &tx);
        handle_key(&mut app, key(KeyCode::Enter), test_client(), &tx);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert!(app.loading);
    }

    #[tokio::test]
    async fn c_is_typed_not_an_error_copy_in_text_prompts() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let typed = |setup: fn(&mut App), read: fn(&App) -> String| {
            let mut app = test_app();
            setup(&mut app);
            app.set_error_flash("boom");
            handle_key(&mut app, key(KeyCode::Char('c')), test_client(), &tx);
            assert!(
                matches!(&app.flash, Some((m, _, true)) if m.contains("boom")),
                "copied: {:?}",
                app.flash
            );
            read(&app)
        };
        let search = typed(|a| a.search_mode = true, |a| a.search_query.clone());
        assert_eq!(search, "c");
        let filter = typed(
            |a| {
                a.filter_prompt = Some(FilterPrompt {
                    kind: FilterKind::Date,
                    input: String::new(),
                    invalid: false,
                })
            },
            |a| a.filter_prompt.as_ref().unwrap().input.clone(),
        );
        assert_eq!(filter, "c");
        let alert = typed(
            |a| {
                a.selected_market = Some(crate::tui::test_market("0xabc", "Q?", 1.0));
                a.screen_stack.push(Screen::MarketDetail);
                a.open_alert_prompt();
            },
            |a| a.alerts.prompt.as_ref().unwrap().input.clone(),
        );
        assert_eq!(alert, "c");
        let address = typed(
            |a| {
                a.active_tab = Tab::Viewer;
                a.viewer_address_editing = true;
            },
            |a| a.viewer_address_input.clone(),
        );
        assert_eq!(address, "c");
        // The order form's size field: the key is the form's, not a copy.
        typed(
            |a| {
                a.order_form = OrderForm {
                    side: Some(Side::Buy),
                    ..Default::default()
                };
                a.screen_stack.push(Screen::OrderEntry);
            },
            |a| a.order_form.size_input.clone(),
        );
    }

    #[tokio::test]
    async fn tab_digits_and_slash_leave_detail_the_same_way_from_every_tab() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let on_detail = |tab: Tab| {
            let mut app = test_app();
            app.active_tab = tab;
            app.selected_market = Some(crate::tui::test_market("0xabc", "Q?", 1.0));
            app.screen_stack.push(Screen::MarketDetail);
            app
        };
        for (tab, digit) in [
            (Tab::Markets, '1'),
            (Tab::Positions, '2'),
            (Tab::Balance, '3'),
            (Tab::Analytics, '4'),
            (Tab::Viewer, '5'),
            (Tab::Strategies, '6'),
        ] {
            // The digit of the tab detail was opened from goes back to it.
            let mut app = on_detail(tab.clone());
            handle_key(&mut app, key(KeyCode::Char(digit)), test_client(), &tx);
            assert_eq!(app.active_tab, tab);
            assert_eq!(app.screen_stack, vec![Screen::MarketList], "{tab:?}");

            // `/` jumps to Markets search, whichever tab is underneath.
            let mut app = on_detail(tab.clone());
            handle_key(&mut app, key(KeyCode::Char('/')), test_client(), &tx);
            assert_eq!(app.active_tab, Tab::Markets, "{tab:?}");
            assert_eq!(app.screen_stack, vec![Screen::MarketList], "{tab:?}");
            assert!(app.search_mode, "{tab:?}");
        }
    }

    #[tokio::test]
    async fn help_overlay_takes_precedence_over_tab_handler() {
        let mut app = test_app();
        app.active_tab = Tab::Positions;
        app.screen_stack.push(Screen::Help);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        // 'q' closes Help instead of opening the quit menu or hitting the tab handler.
        let quit = handle_key(&mut app, key(KeyCode::Char('q')), test_client(), &tx);
        assert!(!quit);
        assert_eq!(app.current_screen(), Some(&Screen::MarketList));
        assert_eq!(app.active_tab, Tab::Positions);
    }
}
