use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::tui::{theme, App, Screen, Tab};

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let tabs = [
        (Tab::Markets, "1 Markets"),
        (Tab::Positions, "2 Positions"),
        (Tab::Balance, "3 Balance"),
        (Tab::Analytics, "4 Analytics"),
        (Tab::Viewer, "5 Viewer"),
        (Tab::Strategies, "6 Strategies"),
    ];

    let mut spans: Vec<Span> = Vec::new();
    spans.push(Span::styled(" ", Style::default().bg(theme::BG)));

    for (i, (tab, label)) in tabs.iter().enumerate() {
        let is_active = &app.active_tab == tab;
        let style = if is_active {
            Style::default()
                .fg(theme::CYAN)
                .bg(theme::BG)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::VERY_DIM).bg(theme::BG)
        };
        spans.push(Span::styled(format!(" {} ", label), style));
        if i < tabs.len() - 1 {
            spans.push(Span::styled(
                "│",
                Style::default().fg(theme::BORDER).bg(theme::BG),
            ));
        }
    }

    // Breadcrumb: only annotate the order-entry overlay; the question itself
    // is already rendered in the detail header, so duplicating it here is noise.
    if matches!(
        app.current_screen(),
        Some(Screen::OrderEntry) | Some(Screen::OrderConfirm)
    ) {
        spans.push(Span::styled(
            "  ›  ",
            Style::default().fg(theme::VERY_DIM).bg(theme::BG),
        ));
        spans.push(Span::styled(
            "Order",
            Style::default().fg(theme::CYAN).bg(theme::BG),
        ));
    }

    let width = |spans: &[Span]| {
        spans
            .iter()
            .map(|s| s.content.chars().count())
            .sum::<usize>()
    };
    let room = (area.width as usize).saturating_sub(width(&spans));
    let right_spans = ws_indicator_spans(app, room);
    let right_w = width(&right_spans) as u16;

    let chunks = Layout::horizontal([Constraint::Min(0), Constraint::Length(right_w)]).split(area);

    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme::BG)),
        chunks[0],
    );
    f.render_widget(
        Paragraph::new(Line::from(right_spans))
            .style(Style::default().bg(theme::BG))
            .alignment(ratatui::layout::Alignment::Right),
        chunks[1],
    );
}

/// Per-channel WS state: only show what's actually connected/active.
/// - book WS is meaningful only when an order book is loaded (a detail is open
///   or we just left one). Green when fresh, yellow when stale (falling back
///   to HTTP polling), red when never received an update.
/// - list feed carries live top of book for the Markets and Positions rows;
///   shown on those tabs unless the book indicator is up. Yellow "stale" when
///   it is down and list prices are from the last reload. "live" is the
///   expected state, so it is dropped when `room` is too narrow for it.
/// - user WS feeds order/balance updates and is meaningful whenever creds exist.
fn ws_indicator_spans(app: &App, room: usize) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();

    let book_state = book_ws_state(app);
    if let Some((label, color)) = book_state {
        spans.push(Span::styled(
            format!(" ● book {} ", label),
            Style::default().fg(color).bg(theme::BG),
        ));
    }

    if app.user_ws_connected {
        spans.push(Span::styled(
            " ● user live ",
            Style::default().fg(theme::GREEN).bg(theme::BG),
        ));
    }

    if book_state.is_none() && matches!(app.active_tab, Tab::Markets | Tab::Positions) {
        const LIVE: &str = " ● list live ";
        let used = 1 + spans
            .iter()
            .map(|s| s.content.chars().count())
            .sum::<usize>();
        let span = match app.list_ws_connected {
            Some(true) if used + LIVE.chars().count() <= room => Some((LIVE, theme::GREEN)),
            Some(false) => Some((" ● list stale ", theme::YELLOW)),
            _ => None,
        };
        if let Some((text, color)) = span {
            spans.insert(
                0,
                Span::styled(text, Style::default().fg(color).bg(theme::BG)),
            );
        }
    }

    if !spans.is_empty() {
        spans.insert(0, Span::styled(" ", Style::default().bg(theme::BG)));
    }
    spans
}

fn book_ws_state(app: &App) -> Option<(&'static str, ratatui::style::Color)> {
    // Only meaningful while the book WS task is active.
    app.ws_cancel.as_ref()?;
    match app.order_book_updated_at {
        None => Some(("…", theme::YELLOW)),
        Some(t) => {
            let secs = t.elapsed().as_secs();
            if secs < 15 {
                Some(("live", theme::GREEN))
            } else {
                Some(("polling", theme::YELLOW))
            }
        }
    }
}
