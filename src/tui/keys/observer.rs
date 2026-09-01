use super::*;

pub(super) fn handle_observer_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => {} // already here
        KeyCode::Char('6') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('7') => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('8') => switch_tab(app, Tab::Engine, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        // `o` — the single live/paper switch. Armed places real exit sells;
        // disarmed paper-logs would-be exits without taking down the read-only
        // observer (spec §9).
        KeyCode::Char('o') => {
            app.observer_disarmed = !app.observer_disarmed;
            if let Some(flag) = &app.observer_disarmed_flag {
                flag.store(app.observer_disarmed, std::sync::atomic::Ordering::Relaxed);
            }
            let msg = if app.observer_disarmed {
                "observer DISARMED — paper only, no real sells"
            } else {
                "observer ARMED — LIVE auto-exit sells will fire"
            };
            app.set_flash(msg);
        }
        KeyCode::Up => {
            app.observer_selected = app.observer_selected.saturating_sub(1);
        }
        KeyCode::Down => {
            let n = app
                .observer_snapshot
                .as_ref()
                .map(|s| s.markets.len())
                .unwrap_or(0);
            if n > 0 {
                app.observer_selected = (app.observer_selected + 1).min(n - 1);
            }
        }
        _ => {}
    }
}

// ── WeatherBot tab key handler ────────────────────────────────────────────────
