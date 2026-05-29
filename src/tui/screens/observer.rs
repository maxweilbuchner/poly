//! Observer tab — read-only view of the METAR-driven stop-loss observer.
//!
//! Layout: one fixed-width row per watched market plus a dim sub-row with
//! the raw METAR string. Columns are right-aligned for numbers and padded
//! to fixed widths so eyes can scan a column without drift.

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
        Constraint::Length(1), // header bar
        Constraint::Length(1), // column titles
        Constraint::Min(0),    // rows
    ])
    .split(inner);

    render_header(f, chunks[0], app, snapshot.markets.len());
    render_column_titles(f, chunks[1]);
    render_table(f, chunks[2], snapshot.markets.as_slice());
}

fn render_disabled(f: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Observer runtime not started yet.",
                Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Waiting for positions + markets to load — the observer auto-",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "discovers held weather markets on the next Tick after data lands.",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Audit log: $XDG_DATA_HOME/poly/observer_audit.jsonl",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_header(f: &mut Frame, area: Rect, app: &App, market_count: usize) {
    let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    spans.push(Span::styled(
        format!("{} markets", market_count),
        Style::default().fg(theme::DIM),
    ));
    spans.push(Span::raw("  ·  "));
    spans.push(Span::styled(
        "status: ",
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

// ── Column geometry ──────────────────────────────────────────────────────────
// Right edge of each column. Used by the title row and the data rows so the
// alignment can't drift.
const ICAO_W: usize = 5; // "ZGGG "
const LOC_W: usize = 18; // "Guangzhou high    "
const DATE_W: usize = 11; // "2026-05-29 "
const SIDE_W: usize = 4; // "YES " or "NO  "
const BUCKET_W: usize = 8; // "≤23°C   " / "26°C    " / "≥29°C   "
const SIZE_W: usize = 7; // "  5.00 "
const MAX_W: usize = 6; // " 27°C "
const FCST_W: usize = 7; // " 27.5°"
const STATUS_W: usize = 14; // " HARD KILL    "
const AGE_W: usize = 8; // " 17m ago"

fn render_column_titles(f: &mut Frame, area: Rect) {
    let title = |s: &'static str, w: usize| {
        Span::styled(
            format!("{:<w$}", s, w = w),
            Style::default().fg(theme::VERY_DIM),
        )
    };
    let title_r = |s: &'static str, w: usize| {
        Span::styled(
            format!("{:>w$}", s, w = w),
            Style::default().fg(theme::VERY_DIM),
        )
    };
    let line = Line::from(vec![
        Span::raw("  "),
        title("ICAO", ICAO_W),
        title("Location", LOC_W),
        title("Date", DATE_W),
        title("Side", SIDE_W),
        title("Bucket", BUCKET_W),
        title_r("Size", SIZE_W),
        title_r(" Max", MAX_W),
        title_r(" Fcst", FCST_W),
        title("  Status", STATUS_W),
        title_r("Age", AGE_W),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_table(f: &mut Frame, area: Rect, markets: &[WatchedMarketSnapshot]) {
    if markets.is_empty() {
        let p = Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "No held weather markets found.",
                Style::default().fg(theme::DIM),
            ),
        ]));
        f.render_widget(p, area);
        return;
    }

    // Sort: HardKill, SoftAdverse, Safe, Winning — most actionable on top.
    let mut sorted: Vec<&WatchedMarketSnapshot> = markets.iter().collect();
    sorted.sort_by_key(|m| status_priority(&m.status));

    let now = Utc::now();
    let mut items: Vec<ListItem> = Vec::with_capacity(sorted.len() * 2);
    for m in &sorted {
        items.push(ListItem::new(row_main(m, now)));
        items.push(ListItem::new(row_metar(m)));
    }

    let list = List::new(items);
    f.render_widget(list, area);
}

fn status_priority(s: &PositionStatus) -> u8 {
    match s {
        PositionStatus::HardKill => 0,
        PositionStatus::SoftAdverse { .. } => 1,
        PositionStatus::Safe => 2,
        PositionStatus::Winning => 3,
    }
}

fn row_main(m: &WatchedMarketSnapshot, now: chrono::DateTime<Utc>) -> Line<'static> {
    let (city, date) = split_label(&m.label);
    let (side_str, side_color) = match &m.position {
        Some(p) => {
            let s = match p.side {
                crate::observer::PositionSide::Yes => "YES ",
                crate::observer::PositionSide::No => "NO  ",
            };
            (s.to_string(), theme::CYAN)
        }
        None => ("—   ".to_string(), theme::VERY_DIM),
    };

    let bucket_str = m
        .held_bucket_label
        .clone()
        .unwrap_or_else(|| "—".to_string());

    let size_str = match &m.position {
        Some(p) => format!("{:>5.2} ", p.size),
        None => "    —  ".to_string(),
    };

    // Highlight max in red when it has overshot the held bucket (HardKill
    // or Winning), in yellow when in-bucket, otherwise default.
    let (max_str, max_color) = match m.observed_max_c {
        Some(t) => {
            let color = match m.status {
                PositionStatus::HardKill => theme::ERROR,
                PositionStatus::Winning => theme::GREEN,
                _ => theme::TEXT,
            };
            (format!(" {:>2}°C", t), color)
        }
        None => (" —   ".to_string(), theme::VERY_DIM),
    };

    let (fcst_str, fcst_color) = match m.forecast_high_c {
        Some(t) => (format!(" {:>4.1}°", t), theme::DIM),
        None => ("    — ".to_string(), theme::VERY_DIM),
    };

    Line::from(vec![
        Span::raw("  "),
        Span::styled(
            format!("{:<w$}", m.icao, w = ICAO_W),
            Style::default().fg(theme::CYAN),
        ),
        Span::styled(
            format!("{:<w$}", truncate(&city, LOC_W - 1), w = LOC_W),
            Style::default().fg(theme::TEXT),
        ),
        Span::styled(
            format!("{:<w$}", date, w = DATE_W),
            Style::default().fg(theme::DIM),
        ),
        Span::styled(
            format!("{:<w$}", side_str, w = SIDE_W),
            Style::default().fg(side_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:<w$}", bucket_str, w = BUCKET_W),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:>w$}", size_str, w = SIZE_W),
            Style::default().fg(theme::DIM),
        ),
        Span::styled(
            format!("{:>w$}", max_str, w = MAX_W),
            Style::default().fg(max_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:>w$}", fcst_str, w = FCST_W),
            Style::default().fg(fcst_color),
        ),
        status_pill(&m.status),
        Span::styled(
            format!("{:>w$}", freshness_str(m, now), w = AGE_W),
            Style::default().fg(if m.feed_fresh {
                theme::DIM
            } else {
                theme::ERROR
            }),
        ),
    ])
}

fn row_metar(m: &WatchedMarketSnapshot) -> Line<'static> {
    // METAR sub-line: dim raw report under the data row so the operator can
    // sanity-check the temp group without leaving the tab.
    let text = match &m.latest_metar_raw {
        Some(raw) => format!("    ↳ {}", truncate(raw, 180)),
        None => "    ↳ no METAR received yet".to_string(),
    };
    Line::from(Span::styled(
        text,
        Style::default()
            .fg(theme::VERY_DIM)
            .add_modifier(Modifier::ITALIC),
    ))
}

fn status_pill(status: &PositionStatus) -> Span<'static> {
    let (label, fg, bg) = match status {
        PositionStatus::Safe => (" safe         ", theme::TEXT, Color::Reset),
        PositionStatus::Winning => (" winning      ", theme::GREEN, Color::Reset),
        PositionStatus::SoftAdverse { .. } => (" soft adverse ", theme::YELLOW, Color::Reset),
        PositionStatus::HardKill => (" HARD KILL    ", theme::BG, theme::ERROR),
    };
    let mut style = Style::default().fg(fg).add_modifier(Modifier::BOLD);
    if bg != Color::Reset {
        style = style.bg(bg);
    }
    Span::styled(label.to_string(), style)
}

fn freshness_str(m: &WatchedMarketSnapshot, now: chrono::DateTime<Utc>) -> String {
    match m.latest_metar_at {
        None => "—   ".to_string(),
        Some(t) => {
            let age = (now - t).num_seconds().max(0);
            if age < 60 {
                format!("{}s ago", age)
            } else if age < 3600 {
                format!("{}m ago", age / 60)
            } else {
                format!("{}h ago", age / 3600)
            }
        }
    }
}

/// Labels look like `"Guangzhou high · 2026-05-29"`. Split into (city, date).
fn split_label(label: &str) -> (String, String) {
    if let Some((city, date)) = label.split_once(" · ") {
        (city.to_string(), date.to_string())
    } else {
        (label.to_string(), String::new())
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
