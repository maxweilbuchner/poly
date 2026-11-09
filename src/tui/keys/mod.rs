use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::client::PolyClient;
use crate::types::{OrderType, PlaceOrderParams, Side};

use super::screens;
use super::state::{App, AppEvent, OrderForm, Screen, Tab};
use super::tasks;
use super::theme;

mod analytics;
mod balance;
mod detail;
mod engine;
mod markets;
mod modals;
mod observer;
mod order;
mod positions;
mod viewer;
mod weatherbot;

pub use modals::root_menu_items;

use analytics::handle_analytics_key;
use balance::handle_balance_key;
use detail::handle_detail_key;
use engine::handle_engine_key;
use markets::handle_markets_key;
use modals::{handle_help_key, handle_quit_confirm_key, handle_setup_key};
use observer::handle_observer_key;
use order::handle_order_key;
use positions::{
    handle_cancel_all_confirm_key, handle_close_confirm_key, handle_positions_key,
    handle_redeem_all_confirm_key, handle_redeem_confirm_key,
};
use viewer::handle_viewer_key;
use weatherbot::handle_weatherbot_key;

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

    // c copies the visible error message to clipboard (no modifiers, error flash showing).
    if key.code == KeyCode::Char('c') && key.modifiers.is_empty() {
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
    // OrderEntry and CloseConfirm can be pushed from any tab.
    if let Some(Screen::OrderEntry) = app.current_screen() {
        handle_order_key(app, key, client, tx);
        return false;
    }
    if let Some(Screen::CloseConfirm) = app.current_screen() {
        return handle_close_confirm_key(app, key, client, tx);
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

    // Global `/` — jump to Markets tab and activate search from any screen.
    // (Viewer tab handles `/` locally for address input.)
    if key.code == KeyCode::Char('/')
        && app.active_tab != Tab::Markets
        && app.active_tab != Tab::Viewer
    {
        switch_tab(app, Tab::Markets, Arc::clone(&client), tx);
        app.search_mode = true;
        app.search_query.clear();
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
        Tab::Observer => {
            handle_observer_key(app, key, client, tx);
            false
        }
        Tab::WeatherBot => {
            handle_weatherbot_key(app, key, client, tx);
            false
        }
        Tab::Engine => {
            handle_engine_key(app, key, client, tx);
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
        Tab::Observer => vec![Screen::MarketList],
        Tab::WeatherBot => vec![Screen::MarketList],
        Tab::Engine => vec![Screen::MarketList],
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
                tasks::spawn_load_orders(client, tx.clone());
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
            if app.analytics_stats.is_none() && !app.analytics_loading {
                app.analytics_loading = true;
                tasks::spawn_compute_analytics(
                    app.db_path.clone(),
                    tx.clone(),
                    Arc::clone(&client),
                    app.calibration_hours,
                );
            }
        }
        Tab::Viewer => {
            // Activate address editing if no address has been entered yet.
            if app.viewer_address.is_none() && app.viewer_address_input.is_empty() {
                app.viewer_address_editing = true;
            }
        }
        Tab::Observer => {
            // Observer runtime is owned outside the TUI event loop; we only
            // read the snapshot it publishes. Nothing to spawn on tab entry.
        }
        Tab::WeatherBot => {
            // Viewing the tab marks every pending poll as seen, clearing the
            // "new METAR" dots.
            app.weatherbot_unseen.clear();
        }
        Tab::Engine => {
            // Read-only: load the ledger + audit tail once on entry, then let
            // the Tick handler keep it fresh while the tab stays visible.
            if !app.engine_loading {
                app.engine_loading = true;
                tasks::spawn_engine_status(tx.clone());
            }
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
                // " 1 Markets │ 2 Positions │ 3 Balance │ 4 Analytics │ 5 Observer │ 6 Viewer │ 7 WeatherBot │ 8 Engine "
                //  0         1         2         3         4         5         6         7         8         9
                //  0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890
                let c = mouse.column;
                let new_tab = if (1..=11).contains(&c) {
                    Some(Tab::Markets)
                } else if (13..=25).contains(&c) {
                    Some(Tab::Positions)
                } else if (27..=37).contains(&c) {
                    Some(Tab::Balance)
                } else if (39..=51).contains(&c) {
                    Some(Tab::Analytics)
                } else if (53..=64).contains(&c) {
                    Some(Tab::Observer)
                } else if (66..=75).contains(&c) {
                    Some(Tab::Viewer)
                } else if (77..=90).contains(&c) {
                    Some(Tab::WeatherBot)
                } else if (92..=101).contains(&c) {
                    Some(Tab::Engine)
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
        assert_eq!(app.active_tab, Tab::Observer);
        assert_eq!(app.screen_stack, vec![Screen::MarketList]);
    }

    #[tokio::test]
    async fn protocol_v2_position_refuses_trade_keys() {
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
        for c in ['x', 's', 'b'] {
            app.flash = None;
            handle_key(&mut app, key(KeyCode::Char(c)), test_client(), &tx);
            assert_eq!(app.current_screen(), Some(&Screen::MarketList), "'{c}'");
            let (msg, _, is_err) = app.flash.as_ref().expect("flash");
            assert!(*is_err && msg.contains("Protocol V2"), "'{c}': {msg}");
        }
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
