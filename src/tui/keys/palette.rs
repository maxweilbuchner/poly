use super::*;

/// Keys of the command palette. Enter closes it and sends the highlighted
/// command's key back through `handle_key`, so a command chosen here takes
/// exactly the path its key takes — confirmations included.
pub(super) fn handle_palette_key(
    app: &mut App,
    key: KeyEvent,
    client: Arc<PolyClient>,
    tx: &UnboundedSender<AppEvent>,
) -> bool {
    let Some(palette) = app.palette.clone() else {
        return false;
    };
    let rows = palette.matches(app);
    let last = rows.len().saturating_sub(1);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let selected = match key.code {
        KeyCode::Esc => {
            app.palette = None;
            return false;
        }
        KeyCode::Char('k') if ctrl => {
            app.palette = None;
            return false;
        }
        KeyCode::Enter => {
            app.palette = None;
            // The rows were just built from the state under the palette, so
            // the key still means what the row says.
            return match rows.get(palette.selected.min(last)) {
                Some(command) => handle_key(app, command.event(), client, tx),
                None => false,
            };
        }
        KeyCode::Down => (palette.selected + 1).min(last),
        KeyCode::Char('n') if ctrl => (palette.selected + 1).min(last),
        KeyCode::Up => palette.selected.min(last).saturating_sub(1),
        KeyCode::Char('p') if ctrl => palette.selected.min(last).saturating_sub(1),
        KeyCode::Backspace => {
            if let Some(p) = &mut app.palette {
                p.query.pop();
            }
            0
        }
        KeyCode::Char(c) if !ctrl => {
            if let Some(p) = &mut app.palette {
                p.query.push(c);
            }
            0
        }
        _ => return false,
    };
    if let Some(p) = &mut app.palette {
        p.selected = selected;
    }
    false
}
