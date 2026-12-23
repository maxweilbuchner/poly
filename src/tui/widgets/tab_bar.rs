use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::tui::{theme, App, Screen, Tab};

/// Columns before the first tab, and between two.
const LEFT: usize = 2;
const GAP: usize = 3;

/// The tab drawn at `column` of the bar, its share of the gaps included.
pub fn tab_at(column: usize) -> Option<Tab> {
    let mut x = LEFT;
    for (tab, label) in Tab::ALL {
        let w = label.chars().count() + 2;
        if (x - 1..x + w + 1).contains(&column) {
            return Some(tab);
        }
        x += w + GAP;
    }
    None
}

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let on_bg = |color| Style::default().fg(color).bg(theme::BG);
    let mut spans: Vec<Span> = vec![Span::styled(" ".repeat(LEFT), on_bg(theme::BG))];
    for (i, (tab, label)) in Tab::ALL.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" ".repeat(GAP), on_bg(theme::BG)));
        }
        let (digit, name) = if app.active_tab == tab {
            (
                on_bg(theme::CYAN),
                on_bg(theme::TEXT).add_modifier(Modifier::BOLD),
            )
        } else {
            (on_bg(theme::VERY_DIM), on_bg(theme::DIM))
        };
        spans.push(Span::styled(format!("{} ", i + 1), digit));
        spans.push(Span::styled(label, name));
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
    } else if app.active_tab == Tab::Research {
        spans.push(Span::styled(" › ", on_bg(theme::VERY_DIM)));
        spans.push(Span::styled(app.research_view.label(), on_bg(theme::CYAN)));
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

/// What runs in the background, right of the tabs: the engine, the price
/// feed of what is on screen (the order book on market detail, else the
/// list), the order feed, and the time. What is as it should be is dropped
/// from the right when `room` is short; what is not always shows.
fn ws_indicator_spans(app: &App, room: usize) -> Vec<Span<'static>> {
    let mut states: Vec<(String, Color)> = Vec::new();
    let s = &app.strategies;
    if s.loaded && !s.reports.is_empty() {
        states.push(match &s.runs_on {
            _ if s.running => ("engine".into(), theme::GREEN),
            Some(host) => (format!("engine on {host}"), theme::YELLOW),
            None => ("engine stopped".into(), theme::YELLOW),
        });
    }
    if let Some((label, color)) = book_ws_state(app) {
        states.push((format!("book {label}"), color));
    } else if matches!(app.active_tab, Tab::Markets | Tab::Portfolio) {
        match app.list_ws_connected {
            Some(true) => states.push(("prices".into(), theme::GREEN)),
            Some(false) => states.push(("prices stale".into(), theme::YELLOW)),
            None => {}
        }
    }
    if app.user_ws_connected {
        states.push(("orders".into(), theme::GREEN));
    }

    let clock = chrono::Local::now().format("%H:%M").to_string();
    // Each takes "● ", its text and a gap of two.
    let width = |states: &[(String, Color)]| -> usize {
        states.iter().map(|(t, _)| t.chars().count() + 4).sum()
    };
    let with_clock = width(&states) + clock.len() + 4 <= room;
    while width(&states) + 2 > room {
        let Some(fine) = states.iter().rposition(|(_, c)| *c == theme::GREEN) else {
            break;
        };
        states.remove(fine);
    }
    let mut spans = Vec::new();
    for (text, color) in states {
        spans.push(Span::styled("● ", Style::default().fg(color)));
        let label = if color == theme::GREEN {
            theme::DIM
        } else {
            color
        };
        spans.push(Span::styled(
            format!("{text}  "),
            Style::default().fg(label),
        ));
    }
    if with_clock {
        spans.push(Span::styled(
            format!("{clock}  "),
            Style::default().fg(theme::DIM),
        ));
    }
    spans
}

fn book_ws_state(app: &App) -> Option<(&'static str, Color)> {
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
