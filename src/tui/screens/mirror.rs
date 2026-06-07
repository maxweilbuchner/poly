//! Mirror tab — the copy-trade view.
//!
//! Follows one leader wallet's fills in a single city's temperature ladders,
//! nets them over a rolling window, and (when armed) replays the
//! leader's net entries/exits onto our own tiny account. Each row is a bracket
//! the leader has touched or we hold: the leader's signed net shares in-window,
//! his most-recent fill price, the realized daily extreme, our lifecycle state,
//! and our current holding.
//!
//! Pressing `Enter` on a row carrying a live buy signal opens the pre-filled buy
//! screen for manual submission (the disarmed-mode path to copying an entry).
//!
//! The table is responsive: Bracket flexes and low-priority columns (Feed → Obs
//! → Last) drop as the window narrows. A scrollbar plus a selection-tracking
//! window keep it usable from five rows to fifty.

use ratatui::{
    layout::{Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::mirror::state::{MirrorPositionState, MirrorSignal, MirrorSnapshot, WatchedMirrorRow};
use crate::tui::{theme, App};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let block = Block::bordered()
        .title(Span::styled(
            " Mirror ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(snapshot) = app.mirror_snapshot.clone() else {
        render_disabled(f, inner);
        return;
    };

    let chunks = Layout::vertical([
        Constraint::Length(1), // header
        Constraint::Length(1), // column titles
        Constraint::Min(0),    // rows
    ])
    .split(inner);

    let cols = Columns::for_width(chunks[1].width);
    render_header(f, chunks[0], app, &snapshot);
    render_column_titles(f, chunks[1], &cols);
    render_table(f, chunks[2], app, &snapshot, &cols);
}

// ── Responsive column geometry ────────────────────────────────────────────────

const DOT_W: usize = 2; // "● "
const NET_W: usize = 9; // "  +12.5 "
const STATE_W: usize = 11; // "buying…    "
const HOLD_W: usize = 8; // "  5.00 "
const LAST_W: usize = 7; // "  0.94 "
const OBS_W: usize = 7; // " 31°C  "
const FEED_W: usize = 7; // "stale  "
const BRACKET_MIN: usize = 10;
const BRACKET_MAX: usize = 26;

struct Columns {
    bracket_w: usize,
    show_feed: bool,
    show_obs: bool,
    show_last: bool,
}

impl Columns {
    fn for_width(width: u16) -> Self {
        let total = width as usize;
        // Always-present columns (plus 2-col left margin).
        let core = 2 + DOT_W + NET_W + STATE_W + HOLD_W + BRACKET_MIN;

        let mut used = core;
        let mut show_feed = false;
        let mut show_obs = false;
        let mut show_last = false;
        if used + FEED_W <= total {
            show_feed = true;
            used += FEED_W;
        }
        if used + OBS_W <= total {
            show_obs = true;
            used += OBS_W;
        }
        if used + LAST_W <= total {
            show_last = true;
            used += LAST_W;
        }
        let slack = total.saturating_sub(used);
        let bracket_w = (BRACKET_MIN + slack).clamp(BRACKET_MIN, BRACKET_MAX);

        Columns {
            bracket_w,
            show_feed,
            show_obs,
            show_last,
        }
    }
}

fn render_disabled(f: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Mirror runtime starting…",
                Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Copies one leader wallet's net temperature-ladder trades once",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "markets finish loading. Starts DISARMED (paper) every launch; press o to go live.",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Audit log: $XDG_DATA_HOME/poly/mirror_audit.jsonl",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_header(f: &mut Frame, area: Rect, app: &App, snapshot: &MirrorSnapshot) {
    let watching = snapshot.rows.len();
    let signals = snapshot
        .rows
        .iter()
        .filter(|r| r.last_signal.is_some())
        .count();

    let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    spans.push(Span::styled(
        "status: ",
        Style::default().fg(theme::VERY_DIM),
    ));
    spans.push(Span::styled(
        if app.mirror_disarmed {
            "DISARMED"
        } else {
            "armed"
        }
        .to_string(),
        Style::default()
            .fg(if app.mirror_disarmed {
                theme::ERROR
            } else {
                theme::GREEN
            })
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::raw("  ·  "));
    spans.push(Span::styled(
        format!("watching {watching}"),
        Style::default().fg(theme::DIM),
    ));
    spans.push(Span::raw("  ·  "));
    spans.push(Span::styled(
        format!("signals {signals}"),
        Style::default().fg(if signals > 0 {
            theme::GREEN
        } else {
            theme::DIM
        }),
    ));
    spans.push(Span::raw("  ·  "));
    spans.push(Span::styled(
        "deployed ",
        Style::default().fg(theme::VERY_DIM),
    ));
    spans.push(Span::styled(
        format!(
            "${:.2}/${:.0}",
            snapshot.deployed_usd, snapshot.deployed_cap_usd
        ),
        Style::default().fg(theme::TEXT),
    ));
    spans.push(Span::raw("  ·  "));
    let pnl_color = if snapshot.paper_realized >= 0.0 {
        theme::GREEN
    } else {
        theme::ERROR
    };
    spans.push(Span::styled("paper ", Style::default().fg(theme::VERY_DIM)));
    spans.push(Span::styled(
        format!("${:+.2}", snapshot.paper_realized),
        Style::default().fg(pnl_color),
    ));
    let wr = match snapshot.paper_win_rate {
        Some(w) => format!(
            " ({:.0}% win, {} open)",
            w * 100.0,
            snapshot.paper_open_count
        ),
        None => format!(" ({} open)", snapshot.paper_open_count),
    };
    spans.push(Span::styled(wr, Style::default().fg(theme::VERY_DIM)));

    if snapshot.breaker_tripped {
        spans.push(Span::raw("  ·  "));
        spans.push(Span::styled(
            "breaker tripped",
            Style::default()
                .fg(theme::ERROR)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if snapshot
        .rows
        .iter()
        .any(|r| app.mirror_unseen.contains(&r.condition_id))
    {
        spans.push(Span::raw("  ·  "));
        spans.push(Span::styled("●", Style::default().fg(theme::CYAN)));
        spans.push(Span::styled(
            " new fill",
            Style::default().fg(theme::VERY_DIM),
        ));
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_column_titles(f: &mut Frame, area: Rect, cols: &Columns) {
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
    let mut spans = vec![
        Span::raw("  "),
        title("", DOT_W),
        title("Bracket", cols.bracket_w),
        title_r("Net", NET_W),
        title("State", STATE_W),
        title_r("Hold", HOLD_W),
    ];
    if cols.show_last {
        spans.push(title_r("Last", LAST_W));
    }
    if cols.show_obs {
        spans.push(title_r("Obs", OBS_W));
    }
    if cols.show_feed {
        spans.push(title("Feed", FEED_W));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_table(
    f: &mut Frame,
    area: Rect,
    app: &mut App,
    snapshot: &MirrorSnapshot,
    cols: &Columns,
) {
    if snapshot.rows.is_empty() {
        let p = Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Leader has no open temperature positions in this city right now.",
                Style::default().fg(theme::DIM),
            ),
        ]));
        f.render_widget(p, area);
        return;
    }

    let total = snapshot.rows.len();
    let height = area.height as usize;
    let selected = app.mirror_selected.min(total.saturating_sub(1));

    let mut offset = app.mirror_scroll.min(total.saturating_sub(1));
    if selected < offset {
        offset = selected;
    } else if height > 0 && selected >= offset + height {
        offset = selected + 1 - height;
    }
    app.mirror_scroll = offset;

    let end = (offset + height).min(total);
    let items: Vec<ListItem> = snapshot.rows[offset..end]
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let is_selected = offset + i == selected;
            let unseen = app.mirror_unseen.contains(&m.condition_id);
            ListItem::new(row_line(m, cols, unseen, is_selected))
        })
        .collect();

    f.render_widget(List::new(items), area);

    if total > height {
        let mut sb_state = ScrollbarState::new(total.saturating_sub(height)).position(offset);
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
}

fn row_line(
    m: &WatchedMirrorRow,
    cols: &Columns,
    unseen: bool,
    is_selected: bool,
) -> Line<'static> {
    let has_signal = m.last_signal.is_some();

    let dot = if unseen {
        Span::styled("● ", Style::default().fg(theme::CYAN))
    } else {
        Span::raw("  ")
    };

    let bracket_color = if has_signal {
        theme::GREEN
    } else {
        theme::TEXT
    };
    let bracket = Span::styled(
        format!(
            "{:<w$}",
            truncate(&m.bracket_label, cols.bracket_w.saturating_sub(1)),
            w = cols.bracket_w
        ),
        Style::default().fg(bracket_color),
    );

    // Net shares the leader holds in-window: green when long, red when unwinding.
    let net_color = if m.leader_net_shares > f64::EPSILON {
        theme::GREEN
    } else if m.leader_net_shares < -f64::EPSILON {
        theme::ERROR
    } else {
        theme::DIM
    };
    let net = Span::styled(
        format!("{:>w$}", format!("{:+.1} ", m.leader_net_shares), w = NET_W),
        Style::default().fg(net_color),
    );

    let (state_str, state_color, state_bold) = state_cell(&m.our_state, m.last_signal.as_ref());
    let state = Span::styled(
        format!("{:<w$}", state_str, w = STATE_W),
        if state_bold {
            Style::default()
                .fg(state_color)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(state_color)
        },
    );

    let hold = Span::styled(
        if m.our_holding > f64::EPSILON {
            format!("{:>w$}", format!("{:.2} ", m.our_holding), w = HOLD_W)
        } else {
            format!("{:>w$}", "— ", w = HOLD_W)
        },
        Style::default().fg(if m.our_holding > f64::EPSILON {
            theme::TEXT
        } else {
            theme::VERY_DIM
        }),
    );

    let mut spans = vec![Span::raw("  "), dot, bracket, net, state, hold];

    if cols.show_last {
        spans.push(Span::styled(
            match m.leader_last_price {
                Some(p) => format!("{:>w$}", format!("{:.2} ", p), w = LAST_W),
                None => format!("{:>w$}", "— ", w = LAST_W),
            },
            Style::default().fg(theme::DIM),
        ));
    }
    if cols.show_obs {
        spans.push(Span::styled(
            match m.observed_extreme_c {
                Some(c) => format!("{:>w$}", format!("{}°C ", c), w = OBS_W),
                None => format!("{:>w$}", "— ", w = OBS_W),
            },
            Style::default().fg(theme::BLUE),
        ));
    }
    if cols.show_feed {
        let (txt, color) = if m.feed_fresh {
            ("fresh", theme::DIM)
        } else {
            ("stale", theme::YELLOW)
        };
        spans.push(Span::styled(
            format!("{:<w$}", txt, w = FEED_W),
            Style::default().fg(color),
        ));
    }

    let mut line = Line::from(spans);
    if is_selected {
        line = line.style(Style::default().bg(theme::BORDER));
    }
    line
}

/// `(label, color, bold)` for the State cell. A live signal advertises the
/// affordance; lifecycle states override it once the executor acts.
fn state_cell(
    state: &MirrorPositionState,
    signal: Option<&MirrorSignal>,
) -> (String, ratatui::style::Color, bool) {
    match state {
        MirrorPositionState::Submitting { .. } => ("buying…".to_string(), theme::CYAN, true),
        MirrorPositionState::Bought { .. } => ("held".to_string(), theme::GREEN, false),
        MirrorPositionState::Exiting { .. } => ("selling…".to_string(), theme::CYAN, true),
        MirrorPositionState::Sold { .. } => ("sold".to_string(), theme::DIM, false),
        MirrorPositionState::Blocked { .. } => ("blocked".to_string(), theme::YELLOW, true),
        MirrorPositionState::Triggered | MirrorPositionState::Idle => match signal {
            Some(MirrorSignal::Buy { .. }) => ("↵ copy".to_string(), theme::GREEN, true),
            Some(MirrorSignal::Sell { .. }) => ("exit ↓".to_string(), theme::ERROR, true),
            None => ("—".to_string(), theme::VERY_DIM, false),
        },
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::test_app;
    use ratatui::{backend::TestBackend, Terminal};

    fn row(label: &str, signal: bool, held: bool) -> WatchedMirrorRow {
        WatchedMirrorRow {
            condition_id: format!("0x{label}"),
            bracket_label: label.to_string(),
            leader_net_shares: if signal { 12.5 } else { 0.0 },
            leader_last_price: Some(0.91),
            observed_extreme_c: Some(31),
            our_state: if held {
                MirrorPositionState::Bought { filled_size: 5.0 }
            } else {
                MirrorPositionState::Idle
            },
            our_holding: if held { 5.0 } else { 0.0 },
            last_signal: signal.then(|| MirrorSignal::Buy {
                condition_id: format!("0x{label}"),
                token_id: "t".into(),
                neg_risk: false,
                bracket_label: label.into(),
                leader_price: 0.91,
                leader_trigger_size: 12.5,
                observed_extreme_c: Some(31),
            }),
            feed_fresh: true,
            has_unseen_fill: false,
        }
    }

    #[test]
    fn wide_window_shows_all_columns() {
        let cols = Columns::for_width(110);
        assert!(cols.show_feed && cols.show_obs && cols.show_last);
        assert!(cols.bracket_w <= BRACKET_MAX);
    }

    #[test]
    fn narrow_window_drops_low_priority_columns() {
        let cols = Columns::for_width(48);
        assert!(!cols.show_last);
        assert!(cols.bracket_w >= BRACKET_MIN);
    }

    #[test]
    fn renders_small_and_large_without_panic() {
        for (w, h) in [(40u16, 10u16), (120, 50)] {
            let mut app = test_app();
            app.mirror_snapshot = Some(MirrorSnapshot {
                rows: vec![row("≥29°C", true, false), row("27-28°C", false, true)],
                disarmed: true,
                deployed_usd: 9.0,
                deployed_cap_usd: 60.0,
                paper_realized: 1.23,
                paper_open_count: 2,
                paper_win_rate: Some(0.75),
                breaker_tripped: false,
                last_fill_at: None,
            });
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|f| {
                    let area = f.size();
                    render(f, area, &mut app);
                })
                .unwrap();
        }
    }

    #[test]
    fn selection_stays_in_range_when_rows_shrink() {
        let mut app = test_app();
        app.mirror_selected = 5;
        app.mirror_snapshot = Some(MirrorSnapshot {
            rows: vec![row("≥29°C", true, false)],
            disarmed: true,
            ..Default::default()
        });
        let backend = TestBackend::new(80, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.size();
                render(f, area, &mut app);
            })
            .unwrap();
        assert!(app.mirror_scroll == 0);
    }
}
