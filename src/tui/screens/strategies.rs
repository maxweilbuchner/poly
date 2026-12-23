use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};

use super::live_rewards;
use super::util::{truncate, truncate_middle};
use crate::engine::ledger::IntentRow;
use crate::engine::live_rewards::LiveRewards;
use crate::engine::stats::{Stats, Verdict};
use crate::engine::{Mode, StrategyReport};
use crate::tui::state::StrategiesState;
use crate::tui::{theme, App};

/// Columns of the list, and the width from which it stands beside the
/// selected strategy instead of shrinking to one line over it: a window of
/// 100 columns, less its margins.
const LIST_W: u16 = 32;
const LIST_FROM: u16 = 98;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let s = &app.strategies;
    let mut notices = notices(s);
    if s.visible().is_empty() {
        notices.extend(nothing_listed(s));
        f.render_widget(Paragraph::new(notices).wrap(Wrap { trim: false }), area);
        return;
    }
    let rows = Layout::vertical([Constraint::Length(notices.len() as u16), Constraint::Min(0)])
        .split(area);
    f.render_widget(Paragraph::new(notices), rows[0]);

    if area.width < LIST_FROM {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(rows[1]);
        f.render_widget(Paragraph::new(position_line(s)), rows[0]);
        render_detail(f, rows[1], app);
        return;
    }
    let columns = Layout::horizontal([
        Constraint::Length(LIST_W),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(rows[1]);
    render_list(f, columns[0], s);
    f.render_widget(
        Block::new()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(theme::BORDER)),
        columns[1],
    );
    render_detail(f, columns[2], app);
}

pub(super) fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), Style::default().fg(theme::DIM))
}

/// The strategy's mode as a badge. Only real money stands out.
fn badge(mode: Mode) -> Span<'static> {
    match mode {
        Mode::Live => Span::styled(
            " LIVE ",
            Style::default()
                .fg(theme::BG)
                .bg(theme::YELLOW)
                .add_modifier(Modifier::BOLD),
        ),
        Mode::Paper => dim("paper"),
        Mode::Off => dim("off"),
    }
}

/// The first line of a strategy's pane: its name, its mode, and `parts`.
pub(super) fn heading(
    r: &StrategyReport,
    parts: Vec<(String, Style)>,
    width: usize,
) -> Line<'static> {
    let badge = badge(r.mode);
    let used = 2 + badge.content.chars().count() + 4;
    let wanted: usize = parts.iter().map(|(p, _)| p.chars().count() + 3).sum();
    let name_w = width.saturating_sub(used + wanted).max(12);
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            truncate(&r.id, name_w),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        badge,
        Span::raw("  "),
    ];
    for (n, (part, style)) in parts.into_iter().enumerate() {
        if n > 0 {
            spans.push(dim(" · "));
        }
        spans.push(Span::styled(part, style));
    }
    Line::from(spans)
}

fn verdict_style(verdict: Verdict) -> Style {
    Style::default().fg(match verdict {
        Verdict::TooShort => theme::DIM,
        Verdict::Negative => theme::RED,
        Verdict::Promising => theme::YELLOW,
        Verdict::Proven => theme::GREEN,
    })
}

pub(super) fn pnl_color(pnl: f64) -> Color {
    if pnl > 0.0 {
        theme::GREEN
    } else if pnl < 0.0 {
        theme::RED
    } else {
        theme::TEXT
    }
}

fn pnl_span(pnl: f64, text: String) -> Span<'static> {
    Span::styled(text, Style::default().fg(pnl_color(pnl)))
}

/// Whether the strategy has placed a real order that filled.
fn has_live_record(r: &StrategyReport) -> bool {
    r.live.resolved + r.live.open > 0
}

/// What stands in the way of the engine, over the strategies: nothing when
/// it runs here and its books could be read.
fn notices(s: &StrategiesState) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if !s.loaded {
        return lines;
    }
    let warn = |text: String| Span::styled(text, Style::default().fg(theme::YELLOW));
    if let (false, Some(host)) = (s.running, &s.runs_on) {
        lines.push(Line::from(vec![
            warn(format!("  Engine runs on {host}")),
            dim(" — not on this machine. The books below are this machine's old copy."),
        ]));
    } else if !s.running {
        lines.push(Line::from(vec![
            warn("  Engine not running".into()),
            dim(" — nothing is evaluated. Restart poly or run `poly engine run`."),
        ]));
    }
    if let Some(error) = &s.error {
        lines.push(Line::from(Span::styled(
            format!("  {error}"),
            Style::default().fg(theme::ERROR),
        )));
    }
    lines
}

/// Why no strategy is listed, and what to do about it.
fn nothing_listed(s: &StrategiesState) -> Vec<Line<'static>> {
    if !s.loaded {
        return vec![Line::from(dim("  Loading…"))];
    }
    if s.reports.is_empty() {
        return vec![
            Line::from(""),
            Line::from("  No strategies configured.").style(Style::default().fg(theme::TEXT)),
            Line::from(dim(format!(
                "  Add a [[strategy]] to {}",
                s.paths.config.display()
            ))),
        ];
    }
    vec![
        Line::from(""),
        Line::from(dim("  Every strategy is off — press o to show them.")),
    ]
}

fn hidden(s: &StrategiesState) -> usize {
    s.reports.len() - s.visible().len()
}

/// The list as one line, for a narrow window: which one is shown, of how
/// many.
fn position_line(s: &StrategiesState) -> Line<'static> {
    let visible = s.visible();
    let at = visible.iter().position(|&i| i == s.selected).unwrap_or(0);
    let mut spans = vec![
        Span::styled(
            format!("  ‹ {} of {} ›", at + 1, visible.len()),
            Style::default().fg(theme::CYAN),
        ),
        dim("  ↑↓ next strategy"),
    ];
    if hidden(s) > 0 {
        spans.push(dim(format!(" · {} off hidden", hidden(s))));
    }
    Line::from(spans)
}

/// The strategies, those trading real money apart from the rest: name and
/// P&L, and under it what it is doing or how its record stands.
fn render_list(f: &mut Frame, area: Rect, s: &StrategiesState) {
    let width = area.width as usize - 1;
    let visible = s.visible();
    // One line each where two do not fit.
    let modes: std::collections::HashSet<_> = visible
        .iter()
        .map(|&i| s.reports[i].mode.as_str())
        .collect();
    let tall = visible.len() * 3 + modes.len() < area.height as usize;

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_at = 0;
    let mut mode = None;
    for &i in &visible {
        let r = &s.reports[i];
        if mode != Some(r.mode) {
            mode = Some(r.mode);
            let name = match r.mode {
                Mode::Live => "REAL MONEY",
                Mode::Paper => "PAPER",
                Mode::Off => "OFF",
            };
            lines.push(Line::from(dim(format!(
                "  {name}{:>1$} ",
                "P&L",
                width - 3 - name.len()
            ))));
        }
        let selected = i == s.selected;
        let (doing, pnl) = match live_rewards(r) {
            Some(earning) => live_rewards::entry(r, earning, s, chrono::Utc::now()),
            None => {
                let st = if r.mode == Mode::Live {
                    &r.live
                } else {
                    &r.stats
                };
                let text = match st.resolved {
                    0 => "nothing closed yet".to_string(),
                    n => format!(
                        "{:.0}% of {n} won · {}",
                        100.0 * st.wins as f64 / n as f64,
                        st.verdict.label()
                    ),
                };
                (vec![dim(text)], Some(st.pnl))
            }
        };
        let base = if selected {
            Style::default().bg(theme::SELECTED_BG)
        } else {
            Style::default()
        };
        let mark = || {
            Span::styled(
                if selected { "▌ " } else { "  " },
                Style::default().fg(theme::CYAN),
            )
        };
        let pnl = match pnl {
            Some(v) => pnl_span(v, format!("{v:>+8.2} ")),
            None => dim(format!("{:>8} ", "—")),
        };
        let name_w = width - 2 - 9;
        let mut name = Style::default().fg(theme::TEXT);
        if selected {
            name = name.add_modifier(Modifier::BOLD);
            selected_at = lines.len();
        }
        lines.push(
            Line::from(vec![
                mark(),
                Span::styled(format!("{:<name_w$}", truncate(&r.id, name_w)), name),
                pnl,
            ])
            .style(base),
        );
        if tall {
            let mut spans = vec![mark()];
            spans.extend(doing);
            // The highlight runs the width of the list.
            let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
            spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
            lines.push(Line::from(spans).style(base));
            lines.push(Line::from(""));
        }
    }
    if hidden(s) > 0 {
        lines.push(Line::from(dim(format!("  {} off hidden", hidden(s)))));
    }
    // Scrolled so far that the selected one shows.
    let skip = (selected_at + 2).saturating_sub(area.height as usize);
    let lines: Vec<Line> = lines.into_iter().skip(skip).collect();
    let list = Rect {
        width: area.width - 1,
        ..area
    };
    f.render_widget(Paragraph::new(lines), list);
}

/// A trail in short clauses: "41 closed", "38 won", "+9.40 USD on $205",
/// …. The t-statistic only once the trail is long enough to be judged by it.
fn trail_parts(st: &Stats) -> Vec<String> {
    if st.resolved + st.open == 0 {
        return vec!["nothing yet".into()];
    }
    let mut parts = vec![format!("{} closed", st.resolved)];
    if st.resolved > 0 {
        parts.push(format!("{} won", st.wins));
        parts.push(format!("{:+.2} USD on ${:.2}", st.pnl, st.staked));
    }
    if let Some(r) = st.return_per_usd {
        parts.push(format!("{:+.1}% per $", 100.0 * r));
    }
    if let (Some(t), false) = (st.t, st.verdict == Verdict::TooShort) {
        parts.push(format!("t {t:+.1}"));
    }
    if st.open > 0 {
        parts.push(format!("{} open (${:.2})", st.open, st.exposure));
    }
    parts.push(format!("{:.0} days", st.days_active.floor()));
    parts
}

/// The verdict, and for a trail too short to judge what it still needs.
fn verdict_part(st: &Stats) -> String {
    if st.verdict != Verdict::TooShort {
        return st.verdict.label().into();
    }
    let mut needs = Vec::new();
    if st.resolved < crate::engine::stats::MIN_RESOLVED {
        needs.push(format!(
            "{} more closed",
            crate::engine::stats::MIN_RESOLVED - st.resolved
        ));
    }
    let days = st.days_active.floor();
    if days < crate::engine::stats::MIN_DAYS {
        needs.push(format!(
            "{:.0} more days",
            crate::engine::stats::MIN_DAYS - days
        ));
    }
    format!("too short: {}", needs.join(", "))
}

fn limits_parts(r: &StrategyReport) -> Vec<String> {
    match &r.risk {
        Some(risk) => vec![
            format!("${:.0} per order", risk.per_order_usd),
            format!("{} orders/day", risk.max_orders_per_day),
            format!("${:.0} daily loss", risk.max_daily_loss_usd),
            format!("${:.0} per market", risk.max_market_exposure_usd),
            format!("${:.0} per event", risk.max_event_exposure_usd),
            format!("${:.0} total", risk.max_total_exposure_usd),
        ],
        None => vec!["not in strategies.toml any more".into()],
    }
}

/// Columns a labelled line's value starts at.
pub(super) const VALUE_COL: usize = 10;

/// `label` followed by `parts` joined with " · ", broken between parts onto
/// further lines that start under the first value, so nothing wraps back to
/// the left edge. `style(i)` styles part `i`.
pub(super) fn labelled(
    label: &str,
    parts: &[String],
    width: usize,
    style: impl Fn(usize) -> Style,
) -> Vec<Line<'static>> {
    let room = width.saturating_sub(VALUE_COL).max(1);
    let mut lines: Vec<Line> = Vec::new();
    let mut spans = vec![Span::raw("  "), dim(format!("{label:<8}"))];
    let mut used = 0;
    for (i, part) in parts.iter().enumerate() {
        let w = part.chars().count();
        if used > 0 && used + 3 + w > room {
            lines.push(Line::from(std::mem::take(&mut spans)));
            spans.push(Span::raw(" ".repeat(VALUE_COL)));
            used = 0;
        }
        if used > 0 {
            spans.push(dim(" · "));
            used += 3;
        }
        spans.push(Span::styled(part.clone(), style(i)));
        used += w;
    }
    lines.push(Line::from(spans));
    lines
}

fn render_detail(f: &mut Frame, area: Rect, app: &App) {
    let Some(r) = app.strategies.selected() else {
        return;
    };
    let text = Style::default().fg(theme::TEXT);
    let width = area.width as usize;
    if let Some(earning) = live_rewards(r) {
        let height = area.height as usize;
        let now = chrono::Utc::now();
        let mut lines = live_rewards::panel(r, earning, &app.strategies, now, width, height);
        // The orders only where a few of them fit.
        if lines.len() + 4 <= height {
            finish_detail(f, area, r, width, &mut lines);
        } else {
            f.render_widget(Paragraph::new(lines), area);
        }
        return;
    }
    let mut paper = trail_parts(&r.stats);
    paper.push(verdict_part(&r.stats));
    let verdict_at = paper.len() - 1;
    let kind = r.kind.as_deref().unwrap_or("(removed)").to_string();
    let mut lines = vec![
        heading(r, vec![(kind, Style::default().fg(theme::DIM))], width),
        Line::from(""),
    ];
    lines.extend(labelled("Paper", &paper, width, |i| {
        if i == verdict_at {
            verdict_style(r.stats.verdict)
        } else {
            text
        }
    }));
    if has_live_record(r) {
        lines.extend(labelled("Live", &trail_parts(&r.live), width, |_| text));
    } else {
        lines.extend(labelled(
            "Live",
            &["no real orders yet".to_string()],
            width,
            |_| Style::default().fg(theme::DIM),
        ));
    }
    lines.extend(labelled("Limits", &limits_parts(r), width, |_| text));
    if r.resting > 0 {
        let resting = [
            format!(
                "{} order{}",
                r.resting,
                if r.resting == 1 { "" } else { "s" }
            ),
            format!("${:.2} committed", r.committed),
        ];
        lines.extend(labelled("Resting", &resting, width, |_| text));
    }
    if r.accrued > 0.0 {
        let rewards = [
            format!("{:+.2} USD", r.accrued),
            "its own estimate".to_string(),
            "unverified".to_string(),
            "not in the record above".to_string(),
        ];
        lines.extend(labelled("Rewards", &rewards, width, |i| {
            if i == 0 {
                text
            } else {
                Style::default().fg(theme::DIM)
            }
        }));
    }
    if r.live_accrued > 0.0 {
        let rewards = [
            format!("{:+.2} USD estimated", r.live_accrued),
            "for the live quotes".to_string(),
            "`poly rewards` shows what was paid".to_string(),
        ];
        lines.extend(labelled("Payout", &rewards, width, |i| {
            if i == 0 {
                text
            } else {
                Style::default().fg(theme::DIM)
            }
        }));
    }
    if let Some(same) = &r.same_quotes {
        lines.extend(labelled("Fills", &same.parts(), width, |_| text));
    }
    if let Some(net) = &r.quoting {
        let mut parts = net.parts();
        parts.push("an estimate, not in the record above".to_string());
        let last = parts.len() - 1;
        lines.extend(labelled("Net", &parts, width, |i| {
            if i == last {
                Style::default().fg(theme::DIM)
            } else {
                text
            }
        }));
    }
    if !r.markouts.is_empty() {
        let mut parts: Vec<String> = r.markouts.iter().map(|m| m.label()).collect();
        let readings = parts.len();
        parts.push("price after each fill against the price paid".to_string());
        lines.extend(labelled("Markout", &parts, width, |i| {
            if i < readings {
                text
            } else {
                Style::default().fg(theme::DIM)
            }
        }));
    }
    lines.extend(upcoming_lines(r, chrono::Utc::now(), width));
    finish_detail(f, area, r, width, &mut lines);
}

/// Games listed under "Coming up" at most.
const UPCOMING_ROWS: usize = 6;

/// When the strategy trades next, and the games it expects to trade in, in
/// local time: nothing for a strategy that names none.
fn upcoming_lines(
    r: &StrategyReport,
    now: chrono::DateTime<chrono::Utc>,
    width: usize,
) -> Vec<Line<'static>> {
    if r.upcoming.is_empty() {
        return Vec::new();
    }
    let text = Style::default().fg(theme::TEXT);
    let quiet = Style::default().fg(theme::DIM);
    let local = |ts: i64| {
        chrono::DateTime::from_timestamp(ts, 0)
            .unwrap_or_default()
            .with_timezone(&chrono::Local)
    };
    let mut lines = Vec::new();
    let next = match r.upcoming.iter().find(|u| u.skip.is_none()) {
        Some(u) => {
            let mut parts = vec![format!(
                "{} buys {}",
                if u.acts_at <= now.timestamp() {
                    "now:".to_string()
                } else {
                    local(u.acts_at).format("%a %H:%M").to_string()
                },
                u.pick
            )];
            if let Some(p) = u.price {
                parts.push(format!("ask {p:.2}"));
            }
            parts.push(format!("kick-off {}", local(u.start).format("%H:%M")));
            parts
        }
        None => vec!["none of the coming games is in its price band".to_string()],
    };
    lines.extend(labelled("Next", &next, width, |i| {
        if i == 0 {
            text
        } else {
            quiet
        }
    }));
    lines.push(Line::from(""));
    // A list the engine has not renewed for an hour says how old it is.
    let stale = r
        .upcoming_at
        .as_deref()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .filter(|at| now.signed_duration_since(*at) > chrono::Duration::hours(1));
    let heading = match stale {
        Some(at) => format!(
            "Coming up (local time, as of {})",
            at.with_timezone(&chrono::Local).format("%m-%d %H:%M")
        ),
        None => "Coming up (local time)".to_string(),
    };
    lines.push(Line::from(vec![Span::raw("  "), dim(heading)]));
    let game_w = width.saturating_sub(2 + 15 + 2 + 6 + 2).clamp(12, 48);
    for u in r.upcoming.iter().take(UPCOMING_ROWS) {
        let mut spans = vec![
            Span::raw("  "),
            Span::styled(
                format!("{:<15}", local(u.start).format("%a %m-%d %H:%M")),
                quiet,
            ),
            Span::raw("  "),
            Span::styled(format!("{:<game_w$}", truncate(&u.game, game_w)), text),
            Span::raw("  "),
            Span::styled(
                u.price.map_or("    —".to_string(), |p| format!("{p:>5.2}")),
                text,
            ),
        ];
        if let Some(why) = &u.skip {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(format!("skips: {why}"), quiet));
        }
        lines.push(Line::from(spans));
    }
    if r.upcoming.len() > UPCOMING_ROWS {
        lines.push(Line::from(dim(format!(
            "  and {} more",
            r.upcoming.len() - UPCOMING_ROWS
        ))));
    }
    lines
}

/// The latest orders under the record, as many as the pane has room for.
fn finish_detail(
    f: &mut Frame,
    inner: Rect,
    r: &StrategyReport,
    width: usize,
    lines: &mut Vec<Line<'static>>,
) {
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::raw("  "), dim("ACTIVITY")]));
    if r.recent.is_empty() {
        lines.push(Line::from(dim("  None yet.")));
    }
    // As many as the pane has lines left for.
    let room = (inner.height as usize).saturating_sub(lines.len());
    for row in latest_rows(&r.recent, room) {
        lines.push(latest_line(&row, r.mode, width));
    }
    f.render_widget(Paragraph::new(std::mem::take(lines)), inner);
}

/// How it stands when it quotes live for liquidity rewards: its row and its
/// panel then show that instead of a betting record.
fn live_rewards(r: &StrategyReport) -> Option<&LiveRewards> {
    r.live_rewards.as_ref().filter(|_| r.mode == Mode::Live)
}

/// Longest outcome name a merged quote spells out.
const OUTCOME_W: usize = 10;

/// One row of the latest-orders list: an order, or the two sides of a quote
/// in one market, first outcome first.
struct LatestRow<'a> {
    first: &'a IntentRow,
    second: Option<&'a IntentRow>,
    /// The order it took the place of, where that is all that became of it.
    was: Option<&'a IntentRow>,
}

/// How long after an order was pulled another counts as its replacement.
const REPLACED_WITHIN_MINS: i64 = 10;

impl LatestRow<'_> {
    /// Whether `self` replaced `older`: the same order at another price,
    /// asked for as the old one was pulled.
    fn replaced(&self, older: &LatestRow) -> bool {
        let time = |r: &IntentRow| chrono::DateTime::parse_from_rfc3339(&r.ts).ok();
        let pulled = |r: &IntentRow| {
            r.status == "cancelled" && r.reason.as_deref().is_none_or(|r| r == "no longer quoted")
        };
        let same = |a: &IntentRow, b: &IntentRow| {
            !a.condition_id.is_empty()
                && a.condition_id == b.condition_id
                && a.outcome == b.outcome
                && a.mode == b.mode
                && a.side == b.side
                && (a.size - b.size).abs() < 1e-9
                && pulled(b)
        };
        let second = match (self.second, older.second) {
            (Some(a), Some(b)) => same(a, b),
            (None, None) => true,
            _ => false,
        };
        second
            && same(self.first, older.first)
            && time(self.first)
                .zip(time(older.first))
                .is_some_and(|(a, b)| (a - b).num_minutes() < REPLACED_WITHIN_MINS)
    }
}

/// Whether `a` and `b` are the two sides of one quote: the same market,
/// mode, side and size, different outcomes, asked for in the same tick.
/// (They are recorded one after the other, moments apart.)
fn same_quote(a: &IntentRow, b: &IntentRow) -> bool {
    let at = |row: &IntentRow| chrono::DateTime::parse_from_rfc3339(&row.ts).ok();
    let together = matches!(
        (at(a), at(b)),
        (Some(a), Some(b)) if (a - b).num_seconds().abs() <= 5
    );
    together
        && !a.condition_id.is_empty()
        && a.condition_id == b.condition_id
        && a.outcome != b.outcome
        && a.mode == b.mode
        && a.side == b.side
        && (a.size - b.size).abs() < 1e-9
}

/// `recent` (newest first) as the rows to show, `max` at most: a quote's two
/// sides are one position and take one row, and an order that only moved to
/// another price is part of the row of the one that replaced it.
fn latest_rows(recent: &[IntentRow], max: usize) -> Vec<LatestRow<'_>> {
    let mut rows: Vec<LatestRow> = Vec::new();
    let mut i = 0;
    while i < recent.len() {
        let row = match recent.get(i + 1) {
            // The older of the two was asked for first.
            Some(older) if same_quote(&recent[i], older) => LatestRow {
                first: older,
                second: Some(&recent[i]),
                was: None,
            },
            _ => LatestRow {
                first: &recent[i],
                second: None,
                was: None,
            },
        };
        i += 1 + row.second.is_some() as usize;
        if let Some(newer) = rows.last_mut().filter(|newer| newer.replaced(&row)) {
            newer.was.get_or_insert(row.first);
        } else if rows.len() == max {
            break;
        } else {
            rows.push(row);
        }
    }
    rows
}

/// What became of an order, as a word.
fn verb(row: &IntentRow) -> &str {
    let buy = row.side == "BUY";
    match row.status.as_str() {
        "resting" if buy => "bid",
        "resting" => "offered",
        "filled" | "partial" if buy => "bought",
        "filled" | "partial" => "sold",
        "cancelled" => "pulled",
        "rejected" => "refused",
        "unfilled" => "missed",
        other => other,
    }
}

fn status_color(status: &str) -> ratatui::style::Color {
    match status {
        "filled" | "partial" => theme::GREEN,
        "resting" => theme::TEXT,
        "rejected" => theme::YELLOW,
        "unknown" => theme::ERROR,
        _ => theme::DIM,
    }
}

/// `row` on one line of `width` columns: when, what became of the order, the
/// order, its market and why. The market gives way first, then the reason;
/// neither ever takes a second line. `mode` is the strategy's: an order of
/// another says so.
fn latest_line(row: &LatestRow, mode: Mode, width: usize) -> Line<'static> {
    let a = row.first;
    let chars = |s: &str| s.chars().count();
    let at = chrono::DateTime::parse_from_rfc3339(&a.ts)
        .map(|at| at.with_timezone(&chrono::Local))
        .ok();
    let when = match at {
        Some(at) if width >= 90 => at.format("%m-%d %H:%M").to_string(),
        Some(at) => at.format("%H:%M").to_string(),
        None => "?".to_string(),
    };
    let size = format!("{:.2}", a.size);
    let size = size.trim_end_matches('0').trim_end_matches('.');
    let name = |r: &IntentRow| truncate(&r.outcome, OUTCOME_W);
    // An intent is labelled "question — outcome"; the outcome is in the order.
    let question = a.label.strip_suffix(&format!(" — {}", a.outcome));
    let mut reasons: Vec<String> = Vec::new();
    if a.mode != mode.as_str() {
        reasons.push(a.mode.clone());
    }
    if a.status == "partial" {
        reasons.push("in part".into());
    }
    let mut order = match row.second {
        Some(b) => {
            if a.status != b.status {
                reasons.push(format!("{} {}", name(b), verb(b)));
            }
            match (&a.reason, &b.reason) {
                (Some(x), Some(y)) if x != y => {
                    reasons.push(format!("{}: {x} · {}: {y}", name(a), name(b)))
                }
                (x, y) => reasons.extend(x.clone().or_else(|| y.clone())),
            }
            let (yes, no) = (a.limit_price, b.limit_price);
            format!("{size} at {yes:.3} {} / {no:.3} {}", name(a), name(b))
        }
        None => {
            reasons.extend(a.reason.clone());
            let outcome = question.map_or(String::new(), |_| format!("{} ", name(a)));
            format!("{size} {outcome}at {:.3}", a.limit_price)
        }
    };
    if let Some(was) = row.was {
        order += &format!(", was {:.3}", was.limit_price);
    }
    let label = question.unwrap_or(&a.label);
    let reason = (!reasons.is_empty()).then(|| reasons.join(" · "));

    let verb = match row.second {
        Some(_) if a.status == "resting" => "quoted",
        _ => verb(a),
    };
    let fixed = 2 + chars(&when) + 2 + 9 + chars(&order) + 2;
    // One column stays free at the end.
    let room = width.saturating_sub(fixed + 1);
    // The question keeps this much before the reason is cut.
    let keep = chars(label).min(24);
    // A reason cut down to a few letters says nothing: whole, or a good
    // part of it, or not at all — and then the question has the room.
    let reason = reason.filter(|r| room.saturating_sub(keep + 3) >= chars(r).min(12));
    let reason_w = reason.as_deref().map_or(0, |r| chars(r) + 3);
    let label_w = room
        .saturating_sub(reason_w)
        .max(keep.min(room))
        .max(8)
        .min(chars(label).max(1));
    let reason_room = room.saturating_sub(label_w + 3);

    let gone = a.status == "cancelled";
    let body = Style::default().fg(if gone { theme::DIM } else { theme::TEXT });
    let mut spans = vec![
        Span::raw("  "),
        dim(format!("{when}  ")),
        Span::styled(
            format!("{verb:<9}"),
            Style::default().fg(status_color(&a.status)),
        ),
        Span::styled(
            format!("{order}  {}", truncate_middle(label, label_w)),
            body,
        ),
    ];
    if let Some(reason) = reason {
        spans.push(dim(format!(" · {}", truncate(&reason, reason_room))));
    }
    Line::from(spans)
}

/// The go-live confirmation: what will happen, the paper trail it rests on,
/// and — in red — every way that trail falls short.
pub fn render_live_confirm(f: &mut Frame, area: Rect, app: &App) {
    let Some(r) = app.strategies.confirming() else {
        return;
    };
    let problems = r.stats.trail_problems();
    let text = Style::default().fg(theme::TEXT);
    let width = area.width.saturating_sub(4).min(76);
    let inner_w = width.saturating_sub(2) as usize;

    let mut lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("{} will place real orders.", r.id),
                text.add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
    ];
    lines.extend(labelled("Paper", &trail_parts(&r.stats), inner_w, |_| text));
    lines.extend(labelled("Limits", &limits_parts(r), inner_w, |_| text));
    if !problems.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "The paper trail does not support this:",
                Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
            ),
        ]));
        for problem in &problems {
            lines.push(Line::from(vec![
                Span::raw("  • "),
                Span::styled(problem.clone(), Style::default().fg(theme::RED)),
            ]));
        }
    }

    // Body, a blank line, the key row, and the border.
    let height = (lines.len() as u16 + 4).min(area.height);
    let modal = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    f.render_widget(Clear, modal);
    let warn = !problems.is_empty();
    let block = Block::bordered()
        .title(Span::styled(
            format!(" Go live: {} ", r.id),
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(if warn {
            theme::RED
        } else {
            theme::BORDER_WARNING
        }))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(modal);
    f.render_widget(block, modal);
    let sections = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
    f.render_widget(Paragraph::new(lines), sections[0]);

    let key = |k: &'static str, strong: bool| {
        Span::styled(
            k,
            if strong {
                Style::default().fg(theme::RED).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::DIM)
            },
        )
    };
    let hint = |t: &'static str| Span::styled(t, Style::default().fg(theme::HINT));
    // With a warning, cancelling is the emphasised way out and Enter is not
    // offered.
    let footer = if warn {
        vec![
            key("y", false),
            hint(" go live anyway   "),
            key("Esc/n", true),
            hint(" cancel"),
        ]
    } else {
        vec![
            key("y/Enter", true),
            hint(" go live   "),
            key("Esc/n", false),
            hint(" cancel"),
        ]
    };
    f.render_widget(
        Paragraph::new(Line::from(footer)).alignment(Alignment::Center),
        sections[1],
    );
}

/// A configured strategy with an empty record, for tests.
#[cfg(test)]
pub(crate) fn test_report(id: &str, mode: Mode) -> StrategyReport {
    let empty = crate::engine::stats::compute(&[], chrono::Utc::now());
    StrategyReport {
        id: id.into(),
        kind: Some("follow".into()),
        mode,
        risk: Some(crate::engine::risk::RiskConfig::default()),
        intents: Default::default(),
        last_intent: None,
        stats: empty.clone(),
        live: empty,
        recent: Vec::new(),
        resting: 0,
        committed: 0.0,
        accrued: 0.0,
        live_accrued: 0.0,
        live_today: 0.0,
        live_since: None,
        day_target: None,
        live_worst: None,
        live_rewards: None,
        upcoming: Vec::new(),
        upcoming_at: None,
        same_quotes: None,
        markouts: Vec::new(),
        quoted: Vec::new(),
        quoting: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::Position;
    use crate::engine::live_rewards::{Held, QuotedNow};
    use crate::tui::state::RewardsPaid;
    use crate::tui::{test_app, Screen, Tab};
    use ratatui::{backend::TestBackend, Terminal};

    /// The whole TUI on a `w`x`h` terminal.
    fn terminal_text(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::render(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `n` resolved $5 positions opened `days` ago, `wins` of them +$1 and
    /// the rest −$5. (All wins have no spread, so no t: use a loss for one.)
    fn trail(n: usize, days: i64, wins: usize) -> Stats {
        let now = chrono::Utc::now();
        let opened = (now - chrono::Duration::days(days)).to_rfc3339();
        let positions: Vec<Position> = (0..n)
            .map(|i| Position {
                token_id: format!("t{i}"),
                event_slug: format!("e{i}"),
                label: String::new(),
                cost: 5.0,
                exposure: 0.0,
                opened_at: opened.clone(),
                pnl: Some(if i < wins { 1.0 } else { -5.0 }),
            })
            .collect();
        crate::engine::stats::compute(&positions, now)
    }

    fn app_with(reports: Vec<StrategyReport>) -> App {
        let mut app = test_app();
        app.active_tab = Tab::Strategies;
        app.strategies.reports = reports;
        app.strategies.loaded = true;
        app.strategies.running = true;
        app
    }

    #[test]
    fn loading_empty_error_and_stopped_states_are_explicit() {
        let mut app = test_app();
        app.active_tab = Tab::Strategies;
        assert!(terminal_text(&mut app, 120, 30).contains("Loading…"));

        let mut app = app_with(Vec::new());
        let text = terminal_text(&mut app, 120, 30);
        assert!(!text.contains("Engine not running"), "{text}");
        assert!(text.contains("No strategies configured."));
        assert!(text.contains("Add a [[strategy]] to"));

        app.strategies.running = false;
        app.strategies.error = Some("strategies.toml: strategy 'x': unknown kind".into());
        let text = terminal_text(&mut app, 120, 30);
        assert!(text.contains("Engine not running"), "{text}");
        assert!(text.contains("unknown kind"));

        // Pinned to another machine: it says where, not that nothing runs.
        app.strategies.runs_on = Some("poly".into());
        let text = terminal_text(&mut app, 120, 30);
        assert!(text.contains("Engine runs on poly"), "{text}");
        assert!(!text.contains("Engine not running"));
    }

    #[test]
    fn the_engines_state_shows_on_every_tab() {
        let mut app = app_with(vec![test_report("a", Mode::Paper)]);
        app.active_tab = Tab::Markets;
        let bar = |app: &mut App| {
            let text = terminal_text(app, 140, 30);
            text.lines().next().unwrap().to_string()
        };
        assert!(bar(&mut app).contains("● engine "), "{}", bar(&mut app));
        app.strategies.running = false;
        assert!(bar(&mut app).contains("● engine stopped"));
        app.strategies.runs_on = Some("poly".into());
        assert!(bar(&mut app).contains("● engine on poly"));
    }

    #[test]
    fn the_list_sets_real_money_apart_from_paper() {
        let mut proven = test_report("rabbit", Mode::Live);
        proven.stats = trail(40, 30, 39);
        proven.live = trail(3, 2, 2);
        let mut bets = test_report("bets", Mode::Paper);
        bets.stats = trail(40, 30, 39);
        // Listed live first, whatever the order of the config.
        let mut app = app_with(vec![bets, proven, test_report("cohort", Mode::Off)]);
        app.strategies.selected = 1;
        let text = terminal_text(&mut app, 140, 30);
        let at = |part: &str| text.find(part).unwrap_or_else(|| panic!("{part}\n{text}"));
        assert!(at("REAL MONEY") < at("▌ rabbit") && at("▌ rabbit") < at("PAPER"));
        assert!(at("PAPER") < at("  bets"));
        // Each by the record of the money it trades.
        let below = |name: &str| {
            let mut lines = text.lines().skip_while(|l| !l.contains(name));
            (lines.next().unwrap(), lines.next().unwrap())
        };
        let (row, doing) = below("▌ rabbit");
        assert!(row.contains("-3.00"), "{row}");
        assert!(doing.contains("67% of 3 won · too short"), "{doing}");
        let (row, doing) = below("  bets");
        assert!(row.contains("+34.00"), "{row}");
        assert!(doing.contains("98% of 40 won · proven"), "{doing}");
        // The detail pane is the selected strategy's.
        assert!(text.contains("rabbit   LIVE "), "{text}");
        assert!(
            text.contains("40 closed · 39 won · +34.00 USD on $200.00"),
            "{text}"
        );
        assert!(text.contains("$5 per order · 20 orders/day"));
        // Off strategies are hidden until asked for.
        assert!(!text.contains("cohort"), "{text}");
        assert!(text.contains("1 off hidden"), "{text}");
        app.strategies.show_off = true;
        let text = terminal_text(&mut app, 140, 30);
        assert!(text.contains("  OFF ") && text.contains("cohort"), "{text}");
        assert!(!text.contains("off hidden"), "{text}");
    }

    #[test]
    fn only_off_strategies_left_says_how_to_show_them() {
        let mut app = app_with(vec![test_report("cohort", Mode::Off)]);
        let text = terminal_text(&mut app, 120, 30);
        assert!(
            text.contains("Every strategy is off — press o to show them."),
            "{text}"
        );
    }

    #[test]
    fn a_narrow_window_shows_one_strategy_and_its_place_in_the_list() {
        let reports = vec![
            test_report("a-rather-long-strategy-name", Mode::Paper),
            test_report("second", Mode::Paper),
            test_report("off", Mode::Off),
        ];
        let mut app = app_with(reports);
        let text = terminal_text(&mut app, 80, 24);
        assert!(
            text.contains("‹ 1 of 2 ›  ↑↓ next strategy · 1 off hidden"),
            "{text}"
        );
        assert!(
            text.contains("a-rather-long-strategy-name  paper"),
            "{text}"
        );
        app.strategies.step(true);
        let text = terminal_text(&mut app, 80, 24);
        assert!(text.contains("‹ 2 of 2 ›"), "{text}");
        assert!(text.contains("  second  paper"), "{text}");
    }

    #[test]
    fn the_selected_strategy_shows_in_a_list_longer_than_the_window() {
        let reports: Vec<_> = (0..30)
            .map(|n| test_report(&format!("strategy-{n:02}"), Mode::Paper))
            .collect();
        let mut app = app_with(reports);
        for selected in [0, 15, 29] {
            app.strategies.selected = selected;
            let text = terminal_text(&mut app, 120, 24);
            let row = format!("▌ strategy-{selected:02}");
            assert!(text.contains(&row), "{row}\n{text}");
        }
    }

    #[test]
    fn latest_intents_show_what_became_of_them_and_why() {
        let mut r = test_report("rabbit", Mode::Paper);
        r.recent = vec![IntentRow {
            ts: "2026-11-12T16:06:31.856325+00:00".into(),
            mode: "paper".into(),
            side: "BUY".into(),
            limit_price: 0.75,
            size: 10.0,
            label: "Fed hikes".into(),
            status: "rejected".into(),
            reason: Some("order $7.50 exceeds the per-order cap $5.00".into()),
            condition_id: "fed".into(),
            outcome: "Yes".into(),
        }];
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, 160, 30);
        let row = text.lines().find(|l| l.contains("Fed hikes")).unwrap();
        // In local time.
        let at = local("2026-11-12T16:06:31Z");
        assert!(
            row.contains(&format!(
                "{at}  refused  10 at 0.750  Fed hikes · order $7.50 exceeds the per-order cap \
                 $5.00"
            )),
            "{row}"
        );
        // An order of the strategy's other mode says so.
        app.strategies.reports[0].recent[0].mode = "live".into();
        let text = terminal_text(&mut app, 160, 30);
        assert!(text.contains("Fed hikes · live · order $7.50"), "{text}");
    }

    fn local(ts: &str) -> String {
        let at: chrono::DateTime<chrono::Utc> = ts.parse().unwrap();
        at.with_timezone(&chrono::Local)
            .format("%m-%d %H:%M")
            .to_string()
    }

    /// An intent of a quote in market `id`, `secs` seconds into 19:52.
    fn quote(id: &str, outcome: &str, price: f64, secs: u32, status: &str) -> IntentRow {
        IntentRow {
            ts: format!("2026-11-12T19:52:{secs:02}.123456+00:00"),
            mode: "paper".into(),
            side: "BUY".into(),
            limit_price: price,
            size: 50.0,
            label: format!("Will {id} be the next to leave the Cabinet before 2029? — {outcome}"),
            status: status.into(),
            reason: (status == "cancelled").then(|| "no longer quoted".to_string()),
            condition_id: id.into(),
            outcome: outcome.into(),
        }
    }

    fn app_with_recent(recent: Vec<IntentRow>) -> App {
        let mut r = test_report("quotes", Mode::Paper);
        r.recent = recent;
        app_with(vec![r])
    }

    /// The lines of the latest-orders list, as drawn.
    fn latest_text(recent: Vec<IntentRow>, w: u16) -> Vec<String> {
        latest_text_at(recent, w, 30)
    }

    fn latest_text_at(recent: Vec<IntentRow>, w: u16, h: u16) -> Vec<String> {
        let text = terminal_text(&mut app_with_recent(recent), w, h);
        let heading = text.lines().find(|l| l.contains("ACTIVITY")).unwrap();
        let from = heading.chars().take_while(|c| *c != 'A').count();
        text.lines()
            .skip_while(|l| !l.contains("ACTIVITY"))
            .skip(1)
            .map(|l| l.chars().skip(from).collect::<String>())
            .take_while(|l| l.contains(" at 0."))
            .collect()
    }

    #[test]
    fn the_two_sides_of_a_quote_take_one_row_at_every_width() {
        // Newest first, as the ledger hands them over.
        let recent = vec![
            quote("Lutnick", "No", 0.37, 40, "resting"),
            quote("Lutnick", "Yes", 0.57, 40, "resting"),
        ];
        for w in [80, 100, 140, 160] {
            let rows = latest_text(recent.clone(), w);
            assert_eq!(rows.len(), 1, "{w}: {rows:#?}");
            assert!(
                rows[0].contains("quoted   50 at 0.570 Yes / 0.370 No  Will"),
                "{w}: {}",
                rows[0]
            );
            // The outcome is in the order, not repeated after the question.
            assert!(!rows[0].contains("— Yes") && !rows[0].contains("— No"));
        }
        let wide = latest_text(recent, 160);
        let at = local("2026-11-12T19:52:40Z");
        assert!(wide[0].starts_with(&at), "{}", wide[0]);
        assert!(wide[0].contains("before 2029?"), "{}", wide[0]);
    }

    #[test]
    fn a_quote_that_only_moved_is_one_row_with_its_last_price() {
        let pair = |yes, no, secs, status| {
            [
                quote("Lutnick", "No", no, secs, status),
                quote("Lutnick", "Yes", yes, secs, status),
            ]
        };
        // Moved twice: it was at 0.470 before.
        let recent = [
            pair(0.57, 0.37, 40, "resting"),
            pair(0.47, 0.47, 20, "cancelled"),
            pair(0.45, 0.49, 0, "cancelled"),
        ]
        .concat();
        let rows = latest_text(recent.clone(), 160);
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert!(
            rows[0].contains("0.570 Yes / 0.370 No, was 0.470"),
            "{}",
            rows[0]
        );

        // Pulled for a reason of its own, it stays a row.
        let mut pulled = recent.clone();
        for side in &mut pulled[2..4] {
            side.reason = Some("guard: a trade at 0.140".into());
        }
        let rows = latest_text(pulled, 160);
        assert_eq!(rows.len(), 2, "{rows:#?}");
        assert!(rows[1].contains("pulled"), "{}", rows[1]);
        assert!(rows[1].contains("guard: a trade at"), "{}", rows[1]);

        // So does one pulled long before, and one of another market.
        let mut old = recent.clone();
        for side in &mut old[2..] {
            side.ts = side.ts.replace("T19:52", "T18:52");
        }
        assert_eq!(latest_text(old, 160).len(), 2);
        let mut other = recent;
        for side in &mut other[2..] {
            side.condition_id = "Rubio".into();
        }
        assert_eq!(latest_text(other, 160).len(), 2);
    }

    #[test]
    fn sides_that_fared_differently_are_each_named() {
        let mut refused = quote("Lutnick", "No", 0.37, 40, "rejected");
        refused.reason = Some("exposure over the cap $10.00".into());
        let rows = latest_text(
            vec![refused, quote("Lutnick", "Yes", 0.57, 40, "resting")],
            180,
        );
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert!(
            rows[0].contains("quoted ")
                && rows[0].contains("No refused · exposure over the cap $10.00"),
            "{}",
            rows[0]
        );
    }

    #[test]
    fn only_the_two_sides_of_one_quote_are_merged() {
        // Two markets quoted in the same tick, and a lone order.
        let mut alone = quote("Bessent", "Yes", 0.60, 5, "filled");
        alone.label = "Bessent out? — Yes".into();
        let rows = latest_text(
            vec![
                quote("Rubio", "No", 0.26, 41, "resting"),
                quote("Rubio", "Yes", 0.64, 41, "resting"),
                quote("Lutnick", "No", 0.37, 40, "resting"),
                quote("Lutnick", "Yes", 0.57, 40, "resting"),
                alone,
            ],
            160,
        );
        assert_eq!(rows.len(), 3, "{rows:#?}");
        for (row, expected) in rows.iter().zip([
            "0.640 Yes / 0.260 No  Will Rubio",
            "0.570 Yes / 0.370 No  Will Lutnick",
            "bought   50 Yes at 0.600  Bessent out?",
        ]) {
            assert!(row.contains(expected), "{row}");
        }
        // The same market on a later tick is another quote, not the other side.
        let rows = latest_text(
            vec![
                quote("Lutnick", "No", 0.37, 40, "resting"),
                quote("Lutnick", "Yes", 0.57, 10, "resting"),
            ],
            140,
        );
        assert_eq!(rows.len(), 2, "{rows:#?}");
    }

    #[test]
    fn the_list_fills_the_pane_and_none_runs_past_it() {
        let recent: Vec<IntentRow> = (0..40)
            .flat_map(|n| {
                let id = format!("Candidate{n}");
                [
                    quote(&id, "No", 0.37, 59 - n, "cancelled"),
                    quote(&id, "Yes", 0.57, 59 - n, "cancelled"),
                ]
            })
            .collect();
        for w in [80u16, 100, 140] {
            // A taller terminal shows more of them, down to the status bar.
            let short = latest_text_at(recent.clone(), w, 30).len();
            let tall = latest_text_at(recent.clone(), w, 45);
            assert!(short >= 8, "{w}: {short}");
            assert_eq!(tall.len(), short + 15, "{w}");
            let text = terminal_text(&mut app_with_recent(recent.clone()), w, 45);
            let last = text.lines().nth(43).unwrap();
            assert!(last.contains("pulled"), "{w}: {last}");
            for row in &tall {
                assert!(row.contains("pulled   50 at 0.570 Yes"), "{w}: {row}");
                // Free of the window's edge, so nothing is cut off by it.
                assert!(row.ends_with(' '), "{w}: {row:?}");
            }
        }
    }

    #[test]
    fn resting_orders_are_listed_only_when_there_are_some() {
        let mut r = test_report("quotes", Mode::Paper);
        let mut app = app_with(vec![r.clone()]);
        assert!(!terminal_text(&mut app, 120, 30).contains("Resting"));

        r.resting = 2;
        r.committed = 8.34;
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, 120, 30);
        assert!(
            text.contains("Resting 2 orders · $8.34 committed"),
            "{text}"
        );
    }

    #[test]
    fn estimated_rewards_are_shown_as_unverified_and_apart_from_the_record() {
        let mut r = test_report("quotes", Mode::Paper);
        let mut app = app_with(vec![r.clone()]);
        assert!(!terminal_text(&mut app, 140, 30).contains("Rewards"));

        r.accrued = 12.345;
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, 140, 30);
        assert!(
            text.contains(
                "Rewards +12.35 USD · its own estimate · unverified · not in the record above"
            ),
            "{text}"
        );
        // The record itself is untouched by it.
        let row = text.lines().find(|l| l.contains("▌ quotes")).unwrap();
        assert!(row.contains("+0.00"), "{row}");
    }

    #[test]
    fn live_fills_are_set_against_the_tapes_for_the_same_quotes() {
        let mut r = test_report("quotes", Mode::Live);
        r.same_quotes = Some(crate::engine::ledger::SameQuotes {
            since: "2026-12-09T10:00:00+00:00".into(),
            quotes: 3,
            live_shares: 2.0,
            tape_shares: 18.0,
        });
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, 140, 30);
        assert!(
            text.contains("Fills   exchange 2.00 sh · tape 18.00 sh · 3 quotes since 2026-12-09"),
            "{text}"
        );
    }

    /// A strategy quoting one market live for rewards, with $4.43 of them
    /// paid since its first live day and $8.86 lost on fills.
    fn app_with_a_pilot() -> App {
        let now = chrono::Utc::now();
        let mut r = test_report("pilot", Mode::Live);
        r.kind = Some("rewards".into());
        r.live_accrued = 6.37;
        r.live_today = 0.13;
        r.live_since = Some("2026-12-09".into());
        r.day_target = Some(1.6);
        r.live = trail(3, 2, 2);
        // Paper notes that live quoting makes beside the point stay out.
        r.accrued = 1.0;
        r.live_rewards = Some(LiveRewards {
            quoting: vec![QuotedNow {
                condition_id: "c".into(),
                question: "Dune?".into(),
                per_day: Some(1.12),
                note: Some("exchange: 4.0% of a $28/day pool".into()),
                expires: now + chrono::Duration::minutes(40),
            }],
            committed: 18.6,
            pnl: -8.86,
            ..Default::default()
        });
        let mut app = app_with(vec![r, test_report("bets", Mode::Paper)]);
        app.strategies.rewards_counted = [(now.date_naive(), 0.13)].into();
        app.strategies.rewards_paid = Some(RewardsPaid {
            by_day: [("2026-12-11", 1.21), ("2026-12-16", 3.22)]
                .map(|(day, usd)| (day.parse().unwrap(), usd))
                .into(),
            read_at: now,
        });
        app
    }

    #[test]
    fn a_live_rewards_strategy_has_a_row_and_a_panel_of_its_own() {
        let mut app = app_with_a_pilot();
        for width in [80, 100, 140] {
            let text = terminal_text(&mut app, width, 40);
            if width >= LIST_FROM {
                // What it does stands where others show a betting record, and
                // its P&L is rewards paid and fills together.
                let mut lines = text.lines().skip_while(|l| !l.contains("▌ pilot"));
                assert!(lines.next().unwrap().contains("-4.43"), "{text}");
                let doing = lines.next().unwrap();
                assert!(doing.contains("quoting 1 · $1.12/day"), "{text}");
            }
            for part in [
                "pilot   LIVE   quoting 1 market · $1.12/day",
                "Today   $0.13 of $1.00",
                "QUOTING",
                "ACTIVITY",
            ] {
                assert!(text.contains(part), "{part}\n{text}");
            }
            let quoted = text.lines().find(|l| l.contains("Dune?")).unwrap();
            for cell in ["$1.12", "4.0%", "$28"] {
                assert!(quoted.contains(cell), "{quoted}");
            }
            for gone in ["Paper  ", "Payout", "Limits", "its own estimate"] {
                assert!(!text.contains(gone), "{gone}\n{text}");
            }
        }
    }

    #[test]
    fn a_pilots_row_says_what_keeps_it_from_quoting() {
        let mut app = app_with_a_pilot();
        // Its row and the one under it, without the pane beside them.
        let row = |app: &mut App| {
            let text = terminal_text(app, 100, 30);
            let lines = text.lines().skip_while(|l| !l.contains("▌ pilot"));
            lines
                .take(2)
                .map(|l| l.chars().take(33).collect::<String>())
                .collect::<String>()
        };
        // The payouts not read, what it made is not known.
        let paid = app.strategies.rewards_paid.take();
        let unread = row(&mut app);
        assert!(unread.contains(" — "), "{unread}");
        app.strategies.rewards_paid = paid;

        app.strategies.running = false;
        assert!(row(&mut app).contains("stopped"));
        app.strategies.running = true;

        let live = |app: &mut App| app.strategies.reports[0].live_rewards.clone().unwrap();
        let mut idle = live(&mut app);
        idle.quoting.clear();
        idle.committed = 0.0;
        app.strategies.reports[0].live_rewards = Some(idle.clone());
        assert!(row(&mut app).contains("idle"));

        idle.held = vec![Held {
            token_id: "t".into(),
            condition_id: "c".into(),
            question: "Dune?".into(),
            outcome: "Yes".into(),
            shares: 20.0,
            cost: 0.14,
            offered: None,
        }];
        app.strategies.reports[0].live_rewards = Some(idle.clone());
        let holding = row(&mut app);
        assert!(holding.contains("holding 1"), "{holding}");
        assert!(holding.contains("-4.43"), "{holding}");

        idle.held.clear();
        app.strategies.reports[0].live_rewards = Some(idle);
        let today = chrono::Utc::now().date_naive();
        app.strategies.rewards_counted.insert(today, 1.61);
        assert!(row(&mut app).contains("done for today"));

        // Taken off live trading, it is a strategy like any other.
        app.strategies.reports[0].mode = Mode::Paper;
        let text = terminal_text(&mut app, 100, 30);
        assert!(text.contains("Limits  "), "{text}");
        assert!(row(&mut app).contains("nothing closed yet"));
    }

    #[test]
    fn the_net_of_quoting_is_shown_as_an_estimate_at_every_width() {
        let mut r = test_report("quotes", Mode::Paper);
        r.quoting = Some(crate::engine::QuotingNet {
            est_rewards: 8.0,
            fill_pnl: -9.4,
            net: -1.4,
            market_days: 4,
            fills: 2,
            open_fills: 1,
            fill_rate: Some(50.0),
            break_even_rate: Some(21.3),
        });
        for width in [80, 140] {
            let mut app = app_with(vec![r.clone()]);
            let text = terminal_text(&mut app, width, 30);
            assert!(text.contains("Net     +8.00 est. rewards"), "{text}");
            for part in [
                "-9.40 on settled fills",
                "net -1.40",
                "2 fills in 4 market-days (50.0 per 100)",
                "breaks even at 21.3 per 100",
                "1 fill still open, not counted",
                "an estimate, not in the record above",
            ] {
                assert!(text.contains(part), "{part}\n{text}");
            }
        }
    }

    #[test]
    fn markouts_are_shown_apart_from_the_record_at_every_width() {
        let mut r = test_report("quotes", Mode::Paper);
        let mut app = app_with(vec![r.clone()]);
        assert!(!terminal_text(&mut app, 140, 30).contains("Markout"));

        r.markouts = vec![
            crate::engine::ledger::Markout {
                horizon_secs: 3600,
                fills: 3,
                per_share: -0.012,
                usd: -0.48,
            },
            crate::engine::ledger::Markout {
                horizon_secs: 86_400,
                fills: 1,
                per_share: 0.03,
                usd: 0.6,
            },
        ];
        for width in [80, 140] {
            let mut app = app_with(vec![r.clone()]);
            let text = terminal_text(&mut app, width, 30);
            assert!(
                text.contains("Markout 1h -1.2¢/share (-$0.48, 3 fills)"),
                "{text}"
            );
            assert!(text.contains("1d +3.0¢/share (+$0.60, 1 fill)"), "{text}");
            assert!(text.contains("price after each fill"), "{text}");
        }
    }

    #[test]
    fn upcoming_games_show_the_next_buy_and_what_it_skips() {
        use crate::engine::strategy::Upcoming;
        let now = chrono::Utc::now().timestamp();
        let game = |start: i64, game: &str, pick: &str, price: f64, skip: Option<&str>| Upcoming {
            start,
            acts_at: start - 3600,
            game: game.into(),
            pick: pick.into(),
            price: Some(price),
            skip: skip.map(Into::into),
        };
        let mut r = test_report("soccer", Mode::Paper);
        r.stats = trail(7, 9, 7);
        r.upcoming = vec![
            game(
                now + 7200,
                "Celtic FC vs. Hibernian FC",
                "Celtic FC",
                0.97,
                Some("ask 0.970 is outside 0.50–0.95"),
            ),
            game(
                now + 86_400,
                "FC Bayern München vs. Hamburger SV",
                "FC Bayern München",
                0.82,
                None,
            ),
        ];
        r.upcoming_at = Some(chrono::Utc::now().to_rfc3339());
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, 160, 40);
        let bayern = chrono::DateTime::from_timestamp(now + 86_400 - 3600, 0)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%a %H:%M")
            .to_string();
        assert!(
            text.contains(&format!(
                "Next    {bayern} buys FC Bayern München · ask 0.82"
            )),
            "{text}"
        );
        assert!(text.contains("Coming up (local time)"), "{text}");
        let celtic = text.lines().find(|l| l.contains("Celtic FC vs.")).unwrap();
        assert!(
            celtic.contains("0.97  skips: ask 0.970 is outside 0.50–0.95"),
            "{celtic}"
        );
        // Seven closed in nine days: what the verdict still waits for.
        assert!(
            text.contains("too short: 23 more closed, 5 more days"),
            "{text}"
        );
    }

    fn confirm_text(stats: Stats, w: u16, h: u16) -> String {
        let mut r = test_report("rabbit", Mode::Paper);
        r.stats = stats;
        let mut app = app_with(vec![r]);
        app.strategies.confirm = Some("rabbit".into());
        app.screen_stack.push(Screen::StrategyLiveConfirm);
        terminal_text(&mut app, w, h)
    }

    #[test]
    fn a_sound_trail_gets_the_plain_confirmation() {
        let text = confirm_text(trail(40, 30, 40), 120, 30);
        assert!(text.contains("Go live: rabbit"), "{text}");
        assert!(text.contains("rabbit will place real orders."));
        assert!(text.contains("y/Enter go live"));
        assert!(!text.contains("does not support this"));
    }

    #[test]
    fn a_short_or_negative_trail_gets_the_warning() {
        let short = confirm_text(trail(12, 6, 12), 120, 30);
        assert!(
            short.contains("The paper trail does not support this:"),
            "{short}"
        );
        assert!(short.contains("• Only 12 closed positions (30 needed)"));
        assert!(short.contains("• Only 6 days of history (14 needed)"));
        assert!(short.contains("y go live anyway"));
        assert!(!short.contains("y/Enter"));

        let negative = confirm_text(trail(40, 30, 20), 120, 30);
        assert!(negative.contains("• Net P&L is -80.00 USD"), "{negative}");

        // Nothing is cut off on a small terminal.
        let small = confirm_text(trail(12, 6, 12), 80, 24);
        assert!(
            small.contains("• Only 6 days of history (14 needed)"),
            "{small}"
        );
        assert!(small.contains("go live anyway"));
    }
}
