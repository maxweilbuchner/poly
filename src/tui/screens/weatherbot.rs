//! WeatherBot tab — the *entry* side of the weather edge.
//!
//! Auto-discovers every open high/low °C and °F temperature ladder, shows where a
//! city's daily extreme has locked the winning bracket, and flags (or, when
//! armed, auto-buys) the near-riskless favorite while it still
//! trades below $1.00. Pressing `Enter` on a flagged row opens the pre-filled
//! buy screen for manual submission.
//!
//! The selected row gets a ladder histogram beneath the table — every bracket
//! of that market priced as a bar, with the bracket holding the observed extreme
//! marked — so "the temperature has landed where the money is" is a glance
//! rather than a column comparison.
//!
//! The table is fully responsive: City flexes with the terminal and the
//! lowest-priority columns (Date → ICAO → Age → Feed) drop progressively as the
//! window narrows. A scrollbar plus a selection-tracking window let it work
//! whether the terminal shows five rows or fifty. The ladder panel yields its
//! space back to the table when the window is short.

use chrono::Utc;
use ratatui::{
    layout::{Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::tui::widgets::ladder::{self, LadderRow};
use crate::tui::{theme, App};
use crate::weatherbot::state::{EntryState, WatchedEntryMarket, WeatherBotSnapshot};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let block = Block::bordered()
        .title(Span::styled(
            " WeatherBot ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(snapshot) = app.weatherbot_snapshot.clone() else {
        render_disabled(f, inner);
        return;
    };

    // The ladder panel is the selected row's bracket histogram. It only claims
    // space when doing so still leaves a usable table (LADDER_MIN_TABLE rows).
    let selected_row = snapshot.rows.get(
        app.weatherbot_selected
            .min(snapshot.rows.len().saturating_sub(1)),
    );
    // The timeline strip is one line; it is the first thing dropped on a very
    // short window, since the table itself is the tab.
    let show_timeline = inner.height >= TIMELINE_MIN_HEIGHT;
    // Header + optional strip + column titles.
    let chrome_h = if show_timeline { 3 } else { 2 };
    let ladder_h = selected_row.map_or(0, |r| ladder_height(r, inner.height, chrome_h));

    let mut constraints = vec![Constraint::Length(1)]; // header
    if show_timeline {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Length(1)); // column titles
    constraints.push(Constraint::Min(0)); // rows
    if ladder_h > 0 {
        constraints.push(Constraint::Length(ladder_h));
    }
    let chunks = Layout::vertical(constraints).split(inner);
    let titles_i = if show_timeline { 2 } else { 1 };

    let cols = Columns::for_width(chunks[titles_i].width);
    render_header(f, chunks[0], app, &snapshot);
    if show_timeline {
        render_timeline(f, chunks[1], &snapshot);
    }
    render_column_titles(f, chunks[titles_i], &cols);
    render_table(f, chunks[titles_i + 1], app, &snapshot, &cols);
    if ladder_h > 0 {
        if let Some(row) = selected_row {
            render_ladder(f, chunks[titles_i + 2], row);
        }
    }
}

// ── Entry-window timeline ─────────────────────────────────────────────────────
//
// Real orders are gated on time-to-resolution landing inside the configured
// window (default T−7h…T−4h): leaders further out still flip, and inside it the
// residual edge no longer clears the taker fee. That makes each ladder's next
// actionable moment a scheduled event, and the strip is that schedule — sorted
// by whichever transition lands soonest.

/// Panel height below which the strip yields its line to the table.
const TIMELINE_MIN_HEIGHT: u16 = 6;
/// Most countdowns to list before collapsing the rest into "+N more", however
/// wide the terminal is — past a handful the strip stops being scannable.
const TIMELINE_MAX_ENTRIES: usize = 4;
/// `"  next: "`.
const TIMELINE_PREFIX_W: usize = 8;
/// `"  ·  "`.
const TIMELINE_SEP_W: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transition {
    /// Too early to trade: counting down to the window's far edge.
    Opens,
    /// Inside the window: counting down to losing eligibility.
    Closes,
}

#[derive(Clone, Debug, PartialEq)]
struct TimelineEntry {
    label: String,
    transition: Transition,
    /// Hours until the transition.
    hours: f64,
}

/// When does `hours_to_resolution` next cross an edge of `window`?
///
/// `None` for a ladder that can no longer be traded — already past the near
/// edge, or resolved — so expired ladders never occupy the strip.
fn next_transition(hours_to_resolution: f64, window: (f64, f64)) -> Option<(Transition, f64)> {
    let (min, max) = window;
    if !hours_to_resolution.is_finite() || hours_to_resolution < min {
        return None;
    }
    if hours_to_resolution > max {
        Some((Transition::Opens, hours_to_resolution - max))
    } else {
        Some((Transition::Closes, hours_to_resolution - min))
    }
}

/// Every watched ladder's next transition, soonest first.
fn timeline_entries(rows: &[WatchedEntryMarket], window: (f64, f64)) -> Vec<TimelineEntry> {
    let mut entries: Vec<TimelineEntry> = rows
        .iter()
        .filter_map(|r| {
            let (transition, hours) = next_transition(r.hours_to_resolution?, window)?;
            Some(TimelineEntry {
                label: format!("{} {}", r.city, r.metric.label().to_lowercase()),
                transition,
                hours,
            })
        })
        .collect();
    entries.sort_by(|a, b| a.hours.total_cmp(&b.hours));
    entries
}

/// `1.2` → `"1h12m"`. Rounds to the nearest minute: the input is a difference
/// of float hours, and flooring renders a conceptual 0.8h as `"0h47m"`. Finer
/// than a minute is precision a 10 s classifier tick does not have anyway.
fn format_countdown(hours: f64) -> String {
    if !hours.is_finite() {
        return "—".to_string();
    }
    let total_min = (hours.max(0.0) * 60.0).round() as u64;
    format!("{}h{:02}m", total_min / 60, total_min % 60)
}

/// One entry's rendered text, e.g. `"Tokyo highest opens 2h00m"`.
fn entry_text(e: &TimelineEntry) -> String {
    let verb = match e.transition {
        Transition::Opens => "opens",
        Transition::Closes => "closes",
    };
    format!("{} {} {}", e.label, verb, format_countdown(e.hours))
}

/// How many entries fit in `width`, leaving room for the `"+N more"` tail when
/// some are left over. Clipping an entry mid-word tells the reader less than
/// admitting there are more, so entries are dropped whole.
fn fit_entries(entries: &[TimelineEntry], width: u16) -> usize {
    let width = width as usize;
    let cap = entries.len().min(TIMELINE_MAX_ENTRIES);
    let mut used = TIMELINE_PREFIX_W;
    let mut shown = 0;
    for (i, e) in entries.iter().take(cap).enumerate() {
        let need = if i > 0 { TIMELINE_SEP_W } else { 0 } + entry_text(e).chars().count();
        // Reserve the tail unless this entry would be the last one anyway.
        let tail = if i + 1 < entries.len() {
            TIMELINE_SEP_W + format!("+{} more", entries.len() - (i + 1)).chars().count()
        } else {
            0
        };
        if used + need + tail > width {
            break;
        }
        used += need;
        shown += 1;
    }
    shown
}

fn render_timeline(f: &mut Frame, area: Rect, snapshot: &WeatherBotSnapshot) {
    let entries = timeline_entries(&snapshot.rows, snapshot.entry_window);
    let mut spans: Vec<Span<'static>> = vec![
        Span::raw("  "),
        Span::styled("next: ", Style::default().fg(theme::VERY_DIM)),
    ];

    if entries.is_empty() {
        // Empty means every row is past its window or has no parseable end
        // date — there is no future transition left to count down to.
        let msg = if snapshot.rows.is_empty() {
            "nothing watched yet"
        } else {
            "no upcoming window — every watched ladder is past its entry window or undated"
        };
        spans.push(Span::styled(msg, Style::default().fg(theme::DIM)));
        f.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    let shown = fit_entries(&entries, area.width);
    for (i, e) in entries.iter().take(shown).enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ·  ", Style::default().fg(theme::VERY_DIM)));
        }
        let (verb, color) = match e.transition {
            Transition::Opens => ("opens", theme::DIM),
            // Already actionable, and the clock is running out.
            Transition::Closes => ("closes", theme::YELLOW),
        };
        spans.push(Span::styled(
            format!("{} ", e.label),
            Style::default().fg(theme::TEXT),
        ));
        spans.push(Span::styled(
            format!("{} {}", verb, format_countdown(e.hours)),
            Style::default().fg(color),
        ));
    }
    if shown < entries.len() {
        spans.push(Span::styled(
            format!("  ·  +{} more", entries.len() - shown),
            Style::default().fg(theme::VERY_DIM),
        ));
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

// ── Ladder panel ──────────────────────────────────────────────────────────────

/// Table rows that must survive before the ladder panel may claim any space.
const LADDER_MIN_TABLE: u16 = 4;
/// Caption line above the bars.
const LADDER_CAPTION_H: u16 = 1;

/// Height the ladder panel wants: a caption plus one row per bracket, or 0 when
/// the market has no ladder or the window is too short to afford it. `chrome_h`
/// is the fixed rows above the table (header, timeline strip, column titles).
fn ladder_height(row: &WatchedEntryMarket, inner_h: u16, chrome_h: u16) -> u16 {
    if row.ladder.is_empty() {
        return 0;
    }
    let want = LADDER_CAPTION_H + row.ladder.len() as u16;
    let affordable = inner_h.saturating_sub(chrome_h + LADDER_MIN_TABLE);
    if affordable < LADDER_CAPTION_H + 1 {
        0
    } else {
        want.min(affordable)
    }
}

fn render_ladder(f: &mut Frame, area: Rect, row: &WatchedEntryMarket) {
    let chunks =
        Layout::vertical([Constraint::Length(LADDER_CAPTION_H), Constraint::Min(0)]).split(area);

    let observed = match row.observed_extreme_c {
        Some(t) => format!("obs {}°", t),
        None => "no observation yet".to_string(),
    };
    // The caption doubles as a rule, so the panel reads as attached to the tab
    // rather than floating below a half-empty table.
    let title = format!("{} {}", row.city, row.metric.label().to_lowercase());
    let detail = format!("  ·  {}  ·  {} brackets ", observed, row.ladder.len());
    let filled = 2 + title.chars().count() + detail.chars().count();
    let caption = Line::from(vec![
        Span::styled("  ", Style::default().fg(theme::BORDER)),
        Span::styled(
            title,
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(detail, Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            "─".repeat((chunks[0].width as usize).saturating_sub(filled)),
            Style::default().fg(theme::BORDER),
        ),
    ]);
    f.render_widget(Paragraph::new(caption), chunks[0]);

    let rows: Vec<LadderRow> = row
        .ladder
        .iter()
        .map(|b| LadderRow {
            label: &b.label,
            price: b.price,
        })
        .collect();
    ladder::render(f, chunks[1], &rows, row.observed_index, row.headroom_deg);
}

// ── Responsive column geometry ────────────────────────────────────────────────
// Fixed widths for every column except City, which flexes. Low-priority columns
// drop as the window narrows so the high-value columns never get squeezed out.

const DOT_W: usize = 2; // "● "
const LOCAL_W: usize = 9; // "12:59 AM "
const HL_W: usize = 3; // "H  "
const LOCK_W: usize = 8; // "locked  "
const BRACKET_W: usize = 9; // "≥29°C    "
const PRICE_W: usize = 7; // "  0.94 "
const EDGE_W: usize = 8; // " +0.060 "
const STATE_W: usize = 11; // "flagged    "
const FEED_W: usize = 7; // "stale  "
const AGE_W: usize = 9; // " 17m ago "
const ICAO_W: usize = 6; // "ZSPD  "
const DATE_W: usize = 11; // "2026-05-29 "
const CITY_MIN: usize = 10;
const CITY_MAX: usize = 22;

struct Columns {
    city_w: usize,
    show_feed: bool,
    show_age: bool,
    show_icao: bool,
    show_date: bool,
}

impl Columns {
    /// Decide which optional columns fit and how wide City may grow.
    fn for_width(width: u16) -> Self {
        let total = width as usize;
        // Always-present columns (plus 2-col left margin). Local is always on:
        // weather markets resolve on the station's local calendar day, so the
        // airport clock is the operative time, not the UTC close.
        let core =
            2 + DOT_W + LOCAL_W + HL_W + LOCK_W + BRACKET_W + PRICE_W + EDGE_W + STATE_W + CITY_MIN;

        // Add optional columns highest-priority-first while they fit.
        let mut used = core;
        let mut show_feed = false;
        let mut show_age = false;
        let mut show_icao = false;
        let mut show_date = false;
        if used + FEED_W <= total {
            show_feed = true;
            used += FEED_W;
        }
        if used + AGE_W <= total {
            show_age = true;
            used += AGE_W;
        }
        if used + ICAO_W <= total {
            show_icao = true;
            used += ICAO_W;
        }
        if used + DATE_W <= total {
            show_date = true;
            used += DATE_W;
        }
        // City absorbs remaining slack up to its cap.
        let slack = total.saturating_sub(used);
        let city_w = (CITY_MIN + slack).clamp(CITY_MIN, CITY_MAX);

        Columns {
            city_w,
            show_feed,
            show_age,
            show_icao,
            show_date,
        }
    }
}

fn render_disabled(f: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "WeatherBot runtime starting…",
                Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Auto-discovers every open high/low °C temperature ladder once",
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
                "Audit log: $XDG_DATA_HOME/poly/weatherbot_audit.jsonl",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_header(f: &mut Frame, area: Rect, app: &App, snapshot: &WeatherBotSnapshot) {
    let watching = snapshot.rows.len();
    let flagged = snapshot.rows.iter().filter(|r| r.signal.is_some()).count();

    let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    spans.push(Span::styled(
        "status: ",
        Style::default().fg(theme::VERY_DIM),
    ));
    spans.push(Span::styled(
        if app.weatherbot_disarmed {
            "DISARMED"
        } else {
            "armed"
        }
        .to_string(),
        Style::default()
            .fg(if app.weatherbot_disarmed {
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
        format!("flagged {flagged}"),
        Style::default().fg(if flagged > 0 {
            theme::GREEN
        } else {
            theme::DIM
        }),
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

    if snapshot
        .rows
        .iter()
        .any(|r| app.weatherbot_unseen.contains(&r.group_key))
    {
        spans.push(Span::raw("  ·  "));
        spans.push(Span::styled("●", Style::default().fg(theme::CYAN)));
        spans.push(Span::styled(
            " new METAR",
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
        title("City", cols.city_w),
        title("Local", LOCAL_W),
        title("H/L", HL_W),
        title("Lock", LOCK_W),
        title("Bracket", BRACKET_W),
        title_r("Price", PRICE_W),
        title_r("Edge", EDGE_W),
        title("State", STATE_W),
    ];
    if cols.show_feed {
        spans.push(title("Feed", FEED_W));
    }
    if cols.show_age {
        spans.push(title_r("Age", AGE_W));
    }
    if cols.show_icao {
        spans.push(title("ICAO", ICAO_W));
    }
    if cols.show_date {
        spans.push(title("Date", DATE_W));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_table(
    f: &mut Frame,
    area: Rect,
    app: &mut App,
    snapshot: &WeatherBotSnapshot,
    cols: &Columns,
) {
    if snapshot.rows.is_empty() {
        let p = Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "No open temperature markets right now.",
                Style::default().fg(theme::DIM),
            ),
        ]));
        f.render_widget(p, area);
        return;
    }

    let total = snapshot.rows.len();
    let height = area.height as usize;
    let selected = app.weatherbot_selected.min(total.saturating_sub(1));

    // Keep the selection inside the visible window.
    let mut offset = app.weatherbot_scroll.min(total.saturating_sub(1));
    if selected < offset {
        offset = selected;
    } else if height > 0 && selected >= offset + height {
        offset = selected + 1 - height;
    }
    app.weatherbot_scroll = offset;

    let now = Utc::now();
    let end = (offset + height).min(total);
    let items: Vec<ListItem> = snapshot.rows[offset..end]
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let is_selected = offset + i == selected;
            let unseen = app.weatherbot_unseen.contains(&m.group_key);
            ListItem::new(row_line(m, now, cols, unseen, is_selected))
        })
        .collect();

    f.render_widget(List::new(items), area);

    // Scrollbar on the right edge when the list overflows.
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
    m: &WatchedEntryMarket,
    now: chrono::DateTime<Utc>,
    cols: &Columns,
    unseen: bool,
    is_selected: bool,
) -> Line<'static> {
    let flagged = m.signal.is_some();
    let locked = m.winning_bracket_label.is_some();

    let dot = if unseen {
        Span::styled("● ", Style::default().fg(theme::CYAN))
    } else {
        Span::raw("  ")
    };

    let city_color = if flagged { theme::GREEN } else { theme::TEXT };
    let city = Span::styled(
        format!(
            "{:<w$}",
            truncate(&m.city, cols.city_w.saturating_sub(1)),
            w = cols.city_w
        ),
        Style::default().fg(city_color),
    );

    let local = Span::styled(
        format!(
            "{:<w$}",
            crate::weather::lookup_airport(&m.icao)
                .and_then(crate::weather::local_time_now)
                .unwrap_or_else(|| "—".to_string()),
            w = LOCAL_W
        ),
        Style::default().fg(theme::TEXT),
    );

    let hl = Span::styled(
        format!("{:<w$}", m.metric.short(), w = HL_W),
        Style::default().fg(theme::BLUE),
    );

    let (lock_str, lock_color) = if locked {
        ("locked", theme::GREEN)
    } else {
        ("—", theme::VERY_DIM)
    };
    let lock = Span::styled(
        format!("{:<w$}", lock_str, w = LOCK_W),
        Style::default().fg(lock_color),
    );

    let bracket = Span::styled(
        format!(
            "{:<w$}",
            m.winning_bracket_label.as_deref().unwrap_or("—"),
            w = BRACKET_W
        ),
        Style::default()
            .fg(if locked { theme::TEXT } else { theme::VERY_DIM })
            .add_modifier(if locked {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
    );

    let price = Span::styled(
        match m.price {
            Some(p) => format!("{:>w$}", format!("{:.2} ", p), w = PRICE_W),
            None => format!("{:>w$}", "— ", w = PRICE_W),
        },
        Style::default().fg(theme::TEXT),
    );

    let edge = Span::styled(
        match m.edge_to_one {
            Some(e) => format!("{:>w$}", format!("+{:.3} ", e), w = EDGE_W),
            None => format!("{:>w$}", "— ", w = EDGE_W),
        },
        Style::default().fg(if flagged { theme::GREEN } else { theme::DIM }),
    );

    let (state_str, state_color, state_bold) = state_cell(&m.entry_state, flagged, locked);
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

    let mut spans = vec![
        Span::raw("  "),
        dot,
        city,
        local,
        hl,
        lock,
        bracket,
        price,
        edge,
        state,
    ];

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
    if cols.show_age {
        spans.push(Span::styled(
            format!("{:>w$}", format!("{} ", freshness_str(m, now)), w = AGE_W),
            Style::default().fg(if m.feed_fresh {
                theme::DIM
            } else {
                theme::ERROR
            }),
        ));
    }
    if cols.show_icao {
        spans.push(Span::styled(
            format!("{:<w$}", m.icao, w = ICAO_W),
            Style::default().fg(theme::DIM),
        ));
    }
    if cols.show_date {
        spans.push(Span::styled(
            format!("{:<w$}", m.date.format("%Y-%m-%d"), w = DATE_W),
            Style::default().fg(theme::DIM),
        ));
    }

    let mut line = Line::from(spans);
    if is_selected {
        line = line.style(Style::default().bg(theme::BORDER));
    }
    line
}

/// `(label, color, bold)` for the State cell. A flagged row advertises the
/// `↵ buy` affordance; lifecycle states override that once the executor acts.
fn state_cell(
    state: &EntryState,
    flagged: bool,
    locked: bool,
) -> (String, ratatui::style::Color, bool) {
    match state {
        EntryState::Bought { .. } => ("bought".to_string(), theme::GREEN, false),
        EntryState::Submitting { .. } => ("buying…".to_string(), theme::CYAN, true),
        EntryState::Blocked { .. } => ("blocked".to_string(), theme::YELLOW, true),
        EntryState::Triggered | EntryState::Idle => {
            if flagged {
                ("↵ buy".to_string(), theme::GREEN, true)
            } else if locked {
                ("locked".to_string(), theme::DIM, false)
            } else {
                ("—".to_string(), theme::VERY_DIM, false)
            }
        }
    }
}

fn freshness_str(m: &WatchedEntryMarket, now: chrono::DateTime<Utc>) -> String {
    match m.latest_metar_at {
        None => "—".to_string(),
        Some(t) => {
            let age = (now - t).num_seconds().max(0);
            if age < 60 {
                format!("{age}s ago")
            } else if age < 3600 {
                format!("{}m ago", age / 60)
            } else {
                format!("{}h ago", age / 3600)
            }
        }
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
    use crate::weatherbot::state::{LadderBucket, TempMetric};
    use chrono::NaiveDate;
    use ratatui::{backend::TestBackend, Terminal};

    use crate::tui::test_app;

    fn row(city: &str, flagged: bool) -> WatchedEntryMarket {
        WatchedEntryMarket {
            group_key: format!("{city}-H"),
            city: city.to_string(),
            icao: "ZSPD".to_string(),
            date: NaiveDate::from_ymd_opt(2026, 5, 29).unwrap(),
            metric: TempMetric::Highest,
            observed_extreme_c: Some(31),
            winning_bracket_label: Some("≥29°C".to_string()),
            price: Some(0.94),
            edge_to_one: Some(0.06),
            signal: None,
            entry_state: if flagged {
                EntryState::Triggered
            } else {
                EntryState::Idle
            },
            feed_fresh: true,
            latest_metar_at: Some(Utc::now()),
            has_unseen_poll: false,
            ladder: ladder_fixture(),
            observed_index: Some(3),
            headroom_deg: Some(2),
            hours_to_resolution: Some(6.5),
        }
    }

    fn ladder_fixture() -> Vec<LadderBucket> {
        [
            ("≤26°C", Some(0.01)),
            ("27°C", Some(0.02)),
            ("28°C", None),
            ("29–30°C", Some(0.94)),
            ("≥31°C", Some(0.03)),
        ]
        .into_iter()
        .map(|(label, price)| LadderBucket {
            label: label.to_string(),
            price,
        })
        .collect()
    }

    #[test]
    fn wide_window_shows_all_columns() {
        let cols = Columns::for_width(120);
        assert!(cols.show_feed && cols.show_age && cols.show_icao && cols.show_date);
        assert!(cols.city_w <= CITY_MAX);
    }

    #[test]
    fn narrow_window_drops_low_priority_columns() {
        let cols = Columns::for_width(70);
        // Date drops first, then ICAO, then Age — narrow keeps the core columns.
        assert!(!cols.show_date);
        assert!(cols.city_w >= CITY_MIN);
    }

    #[test]
    fn countdown_formats_hours_and_minutes() {
        assert_eq!(format_countdown(1.2), "1h12m");
        assert_eq!(format_countdown(0.8), "0h48m");
        assert_eq!(format_countdown(12.0), "12h00m");
        // Sub-minute and negative remainders floor to zero rather than
        // rendering a precision the 10s classifier tick doesn't have.
        assert_eq!(format_countdown(0.008), "0h00m");
        assert_eq!(format_countdown(-3.0), "0h00m");
    }

    #[test]
    fn next_transition_tracks_the_entry_window_edges() {
        let w = (4.0, 7.0);
        // Before the window: counting down to it opening at T−7h.
        let (t, h) = next_transition(8.2, w).unwrap();
        assert_eq!(t, Transition::Opens);
        assert!((h - 1.2).abs() < 1e-9, "{h}");
        // Inside: counting down to losing eligibility at T−4h.
        let (t, h) = next_transition(4.8, w).unwrap();
        assert_eq!(t, Transition::Closes);
        assert!((h - 0.8).abs() < 1e-9, "{h}");
        // On the edges — max is still "inside", min is the last actionable moment.
        assert_eq!(next_transition(7.0, w), Some((Transition::Closes, 3.0)));
        assert_eq!(next_transition(4.0, w), Some((Transition::Closes, 0.0)));
        assert_eq!(format_countdown(f64::INFINITY), "—");
        // Past the window and already resolved both drop out of the strip.
        assert_eq!(next_transition(3.9, w), None);
        assert_eq!(next_transition(-1.0, w), None);
        assert_eq!(next_transition(f64::NAN, w), None);
    }

    #[test]
    fn timeline_sorts_soonest_first_and_skips_expired_ladders() {
        let mut far = row("Tokyo", false);
        far.hours_to_resolution = Some(9.0); // opens in 2h
        let mut soon = row("Guangzhou", false);
        soon.hours_to_resolution = Some(4.8); // closes in 0h48m
        let mut expired = row("Madrid", false);
        expired.hours_to_resolution = Some(1.0); // past the window
        let mut undated = row("Lisbon", false);
        undated.hours_to_resolution = None; // no parseable end date

        let entries = timeline_entries(&[far, soon, expired, undated], (4.0, 7.0));
        assert_eq!(entries.len(), 2, "expired and undated ladders drop out");
        assert_eq!(entries[0].label, "Guangzhou highest");
        assert_eq!(entries[0].transition, Transition::Closes);
        assert_eq!(format_countdown(entries[0].hours), "0h48m");
        assert_eq!(entries[1].label, "Tokyo highest");
        assert_eq!(entries[1].transition, Transition::Opens);
        assert_eq!(format_countdown(entries[1].hours), "2h00m");

        assert!(timeline_entries(&[], (4.0, 7.0)).is_empty());
    }

    #[test]
    fn strip_drops_whole_entries_rather_than_clipping() {
        let e = |city: &str, hours: f64| TimelineEntry {
            label: format!("{} highest", city),
            transition: Transition::Opens,
            hours,
        };
        // "Tokyo highest opens 2h00m" = 25 chars, "  next: " = 8.
        let one = vec![e("Tokyo", 2.0)];
        assert_eq!(fit_entries(&one, 40), 1);
        assert_eq!(fit_entries(&one, 33), 1, "exact fit, no tail to reserve");
        assert_eq!(fit_entries(&one, 32), 0, "one column short");

        // With more behind it, the tail must fit too: 8 + 25 + 5 + 7 = 45.
        let two = vec![e("Tokyo", 2.0), e("Osaka", 3.0)];
        assert_eq!(fit_entries(&two, 45), 1);
        assert_eq!(fit_entries(&two, 44), 0);
        // Wide enough for both, and the cap still holds on a huge terminal.
        assert_eq!(fit_entries(&two, 200), 2);
        let many: Vec<TimelineEntry> = (0..9).map(|i| e("Tokyo", i as f64)).collect();
        assert_eq!(fit_entries(&many, 500), TIMELINE_MAX_ENTRIES);
        assert_eq!(fit_entries(&[], 500), 0);
    }

    /// The strip paints its countdown at usable heights and yields its line
    /// back to the table when the panel gets short.
    #[test]
    fn timeline_strip_renders_and_yields_when_short() {
        let painted = |w: u16, h: u16| -> String {
            let mut app = test_app();
            let mut soon = row("Guangzhou", false);
            soon.hours_to_resolution = Some(4.8);
            app.weatherbot_snapshot = Some(WeatherBotSnapshot {
                rows: vec![soon],
                disarmed: true,
                entry_window: (4.0, 7.0),
                ..Default::default()
            });
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| {
                let a = f.area();
                render(f, a, &mut app);
            })
            .unwrap();
            let buf = t.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let wide = painted(100, 20);
        assert!(
            wide.contains("Guangzhou highest closes 0h48m"),
            "strip missing from:\n{wide}"
        );
        // Too short for the strip: the table keeps the line.
        let short = painted(100, TIMELINE_MIN_HEIGHT - 1 + 2);
        assert!(!short.contains("next:"), "strip should yield:\n{short}");
    }

    #[test]
    fn ladder_panel_yields_to_the_table_when_the_window_is_short() {
        let r = row("Shanghai", true); // 5 brackets → wants 6 rows
        assert_eq!(
            ladder_height(&r, 50, 3),
            6,
            "full ladder fits in a tall window"
        );
        // 3 chrome + 4 table rows must survive, so 13 leaves 6 for the panel.
        assert_eq!(ladder_height(&r, 13, 3), 6);
        // Squeezed: the panel truncates rather than starving the table.
        assert_eq!(ladder_height(&r, 10, 3), 3);
        // Too short to show a caption plus one bar at all.
        assert_eq!(ladder_height(&r, 7, 3), 0);
        assert_eq!(ladder_height(&r, 0, 3), 0);

        let mut empty = row("Tokyo", false);
        empty.ladder.clear();
        assert_eq!(ladder_height(&empty, 50, 3), 0, "no ladder, no panel");
    }

    #[test]
    fn renders_small_and_large_without_panic() {
        for (w, h) in [(40u16, 10u16), (120, 50), (30, 8), (20, 4)] {
            let mut app = test_app();
            app.weatherbot_snapshot = Some(WeatherBotSnapshot {
                rows: vec![row("Shanghai", true), row("Tokyo", false)],
                disarmed: true,
                paper_realized: 1.23,
                paper_open_count: 2,
                paper_win_rate: Some(0.75),
                entry_window: (4.0, 7.0),
            });
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal
                .draw(|f| {
                    let area = f.area();
                    render(f, area, &mut app);
                })
                .unwrap();
        }
    }

    #[test]
    fn selection_stays_in_range_when_rows_shrink() {
        let mut app = test_app();
        app.weatherbot_selected = 5;
        app.weatherbot_snapshot = Some(WeatherBotSnapshot {
            rows: vec![row("Shanghai", true)],
            disarmed: true,
            ..Default::default()
        });
        let backend = TestBackend::new(80, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render(f, area, &mut app);
            })
            .unwrap();
        // Render clamps the scroll offset into range.
        assert!(app.weatherbot_scroll == 0);
    }
}
