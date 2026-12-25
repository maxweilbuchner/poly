use super::*;
use crate::engine::{self, Mode};

pub(super) fn handle_strategies_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Tab => switch_tab(app, Tab::Research, client, tx),
        KeyCode::Down | KeyCode::Char('j') => app.strategies.step(true),
        KeyCode::Up | KeyCode::Char('k') => app.strategies.step(false),
        KeyCode::Char('r') => {
            app.loading = true;
            tasks::spawn_load_strategies(tx.clone(), app.strategies.paths.clone());
            // Read again on the next tick.
            app.strategies.rewards_paid_at = None;
            app.strategies.rewards_counted_at = None;
            app.strategies.exits_at = None;
        }
        KeyCode::Char('m') => cycle_mode(app),
        KeyCode::Char('o') => {
            app.strategies.show_off = !app.strategies.show_off;
            app.strategies.select_visible();
        }
        KeyCode::Char('K') => stop_live(app),
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        _ => {}
    }
}

/// `m` — off → paper → live → off. Only the step to live asks first.
fn cycle_mode(app: &mut App) {
    let Some(report) = app.strategies.selected() else {
        return;
    };
    let id = report.id.clone();
    if report.kind.is_none() {
        app.set_error_flash(format!("{id} is no longer in strategies.toml"));
        return;
    }
    match report.mode {
        Mode::Off => set_mode(app, &id, Mode::Paper),
        Mode::Paper if !app.has_credentials => {
            app.set_error_flash("Live trading needs credentials — run setup from the q menu");
        }
        Mode::Paper => {
            app.strategies.confirm = Some(id);
            app.screen_stack.push(Screen::StrategyLiveConfirm);
        }
        Mode::Live => set_mode(app, &id, Mode::Off),
    }
}

/// Saves the mode and shows it at once; the engine applies it on its next
/// tick.
fn set_mode(app: &mut App, id: &str, mode: Mode) {
    if save_mode(app, id, mode) {
        app.set_flash(format!("{id} is now {}", mode.as_str()));
    }
}

/// `set_mode` without its flash; false (and an error flash) when the mode
/// could not be saved.
fn save_mode(app: &mut App, id: &str, mode: Mode) -> bool {
    if let Err(e) = engine::set_mode(&app.strategies.paths.state, id, mode) {
        app.set_error_flash(format!("Could not save the mode: {e}"));
        return false;
    }
    if let Some(report) = app.strategies.reports.iter_mut().find(|r| r.id == id) {
        report.mode = mode;
    }
    // A strategy turned off leaves the list unless off ones are shown.
    app.strategies.select_visible();
    true
}

/// `K` — every live strategy back to paper, without asking.
fn stop_live(app: &mut App) {
    if let Err(e) = engine::stop_live(&app.strategies.paths.state) {
        app.set_error_flash(format!("Could not stop live trading: {e}"));
        return;
    }
    let mut stopped = Vec::new();
    for report in &mut app.strategies.reports {
        if report.mode == Mode::Live {
            report.mode = Mode::Paper;
            stopped.push(report.id.clone());
        }
    }
    if stopped.is_empty() {
        app.set_flash("No strategy is live");
    } else {
        app.set_flash(format!("Back to paper: {}", stopped.join(", ")));
    }
}

/// The go-live confirmation. `y` always confirms; `Enter` only when the
/// paper trail has nothing against it, so a warning is never confirmed by
/// the key that dismisses most dialogs.
pub(super) fn handle_live_confirm_key(app: &mut App, key: KeyEvent) {
    let clean = app
        .strategies
        .confirming()
        .is_some_and(|r| r.stats.trail_problems().is_empty());
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => confirm_live(app),
        KeyCode::Enter if clean => confirm_live(app),
        KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
            app.strategies.confirm = None;
            app.screen_stack.pop();
        }
        _ => {}
    }
}

fn confirm_live(app: &mut App) {
    app.screen_stack.pop();
    if let Some(id) = app.strategies.confirm.take() {
        set_mode(app, &id, Mode::Live);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::Position;
    use crate::tui::screens::strategies::test_report;
    use crate::tui::state::RewardsPaid;
    use crate::tui::test_app;

    fn test_client() -> Arc<PolyClient> {
        Arc::new(PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ))
    }

    /// The Strategies tab over its own temp folder, with credentials, on
    /// strategies `a` (paper), `b` (off) and `c` (live).
    fn tab() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        app.active_tab = Tab::Strategies;
        app.has_credentials = true;
        app.strategies.paths = engine::EnginePaths::under(dir.path(), dir.path());
        app.strategies.reports = vec![
            test_report("a", Mode::Paper),
            test_report("b", Mode::Off),
            test_report("c", Mode::Live),
        ];
        app.strategies.loaded = true;
        (app, dir)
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

    fn saved(app: &App, id: &str) -> Option<Mode> {
        engine::load_modes(&app.strategies.paths.state)
            .get(id)
            .copied()
    }

    fn mode(app: &App, id: &str) -> Mode {
        app.strategies
            .reports
            .iter()
            .find(|r| r.id == id)
            .unwrap()
            .mode
    }

    /// A trail long enough and profitable: 40 wins of +$1 over 30 days.
    fn sound_trail() -> engine::stats::Stats {
        let now = chrono::Utc::now();
        let opened = (now - chrono::Duration::days(30)).to_rfc3339();
        let positions: Vec<Position> = (0..40)
            .map(|i| Position {
                token_id: format!("t{i}"),
                event_slug: format!("e{i}"),
                label: String::new(),
                cost: 5.0,
                exposure: 0.0,
                opened_at: opened.clone(),
                pnl: Some(1.0),
                closed_at: None,
            })
            .collect();
        engine::stats::compute(&positions, now)
    }

    #[tokio::test]
    async fn m_turns_an_off_strategy_to_paper_at_once() {
        let (mut app, _dir) = tab();
        app.strategies.show_off = true;
        app.strategies.selected = 1;
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(mode(&app, "b"), Mode::Paper);
        assert_eq!(saved(&app, "b"), Some(Mode::Paper));
        assert_eq!(app.screen_stack.len(), 1, "no dialog");
    }

    #[tokio::test]
    async fn o_shows_and_hides_off_strategies_and_arrows_skip_hidden_rows() {
        let (mut app, _dir) = tab();
        // Listed live first: `c`, then `a`; `b` is off.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.strategies.selected().unwrap().id, "a");
        press(&mut app, KeyCode::Up);
        assert_eq!(app.strategies.selected().unwrap().id, "c");
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.strategies.selected().unwrap().id, "b");
        // Hiding them again moves the selection off the hidden row.
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.strategies.selected().unwrap().id, "c");
    }

    #[tokio::test]
    async fn a_strategy_turned_off_leaves_the_list() {
        let (mut app, _dir) = tab();
        app.strategies.selected = 2;
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(mode(&app, "c"), Mode::Off);
        assert_eq!(app.strategies.selected().unwrap().id, "a");
    }

    #[tokio::test]
    async fn m_on_paper_asks_before_going_live() {
        let (mut app, _dir) = tab();
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.current_screen(), Some(&Screen::StrategyLiveConfirm));
        // Nothing changes until the dialog is answered.
        assert_eq!(mode(&app, "a"), Mode::Paper);
        assert_eq!(saved(&app, "a"), None);

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen_stack.len(), 1);
        assert_eq!(app.strategies.confirm, None);
        assert_eq!(mode(&app, "a"), Mode::Paper);
        assert_eq!(saved(&app, "a"), None);
    }

    #[tokio::test]
    async fn a_weak_trail_needs_y_and_ignores_enter() {
        // `a` has no resolved positions: too short.
        let (mut app, _dir) = tab();
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current_screen(), Some(&Screen::StrategyLiveConfirm));
        assert_eq!(mode(&app, "a"), Mode::Paper);

        press(&mut app, KeyCode::Char('y'));
        assert_eq!(app.screen_stack.len(), 1);
        assert_eq!(mode(&app, "a"), Mode::Live);
        assert_eq!(saved(&app, "a"), Some(Mode::Live));
    }

    #[tokio::test]
    async fn a_sound_trail_confirms_with_enter() {
        let (mut app, _dir) = tab();
        app.strategies.reports[0].stats = sound_trail();
        press(&mut app, KeyCode::Char('m'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen_stack.len(), 1);
        assert_eq!(saved(&app, "a"), Some(Mode::Live));
    }

    #[tokio::test]
    async fn going_live_needs_credentials() {
        let (mut app, _dir) = tab();
        app.has_credentials = false;
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.screen_stack.len(), 1, "no dialog");
        assert!(matches!(&app.flash, Some((msg, _, true)) if msg.contains("credentials")));
        assert_eq!(mode(&app, "a"), Mode::Paper);
    }

    #[tokio::test]
    async fn m_takes_a_live_strategy_off_without_asking() {
        let (mut app, _dir) = tab();
        app.strategies.selected = 2;
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.screen_stack.len(), 1);
        assert_eq!(mode(&app, "c"), Mode::Off);
        assert_eq!(saved(&app, "c"), Some(Mode::Off));
    }

    #[tokio::test]
    async fn a_strategy_removed_from_the_config_keeps_its_mode() {
        let (mut app, _dir) = tab();
        app.strategies.reports[0].kind = None;
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.screen_stack.len(), 1);
        assert!(matches!(&app.flash, Some((_, _, true))));
        assert_eq!(saved(&app, "a"), None);
    }

    #[tokio::test]
    async fn shift_k_takes_every_live_strategy_to_paper() {
        let (mut app, _dir) = tab();
        engine::set_mode(&app.strategies.paths.state, "c", Mode::Live).unwrap();
        engine::set_mode(&app.strategies.paths.state, "b", Mode::Off).unwrap();
        press(&mut app, KeyCode::Char('K'));
        assert_eq!(mode(&app, "c"), Mode::Paper);
        assert_eq!(saved(&app, "c"), Some(Mode::Paper));
        // Off stays off.
        assert_eq!(mode(&app, "b"), Mode::Off);
        assert_eq!(saved(&app, "b"), Some(Mode::Off));
        assert!(matches!(&app.flash, Some((msg, _, false)) if msg == "Back to paper: c"));

        press(&mut app, KeyCode::Char('K'));
        assert!(matches!(&app.flash, Some((msg, _, false)) if msg == "No strategy is live"));
    }

    #[tokio::test]
    async fn payouts_once_read_outlast_a_failed_read() {
        let (mut app, _dir) = tab();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let load = |app: &mut App, usd: Option<f64>| {
            let paid = usd.map(|usd| RewardsPaid {
                by_day: [("2026-12-16".parse().unwrap(), usd)].into(),
                read_at: chrono::Utc::now(),
            });
            let event = AppEvent::RewardsPaidLoaded(paid);
            crate::tui::events::handle_event(app, event, test_client(), &tx);
            let s = &app.strategies;
            let read = s
                .rewards_paid
                .as_ref()
                .map(|p| p.by_day.values().sum::<f64>());
            (read, s.rewards_paid_failed)
        };
        assert_eq!(load(&mut app, None), (None, true));
        assert_eq!(load(&mut app, Some(1.04)), (Some(1.04), false));
        assert_eq!(load(&mut app, None), (Some(1.04), true));
        // Nor does a day whose count could not be read lose the last one.
        let day = "2026-12-16".parse().unwrap();
        for counts in [[(day, 0.83)].into(), Default::default()] {
            let event = AppEvent::RewardsCountedLoaded(counts);
            crate::tui::events::handle_event(&mut app, event, test_client(), &tx);
        }
        assert_eq!(app.strategies.earned_on(day, 0.5), (0.83, true));
        // Asked for by hand, they are read again at the next tick.
        app.strategies.rewards_paid_at = Some(std::time::Instant::now());
        app.strategies.rewards_counted_at = Some(std::time::Instant::now());
        press(&mut app, KeyCode::Char('r'));
        assert!(app.strategies.rewards_paid_at.is_none());
        assert!(app.strategies.rewards_counted_at.is_none());
    }

    #[tokio::test]
    async fn selection_is_clamped_and_follows_its_strategy_across_reloads() {
        let (mut app, _dir) = tab();
        for _ in 0..5 {
            press(&mut app, KeyCode::Down);
        }
        assert_eq!(app.strategies.selected, 0);
        for _ in 0..5 {
            press(&mut app, KeyCode::Up);
        }
        assert_eq!(app.strategies.selected, 2);

        // A reload that lists `c` first keeps the selection on `c`.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        crate::tui::events::handle_event(
            &mut app,
            AppEvent::StrategiesLoaded {
                running: true,
                runs_on: None,
                error: None,
                reports: vec![test_report("c", Mode::Live), test_report("a", Mode::Paper)],
            },
            test_client(),
            &tx,
        );
        assert_eq!(app.strategies.selected, 0);
        assert!(app.strategies.running && app.strategies.loaded);

        // The first load selects the first one listed, wherever it stands
        // in the config.
        let (mut app, _dir) = tab();
        let reports = std::mem::take(&mut app.strategies.reports);
        crate::tui::events::handle_event(
            &mut app,
            AppEvent::StrategiesLoaded {
                running: true,
                runs_on: None,
                error: None,
                reports,
            },
            test_client(),
            &tx,
        );
        assert_eq!(app.strategies.selected().unwrap().id, "c");
    }
}
