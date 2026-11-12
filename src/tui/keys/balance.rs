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
        KeyCode::Char('5') => switch_tab(app, Tab::Viewer, client, tx),
        KeyCode::Char('6') => switch_tab(app, Tab::Strategies, client, tx),
        KeyCode::Tab => switch_tab(app, Tab::Analytics, client, tx),
        KeyCode::Char('r') => {
            app.loading = true;
            tasks::spawn_load_balance(client, tx.clone());
        }
        // t — net-worth chart range: 1d → 1w → 1m → all
        KeyCode::Char('t') => {
            app.net_worth_range = app.net_worth_range.next();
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
