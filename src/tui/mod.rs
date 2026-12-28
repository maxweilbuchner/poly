pub mod screens {
    pub mod alerts;
    pub mod analytics;
    pub mod detail;
    mod favourites;
    pub mod live_rewards;
    pub mod markets;
    pub mod order;
    pub mod portfolio;
    pub mod preview;
    pub mod rewards;
    pub mod setup;
    pub mod strategies;
    pub mod util;
    pub mod viewer;
}

pub mod widgets {
    pub mod account_strip;
    pub mod order_book;
    pub mod status_bar;
    pub mod tab_bar;
}

pub mod alerts;
pub mod commands;
pub mod theme;
mod ui;

mod events;
mod keys;
mod state;
pub mod tasks;

// Re-export public API so external `use crate::tui::*` paths keep working.
pub use keys::{is_auth_error, root_menu_items};
pub use state::*;

use std::sync::Arc;
use std::time::Duration;

use crossterm::event::KeyCode;
use tokio::sync::mpsc;

use crate::client::{self, PolyClient};
use crate::error::AppError;

// ── Entry point ───────────────────────────────────────────────────────────────

// Minimal mouse reporting: button-tracking (1000) + SGR extended coords
// (1006). We deliberately do NOT use crossterm's EnableMouseCapture, which
// also turns on any-motion (1003) and drag (1002). Poly only needs clicks
// and the wheel; the narrower mode keeps Terminal.app from routing the wheel
// to its own scrollback (scrolling away from the alt-screen) and avoids the
// motion-event flood that can starve the tick loop.
//
// While any mouse reporting is on, the terminal's own text selection is
// disabled — that is why select mode (`v` on the market detail screen)
// temporarily writes MOUSE_OFF: it hands the mouse back to the terminal so
// native select/copy works, and the run loop re-arms MOUSE_ON the moment the
// mode ends.
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1000l\x1b[?1006l";

pub async fn run(client: PolyClient, tui_cfg: TuiConfig) -> client::Result<()> {
    use crossterm::{
        execute,
        style::Print,
        terminal::{
            disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
        },
    };
    use ratatui::{backend::CrosstermBackend, Terminal};
    use std::io;

    // Install panic hook to restore terminal and write a crash log.
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), Print(MOUSE_OFF), LeaveAlternateScreen);

        // Write crash details to $XDG_DATA_HOME/poly/crash.log so the user
        // has something concrete to attach to a bug report.
        let crash_path = crate::config::data_dir().join("crash.log");
        if let Some(parent) = crash_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let timestamp = chrono::Utc::now().to_rfc3339();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let entry = format!(
            "--- crash at {} ---\n{}\n\nBacktrace:\n{}\n\n",
            timestamp, info, backtrace
        );
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&crash_path)
        {
            use std::io::Write;
            let _ = f.write_all(entry.as_bytes());
            eprintln!("poly crashed — details written to {}", crash_path.display());
        }

        original_hook(info);
    }));

    enable_raw_mode().map_err(AppError::other)?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        Print(MOUSE_ON),
        SetTitle("POLY")
    )
    .map_err(AppError::other)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(AppError::other)?;

    let (result, setup_done) = run_app(&mut terminal, client, tui_cfg).await;

    // Always restore terminal, even on error.
    disable_raw_mode().map_err(AppError::other)?;
    execute!(
        terminal.backend_mut(),
        Print(MOUSE_OFF),
        LeaveAlternateScreen
    )
    .map_err(AppError::other)?;
    terminal.show_cursor().map_err(AppError::other)?;

    if setup_done {
        println!();
        println!("  Configuration saved. Run `poly` again to start with your new credentials.");
        println!();
    }

    result
}

/// The next key or mouse event, or a tick after 50 ms without one.
fn next_input() -> Option<AppEvent> {
    use crossterm::event::{poll, read, Event};
    if !poll(Duration::from_millis(50)).unwrap_or(false) {
        return Some(AppEvent::Tick);
    }
    match read() {
        Ok(Event::Key(k)) => Some(AppEvent::Key(k)),
        Ok(Event::Mouse(m)) => Some(AppEvent::Mouse(m)),
        _ => None,
    }
}

/// Reads the input on a thread of its own: the wait blocks, and on a machine
/// with one core it would keep the runtime's only worker from loading anything.
fn spawn_input_reader(tx: mpsc::UnboundedSender<AppEvent>, next: fn() -> Option<AppEvent>) {
    std::thread::spawn(move || loop {
        if next().is_some_and(|event| tx.send(event).is_err()) {
            break;
        }
    });
}

async fn run_app(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    client: PolyClient,
    tui_cfg: TuiConfig,
) -> (client::Result<()>, bool) {
    // Deliberately unbounded: senders include the crossterm input pump and
    // dozens of fire-and-forget spawn_* tasks, none of which can await a
    // bounded `send` without either dropping key events (try_send) or
    // freezing input when the loop is busy. The receiver drains every event
    // it gets, and per-source throttling (Tick cadence, API semaphore) keeps
    // the queue depth bounded in practice.
    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let client = Arc::new(client);

    spawn_input_reader(tx.clone(), next_input);

    let mut app = App::new();
    app.refresh_interval_secs = tui_cfg.refresh_interval_secs.unwrap_or(30);
    app.max_markets = tui_cfg
        .max_markets
        .unwrap_or(DEFAULT_MAX_MARKETS)
        .min(MAX_MARKETS);
    app.order_form.dry_run = tui_cfg.default_dry_run.unwrap_or(false);
    app.market_max_slippage = tui_cfg
        .market_max_slippage
        .filter(|s| s.is_finite() && *s >= 0.0)
        .unwrap_or(DEFAULT_MARKET_MAX_SLIPPAGE);
    app.has_credentials = client.has_credentials();
    app.alerts.bell = tui_cfg.alert_bell.unwrap_or(true);
    app.hourly_snapshots = tui_cfg.snapshots.unwrap_or(true);

    // Restore persisted filter/sort state.
    let ui_state = crate::persist::load_ui_state();
    app.sort_mode = ui_state.sort_mode;
    app.date_filter = ui_state.date_filter;
    app.prob_filter = ui_state.prob_filter;
    app.volume_filter = ui_state.volume_filter;
    app.date_custom = ui_state.date_custom;
    app.prob_custom = ui_state.prob_custom;
    app.volume_custom = ui_state.volume_custom;
    app.category_filter = ui_state.category_filter;
    app.show_settled_losses = ui_state.show_settled_losses;
    app.group_events = ui_state.group_events;

    // Auto-show setup wizard on first launch when no credentials are configured.
    if !crate::setup::has_config() && !client.has_credentials() {
        app.setup_form.is_first_launch = true;
        app.screen_stack.push(Screen::Setup);
    }

    app.loading = true;
    tasks::spawn_load_markets(Arc::clone(&client), tx.clone(), app.max_markets);

    // Preload all tabs in the background so data is ready when the user switches.
    tasks::spawn_load_positions(Arc::clone(&client), tx.clone());
    tasks::spawn_load_orders(Arc::clone(&client), tx.clone());
    tasks::spawn_load_history(Arc::clone(&client), tx.clone());
    tasks::spawn_load_balance(Arc::clone(&client), tx.clone());
    tasks::spawn_load_strategies(tx.clone(), app.strategies.paths.clone());
    tasks::request_analytics(&mut app, &tx, &client);

    // Run the strategy engine while the TUI is open, unless `poly engine run`
    // already does.
    tasks::spawn_engine(
        Arc::clone(&client),
        tx.clone(),
        app.strategies.paths.clone(),
    );

    // Probe credentials in the background so any auth problem is visible before
    // the user navigates to trading screens and attempts to place an order.
    {
        let client2 = Arc::clone(&client);
        let tx2 = tx.clone();
        tokio::spawn(async move {
            let warning = client2.check_credentials().await;
            let _ = tx2.send(AppEvent::AuthChecked(warning));
        });
    }

    // Start the user WebSocket channel for live order/trade events.
    // Only when CLOB credentials are available.
    if let Some(auth) = client.auth.clone() {
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        app.user_ws_cancel = Some(cancel_tx);
        tasks::spawn_ws_user_channel(auth, tx.clone(), cancel_rx);
    }

    // Start the list price feed (public, no credentials). It connects once
    // the Tick handler hands it a non-empty asset set.
    {
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let (assets_tx, assets_rx) = tokio::sync::watch::channel(Vec::new());
        app.list_ws_cancel = Some(cancel_tx);
        app.list_ws_assets = Some(assets_tx);
        tasks::spawn_ws_list_prices(tx.clone(), assets_rx, cancel_rx);
    }

    // Load snapshot metadata and resolved IDs off the main thread so the first
    // frame renders immediately instead of blocking on disk I/O.
    {
        let tx2 = tx.clone();
        tokio::task::spawn_blocking(move || {
            let meta = crate::persist::load_snapshot_meta();
            let _ = tx2.send(AppEvent::SnapshotMetaLoaded(meta));
        });
    }
    {
        let tx2 = tx.clone();
        let db = app.db_path.clone();
        tokio::task::spawn_blocking(move || {
            let ids = crate::db::open(&db)
                .and_then(|c| crate::db::load_resolved_ids(&c))
                .unwrap_or_default();
            let _ = tx2.send(AppEvent::ResolvedIdsLoaded(ids));
        });
    }

    // Load net worth history from DB so the chart is immediately available
    // if previous sessions logged data.
    tasks::spawn_load_net_worth_history(tx.clone(), app.db_path.clone());

    // Tracks whether mouse reporting is currently armed in the terminal, so
    // select mode can hand the mouse back for native text selection and get
    // it re-armed afterwards without redundant escape writes.
    let mut mouse_reporting = true;
    // In select mode the frame is frozen: background events are still handled
    // but only a keypress redraws. Live cells (countdown, order book) changing
    // under a native selection make the terminal drop it.
    let mut redraw = true;

    loop {
        let want_reporting = app.mouse_reporting_wanted();
        if want_reporting != mouse_reporting {
            use crossterm::{execute, style::Print};
            let seq = if want_reporting { MOUSE_ON } else { MOUSE_OFF };
            if execute!(terminal.backend_mut(), Print(seq)).is_ok() {
                mouse_reporting = want_reporting;
            }
        }

        // The palette moves on arrows, which a frozen frame would not show.
        if redraw || !app.mouse_select_mode || app.palette.is_some() {
            if let Err(e) = terminal.draw(|f| ui::render(f, &mut app)) {
                return (Err(AppError::other(e)), app.setup_complete);
            }
        }

        match rx.recv().await {
            Some(event) => {
                redraw = select_mode_redraws_on(&event);
                if events::handle_event(&mut app, event, Arc::clone(&client), &tx) {
                    break;
                }
                app.end_select_mode_off_detail();
                if app.setup_complete {
                    break;
                }
            }
            None => break,
        }
    }

    // Reporting may still be off here (quitting from select mode); the
    // teardown MOUSE_OFF in `run` is written unconditionally, and writing it
    // when reporting is already off is harmless.
    (Ok(()), app.setup_complete)
}

/// Whether `event` should redraw a frame frozen by select mode: any keypress
/// except arrows, which terminals send for wheel/trackpad scrolling while
/// mouse reporting is off (alternate scroll).
fn select_mode_redraws_on(event: &AppEvent) -> bool {
    matches!(event, AppEvent::Key(k) if !matches!(
        k.code,
        KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
    ))
}

// ── Test helpers ─────────────────────────────────────────────────────────────

#[cfg(test)]
use crate::types::{Market, MarketStatus, Outcome};
#[cfg(test)]
use std::collections::HashSet;

/// Create an App suitable for unit tests (no disk I/O).
#[cfg(test)]
pub fn test_app() -> App {
    App {
        active_tab: Tab::Markets,
        research_view: ResearchView::default(),
        screen_stack: vec![Screen::MarketList],
        markets: Vec::new(),
        search_query: String::new(),
        search_mode: false,
        remote_search: RemoteSearch::default(),
        search_extra: Vec::new(),
        market_list_state: ratatui::widgets::ListState::default(),
        sort_mode: SortMode::default(),
        date_filter: DateFilter::default(),
        prob_filter: ProbFilter::default(),
        volume_filter: VolumeFilter::default(),
        date_custom: None,
        prob_custom: None,
        volume_custom: None,
        filter_prompt: None,
        category_filter: None,
        group_events: false,
        expanded_events: HashSet::new(),
        event_extra: std::collections::HashMap::new(),
        selected_market: None,
        order_books: Vec::new(),
        positions: Vec::new(),
        orders: Vec::new(),
        positions_focus_orders: false,
        positions_list_state: ratatui::widgets::ListState::default(),
        orders_list_state: ratatui::widgets::ListState::default(),
        show_settled_losses: false,
        positions_show_history: false,
        fills: Vec::new(),
        fills_loaded: false,
        fills_error: None,
        fills_list_state: ratatui::widgets::ListState::default(),
        closed_realized_pnl: None,
        balance: None,
        allowance: None,
        net_worth_history: Vec::new(),
        net_worth_last_at: None,
        net_worth_in_progress: false,
        net_worth_range: ChartRange::default(),
        position_bids: std::collections::HashMap::new(),
        flash: None,
        order_form: OrderForm::default(),
        filtered_indices: Vec::new(),
        list_rows: Vec::new(),
        market_id_set: HashSet::new(),
        cached_categories: Vec::new(),
        watchlist: HashSet::new(),
        watchlist_only: false,
        alerts: Default::default(),
        price_history: std::collections::HashMap::new(),
        trades: std::collections::HashMap::new(),
        trades_failed: std::collections::HashSet::new(),
        price_history_failed: std::collections::HashSet::new(),
        sparkline_interval: "1d",
        ws_cancel: None,
        order_book_updated_at: None,
        user_ws_cancel: None,
        user_ws_connected: false,
        list_ws_cancel: None,
        list_ws_assets: None,
        list_ws_connected: None,
        live_quotes: Default::default(),
        list_order_stale: false,
        reload_anchor: None,
        list_resorted_at: None,
        list_nav_at: None,
        preview_shown: false,
        preview: None,
        loading: false,
        markets_loading_more: false,
        last_error: None,
        menu_index: 0,
        close_confirm_pos_idx: None,
        redeem_confirm_pos_idx: None,
        cancel_confirm_order_id: None,
        market_max_slippage: DEFAULT_MARKET_MAX_SLIPPAGE,
        has_credentials: true,
        detail_outcome_index: 0,
        rules_scroll: 0,
        help_scroll: 0,
        palette: None,
        mouse_select_mode: false,
        tick: 0,
        positions_refreshed_at: None,
        balance_refreshed_at: None,
        markets_refreshed_at: None,
        refresh_interval_secs: 30,
        max_markets: MAX_MARKETS,
        db_path: std::path::PathBuf::from("/tmp/poly-test.db"),
        hourly_snapshots: true,
        snapshot_in_progress: false,
        snapshot_last_at: None,
        snapshot_last_count: 0,
        snapshot_fetched_so_far: 0,
        snapshot_error: None,
        snapshot_retry_at: None,
        known_resolved_ids: HashSet::new(),
        resolutions_new_last_run: 0,
        analytics_stats: None,
        analytics_loading: false,
        analytics_running: false,
        analytics_rerun: false,
        analytics_error: None,
        calibration_fetch_done: 0,
        calibration_fetch_total: 0,
        auth_warning: None,
        prev_live_order_ids: HashSet::new(),
        setup_form: screens::setup::SetupForm::default(),
        setup_complete: false,
        viewer_address_input: String::new(),
        viewer_address_editing: false,
        viewer_address: None,
        viewer_positions: Vec::new(),
        viewer_list_state: ratatui::widgets::ListState::default(),
        viewer_recent: Vec::new(),
        viewer_recent_selected: None,
        strategies: StrategiesState::default(),
    }
}

#[cfg(test)]
fn test_market(id: &str, question: &str, volume: f64) -> Market {
    Market {
        condition_id: id.to_string(),
        question: question.to_string(),
        description: None,
        slug: question.to_lowercase().replace(' ', "-"),
        group_slug: String::new(),
        event_id: String::new(),
        event_slug: String::new(),
        event_title: String::new(),
        group_item_title: String::new(),
        status: MarketStatus::Active,
        end_date: Some("2026-12-31T00:00:00Z".to_string()),
        volume,
        liquidity: volume * 0.1,
        outcomes: vec![
            Outcome {
                name: "Yes".into(),
                token_id: format!("{id}-yes"),
                price: 0.65,
                bid: 0.64,
                ask: 0.66,
                bid_depth: 100.0,
                ask_depth: 100.0,
            },
            Outcome {
                name: "No".into(),
                token_id: format!("{id}-no"),
                price: 0.35,
                bid: 0.34,
                ask: 0.36,
                bid_depth: 100.0,
                ask_depth: 100.0,
            },
        ],
        category: None,
        tags: vec![],
        neg_risk: false,
        best_bid: None,
        best_ask: None,
        day_change: None,
        volume_24h: 0.0,
    }
}

// ── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Order, OrderStatus, Side};
    use crossterm::event::{KeyEvent, KeyModifiers};
    use std::time::{Duration, Instant};

    // ── Input ────────────────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn waiting_for_keys_leaves_the_only_worker_free() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        spawn_input_reader(tx, || {
            std::thread::sleep(Duration::from_millis(5));
            Some(AppEvent::Tick)
        });
        assert!(rx.recv().await.is_some(), "the reader runs");

        // A std channel: without a free worker, tokio's own timeout never ends.
        let (done, loaded) = std::sync::mpsc::channel();
        tokio::spawn(async move { done.send(()) });
        assert!(
            loaded.recv_timeout(Duration::from_secs(5)).is_ok(),
            "other tasks get no turn while the TUI waits for keys"
        );
    }

    // ── Tab switching ────────────────────────────────────────────────────────

    #[test]
    fn initial_state_is_markets_tab() {
        let app = test_app();
        assert_eq!(app.active_tab, Tab::Markets);
        assert!(matches!(app.current_screen(), Some(Screen::MarketList)));
    }

    #[test]
    fn tab_switching() {
        let mut app = test_app();
        app.active_tab = Tab::Portfolio;
        assert_eq!(app.active_tab, Tab::Portfolio);
        app.active_tab = Tab::Research;
        assert_eq!(app.active_tab, Tab::Research);
    }

    // ── Screen stack ─────────────────────────────────────────────────────────

    #[test]
    fn screen_push_pop() {
        let mut app = test_app();
        assert_eq!(app.screen_stack.len(), 1);

        app.screen_stack.push(Screen::MarketDetail);
        assert!(matches!(app.current_screen(), Some(Screen::MarketDetail)));
        assert_eq!(app.screen_stack.len(), 2);

        app.screen_stack.push(Screen::OrderEntry);
        assert!(matches!(app.current_screen(), Some(Screen::OrderEntry)));
        assert_eq!(app.screen_stack.len(), 3);

        app.screen_stack.pop();
        assert!(matches!(app.current_screen(), Some(Screen::MarketDetail)));

        app.screen_stack.pop();
        assert!(matches!(app.current_screen(), Some(Screen::MarketList)));
    }

    #[test]
    fn select_mode_releases_the_mouse_only_while_detail_is_topmost() {
        let mut app = test_app();
        // Default: reporting armed.
        assert!(app.mouse_reporting_wanted());

        // Select mode on the detail screen releases the mouse.
        app.screen_stack.push(Screen::MarketDetail);
        app.mouse_select_mode = true;
        app.end_select_mode_off_detail();
        assert!(!app.mouse_reporting_wanted());
        assert!(
            app.mouse_select_mode,
            "mode persists while detail is topmost"
        );

        // A modal on top ends select mode and re-arms reporting.
        app.screen_stack.push(Screen::Help);
        app.end_select_mode_off_detail();
        assert!(app.mouse_reporting_wanted());
        assert!(!app.mouse_select_mode, "any navigation away drops the mode");

        // Back on detail, the mode does not resurrect itself.
        app.screen_stack.pop();
        assert!(app.mouse_reporting_wanted());
    }

    #[test]
    fn select_mode_frame_redraws_only_on_non_arrow_keys() {
        let key = |code| AppEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(select_mode_redraws_on(&key(KeyCode::Char('v'))));
        assert!(select_mode_redraws_on(&key(KeyCode::Esc)));
        for code in [KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right] {
            assert!(!select_mode_redraws_on(&key(code)), "{code:?} is scroll");
        }
        assert!(!select_mode_redraws_on(&AppEvent::Tick));
    }

    #[test]
    fn screen_stack_pop_on_empty_returns_none() {
        let mut app = test_app();
        app.screen_stack.clear();
        assert!(app.current_screen().is_none());
    }

    #[test]
    fn modal_screens_push_and_pop() {
        let mut app = test_app();
        app.screen_stack.push(Screen::Help);
        assert!(matches!(app.current_screen(), Some(Screen::Help)));
        app.screen_stack.pop();
        assert!(matches!(app.current_screen(), Some(Screen::MarketList)));

        app.screen_stack.push(Screen::QuitConfirm);
        assert!(matches!(app.current_screen(), Some(Screen::QuitConfirm)));
    }

    // ── Sort mode cycling ────────────────────────────────────────────────────

    #[test]
    fn sort_mode_cycles() {
        let s = SortMode::Volume;
        assert_eq!(s.next(), SortMode::Volume24h);
        assert_eq!(s.next().next(), SortMode::Change24h);
        assert_eq!(s.next().next().next(), SortMode::EndDate);
        assert_eq!(s.next().next().next().next(), SortMode::Probability);
        assert_eq!(s.next().next().next().next().next(), SortMode::Volume);
    }

    #[test]
    fn sort_mode_labels() {
        assert_eq!(SortMode::Volume.label(), "vol");
        assert_eq!(SortMode::EndDate.label(), "end date");
        assert_eq!(SortMode::Probability.label(), "prob");
    }

    // ── Date filter cycling ──────────────────────────────────────────────────

    #[test]
    fn date_filter_cycles_through_all_variants() {
        let mut f = DateFilter::All;
        let variants = [
            DateFilter::Hours3,
            DateFilter::Hours6,
            DateFilter::Hours9,
            DateFilter::Hours12,
            DateFilter::Hours24,
            DateFilter::Week,
            DateFilter::Month,
            DateFilter::All,
        ];
        for expected in &variants {
            f = f.next();
            assert_eq!(&f, expected);
        }
    }

    // ── Prob filter cycling ──────────────────────────────────────────────────

    #[test]
    fn prob_filter_cycles() {
        let mut f = ProbFilter::All;
        assert_eq!(f.next(), ProbFilter::Prob5_95);
        f = f.next(); // 5-95
        f = f.next(); // 80-98
        f = f.next(); // 2-20
        assert_eq!(f.next(), ProbFilter::All);
    }

    // ── Typed filter values ──────────────────────────────────────────────────

    #[test]
    fn date_window_input_parses_hours_days_and_weeks() {
        assert_eq!(parse_date_window("36h"), Some(36));
        assert_eq!(parse_date_window("2d"), Some(48));
        assert_eq!(parse_date_window(" 1W "), Some(168));
        for bad in ["", "36", "h", "0h", "-2d", "1.5d", "2 days", "99999w"] {
            assert_eq!(parse_date_window(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn prob_range_input_parses_a_percent_range() {
        assert_eq!(parse_prob_range("20-60"), Some((20.0, 60.0)));
        assert_eq!(parse_prob_range(" 0 - 2.5% "), Some((0.0, 2.5)));
        for bad in ["", "20", "60-20", "20-20", "20-101", "a-b", "20-", "nan-50"] {
            assert_eq!(parse_prob_range(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn min_volume_input_parses_plain_k_and_m_amounts() {
        assert_eq!(parse_min_volume("1500"), Some(1_500.0));
        assert_eq!(parse_min_volume("50k"), Some(50_000.0));
        assert_eq!(parse_min_volume("$2M"), Some(2_000_000.0));
        assert_eq!(parse_min_volume("1.5k"), Some(1_500.0));
        for bad in ["", "k", "0", "-5k", "50x", "inf", "nan"] {
            assert_eq!(parse_min_volume(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn typed_filter_labels_read_like_the_input() {
        let mut app = test_app();
        app.date_custom = Some(36);
        assert_eq!(app.date_label(), "36h");
        app.date_custom = Some(48);
        assert_eq!(app.date_label(), "2d");
        app.date_custom = Some(336);
        assert_eq!(app.date_label(), "2w");
        app.prob_custom = Some((20.0, 62.5));
        assert_eq!(app.prob_label(), "20-62.5%");
        app.volume_custom = Some(1_500.0);
        assert_eq!(app.volume_label(), ">1.5K");
        app.volume_custom = Some(2_000_000.0);
        assert_eq!(app.volume_label(), ">2M");
        app.volume_custom = Some(500.0);
        assert_eq!(app.volume_label(), ">500");
    }

    fn submit(app: &mut App, kind: FilterKind, input: &str) -> bool {
        app.filter_prompt = Some(FilterPrompt {
            kind,
            input: input.into(),
            invalid: false,
        });
        app.submit_filter_prompt()
    }

    #[test]
    fn typed_prob_range_filters_on_the_first_outcome() {
        let mut app = test_app();
        // test_market prices Yes at 0.65.
        let mut longshot = test_market("0x2", "Long shot?", 1000.0);
        longshot.outcomes[0].price = 0.10;
        longshot.outcomes[1].price = 0.90;
        app.markets = vec![test_market("0x1", "Likely?", 1000.0), longshot];

        assert!(submit(&mut app, FilterKind::Prob, "60-70"));
        assert_eq!(app.filter_prompt, None);
        let ids = |app: &App| -> Vec<String> {
            app.filtered_markets()
                .iter()
                .map(|m| m.condition_id.clone())
                .collect()
        };
        assert_eq!(ids(&app), ["0x1"]);

        assert!(submit(&mut app, FilterKind::Prob, "0-20"));
        assert_eq!(ids(&app), ["0x2"]);

        // The presets use the same price: 2-20% is the long shot, not its 90% "No".
        app.prob_custom = None;
        app.prob_filter = ProbFilter::Prob2_20;
        app.rebuild_filter();
        assert_eq!(ids(&app), ["0x2"]);
        app.prob_filter = ProbFilter::Prob80_98;
        app.rebuild_filter();
        assert!(ids(&app).is_empty());
    }

    #[test]
    fn typed_date_window_and_min_volume_filter_the_list() {
        let ends_in = |h: i64| Some((chrono::Utc::now() + chrono::Duration::hours(h)).to_rfc3339());
        let mut soon = test_market("0x1", "Soon?", 80_000.0);
        soon.end_date = ends_in(30);
        let mut later = test_market("0x2", "Later?", 20_000.0);
        later.end_date = ends_in(60);
        let mut app = test_app();
        app.markets = vec![soon, later];

        assert!(submit(&mut app, FilterKind::Date, "36h"));
        assert_eq!(app.filtered_markets().len(), 1);
        assert_eq!(app.filtered_markets()[0].condition_id, "0x1");
        assert!(submit(&mut app, FilterKind::Date, "3d"));
        assert_eq!(app.filtered_markets().len(), 2);

        assert!(submit(&mut app, FilterKind::Volume, "50k"));
        assert_eq!(app.filtered_markets().len(), 1);
        assert_eq!(app.filtered_markets()[0].condition_id, "0x1");
    }

    #[test]
    fn typed_value_replaces_the_preset_and_empty_input_clears_both() {
        let mut app = test_app();
        app.volume_filter = VolumeFilter::K10;
        assert!(submit(&mut app, FilterKind::Volume, "50k"));
        assert_eq!(app.volume_filter, VolumeFilter::All);
        assert_eq!(app.min_volume(), 50_000.0);

        assert!(submit(&mut app, FilterKind::Volume, ""));
        assert_eq!(app.volume_custom, None);
        assert_eq!(app.min_volume(), 0.0);

        app.prob_filter = ProbFilter::Prob80_98;
        assert!(submit(&mut app, FilterKind::Prob, " "));
        assert_eq!(app.prob_range(), None);
    }

    #[test]
    fn invalid_typed_value_keeps_the_prompt_open_and_the_filter_unchanged() {
        let mut app = test_app();
        app.prob_filter = ProbFilter::Prob80_98;
        assert!(!submit(&mut app, FilterKind::Prob, "60-20"));
        let prompt = app.filter_prompt.as_ref().expect("prompt stays open");
        assert!(prompt.invalid);
        assert_eq!(prompt.input, "60-20");
        assert_eq!(app.prob_filter, ProbFilter::Prob80_98);
        assert_eq!(app.prob_custom, None);
    }

    // ── Volume filter ────────────────────────────────────────────────────────

    #[test]
    fn volume_filter_cycles_and_thresholds() {
        assert_eq!(VolumeFilter::All.min_volume(), 0.0);
        assert_eq!(VolumeFilter::K1.min_volume(), 1_000.0);
        assert_eq!(VolumeFilter::K10.min_volume(), 10_000.0);
        assert_eq!(VolumeFilter::K100.min_volume(), 100_000.0);

        let mut v = VolumeFilter::All;
        v = v.next();
        assert_eq!(v, VolumeFilter::K1);
        v = v.next();
        assert_eq!(v, VolumeFilter::K10);
        v = v.next();
        assert_eq!(v, VolumeFilter::K100);
        v = v.next();
        assert_eq!(v, VolumeFilter::All);
    }

    // ── Flash messages ───────────────────────────────────────────────────────

    #[test]
    fn set_flash_stores_info_message() {
        let mut app = test_app();
        app.set_flash("hello");
        let (msg, _, is_err) = app.flash.as_ref().unwrap();
        assert_eq!(msg, "hello");
        assert!(!is_err);
    }

    #[test]
    fn set_error_flash_stores_error_message() {
        let mut app = test_app();
        app.set_error_flash("oops");
        let (msg, _, is_err) = app.flash.as_ref().unwrap();
        assert_eq!(msg, "oops");
        assert!(is_err);
    }

    #[test]
    fn flash_expiry_info_3s_error_5s() {
        let mut app = test_app();

        // Info: expires after 3s
        app.flash = Some((
            "info".into(),
            Instant::now() - Duration::from_secs(4),
            false,
        ));
        let (_, t, is_err) = app.flash.as_ref().unwrap();
        let ttl = if *is_err { 5 } else { 3 };
        assert!(t.elapsed() >= Duration::from_secs(ttl));

        // Error: NOT expired after 4s
        app.flash = Some(("err".into(), Instant::now() - Duration::from_secs(4), true));
        let (_, t, is_err) = app.flash.as_ref().unwrap();
        let ttl = if *is_err { 5 } else { 3 };
        assert!(t.elapsed() < Duration::from_secs(ttl));

        // Error: expired after 6s
        app.flash = Some(("err".into(), Instant::now() - Duration::from_secs(6), true));
        let (_, t, is_err) = app.flash.as_ref().unwrap();
        let ttl = if *is_err { 5 } else { 3 };
        assert!(t.elapsed() >= Duration::from_secs(ttl));
    }

    // ── Order form validation ────────────────────────────────────────────────

    #[test]
    fn order_form_cost_calculation() {
        let form = OrderForm {
            size_input: "10".into(),
            price_input: "0.65".into(),
            ..Default::default()
        };
        assert!((form.cost().unwrap() - 6.5).abs() < 1e-9);
    }

    #[test]
    fn order_form_cost_returns_none_for_invalid_input() {
        let form = OrderForm {
            size_input: "abc".into(),
            price_input: "0.50".into(),
            ..Default::default()
        };
        assert!(form.cost().is_none());

        let form = OrderForm {
            size_input: "10".into(),
            price_input: "xyz".into(),
            ..Default::default()
        };
        assert!(form.cost().is_none());
    }

    #[test]
    fn order_form_market_order_cost_uses_market_price() {
        let form = OrderForm {
            market_order: true,
            size_input: "20".into(),
            price_input: "0.50".into(), // should be ignored
            market_price: Some(0.75),
            ..Default::default()
        };
        assert!((form.cost().unwrap() - 15.0).abs() < 1e-9);
    }

    #[test]
    fn order_form_market_order_cost_none_without_market_price() {
        let form = OrderForm {
            market_order: true,
            size_input: "10".into(),
            market_price: None,
            ..Default::default()
        };
        assert!(form.cost().is_none());
    }

    // ── rebuild_filter ───────────────────────────────────────────────────────

    #[test]
    fn rebuild_filter_includes_all_by_default() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Will it rain?", 5000.0),
            test_market("b", "Who wins the election?", 10000.0),
            test_market("c", "Bitcoin above 100K?", 500.0),
        ];
        app.rebuild_filter();
        assert_eq!(app.filtered_indices.len(), 3);
    }

    #[test]
    fn rebuild_filter_text_search() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Will it rain tomorrow?", 5000.0),
            test_market("b", "Who wins the election?", 10000.0),
            test_market("c", "Will it rain next week?", 500.0),
        ];
        app.search_query = "rain".into();
        app.rebuild_filter();
        assert_eq!(app.filtered_indices.len(), 2);
    }

    #[test]
    fn rebuild_filter_text_search_case_insensitive() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Bitcoin Price Prediction", 5000.0),
            test_market("b", "BITCOIN Moon?", 10000.0),
            test_market("c", "Election results", 500.0),
        ];
        app.search_query = "bitcoin".into();
        app.rebuild_filter();
        assert_eq!(app.filtered_indices.len(), 2);
    }

    #[test]
    fn rebuild_filter_volume_filter() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Low vol", 500.0),
            test_market("b", "Mid vol", 5000.0),
            test_market("c", "High vol", 50000.0),
        ];
        app.volume_filter = VolumeFilter::K10;
        app.rebuild_filter();
        assert_eq!(app.filtered_indices.len(), 1);
        assert_eq!(app.markets[app.filtered_indices[0]].condition_id, "c");
    }

    #[test]
    fn rebuild_filter_sorts_by_volume_desc() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Low", 100.0),
            test_market("b", "High", 99999.0),
            test_market("c", "Mid", 5000.0),
        ];
        app.sort_mode = SortMode::Volume;
        app.rebuild_filter();
        let ids: Vec<&str> = app
            .filtered_indices
            .iter()
            .map(|&i| app.markets[i].condition_id.as_str())
            .collect();
        assert_eq!(ids, vec!["b", "c", "a"]);
    }

    #[test]
    fn rebuild_filter_sorts_by_24h_volume_and_24h_move() {
        let mut app = test_app();
        let mut m1 = test_market("a", "Quiet", 100.0);
        m1.volume_24h = 10.0;
        m1.day_change = Some(0.01);
        let mut m2 = test_market("b", "Busy", 100.0);
        m2.volume_24h = 900.0;
        m2.day_change = None;
        let mut m3 = test_market("c", "Falling", 100.0);
        m3.volume_24h = 50.0;
        m3.day_change = Some(-0.20);
        app.markets = vec![m1, m2, m3];
        let ids = |app: &App| -> Vec<String> {
            app.filtered_indices
                .iter()
                .map(|&i| app.markets[i].condition_id.clone())
                .collect()
        };

        app.sort_mode = SortMode::Volume24h;
        app.rebuild_filter();
        assert_eq!(ids(&app), ["b", "c", "a"]);

        // Biggest move first, whichever direction; no data sorts last.
        app.sort_mode = SortMode::Change24h;
        app.rebuild_filter();
        assert_eq!(ids(&app), ["c", "a", "b"]);
    }

    #[test]
    fn rebuild_filter_sorts_by_end_date_asc() {
        let mut app = test_app();
        let mut m1 = test_market("a", "Late", 100.0);
        m1.end_date = Some("2099-12-31T00:00:00Z".into());
        let mut m2 = test_market("b", "Early", 100.0);
        m2.end_date = Some("2099-01-01T00:00:00Z".into());
        let mut m3 = test_market("c", "Mid", 100.0);
        m3.end_date = Some("2099-06-15T00:00:00Z".into());
        app.markets = vec![m1, m2, m3];
        app.sort_mode = SortMode::EndDate;
        app.rebuild_filter();
        let ids: Vec<&str> = app
            .filtered_indices
            .iter()
            .map(|&i| app.markets[i].condition_id.as_str())
            .collect();
        assert_eq!(ids, vec!["b", "c", "a"]);
    }

    #[test]
    fn rebuild_filter_sorts_by_probability_desc() {
        let mut app = test_app();
        let mut m1 = test_market("a", "Low prob", 100.0);
        m1.outcomes[0].price = 0.30;
        let mut m2 = test_market("b", "High prob", 100.0);
        m2.outcomes[0].price = 0.95;
        let mut m3 = test_market("c", "Mid prob", 100.0);
        m3.outcomes[0].price = 0.60;
        app.markets = vec![m1, m2, m3];
        app.sort_mode = SortMode::Probability;
        app.rebuild_filter();
        let ids: Vec<&str> = app
            .filtered_indices
            .iter()
            .map(|&i| app.markets[i].condition_id.as_str())
            .collect();
        assert_eq!(ids, vec!["b", "c", "a"]);
    }

    #[test]
    fn rebuild_filter_watchlist_only() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Starred", 100.0),
            test_market("b", "Not starred", 100.0),
        ];
        app.watchlist.insert("a".into());
        app.watchlist_only = true;
        app.rebuild_filter();
        assert_eq!(app.filtered_indices.len(), 1);
        assert_eq!(app.markets[app.filtered_indices[0]].condition_id, "a");
    }

    #[test]
    fn rebuild_filter_combined_search_and_volume() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Bitcoin price today?", 500.0),
            test_market("b", "Bitcoin above 100K?", 50000.0),
            test_market("c", "Election results?", 50000.0),
        ];
        app.search_query = "bitcoin".into();
        app.volume_filter = VolumeFilter::K10;
        app.rebuild_filter();
        assert_eq!(app.filtered_indices.len(), 1);
        assert_eq!(app.markets[app.filtered_indices[0]].condition_id, "b");
    }

    #[test]
    fn rebuild_filter_populates_cached_categories() {
        let mut app = test_app();
        app.markets = vec![
            test_market("a", "Will the highest temperature in NYC be 80?", 100.0),
            test_market("b", "Bitcoin above 100K?", 100.0),
        ];
        app.rebuild_filter();
        assert!(app.cached_categories.contains(&"Weather".to_string()));
        assert!(app.cached_categories.contains(&"Crypto".to_string()));
    }

    // ── market_category ──────────────────────────────────────────────────────

    #[test]
    fn market_category_identifies_weather() {
        let m = test_market("a", "Will the highest temperature in London be 80?", 100.0);
        assert_eq!(market_category(&m), Some("Weather"));
    }

    #[test]
    fn market_category_identifies_crypto() {
        let m = test_market("a", "Will Bitcoin reach 200K?", 100.0);
        assert_eq!(market_category(&m), Some("Crypto"));
    }

    #[test]
    fn market_category_identifies_sports_by_slug() {
        let mut m = test_market("a", "Some game result", 100.0);
        m.slug = "nba-lakers-vs-celtics".into();
        assert_eq!(market_category(&m), Some("Sports"));
    }

    #[test]
    fn market_category_returns_none_for_unknown() {
        let m = test_market("a", "Will something happen?", 100.0);
        assert_eq!(market_category(&m), None);
    }

    #[test]
    fn market_category_nominations_and_elections_are_politics() {
        for (q, slug) in [
            (
                "Will Oprah Winfrey win the 2028 Democratic presidential nomination?",
                "will-oprah-winfrey-win-the-2028-democratic-presidential-nomination",
            ),
            (
                "Will J.D. Vance win the 2028 Republican presidential nomination?",
                "will-jd-vance-win-the-2028-republican-presidential-nomination",
            ),
            (
                "Will the Democratic Party win the 2028 US presidential election?",
                "will-the-democratic-party-win-the-2028-us-presidential-election",
            ),
            (
                "Will Kuomintang (KMT) win the most head of local government elections in the 2026 Taiwan local elections?",
                "will-kuomintang-kmt-win-the-most-head-of-local-government-elections-in-the-2026-taiwan-local-elections",
            ),
        ] {
            assert_eq!(market_category_from_parts(q, slug), Some("Politics"), "{q}");
        }
    }

    #[test]
    fn market_category_season_and_match_winners_stay_sports() {
        for (q, slug) in [
            (
                "Will Shakhtar Donetsk win the 2026-27 UEFA Champions League?",
                "will-shakhtar-donetsk-win-the-202627-uefa-champions-league",
            ),
            (
                "Will Paris FC win on 2026-11-10?",
                "fl1-par-mon-2026-11-10-par",
            ),
            (
                "Will Scottie Scheffler win the 2027 Masters?",
                "will-scottie-scheffler-win-the-2027-masters",
            ),
            (
                "Will Ukraine win the 2026 FIFA World Cup?",
                "will-ukraine-win-the-2026-fifa-world-cup",
            ),
            (
                "Who will be the first selection in the 2027 NFL draft?",
                "first-selection-2027-nfl-draft",
            ),
        ] {
            assert_eq!(market_category_from_parts(q, slug), Some("Sports"), "{q}");
        }
    }

    #[test]
    fn market_category_leaves_tweet_and_stream_markets_unlabelled() {
        for (q, slug) in [
            (
                "Will Elon Musk post 260-279 tweets from November 3 to November 10, 2026?",
                "elon-musk-of-tweets-november-3-november-10-2026-260-279",
            ),
            (
                "Will Kai Cenat finish his GTA marathon by November 10?",
                "will-kai-cenat-finish-his-gta-marathon-by-november-10-20261105",
            ),
            (
                "Will Kai Cenat finish his GTA marathon by November 11, 7:59 AM ET?",
                "will-kai-cenat-finish-his-gta-marathon-by-november-11-759-am-et",
            ),
        ] {
            assert_eq!(market_category_from_parts(q, slug), None, "{q}");
        }
    }

    // ── Market list loading ──────────────────────────────────────────────────

    #[test]
    fn market_returned_on_two_pages_is_listed_once() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = test_app();
        let ids = |app: &App| -> Vec<String> {
            app.markets.iter().map(|m| m.condition_id.clone()).collect()
        };

        // The first batch holds several pages; "b" moved from the end of one
        // page to the start of the next between the two requests.
        let first = vec![
            test_market("a", "Market A", 300.0),
            test_market("b", "Will China invade Taiwan by end of 2026?", 200.0),
            test_market("b", "Will China invade Taiwan by end of 2026?", 200.0),
            test_market("c", "Market C", 100.0),
        ];
        events::handle_event(
            &mut app,
            AppEvent::MarketsLoaded(first, false),
            Arc::clone(&client),
            &tx,
        );
        assert_eq!(ids(&app), ["a", "b", "c"]);
        assert_eq!(app.filtered_indices.len(), 3);

        // A later batch repeating a listed market adds only the new one.
        let more = vec![
            test_market("c", "Market C", 100.0),
            test_market("d", "Market D", 50.0),
        ];
        events::handle_event(&mut app, AppEvent::MarketsAppended(more, true), client, &tx);
        assert_eq!(ids(&app), ["a", "b", "c", "d"]);
    }

    #[test]
    fn a_reload_keeps_the_cursor_on_its_market_under_every_sort() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let priced = |id: &str, volume: f64, yes: f64| {
            let mut m = test_market(id, id, volume);
            m.outcomes[0].price = yes;
            m
        };
        let cursor_id = |app: &App| app.selected_row_market().map(|m| m.condition_id.clone());
        for sort in [SortMode::Volume, SortMode::Probability] {
            let mut app = test_app();
            app.sort_mode = sort.clone();
            // Probability order: 0xa 0.9, 0xb 0.6, 0xc 0.3. Volume order the same.
            let page = |a: f64, b: f64, c: f64| {
                vec![
                    priced("0xa", 3.0, a),
                    priced("0xb", 2.0, b),
                    priced("0xc", 1.0, c),
                ]
            };
            let load = |app: &mut App, markets, is_final| {
                let ev = AppEvent::MarketsLoaded(markets, is_final);
                events::handle_event(app, ev, Arc::clone(&client), &tx);
            };
            load(&mut app, page(0.9, 0.6, 0.3), true);
            app.market_list_state.select(Some(1));
            assert_eq!(cursor_id(&app).as_deref(), Some("0xb"));

            // 0xb's price and volume pass 0xa's: it moves to the top.
            let moved = vec![
                priced("0xa", 3.0, 0.5),
                priced("0xb", 4.0, 0.7),
                priced("0xc", 1.0, 0.3),
            ];
            load(&mut app, moved.clone(), true);
            assert_eq!(cursor_id(&app).as_deref(), Some("0xb"), "{sort:?}");

            // The reload comes in two pages and 0xb is on the second.
            app.market_list_state.select(Some(0));
            assert_eq!(cursor_id(&app).as_deref(), Some("0xb"));
            load(&mut app, vec![moved[0].clone()], false);
            let rest = vec![moved[1].clone(), moved[2].clone()];
            let ev = AppEvent::MarketsAppended(rest, true);
            events::handle_event(&mut app, ev, Arc::clone(&client), &tx);
            assert_eq!(cursor_id(&app).as_deref(), Some("0xb"), "{sort:?} paged");

            // A market that is gone falls back to the old index.
            let at = app.market_list_state.selected();
            let gone = vec![priced("0xa", 3.0, 0.9), priced("0xc", 1.0, 0.3)];
            load(&mut app, gone, true);
            assert_eq!(app.market_list_state.selected(), at, "{sort:?}");
        }
    }

    // ── Positions focus toggle ───────────────────────────────────────────────

    #[test]
    fn positions_focus_toggle() {
        let mut app = test_app();
        assert!(!app.positions_focus_orders);
        app.positions_focus_orders = true;
        assert!(app.positions_focus_orders);
        app.positions_focus_orders = false;
        assert!(!app.positions_focus_orders);
    }

    // ── Trades tape ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn live_trades_extend_a_loaded_tape_and_survive_a_reload() {
        use crate::types::Trade;
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let trade = |timestamp: u64| Trade {
            token_id: "t".into(),
            timestamp,
            price: 0.5,
            size: 10.0,
            side: None,
        };
        let send = |app: &mut App, event: AppEvent| {
            events::handle_event(app, event, Arc::clone(&client), &tx);
        };
        let stamps = |app: &App| -> Vec<u64> {
            let trades = app.trades.get("0xabc").map(|t| t.as_slice()).unwrap_or(&[]);
            trades.iter().map(|t| t.timestamp).collect()
        };
        let mut app = test_app();

        // Before the first page lands a live fill is not the tape.
        send(&mut app, AppEvent::TradeReceived("0xabc".into(), trade(90)));
        assert!(!app.trades.contains_key("0xabc"));

        let page = AppEvent::TradesLoaded("0xabc".into(), vec![trade(100), trade(80)]);
        send(&mut app, page);
        send(
            &mut app,
            AppEvent::TradeReceived("0xabc".into(), trade(120)),
        );
        assert_eq!(stamps(&app), [120, 100, 80]);

        // A reload that predates the live fill keeps it on top.
        app.trades_failed.insert("0xabc".into());
        let page = AppEvent::TradesLoaded("0xabc".into(), vec![trade(110), trade(100)]);
        send(&mut app, page);
        assert_eq!(stamps(&app), [120, 110, 100]);
        assert!(app.trades_failed.is_empty());

        for i in 0..tasks::TAPE_TRADES as u64 + 5 {
            send(
                &mut app,
                AppEvent::TradeReceived("0xabc".into(), trade(200 + i)),
            );
        }
        assert_eq!(app.trades["0xabc"].len(), tasks::TAPE_TRADES);
    }

    // ── Detail outcome index ─────────────────────────────────────────────────

    #[test]
    fn detail_outcome_index_defaults_to_zero() {
        let app = test_app();
        assert_eq!(app.detail_outcome_index, 0);
    }

    // ── Fill detection ───────────────────────────────────────────────────────

    #[test]
    fn fill_detection_sets_flash_when_order_disappears() {
        let mut app = test_app();
        // Simulate: order "abc" was live on previous refresh
        app.prev_live_order_ids.insert("abc".into());
        app.prev_live_order_ids.insert("def".into());

        // New refresh: "def" is still live, "abc" is gone (filled)
        let new_orders = [Order {
            id: "def".into(),
            asset_id: String::new(),
            side: Side::Buy,
            price: 0.5,
            original_size: 10.0,
            size_matched: 0.0,
            status: OrderStatus::Live,
            outcome: String::new(),
            market: String::new(),
            created_at: String::new(),
        }];

        // Simulate the fill detection logic from OrdersLoaded handler
        let new_ids: HashSet<String> = new_orders.iter().map(|o| o.id.clone()).collect();
        let filled: Vec<&str> = app
            .prev_live_order_ids
            .iter()
            .filter(|id| !new_ids.contains(id.as_str()))
            .map(|s| s.as_str())
            .collect();
        assert_eq!(filled.len(), 1);
        assert_eq!(filled[0], "abc");
    }

    #[test]
    fn cancel_removes_from_prev_live_ids() {
        let mut app = test_app();
        app.prev_live_order_ids.insert("abc".into());
        app.prev_live_order_ids.insert("def".into());

        // Simulate cancel of "abc"
        app.prev_live_order_ids.remove("abc");
        assert!(!app.prev_live_order_ids.contains("abc"));
        assert!(app.prev_live_order_ids.contains("def"));
    }

    #[test]
    fn cancel_all_clears_prev_live_ids() {
        let mut app = test_app();
        app.prev_live_order_ids.insert("abc".into());
        app.prev_live_order_ids.insert("def".into());

        // Simulate cancel-all
        app.prev_live_order_ids.clear();
        assert!(app.prev_live_order_ids.is_empty());
    }

    #[test]
    fn no_false_fill_on_first_load() {
        let app = test_app();
        // First load: prev_live_order_ids is empty, so no fills should be detected
        assert!(app.prev_live_order_ids.is_empty());
    }

    // ── Market detail ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn detail_t_steps_through_the_six_chart_ranges() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = test_app();
        app.selected_market = Some(test_market("0xabc", "Will it happen?", 1000.0));
        app.screen_stack.push(Screen::MarketDetail);
        app.price_history_failed.insert("0xabc:1w".to_string());

        let mut seen = vec![app.sparkline_interval];
        for _ in 0..6 {
            keys::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
                Arc::clone(&client),
                &tx,
            );
            seen.push(app.sparkline_interval);
        }
        assert_eq!(seen, ["1d", "1w", "1m", "all", "1h", "6h", "1d"]);
        // Stepping onto a range that failed before retries it.
        assert!(app.price_history_failed.is_empty());
    }

    // ── Research tab ─────────────────────────────────────────────────────────

    #[test]
    fn viewer_tab_keeps_global_keys_until_slash() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let press = |app: &mut App, c: char| {
            keys::handle_key(
                app,
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                Arc::clone(&client),
                &tx,
            )
        };

        let mut app = test_app();
        press(&mut app, '4');
        assert_eq!(app.active_tab, Tab::Research);
        press(&mut app, '?');
        assert_eq!(app.current_screen(), Some(&Screen::Help));
        assert!(app.viewer_address_input.is_empty());

        // `/` is the way into address entry; from there keys are text.
        app.screen_stack.pop();
        press(&mut app, '/');
        press(&mut app, '?');
        assert_eq!(app.viewer_address_input, "?");
    }

    // ── Snapshot scheduling ──────────────────────────────────────────────────

    #[test]
    fn snapshot_taken_by_the_collector_is_not_repeated() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();

        // Our last pull is over an hour old, so the scheduler started a task…
        let mut app = test_app();
        app.snapshot_last_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
        assert!(app.snapshot_due());
        app.snapshot_in_progress = true;

        // …which found that `poly collect` wrote this hour five minutes ago.
        let at = chrono::Utc::now() - chrono::Duration::minutes(5);
        let meta = crate::persist::SnapshotMeta {
            last_snapshot_at: Some(at.to_rfc3339()),
            last_snapshot_count: 9812,
        };
        assert!(!meta.due(crate::collect::SNAPSHOT_INTERVAL_SECS));
        for event in [
            AppEvent::SnapshotSkipped(false),
            AppEvent::SnapshotMetaLoaded(meta),
        ] {
            events::handle_event(&mut app, event, Arc::clone(&client), &tx);
        }
        assert!(!app.snapshot_in_progress);
        assert_eq!(app.snapshot_last_count, 9812);

        // "Last pull" now shows the collector's run, and nothing is due until
        // an hour after it — also once the one-minute hold-off has passed.
        assert!(!app.snapshot_due());
        app.snapshot_retry_at = None;
        assert!(!app.snapshot_due());
    }

    #[test]
    fn failed_snapshot_is_not_retried_on_the_next_tick() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();

        // First-run arm: never snapshotted, past the 30 s startup delay.
        let mut app = test_app();
        app.tick = 600;
        assert!(app.snapshot_due());
        app.snapshot_in_progress = true;
        events::handle_event(
            &mut app,
            AppEvent::SnapshotError("offline".into()),
            Arc::clone(&client),
            &tx,
        );
        assert!(!app.snapshot_in_progress);
        assert!(!app.snapshot_due());

        // Hourly arm: last completed snapshot is over an hour old.
        app.snapshot_last_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
        assert!(!app.snapshot_due());

        // Once the retry delay has passed the snapshot is due again.
        app.snapshot_retry_at = Some(Instant::now() - Duration::from_secs(1));
        assert!(app.snapshot_due());
    }

    #[test]
    fn no_snapshot_is_due_when_the_config_turns_them_off() {
        let cfg: TuiConfig = toml::from_str("snapshots = false").unwrap();
        let mut app = test_app();
        app.hourly_snapshots = cfg.snapshots.unwrap_or(true);

        // First-run arm: never snapshotted, past the 30 s startup delay.
        app.tick = 600;
        assert!(!app.snapshot_due());

        // Hourly arm: the last one, pulled by hand, is over an hour old.
        app.snapshot_last_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
        assert!(!app.snapshot_due());
    }

    // ── Analytics read errors ────────────────────────────────────────────────

    #[test]
    fn unreadable_database_is_an_error_not_an_empty_dataset() {
        // A directory can't be opened as a database.
        assert!(tasks::read_analytics_stats(&std::env::temp_dir()).is_err());
    }

    // ── Remote market search ─────────────────────────────────────────────────

    /// An app showing one loaded market, with a remote search for `query` running.
    fn app_searching(query: &str) -> App {
        let mut app = test_app();
        app.markets = vec![test_market("0x1", "Bitcoin above 100k?", 1000.0)];
        app.market_id_set.insert("0x1".into());
        app.search_query = query.into();
        app.remote_search = RemoteSearch::Searching;
        app.rebuild_filter();
        app
    }

    fn send(app: &mut App, event: AppEvent) {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        events::handle_event(app, event, client, &tx);
    }

    #[test]
    fn search_results_are_merged_without_duplicates() {
        let mut app = app_searching("bitcoin");
        let found = vec![
            test_market("0x1", "Bitcoin above 100k?", 1000.0),
            test_market("0x2", "Bitcoin above 200k?", 10.0),
            test_market("0x2", "Bitcoin above 200k?", 10.0),
        ];
        send(
            &mut app,
            AppEvent::MarketSearchLoaded("bitcoin".into(), found),
        );
        assert_eq!(app.markets.len(), 2);
        assert_eq!(app.filtered_markets().len(), 2);
        assert_eq!(app.remote_search, RemoteSearch::Added(1));
    }

    #[test]
    fn search_that_finds_only_loaded_markets_adds_nothing() {
        let mut app = app_searching("bitcoin");
        let found = vec![test_market("0x1", "Bitcoin above 100k?", 1000.0)];
        send(
            &mut app,
            AppEvent::MarketSearchLoaded("bitcoin".into(), found),
        );
        assert_eq!(app.markets.len(), 1);
        assert_eq!(app.remote_search, RemoteSearch::Added(0));
    }

    #[test]
    fn stale_search_response_is_ignored() {
        let mut app = app_searching("bitcoin");
        let found = vec![test_market("0x9", "Ethereum above 10k?", 10.0)];
        send(
            &mut app,
            AppEvent::MarketSearchLoaded("ethereum".into(), found),
        );
        assert_eq!(app.markets.len(), 1);
        assert_eq!(app.remote_search, RemoteSearch::Searching);

        send(
            &mut app,
            AppEvent::MarketSearchFailed("ethereum".into(), AppError::Network("x".into())),
        );
        assert_eq!(app.remote_search, RemoteSearch::Searching);
        assert!(app.flash.is_none());

        // An answer that arrives after the search was restarted is dropped too.
        app.begin_search();
        let found = vec![test_market("0x2", "Bitcoin above 200k?", 10.0)];
        send(
            &mut app,
            AppEvent::MarketSearchLoaded("bitcoin".into(), found),
        );
        assert_eq!(app.markets.len(), 1);
        assert_eq!(app.remote_search, RemoteSearch::Idle);
    }

    #[test]
    fn failed_search_is_reported() {
        let mut app = app_searching("bitcoin");
        send(
            &mut app,
            AppEvent::MarketSearchFailed("bitcoin".into(), AppError::Network("offline".into())),
        );
        assert_eq!(app.remote_search, RemoteSearch::Failed);
        assert!(matches!(&app.flash, Some((msg, _, true)) if msg.contains("offline")));
    }

    #[test]
    fn list_reload_keeps_search_results_until_the_query_is_cleared() {
        let mut app = app_searching("bitcoin");
        let found = vec![test_market("0x2", "Bitcoin above 200k?", 10.0)];
        send(
            &mut app,
            AppEvent::MarketSearchLoaded("bitcoin".into(), found),
        );

        let page = || vec![test_market("0x1", "Bitcoin above 100k?", 1000.0)];
        send(&mut app, AppEvent::MarketsLoaded(page(), true));
        assert_eq!(app.markets.len(), 2);
        assert_eq!(app.filtered_markets().len(), 2);

        app.begin_search();
        send(&mut app, AppEvent::MarketsLoaded(page(), true));
        assert_eq!(app.markets.len(), 1);
        assert!(app.market_id_set.contains("0x1") && !app.market_id_set.contains("0x2"));
    }

    fn quote(token: &str, bid: f64, ask: f64) -> ListQuotes {
        ListQuotes::from([(token.to_string(), (Some(bid), Some(ask)))])
    }

    fn market<'a>(app: &'a App, id: &str) -> &'a Market {
        app.markets.iter().find(|m| m.condition_id == id).unwrap()
    }

    #[test]
    fn a_reload_keeps_a_fresher_live_quote_and_replaces_a_stale_one() {
        let gamma = |id: &str, volume_24h: f64| {
            let mut m = test_market(id, id, 1000.0);
            (m.best_bid, m.best_ask) = (Some(0.64), Some(0.66));
            m.volume_24h = volume_24h;
            m
        };
        let mut app = test_app();
        send(
            &mut app,
            AppEvent::MarketsLoaded(vec![gamma("0xa", 1.0), gamma("0xb", 1.0)], true),
        );
        let mut quotes = quote("0xa-yes", 0.70, 0.72);
        quotes.extend(quote("0xb-yes", 0.80, 0.82));
        send(&mut app, AppEvent::ListQuotes(quotes));
        // 0xb's quote is older than a reload may be.
        app.live_quotes.get_mut("0xb-yes").unwrap().0 = Instant::now()
            .checked_sub(LIVE_QUOTE_KEEP + Duration::from_secs(1))
            .unwrap();

        // A reload over two pages; 0xa comes back on the second.
        send(
            &mut app,
            AppEvent::MarketsLoaded(vec![gamma("0xb", 2.0)], false),
        );
        send(
            &mut app,
            AppEvent::MarketsAppended(vec![gamma("0xa", 2.0)], true),
        );

        let a = market(&app, "0xa");
        assert_eq!((a.best_bid, a.best_ask), (Some(0.70), Some(0.72)));
        assert!((a.outcomes[0].price - 0.71).abs() < 1e-9);
        assert!((a.outcomes[1].price - 0.29).abs() < 1e-9);
        // Gamma-only fields always take the reload's values.
        assert_eq!(a.volume_24h, 2.0);

        let b = market(&app, "0xb");
        assert_eq!((b.best_bid, b.best_ask), (Some(0.64), Some(0.66)));
        assert_eq!(b.outcomes[0].price, 0.65);
        assert!(!app.live_quotes.contains_key("0xb-yes"));
    }

    /// Markets priced `yes`, sorted by probability.
    fn app_by_probability(markets: &[(&str, &str, f64)]) -> App {
        let mut app = test_app();
        app.markets = markets
            .iter()
            .map(|&(id, event, yes)| {
                let mut m = test_market(id, id, 1.0);
                m.event_id = event.into();
                m.event_title = event.into();
                m.outcomes[0].price = yes;
                m.outcomes[1].price = 1.0 - yes;
                m
            })
            .collect();
        app.sort_mode = SortMode::Probability;
        app.rebuild_filter();
        app
    }

    fn row_ids(app: &App) -> Vec<String> {
        app.list_rows
            .iter()
            .map(|r| match r {
                ListRow::Market(i) | ListRow::Member(i) => app.markets[*i].condition_id.clone(),
                ListRow::Event(ms) => app.markets[ms[0]].event_id.clone(),
            })
            .collect()
    }

    #[test]
    fn live_prices_resort_the_list_with_the_cursor_on_its_market() {
        let mut app = app_by_probability(&[("a", "", 0.90), ("b", "", 0.80), ("c", "", 0.70)]);
        app.market_list_state.select(Some(1));
        send(&mut app, AppEvent::ListQuotes(quote("c-yes", 0.94, 0.96)));
        // Priced at once, re-sorted on the next tick.
        assert_eq!(row_ids(&app), ["a", "b", "c"]);
        let t0 = Instant::now();
        app.resort_list_if_due(t0);
        assert_eq!(row_ids(&app), ["c", "a", "b"]);
        assert_eq!(app.selected_row_market().unwrap().condition_id, "b");

        // At most one re-sort per LIST_RESORT_EVERY.
        send(&mut app, AppEvent::ListQuotes(quote("b-yes", 0.98, 0.99)));
        app.resort_list_if_due(t0 + LIST_RESORT_EVERY - Duration::from_millis(1));
        assert_eq!(row_ids(&app), ["c", "a", "b"]);
        app.resort_list_if_due(t0 + LIST_RESORT_EVERY);
        assert_eq!(row_ids(&app), ["b", "c", "a"]);
        assert_eq!(app.market_list_state.selected(), Some(0));
    }

    /// The preview loads once the selection has rested on a row, reads the
    /// book again while it stays, and takes no reply meant for another row.
    #[test]
    fn preview_follows_the_selection_once_it_rests() {
        let mut app = app_by_probability(&[("a", "", 0.90), ("b", "", 0.80)]);
        app.market_list_state.select(Some(0));
        let t0 = Instant::now();
        assert!(app.preview_due(t0).is_none());
        assert!(app.preview.is_none(), "no room for it, so nothing to load");

        app.preview_shown = true;
        assert!(app.preview_due(t0).is_none());
        app.market_list_state.select(Some(1));
        let moved = t0 + PREVIEW_REST;
        assert!(app.preview_due(moved).is_none(), "still scrolling");
        assert!(app
            .preview_due(moved + PREVIEW_REST - Duration::from_millis(1))
            .is_none());
        let asked = moved + PREVIEW_REST;
        let (market, token, first) = app.preview_due(asked).unwrap();
        assert_eq!(
            (market.condition_id.as_str(), token.as_str()),
            ("b", "b-yes")
        );
        assert!(first);
        assert!(app.preview_due(asked).is_none(), "asked already");

        let book = |token: &str| crate::types::OrderBook {
            token_id: token.into(),
            bids: Vec::new(),
            asks: Vec::new(),
        };
        send(
            &mut app,
            AppEvent::PreviewBook("a-yes".into(), Some(book("a-yes"))),
        );
        assert!(
            app.preview.as_ref().unwrap().book.is_none(),
            "a's late reply"
        );
        send(
            &mut app,
            AppEvent::PreviewBook("b-yes".into(), Some(book("b-yes"))),
        );
        assert!(app.preview.as_ref().unwrap().book.is_some());

        let (_, _, first) = app.preview_due(asked + PREVIEW_EVERY).unwrap();
        assert!(!first);

        // Nothing loads for a list that is covered or on another tab.
        let later = asked + PREVIEW_EVERY * 3;
        app.screen_stack.push(Screen::Help);
        assert!(app.preview_due(later).is_none());
        app.screen_stack.pop();
        app.active_tab = Tab::Portfolio;
        assert!(app.preview_due(later).is_none());
    }

    #[test]
    fn no_resort_while_the_selection_is_moving() {
        let mut app = app_by_probability(&[("a", "", 0.90), ("b", "", 0.80), ("c", "", 0.70)]);
        app.market_list_state.select(Some(0));
        send(&mut app, AppEvent::ListQuotes(quote("c-yes", 0.94, 0.96)));
        send(
            &mut app,
            AppEvent::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        );
        let moved = app.list_nav_at.unwrap();
        app.resort_list_if_due(moved + LIST_NAV_QUIET - Duration::from_millis(1));
        assert_eq!(row_ids(&app), ["a", "b", "c"]);
        app.resort_list_if_due(moved + LIST_NAV_QUIET);
        assert_eq!(row_ids(&app), ["c", "a", "b"]);
        assert_eq!(app.selected_row_market().unwrap().condition_id, "b");

        // Other sorts do not depend on the price: nothing to re-sort.
        app.sort_mode = SortMode::Volume;
        send(&mut app, AppEvent::ListQuotes(quote("a-yes", 0.98, 0.99)));
        assert!(!app.list_order_stale);
    }

    #[test]
    fn grouped_resort_keeps_the_event_open_and_the_cursor_on_its_member() {
        let mut app = app_by_probability(&[("s1", "", 0.90), ("e1", "E", 0.85), ("e2", "E", 0.55)]);
        app.group_events = true;
        app.set_event_expanded("E", true);
        assert_eq!(row_ids(&app), ["s1", "E", "e1", "e2"]);
        app.market_list_state.select(Some(3));

        send(&mut app, AppEvent::ListQuotes(quote("e1-yes", 0.97, 0.99)));
        app.resort_list_if_due(Instant::now());
        assert_eq!(row_ids(&app), ["E", "e1", "e2", "s1"]);
        assert_eq!(app.selected_row_market().unwrap().condition_id, "e2");
    }

    #[test]
    fn search_matches_outcome_names_but_not_yes_or_no() {
        let mut app = test_app();
        let mut teams = test_market("0x1", "Who wins the final?", 1000.0);
        teams.outcomes[0].name = "Lakers".into();
        teams.outcomes[1].name = "Celtics".into();
        app.markets = vec![teams, test_market("0x2", "Will it rain?", 500.0)];

        app.search_query = "celtics".into();
        app.rebuild_filter();
        assert_eq!(app.filtered_markets().len(), 1);
        assert_eq!(app.filtered_markets()[0].condition_id, "0x1");

        app.search_query = "yes".into();
        app.rebuild_filter();
        assert!(app.filtered_markets().is_empty());
    }

    #[test]
    fn analytics_error_keeps_the_previous_figures() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = test_app();
        app.analytics_loading = true;
        app.analytics_stats = Some(AnalyticsStats {
            snapshot_rows: 42,
            ..Default::default()
        });

        events::handle_event(
            &mut app,
            AppEvent::AnalyticsError("database is locked".into()),
            Arc::clone(&client),
            &tx,
        );
        assert!(!app.analytics_loading);
        assert_eq!(app.analytics_error.as_deref(), Some("database is locked"));
        assert_eq!(app.analytics_stats.as_ref().unwrap().snapshot_rows, 42);

        events::handle_event(
            &mut app,
            AppEvent::AnalyticsComputed(Box::default()),
            client,
            &tx,
        );
        assert!(app.analytics_error.is_none());
    }

    #[tokio::test]
    async fn analytics_requests_never_overlap() {
        let client = Arc::new(PolyClient::new_test("http://x", "http://x", "http://x"));
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = test_app();
        app.db_path = tempfile::tempdir().unwrap().keep().join("test.db");

        tasks::request_analytics(&mut app, &tx, &client);
        assert!(app.analytics_running && !app.analytics_rerun);

        // A refresh during the run (hourly snapshot, `r`) is queued, not started.
        tasks::request_analytics(&mut app, &tx, &client);
        assert!(app.analytics_running && app.analytics_rerun);

        // When the task ends the queued refresh starts, once.
        events::handle_event(
            &mut app,
            AppEvent::AnalyticsTaskDone,
            Arc::clone(&client),
            &tx,
        );
        assert!(app.analytics_running && !app.analytics_rerun);

        events::handle_event(&mut app, AppEvent::AnalyticsTaskDone, client, &tx);
        assert!(!app.analytics_running);
    }
}
