use super::*;

pub(super) fn handle_balance_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) {
    match key.code {
        KeyCode::Char('1') => switch_tab(app, Tab::Markets, client, tx),
        KeyCode::Char('2') => switch_tab(app, Tab::Positions, client, tx),
        KeyCode::Char('3') => {} // already here
        KeyCode::Char('4') => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('5') => switch_tab(app, Tab::Observer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('7') => switch_tab(app, Tab::WeatherBot, client, tx),
        KeyCode::Char('8') => switch_tab(app, Tab::Engine, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('r') => {
            app.loading = true;
            tasks::spawn_load_balance(client, tx.clone());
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
