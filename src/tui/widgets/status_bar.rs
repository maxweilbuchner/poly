use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::tui::{theme, App, ResearchView, Screen, Tab};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    // Check flash expiry and clear if needed.
    if let Some((_, t, is_err)) = &app.flash {
        let ttl = if *is_err { 5 } else { 3 };
        if t.elapsed() >= std::time::Duration::from_secs(ttl) {
            app.flash = None;
        }
    }

    let spinner_chars = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let spin = spinner_chars[(app.tick / 2) as usize % spinner_chars.len()];

    // Flash: give the full row (minus version) to the message so it's never clipped.
    if let Some((msg, _, is_err)) = &app.flash {
        let chunks = Layout::horizontal([Constraint::Min(0), Constraint::Length(16)]).split(area);

        let color = if *is_err { theme::ERROR } else { theme::YELLOW };
        let left = Paragraph::new(Line::from(vec![
            Span::raw(" "),
            Span::styled(msg.clone(), Style::default().fg(color).bg(theme::BG)),
        ]))
        .style(Style::default().bg(theme::BG));
        f.render_widget(left, chunks[0]);

        render_version(f, chunks[1], app.user_ws_connected);
        return;
    }

    // Build spinner label (if any). Tab-specific labels tell users what's actually
    // being fetched instead of a generic "fetching…" that lingers without context.
    let spinner_label: Option<String> = if app.loading {
        // Detail opened over any tab: what loads is the market, not the tab.
        let over_detail = app.screen_stack.contains(&Screen::MarketDetail);
        let what = match app.active_tab {
            _ if over_detail => "market",
            Tab::Markets => "markets",
            Tab::Portfolio => "portfolio",
            Tab::Strategies => "strategies",
            Tab::Research => "wallet",
        };
        Some(format!(" {} loading {}…  ", spin, what))
    } else if app.markets_loading_more {
        Some(format!(" {} more markets…  ", spin))
    } else {
        None
    };

    let spin_w = spinner_label
        .as_ref()
        .map(|s| s.chars().count() as u16)
        .unwrap_or(0);

    // Auth warning column — shown persistently whenever credentials were probed and rejected.
    const AUTH_WARN_W: u16 = 20; // " ⚠ creds invalid  " — fixed width keeps layout stable
    let auth_warn = app.auth_warning.as_ref().map(|_| " ⚠ creds invalid  ");

    match (spin_w > 0, auth_warn) {
        (true, Some(aw)) => {
            // Four-column: key hints | spinner | auth warn | version
            let chunks = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(spin_w),
                Constraint::Length(AUTH_WARN_W),
                Constraint::Length(16),
            ])
            .split(area);
            f.render_widget(
                Paragraph::new(Line::from(hints_that_fit(app, chunks[0].width)))
                    .style(Style::default().bg(theme::BG)),
                chunks[0],
            );
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    spinner_label.clone().unwrap_or_default(),
                    Style::default().fg(theme::VERY_DIM).bg(theme::BG),
                )]))
                .style(Style::default().bg(theme::BG)),
                chunks[1],
            );
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    aw,
                    Style::default().fg(theme::ERROR).bg(theme::BG),
                )]))
                .style(Style::default().bg(theme::BG)),
                chunks[2],
            );
            render_version(f, chunks[3], app.user_ws_connected);
        }
        (true, None) => {
            // Three-column: key hints | spinner | version
            let chunks = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(spin_w),
                Constraint::Length(16),
            ])
            .split(area);
            f.render_widget(
                Paragraph::new(Line::from(hints_that_fit(app, chunks[0].width)))
                    .style(Style::default().bg(theme::BG)),
                chunks[0],
            );
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    spinner_label.unwrap_or_default(),
                    Style::default().fg(theme::VERY_DIM).bg(theme::BG),
                )]))
                .style(Style::default().bg(theme::BG)),
                chunks[1],
            );
            render_version(f, chunks[2], app.user_ws_connected);
        }
        (false, Some(aw)) => {
            // Three-column: key hints | auth warn | version
            let chunks = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(AUTH_WARN_W),
                Constraint::Length(16),
            ])
            .split(area);
            f.render_widget(
                Paragraph::new(Line::from(hints_that_fit(app, chunks[0].width)))
                    .style(Style::default().bg(theme::BG)),
                chunks[0],
            );
            f.render_widget(
                Paragraph::new(Line::from(vec![Span::styled(
                    aw,
                    Style::default().fg(theme::ERROR).bg(theme::BG),
                )]))
                .style(Style::default().bg(theme::BG)),
                chunks[1],
            );
            render_version(f, chunks[2], app.user_ws_connected);
        }
        (false, None) => {
            // Two-column: key hints | version
            let chunks =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(16)]).split(area);
            f.render_widget(
                Paragraph::new(Line::from(hints_that_fit(app, chunks[0].width)))
                    .style(Style::default().bg(theme::BG)),
                chunks[0],
            );
            render_version(f, chunks[1], app.user_ws_connected);
        }
    }
}

/// The key hints up to the last one there is room for as a whole.
fn hints_that_fit(app: &App, width: u16) -> Vec<Span<'static>> {
    let mut spans = key_hint_spans(app);
    let mut used = 0;
    for i in 0..spans.len() {
        let key = spans[i].content.chars().count();
        let action = spans
            .get(i + 1)
            .map_or(0, |s| s.content.trim_end().chars().count());
        let is_key = spans[i].style.fg == Some(theme::CYAN);
        if is_key && used + key + action > width as usize {
            spans.truncate(i);
            break;
        }
        used += key;
    }
    spans
}

fn render_version(f: &mut Frame, area: Rect, _ws_connected: bool) {
    // WS state is now shown in the tab bar; this row keeps just the version.
    let spans = vec![Span::styled(
        concat!("poly v", env!("CARGO_PKG_VERSION"), " "),
        Style::default().fg(theme::VERY_DIM).bg(theme::BG),
    )];
    let v = Paragraph::new(Line::from(spans))
        .style(Style::default().bg(theme::BG))
        .alignment(ratatui::layout::Alignment::Right);
    f.render_widget(v, area);
}

/// Push a styled key+action pair onto a span vec.
/// key is rendered in CYAN; action is rendered in DIM followed by two spaces.
fn push_hint(spans: &mut Vec<Span<'static>>, key: &'static str, action: &'static str) {
    spans.push(Span::styled(key, Style::default().fg(theme::CYAN)));
    spans.push(Span::styled(
        format!(" {}  ", action),
        Style::default().fg(theme::DIM),
    ));
}

pub(crate) fn key_hint_spans(app: &App) -> Vec<Span<'static>> {
    let mut s: Vec<Span<'static>> = vec![Span::raw(" ")];

    if app.palette.is_some() {
        push_hint(&mut s, "↑↓", "select");
        push_hint(&mut s, "Enter", "run");
        push_hint(&mut s, "Esc", "close");
        return s;
    }

    // Modal overlays take priority regardless of active tab.
    match app.current_screen() {
        Some(Screen::OrderEntry) => {
            // Kept short so Enter and Esc still fit at 80 columns; the
            // dry-run toggle is labelled on the form itself.
            push_hint(&mut s, "Space", "type");
            push_hint(&mut s, "↑↓[]", "price");
            push_hint(&mut s, "m", "max");
            push_hint(&mut s, "Enter", "submit");
            push_hint(&mut s, "Esc", "cancel");
            return s;
        }
        Some(Screen::OrderConfirm) => {
            push_hint(&mut s, "y", "confirm");
            push_hint(&mut s, "Esc", "back to form");
            return s;
        }
        Some(Screen::CloseConfirm) => {
            push_hint(&mut s, "y", "confirm");
            push_hint(&mut s, "r", "retry price");
            push_hint(&mut s, "Esc", "cancel");
            return s;
        }
        Some(Screen::CancelOrderConfirm) => {
            push_hint(&mut s, "y", "cancel order");
            push_hint(&mut s, "Esc", "abort");
            return s;
        }
        Some(Screen::CancelAllConfirm) => {
            push_hint(&mut s, "y", "cancel all");
            push_hint(&mut s, "Esc", "abort");
            return s;
        }
        Some(Screen::RedeemConfirm) | Some(Screen::RedeemAllConfirm) => {
            push_hint(&mut s, "y", "confirm redeem");
            push_hint(&mut s, "Esc", "cancel");
            return s;
        }
        Some(Screen::AmendPicker) => {
            push_hint(&mut s, "↑↓", "select");
            push_hint(&mut s, "Enter", "amend");
            push_hint(&mut s, "Esc", "cancel");
            return s;
        }
        Some(Screen::QuitConfirm) => {
            push_hint(&mut s, "y", "quit");
            push_hint(&mut s, "Esc", "cancel");
            return s;
        }
        Some(Screen::Setup) => {
            push_hint(&mut s, "Enter", "next");
            push_hint(&mut s, "Esc", "cancel");
            return s;
        }
        Some(Screen::Help) => {
            push_hint(&mut s, "↑↓", "scroll");
            push_hint(&mut s, "Esc", "close");
            push_hint(&mut s, ":", "commands");
            return s;
        }
        Some(Screen::Alerts) => {
            push_hint(&mut s, "↑↓", "select");
            push_hint(&mut s, "d", "delete");
            push_hint(&mut s, "Enter", "open");
            push_hint(&mut s, "Esc", "close");
            push_hint(&mut s, ":", "commands");
            return s;
        }
        Some(Screen::MarketDetail | Screen::MarketList) if app.alert_prompt_shown() => {
            push_hint(&mut s, "Esc", "cancel");
            push_hint(&mut s, "Enter", "save");
            return s;
        }
        Some(Screen::MarketRules) => {
            push_hint(&mut s, "↑↓", "scroll");
            push_hint(&mut s, "PgUp/PgDn", "page");
            push_hint(&mut s, "Esc", "close");
            push_hint(&mut s, ":", "commands");
            return s;
        }
        // Detail can be pushed from any tab; its hints don't depend on which.
        Some(Screen::MarketDetail) => {
            // Kept to what fits at 80 columns; copy, refresh, select
            // mode and Esc are on the help screen.
            push_hint(&mut s, "←→", "outcome");
            push_hint(&mut s, "t", "range");
            push_hint(&mut s, "b", "buy");
            push_hint(&mut s, "s", "sell");
            push_hint(&mut s, "e", "rules");
            push_hint(&mut s, "o", "open");
            push_hint(&mut s, "?", "help");
            return s;
        }
        _ => {}
    }

    match app.active_tab {
        Tab::Markets => {
            if app.filter_prompt.is_some() {
                push_hint(&mut s, "Esc", "cancel");
                push_hint(&mut s, "Enter", "apply");
            } else if app.search_mode {
                push_hint(&mut s, "Esc", "cancel");
                push_hint(&mut s, "Enter", "search Polymarket");
            } else {
                // The first seven fit beside the version at 80 columns.
                push_hint(&mut s, "↑↓", "select");
                push_hint(&mut s, "s", "sort");
                push_hint(&mut s, "d", "ends");
                push_hint(&mut s, "p", "price");
                push_hint(&mut s, "v", "volume");
                push_hint(&mut s, "b", "buy");
                push_hint(&mut s, "?", "help");
                push_hint(&mut s, "c", "category");
                push_hint(&mut s, "g", "by event");
                push_hint(&mut s, "*", "star");
                push_hint(&mut s, "w", "starred");
                push_hint(&mut s, "q", "menu");
                push_hint(&mut s, ":", "commands");
            }
        }
        Tab::Portfolio => {
            // Kept to what fits beside the version at 80 columns; the rest
            // (↑↓, A, Tab, r, q) is on the help screen.
            let h_label = if app.positions_show_history {
                "orders"
            } else {
                "history"
            };
            if !app.positions_focus_orders {
                push_hint(&mut s, "b/s", "trade");
                push_hint(&mut s, "x", "close");
                push_hint(&mut s, "R", "redeem");
                push_hint(&mut s, "l", "settled");
                push_hint(&mut s, "h", h_label);
            } else if app.positions_show_history {
                push_hint(&mut s, "↑↓", "scroll");
                push_hint(&mut s, "h", h_label);
                push_hint(&mut s, "Tab", "positions");
                push_hint(&mut s, "r", "refresh");
            } else {
                push_hint(&mut s, "e", "amend");
                push_hint(&mut s, "c/C", "cancel/all");
                push_hint(&mut s, "h", h_label);
                push_hint(&mut s, "Tab", "positions");
            }
            push_hint(&mut s, "?", "help");
            // Past the edge at 80 columns, where the row is full.
            push_hint(&mut s, "t", "range");
            push_hint(&mut s, ":", "commands");
        }
        Tab::Research if app.research_view == ResearchView::Snapshots => {
            push_hint(&mut s, "Tab", "wallets");
            push_hint(&mut s, "r", "recompute");
            push_hint(&mut s, "p", "snapshot");
            push_hint(&mut s, "q", "menu");
            push_hint(&mut s, ":", "commands");
        }
        Tab::Research => {
            if app.viewer_address_editing {
                push_hint(&mut s, "Enter", "submit");
                push_hint(&mut s, "Esc", "cancel");
            } else {
                push_hint(&mut s, "/", "address");
                push_hint(&mut s, "Tab", "snapshots");
                if app.viewer_address.is_some() {
                    push_hint(&mut s, "↑↓", "navigate");
                    push_hint(&mut s, "Enter", "open");
                    push_hint(&mut s, "r", "refresh");
                } else {
                    // With an address the row is full at 80 columns.
                    push_hint(&mut s, ":", "commands");
                }
                push_hint(&mut s, "q", "menu");
            }
        }
        Tab::Strategies => {
            push_hint(&mut s, "↑↓", "navigate");
            push_hint(&mut s, "m", "mode");
            push_hint(&mut s, "K", "stop live");
            push_hint(
                &mut s,
                "o",
                if app.strategies.show_off {
                    "hide off"
                } else {
                    "show off"
                },
            );
            // `r` stays in help: the tab re-reads the engine every 5s.
            push_hint(&mut s, "q", "menu");
            push_hint(&mut s, ":", "commands");
        }
    }

    s
}
