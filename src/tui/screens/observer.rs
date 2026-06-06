//! Observer tab — read-only view of the METAR-driven stop-loss observer.
//!
//! Layout: one row per watched market plus a dim sub-row with the raw METAR
//! string. Every column is a fixed width except Location, which flexes with
//! the terminal up to `LOC_MAX`. The columns are left-packed — slack beyond the
//! capped table becomes right margin rather than a void inside each row — so
//! Age stays adjacent to Status no matter how wide the terminal gets. Numbers
//! are right-aligned so eyes can scan a column without drift.

use chrono::Utc;
use ratatui::{
    layout::{Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::observer::signal::PositionStatus;
use crate::observer::state::WatchedMarketSnapshot;
use crate::tui::{theme, App};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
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
    let new_scroll = render_table(
        f,
        chunks[2],
        snapshot.markets.as_slice(),
        app.observer_selected,
        app.observer_scroll,
    );
    app.observer_scroll = new_scroll;
}

// ── Responsive column geometry ────────────────────────────────────────────────
// Every column except Location is fixed-width. Location absorbs the slack up to
// `LOC_MAX`; anything beyond a full-width Location is left as right margin so
// the table never stretches a row into a void. Age trails Status by a fixed gap.
const LOC_MIN: usize = 14;
const LOC_MAX: usize = 40;

/// `(location_width, metar_width)` for a given inner width.
fn flexible_widths(width: u16) -> (usize, usize) {
    const FIXED: usize = 2
        + ICAO_W
        + DATE_W
        + SIDE_W
        + BUCKET_W
        + SIZE_W
        + MAX_W
        + FCST_W
        + STATUS_W
        + AGE_GAP
        + AGE_W;
    let total = width as usize;
    let avail = total.saturating_sub(FIXED);
    let loc = avail.clamp(LOC_MIN, LOC_MAX);
    // METAR sub-line spans the full width less the "    ↳ " indent.
    let metar = total.saturating_sub(6).max(8);
    (loc, metar)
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
// Fixed widths for every column except Location (which flexes — see
// `flexible_widths`). Shared by the title row and the data rows so the
// alignment can't drift.
const ICAO_W: usize = 5; // "ZGGG "
const DATE_W: usize = 11; // "2026-05-29 "
const SIDE_W: usize = 5; // "YES  " or "NO   " (trailing gap before Bucket)
const BUCKET_W: usize = 8; // "≤23°C   " / "26°C    " / "≥29°C   "
const SIZE_W: usize = 7; // "  5.00 "
const MAX_W: usize = 6; // " 27°C "
const FCST_W: usize = 7; // " 27.5°"
const STATUS_W: usize = 14; // "● HARD KILL   "
const AGE_W: usize = 8; // " 17m ago"
const AGE_GAP: usize = 2; // fixed gap between Status and the Age column

fn render_column_titles(f: &mut Frame, area: Rect) {
    let (loc_w, _) = flexible_widths(area.width);
    let title = |s: &str, w: usize| {
        Span::styled(
            format!("{:<w$}", s, w = w),
            Style::default().fg(theme::VERY_DIM),
        )
    };
    let title_r = |s: &str, w: usize| {
        Span::styled(
            format!("{:>w$}", s, w = w),
            Style::default().fg(theme::VERY_DIM),
        )
    };
    let line = Line::from(vec![
        Span::raw("  "),
        title("ICAO", ICAO_W),
        title("Location", loc_w),
        title("Date", DATE_W),
        title("Side", SIDE_W),
        title("Bucket", BUCKET_W),
        title_r("Size", SIZE_W),
        title_r("Max", MAX_W),
        title_r("Fcst", FCST_W),
        title("  Status", STATUS_W),
        Span::raw(" ".repeat(AGE_GAP)),
        title_r("Age", AGE_W),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

/// Renders the table windowed to `area`, keeping the selected market visible,
/// and returns the (clamped) scroll offset to persist. The wheel/arrows move
/// `selected`; the viewport follows it here so the list scrolls in place
/// instead of letting the selection wander off-screen.
fn render_table(
    f: &mut Frame,
    area: Rect,
    markets: &[WatchedMarketSnapshot],
    selected: usize,
    scroll: usize,
) -> usize {
    if markets.is_empty() {
        let p = Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "No held weather markets found.",
                Style::default().fg(theme::DIM),
            ),
        ]));
        f.render_widget(p, area);
        return 0;
    }

    // Sort: HardKill, SoftAdverse, Safe, Winning — most actionable on top.
    let mut sorted: Vec<&WatchedMarketSnapshot> = markets.iter().collect();
    sorted.sort_by_key(|m| status_priority(&m.status));

    let (loc_w, metar_w) = flexible_widths(area.width);
    let now = Utc::now();

    let total = sorted.len();
    // Each market spans two lines (main row + METAR sub-row), so the viewport
    // is measured in whole markets to never split a pair across the edge.
    let cap = (area.height as usize / 2).max(1);
    let selected = selected.min(total.saturating_sub(1));
    let offset = viewport_offset(total, cap, selected, scroll);

    let end = (offset + cap).min(total);
    let mut items: Vec<ListItem> = Vec::with_capacity((end - offset) * 2);
    for (i, m) in sorted[offset..end].iter().enumerate() {
        let mut main = row_main(m, now, loc_w);
        if offset + i == selected {
            main.spans[0] = Span::styled(
                "▸ ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            );
        }
        items.push(ListItem::new(main));
        items.push(ListItem::new(row_metar(m, metar_w)));
    }
    f.render_widget(List::new(items), area);

    // Scrollbar on the right edge when the list overflows the viewport.
    if total > cap {
        let mut sb_state = ScrollbarState::new(total.saturating_sub(cap)).position(offset);
        let sb = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .style(Style::default().fg(theme::VERY_DIM));
        f.render_stateful_widget(
            sb,
            area.inner(Margin {
                horizontal: 0,
                vertical: 0,
            }),
            &mut sb_state,
        );
    }
    offset
}

/// Clamp the scroll offset so `selected` stays inside a `cap`-tall viewport
/// over `total` rows, nudging the window only when the selection crosses an
/// edge (so the list scrolls in place rather than re-centering every step).
fn viewport_offset(total: usize, cap: usize, selected: usize, scroll: usize) -> usize {
    let mut offset = scroll.min(total.saturating_sub(1));
    if selected < offset {
        offset = selected;
    } else if cap > 0 && selected >= offset + cap {
        offset = selected + 1 - cap;
    }
    offset
}

fn status_priority(s: &PositionStatus) -> u8 {
    match s {
        PositionStatus::HardKill => 0,
        PositionStatus::SoftAdverse { .. } => 1,
        PositionStatus::Safe => 2,
        PositionStatus::Winning => 3,
    }
}

fn row_main(m: &WatchedMarketSnapshot, now: chrono::DateTime<Utc>, loc_w: usize) -> Line<'static> {
    let (city, date) = split_label(&m.label);
    let (side_str, side_color) = match &m.position {
        Some(p) => {
            let s = match p.side {
                crate::observer::PositionSide::Yes => "YES",
                crate::observer::PositionSide::No => "NO",
            };
            (s.to_string(), theme::CYAN)
        }
        None => ("—".to_string(), theme::VERY_DIM),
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

    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            format!("{:<w$}", m.icao, w = ICAO_W),
            Style::default().fg(theme::CYAN),
        ),
        Span::styled(
            format!(
                "{:<w$}",
                truncate(&city, loc_w.saturating_sub(1)),
                w = loc_w
            ),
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
    ];
    spans.extend(status_pill(&m.status));
    spans.push(Span::raw(" ".repeat(AGE_GAP)));
    spans.push(Span::styled(
        format!("{:>w$}", freshness_str(m, now), w = AGE_W),
        Style::default().fg(if m.feed_fresh {
            theme::DIM
        } else {
            theme::ERROR
        }),
    ));
    Line::from(spans)
}

fn row_metar(m: &WatchedMarketSnapshot, metar_w: usize) -> Line<'static> {
    // METAR sub-line: dim raw report under the data row so the operator can
    // sanity-check the temp group without leaving the tab.
    let text = match &m.latest_metar_raw {
        Some(raw) => format!("    ↳ {}", truncate(raw, metar_w)),
        None => "    ↳ no METAR received yet".to_string(),
    };
    Line::from(Span::styled(
        text,
        Style::default()
            .fg(theme::VERY_DIM)
            .add_modifier(Modifier::ITALIC),
    ))
}

/// Status badge: a severity-coloured dot plus label, fixed at `STATUS_W` cols.
/// "safe" is intentionally quiet (dim) so the eye is drawn to escalating
/// states; HardKill is a filled block to alarm. Returns one span per piece.
fn status_pill(status: &PositionStatus) -> Vec<Span<'static>> {
    // HardKill: a solid filled block for maximum alarm.
    if matches!(status, PositionStatus::HardKill) {
        return vec![Span::styled(
            "● HARD KILL   ".to_string(),
            Style::default()
                .fg(theme::BG)
                .bg(theme::ERROR)
                .add_modifier(Modifier::BOLD),
        )];
    }
    let (label, color, bold) = match status {
        PositionStatus::Safe => ("safe", theme::DIM, false),
        PositionStatus::Winning => ("winning", theme::GREEN, true),
        PositionStatus::SoftAdverse { .. } => ("soft adverse", theme::YELLOW, true),
        PositionStatus::HardKill => unreachable!(),
    };
    let label_style = if bold {
        Style::default().fg(color).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(color)
    };
    vec![
        Span::styled("● ".to_string(), Style::default().fg(color)),
        Span::styled(format!("{:<12}", label), label_style),
    ]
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

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed columns + 2-col left margin, mirrored from `flexible_widths`.
    const FIXED: usize = 2
        + ICAO_W
        + DATE_W
        + SIDE_W
        + BUCKET_W
        + SIZE_W
        + MAX_W
        + FCST_W
        + STATUS_W
        + AGE_GAP
        + AGE_W;

    #[test]
    fn wide_window_caps_location_for_left_packed_table() {
        // Slack beyond a full-width Location becomes right margin, not a void
        // inside the row, so Location simply caps and the table stays compact.
        let (loc, _) = flexible_widths(150);
        assert_eq!(loc, LOC_MAX, "location is capped on a wide terminal");
        assert!(FIXED + loc <= 150, "table never exceeds the inner width");
    }

    #[test]
    fn medium_window_grows_location() {
        let (loc, _) = flexible_widths(100);
        assert!((LOC_MIN..=LOC_MAX).contains(&loc));
        assert_eq!(FIXED + loc, 100);
    }

    #[test]
    fn narrow_window_holds_location_floor() {
        let (loc, _) = flexible_widths(80);
        assert_eq!(loc, LOC_MIN, "location never shrinks below its floor");
    }

    #[test]
    fn metar_width_tracks_window() {
        let (_, narrow) = flexible_widths(60);
        let (_, wide) = flexible_widths(200);
        assert!(wide > narrow);
    }

    #[test]
    fn viewport_follows_selection_on_scroll() {
        // Fits entirely: never scrolls.
        assert_eq!(viewport_offset(3, 5, 2, 0), 0);
        // Selection below the window pulls the window down by the overshoot.
        assert_eq!(viewport_offset(20, 5, 7, 0), 3); // 7 + 1 - 5
                                                     // Selection above the window snaps the window up to it.
        assert_eq!(viewport_offset(20, 5, 2, 10), 2);
        // Selection already inside the window leaves the offset untouched.
        assert_eq!(viewport_offset(20, 5, 6, 4), 4);
        // Degenerate zero-height viewport never panics.
        assert_eq!(viewport_offset(20, 0, 6, 4), 4);
    }
}
