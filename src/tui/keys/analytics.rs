use super::*;

pub(super) fn handle_analytics_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Char('s') => {
            app.analytics_panel_collapsed = !app.analytics_panel_collapsed;
        }
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => {} // already here
        KeyCode::Char('5') => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('7') => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('8') => switch_tab(app, Tab::Engine, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('r') => {
            if !app.analytics_loading {
                app.analytics_loading = true;
                tasks::spawn_compute_analytics(
                    app.db_path.clone(),
                    tx.clone(),
                    Arc::clone(&client),
                    app.calibration_hours,
                );
            }
        }
        KeyCode::Char('t') => {
            // Cycle calibration horizon: 3 → 6 → 9 → 12 → 3 hours.
            app.calibration_hours = match app.calibration_hours {
                3 => 6,
                6 => 9,
                9 => 12,
                _ => 3,
            };
            // Trigger a recompute so the chart updates immediately.
            if !app.analytics_loading {
                app.analytics_loading = true;
                tasks::spawn_compute_analytics(
                    app.db_path.clone(),
                    tx.clone(),
                    Arc::clone(&client),
                    app.calibration_hours,
                );
            }
        }
        KeyCode::Char('w') => {
            app.regression_weighted = !app.regression_weighted;
        }
        KeyCode::Char('p') => {
            if !app.snapshot_in_progress {
                app.snapshot_in_progress = true;
                app.snapshot_fetched_so_far = 0;
                tasks::spawn_snapshot_markets(
                    Arc::clone(&client),
                    tx.clone(),
                    app.db_path.clone(),
                    app.known_resolved_ids.clone(),
                );
            }
        }
        KeyCode::Char('c') => {
            let path = app.db_path.display().to_string();
            tasks::copy_to_clipboard(&path);
            app.set_flash("DB path copied to clipboard");
        }
        KeyCode::Char('o') => {
            if let Some(dir) = app.db_path.parent() {
                let dir = dir.to_path_buf();
                tokio::spawn(async move {
                    #[cfg(target_os = "macos")]
                    let _ = tokio::process::Command::new("open").arg(&dir).spawn();
                    #[cfg(target_os = "linux")]
                    let _ = tokio::process::Command::new("xdg-open").arg(&dir).spawn();
                    #[cfg(target_os = "windows")]
                    let _ = tokio::process::Command::new("explorer").arg(&dir).spawn();
                });
                app.set_flash("Opened snapshot folder");
            }
        }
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
