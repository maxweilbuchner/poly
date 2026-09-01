use super::*;

pub(super) fn handle_engine_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    let row_count = app
        .engine_snapshot
        .as_ref()
        .map(|s| s.audit.len())
        .unwrap_or(0);
    // The table renders newest-first, so "down" walks towards older records —
    // i.e. down the stored (oldest-first) index.
    let selected = app.engine_table_state.selected();

    match key.code {
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => switch_tab(app, Tab::Balance, client, tx),
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('7') => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('8') => {} // already here
        KeyCode::Tab => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('q') => {
            app.menu_index = 0;
            app.screen_stack.push(Screen::QuitConfirm);
        }
        KeyCode::Char('?') => {
            app.screen_stack.push(Screen::Help);
        }
        // `r` forces a re-read of the ledger + audit tail (the Tick refresh is
        // on a 5 s timer).
        KeyCode::Char('r') => {
            if !app.engine_loading {
                app.engine_loading = true;
                tasks::spawn_engine_status(tx.clone());
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if row_count > 0 {
                let i = selected.unwrap_or(row_count - 1);
                app.engine_table_state
                    .select(Some((i + 1).min(row_count - 1)));
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if row_count > 0 {
                let i = selected.unwrap_or(row_count - 1);
                app.engine_table_state.select(Some(i.saturating_sub(1)));
            }
        }
        KeyCode::Home => {
            if row_count > 0 {
                app.engine_table_state.select(Some(row_count - 1));
            }
        }
        KeyCode::End => {
            if row_count > 0 {
                app.engine_table_state.select(Some(0));
            }
        }
        _ => {}
    }
}
