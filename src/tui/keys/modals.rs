use super::*;

// ── Root menu (triggered by q) ────────────────────────────────────────────────

/// Returns the items for the root menu depending on navigation context.
/// Each entry is (label, key_hint, color).
pub fn root_menu_items(app: &App) -> Vec<(&'static str, &'static str, ratatui::style::Color)> {
    let can_go_back = app.screen_stack.len() >= 2
        && matches!(
            app.screen_stack.get(app.screen_stack.len() - 2),
            Some(Screen::MarketDetail) | Some(Screen::OrderEntry)
        );

    let mut items: Vec<(&'static str, &'static str, ratatui::style::Color)> =
        vec![("Quit", "q", theme::RED)];
    if can_go_back {
        items.push(("Back", "h", ratatui::style::Color::Rgb(100, 150, 220)));
    }
    items.push(("Setup", "s", ratatui::style::Color::Rgb(62, 224, 126)));
    items.push(("Help", "?", theme::CYAN));
    items.push(("Cancel", "Esc", ratatui::style::Color::Rgb(140, 140, 165)));
    items
}

fn execute_menu_item(app: &mut App, index: usize) -> bool {
    let items = root_menu_items(app);
    match items.get(index).map(|(label, ..)| *label) {
        Some("Quit") => return true,
        Some("Back") => {
            app.screen_stack.pop(); // remove QuitConfirm
            app.screen_stack.pop(); // go back one real screen
        }
        Some("Setup") => {
            app.screen_stack.pop();
            app.setup_form = screens::setup::SetupForm::default();
            app.screen_stack.push(Screen::Setup);
        }
        Some("Help") => {
            app.screen_stack.pop();
            app.screen_stack.push(Screen::Help);
        }
        Some("Cancel") => {
            app.screen_stack.pop();
        }
        _ => {}
    }
    false
}

pub(super) fn handle_quit_confirm_key(app: &mut App, key: KeyEvent) -> bool {
    let n = root_menu_items(app).len();

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            app.menu_index = (app.menu_index + n - 1) % n;
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.menu_index = (app.menu_index + 1) % n;
        }
        KeyCode::Enter => return execute_menu_item(app, app.menu_index),
        // Direct shortcuts
        KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Char('y') | KeyCode::Char('Y') => {
            return true
        }
        KeyCode::Char('?') => {
            app.screen_stack.pop();
            app.screen_stack.push(Screen::Help);
        }
        KeyCode::Char('s') => {
            app.screen_stack.pop();
            app.setup_form = screens::setup::SetupForm::default();
            app.screen_stack.push(Screen::Setup);
        }
        KeyCode::Char('h') => {
            // Back — only acts if Back item is present
            if root_menu_items(app).iter().any(|(l, ..)| *l == "Back") {
                app.screen_stack.pop();
                app.screen_stack.pop();
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            app.screen_stack.pop();
        }
        _ => {}
    }
    false
}

// ── Setup wizard key handler ─────────────────────────────────────────────────

pub(super) fn handle_setup_key(app: &mut App, key: KeyEvent) -> bool {
    use screens::setup::SetupStep;

    match key.code {
        KeyCode::Esc => {
            app.screen_stack.pop();
            app.setup_form = screens::setup::SetupForm::default();
        }
        KeyCode::Enter => {
            let done = app.setup_form.advance();
            if done {
                match app.setup_form.save() {
                    Ok(path) => {
                        app.screen_stack.pop();
                        app.set_flash(format!(
                            "Config saved to {}. Restart poly to apply.",
                            path.display()
                        ));
                        app.setup_complete = true;
                    }
                    Err(e) => {
                        app.setup_form.error = Some(format!("Failed to save: {}", e));
                    }
                }
            }
        }
        KeyCode::BackTab => {
            app.setup_form.go_back();
        }
        KeyCode::Backspace => {
            if app.setup_form.current_input().is_empty()
                && app.setup_form.step != SetupStep::PrivateKey
            {
                app.setup_form.go_back();
            } else {
                app.setup_form.backspace();
            }
        }
        KeyCode::Char(c) => {
            if app.setup_form.step != SetupStep::Confirm {
                app.setup_form.push_char(c);
            }
        }
        _ => {}
    }
    false
}

// ── Help overlay key handler ──────────────────────────────────────────────────

/// Rows `PgUp`/`PgDn` move the help overlay by.
const HELP_PAGE: u16 = 10;

/// Keys of the help overlay. Scrolling past the end is clamped when the
/// overlay renders, which knows how many rows fit.
pub(super) fn handle_help_key(app: &mut App, key: KeyEvent) -> bool {
    match key.code {
        KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => {
            app.screen_stack.pop();
            app.help_scroll = 0;
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.help_scroll = app.help_scroll.saturating_sub(1);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.help_scroll = app.help_scroll.saturating_add(1);
        }
        KeyCode::PageUp => {
            app.help_scroll = app.help_scroll.saturating_sub(HELP_PAGE);
        }
        KeyCode::PageDown => {
            app.help_scroll = app.help_scroll.saturating_add(HELP_PAGE);
        }
        _ => {}
    }
    false
}

// ── Mouse handler ─────────────────────────────────────────────────────────────
