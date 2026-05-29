//! Observer tab — read-only view of the METAR-driven stop-loss observer.
//!
//! Each row is one configured market: ICAO + label, current `observed_max`,
//! the latest METAR (raw, with timestamp), the position (if mapped — PR 3
//! wires the live join), the classification status as a colour-coded pill,
//! and a freshness chip showing how long since the last successful poll.
//!
//! No keys mutate anything except `o` (kill-switch toggle) — the executor
//! lands in PR 3.

use chrono::Utc;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
    Frame,
};

use crate::observer::signal::PositionStatus;
use crate::observer::state::WatchedMarketSnapshot;
use crate::tui::{theme, App};

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered()
        .title(Span::styled(
            " Observer ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(snapshot) = &app.observer_snapshot else {
        render_disabled(f, inner);
        return;
    };

    let chunks = Layout::vertical([
        Constraint::Length(1), // header
        Constraint::Min(0),    // table
    ])
    .split(inner);

    render_header(f, chunks[0], app, snapshot.markets.len());
    render_table(f, chunks[1], snapshot.markets.as_slice());
}

fn render_disabled(f: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Observer runtime not started.",
                Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Create ~/.config/poly/observer.toml (spec §5) and re-launch with ",
                Style::default().fg(theme::VERY_DIM),
            ),
            Span::styled("`poly --observer`", Style::default().fg(theme::CYAN)),
            Span::styled(" to enable.", Style::default().fg(theme::VERY_DIM)),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "The runtime polls METAR every 60s per configured market and",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "writes classifications to $XDG_DATA_HOME/poly/observer_audit.jsonl.",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_header(f: &mut Frame, area: Rect, app: &App, market_count: usize) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        format!("{} markets", market_count),
        Style::default().fg(theme::DIM),
    ));
    spans.push(Span::raw("  ·  "));
    spans.push(Span::styled(
        "armed status: ",
        Style::default().fg(theme::VERY_DIM),
    ));
    spans.push(Span::styled(
        if app.observer_disarmed {
            "DISARMED"
        } else {
            "armed"
        }
        .to_string(),
        Style::default()
            .fg(if app.observer_disarmed {
                theme::ERROR
            } else {
                theme::GREEN
            })
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw("  ·  "));
    spans.push(Span::styled("press ", Style::default().fg(theme::VERY_DIM)));
    spans.push(Span::styled(
        "o",
        Style::default()
            .fg(theme::CYAN)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        " to toggle kill-switch",
        Style::default().fg(theme::VERY_DIM),
    ));
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_table(f: &mut Frame, area: Rect, markets: &[WatchedMarketSnapshot]) {
    if markets.is_empty() {
        let p = Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "No markets in observer.toml.",
                Style::default().fg(theme::DIM),
            ),
        ]));
        f.render_widget(p, area);
        return;
    }

    let now = Utc::now();
    let items: Vec<ListItem> = markets
        .iter()
        .map(|m| {
            let mut spans: Vec<Span<'static>> = Vec::new();
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                format!("{:>5} ", m.icao),
                Style::default().fg(theme::CYAN),
            ));
            spans.push(Span::styled(
                format!("{:<28} ", truncate(&m.label, 28)),
                Style::default().fg(theme::TEXT),
            ));
            // Position chip — side + bucket index + size — so you can see
            // the live portfolio join at a glance.
            let pos_str = match &m.position {
                Some(p) => {
                    let side = match p.side {
                        crate::observer::PositionSide::Yes => "YES",
                        crate::observer::PositionSide::No => "NO",
                    };
                    format!("{} b{} {:>5.2} ", side, p.bucket_index, p.size)
                }
                None => "  (no position)    ".to_string(),
            };
            let pos_color = if m.position.is_some() {
                theme::CYAN
            } else {
                theme::VERY_DIM
            };
            spans.push(Span::styled(pos_str, Style::default().fg(pos_color)));
            spans.push(Span::styled("max ", Style::default().fg(theme::VERY_DIM)));
            spans.push(Span::styled(
                match m.observed_max_c {
                    Some(t) => format!("{:>3}°C ", t),
                    None => "  —°C ".to_string(),
                },
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled("fcst ", Style::default().fg(theme::VERY_DIM)));
            spans.push(Span::styled(
                match m.forecast_high_c {
                    Some(t) => format!("{:>4.1}°C ", t),
                    None => "   —    ".to_string(),
                },
                Style::default().fg(theme::DIM),
            ));
            spans.push(status_pill(&m.status));
            spans.push(Span::raw("  "));
            spans.push(freshness_chip(m, now));
            Line::from(spans)
        })
        .map(ListItem::new)
        .collect();

    // METAR detail under each row would clutter the list view; the latest raw
    // METAR is reported in the audit log, and a detail panel can follow in
    // PR 3 alongside the executor.
    let list = List::new(items);
    f.render_widget(list, area);
}

fn status_pill(status: &PositionStatus) -> Span<'static> {
    let (label, fg, bg) = match status {
        PositionStatus::Safe => ("safe", theme::TEXT, Color::Reset),
        PositionStatus::Winning => ("winning", theme::GREEN, Color::Reset),
        PositionStatus::SoftAdverse { .. } => ("soft adverse", theme::YELLOW, Color::Reset),
        PositionStatus::HardKill => ("HARD KILL", theme::BG, theme::ERROR),
    };
    let mut style = Style::default().fg(fg).add_modifier(Modifier::BOLD);
    if bg != Color::Reset {
        style = style.bg(bg);
    }
    Span::styled(format!(" {} ", label), style)
}

fn freshness_chip(m: &WatchedMarketSnapshot, now: chrono::DateTime<Utc>) -> Span<'static> {
    match m.latest_metar_at {
        None => Span::styled(
            "no METAR yet".to_string(),
            Style::default().fg(theme::VERY_DIM),
        ),
        Some(t) => {
            let age = (now - t).num_seconds().max(0);
            let label = if age < 60 {
                format!("METAR {}s ago", age)
            } else if age < 3600 {
                format!("METAR {}m ago", age / 60)
            } else {
                format!("METAR {}h ago", age / 3600)
            };
            let color = if m.feed_fresh {
                theme::DIM
            } else {
                theme::ERROR
            };
            Span::styled(label, Style::default().fg(color))
        }
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut)
    }
}
