use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

use super::live_rewards;
use super::util::truncate;
use crate::engine::ledger::IntentRow;
use crate::engine::live_rewards::LiveRewards;
use crate::engine::stats::{Stats, Verdict};
use crate::engine::{Mode, StrategyReport};
use crate::tui::{theme, App};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let s = &app.strategies;
    // The table takes what its rows need, the detail pane the rest.
    let table_h = (s.visible().len() as u16 + 5).min(area.height / 2).max(6);
    let chunks = Layout::vertical([Constraint::Length(table_h), Constraint::Min(0)]).split(area);
    render_table(f, chunks[0], app);
    render_detail(f, chunks[1], app);
}

fn panel(title: String) -> Block<'static> {
    Block::bordered()
        .title(Span::styled(
            format!(" {title} "),
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
}

pub(super) fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), Style::default().fg(theme::DIM))
}

fn mode_span(mode: Mode, width: usize) -> Span<'static> {
    let (text, style) = match mode {
        Mode::Live => (
            "LIVE",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ),
        Mode::Paper => ("paper", Style::default().fg(theme::CYAN)),
        Mode::Off => ("off", Style::default().fg(theme::DIM)),
    };
    Span::styled(format!("{text:<width$}"), style)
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

fn render_table(f: &mut Frame, area: Rect, app: &App) {
    let s = &app.strategies;
    let visible = s.visible();
    let hidden = s.reports.len() - visible.len();
    let mut block = panel("Strategies".into());
    if hidden > 0 {
        block = block.title(Span::styled(
            format!("· {hidden} off hidden "),
            Style::default().fg(theme::YELLOW),
        ));
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    if !s.loaded {
        lines.push(Line::from(dim("  Loading…")));
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }

    lines.push(if s.running {
        Line::from(vec![
            Span::raw("  "),
            Span::styled("Engine running", Style::default().fg(theme::GREEN)),
        ])
    } else if let Some(host) = &s.runs_on {
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("Engine runs on {host}"),
                Style::default().fg(theme::YELLOW),
            ),
            dim(" — not on this machine. The books below are this machine's old copy."),
        ])
    } else {
        Line::from(vec![
            Span::raw("  "),
            Span::styled("Engine not running", Style::default().fg(theme::YELLOW)),
            dim(" — nothing is evaluated. Restart poly or run `poly engine run`."),
        ])
    });
    if let Some(error) = &s.error {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(error.clone(), Style::default().fg(theme::ERROR)),
        ]));
    }

    if s.reports.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "No strategies configured.",
                Style::default().fg(theme::TEXT),
            ),
        ]));
        lines.push(Line::from(dim(format!(
            "  Add a [[strategy]] to {}",
            s.paths.config.display()
        ))));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        return;
    }
    if visible.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(dim(
            "  Every strategy is off — press o to show them.",
        )));
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }

    // Name, mode, verdict, closed, paper P&L and open exposure always
    // show (63 columns). The rest join in this order while they fit.
    let mut spare = (inner.width as usize).saturating_sub(63);
    let mut fits = |cols: usize| {
        let fits = spare >= cols;
        if fits {
            spare -= cols;
        }
        fits
    };
    let live = fits(10);
    let win = fits(6);
    let ret = fits(8);
    let t = fits(7);
    let name_w = if fits(6) { 18 } else { 12 };
    let kind = fits(12);

    let mut head = format!("   {:<name_w$}  ", "STRATEGY");
    if kind {
        head += &format!("{:<10}  ", "KIND");
    }
    head += &format!("{:<5}  {:<9}  {:>8}  ", "MODE", "VERDICT", "CLOSED");
    if win {
        head += &format!("{:>4}  ", "WIN%");
    }
    head += &format!("{:>9}  ", "PAPER P&L");
    if ret {
        head += &format!("{:>6}  ", "RET/$");
    }
    if t {
        head += &format!("{:>5}  ", "T");
    }
    if live {
        head += &format!("{:>8}  ", "LIVE P&L");
    }
    head += &format!("{:>7}", "OPEN");
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        head,
        Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD),
    )));

    // Window the rows around the selection.
    let room = (inner.height as usize).saturating_sub(lines.len()).max(1);
    let at = visible.iter().position(|&i| i == s.selected).unwrap_or(0);
    let first = (at + 1).saturating_sub(room);
    for &i in visible.iter().skip(first).take(room) {
        let r = &s.reports[i];
        let st = &r.stats;
        let dash = || "—".to_string();
        let selected = i == s.selected;
        let text = Style::default().fg(theme::TEXT);
        let mut spans = vec![
            Span::styled(
                if selected { " ▸ " } else { "   " },
                Style::default().fg(theme::CYAN),
            ),
            Span::styled(
                format!("{:<name_w$}  ", truncate(&r.id, name_w)),
                if selected {
                    text.add_modifier(Modifier::BOLD)
                } else {
                    text
                },
            ),
        ];
        if kind {
            spans.push(dim(format!(
                "{:<10}  ",
                truncate(r.kind.as_deref().unwrap_or("(removed)"), 10)
            )));
        }
        spans.push(mode_span(r.mode, 5));
        spans.push(Span::raw("  "));
        if let Some(earning) = live_rewards(r) {
            // The columns from VERDICT to T, as one.
            let status_w = 30 + 6 * win as usize + 8 * ret as usize + 7 * t as usize;
            spans.extend(live_rewards::row_cells(r, earning, s, status_w, live));
            lines.push(Line::from(spans));
            continue;
        }
        spans.push(Span::styled(
            format!("{:<9}  ", st.verdict.label()),
            verdict_style(st.verdict),
        ));
        spans.push(Span::styled(format!("{:>8}  ", st.resolved), text));
        if win {
            spans.push(Span::styled(
                format!(
                    "{:>4}  ",
                    if st.resolved > 0 {
                        format!("{:.0}%", 100.0 * st.wins as f64 / st.resolved as f64)
                    } else {
                        dash()
                    }
                ),
                text,
            ));
        }
        spans.push(pnl_span(st.pnl, format!("{:>+9.2}  ", st.pnl)));
        if ret {
            spans.push(Span::styled(
                format!(
                    "{:>6}  ",
                    st.return_per_usd
                        .map(|v| format!("{:+.1}%", 100.0 * v))
                        .unwrap_or_else(dash)
                ),
                text,
            ));
        }
        if t {
            spans.push(Span::styled(
                format!(
                    "{:>5}  ",
                    st.t.map(|v| format!("{v:+.1}")).unwrap_or_else(dash)
                ),
                text,
            ));
        }
        if live {
            spans.push(if has_live_record(r) {
                pnl_span(r.live.pnl, format!("{:>+8.2}  ", r.live.pnl))
            } else {
                dim(format!("{:>8}  ", "—"))
            });
        }
        spans.push(Span::styled(
            format!("{:>7}", format!("${:.2}", st.exposure + r.live.exposure)),
            text,
        ));
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), inner);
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
    let block = panel(r.id.clone());
    let inner = block.inner(area);
    f.render_widget(block, area);

    let text = Style::default().fg(theme::TEXT);
    let width = inner.width as usize;
    if let Some(earning) = live_rewards(r) {
        let height = inner.height as usize;
        // A balance of nothing is one that could not be read.
        let cash = app.balance.filter(|usd| *usd > 0.0);
        let now = chrono::Utc::now();
        let mut lines = live_rewards::panel(r, earning, &app.strategies, cash, now, width, height);
        // The orders only where a few of them fit. Their times are UTC, the
        // clock times above them local.
        if lines.len() + 4 <= height {
            let heading = "Latest orders it asked for (UTC)";
            finish_detail(f, inner, r, width, &mut lines, heading);
        } else {
            f.render_widget(Paragraph::new(lines), inner);
        }
        return;
    }
    let mut paper = trail_parts(&r.stats);
    paper.push(verdict_part(&r.stats));
    let verdict_at = paper.len() - 1;
    let mut lines = labelled("Paper", &paper, width, |i| {
        if i == verdict_at {
            verdict_style(r.stats.verdict)
        } else {
            text
        }
    });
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
    let heading = "Latest orders it asked for";
    finish_detail(f, inner, r, width, &mut lines, heading);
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
    heading: &'static str,
) {
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::raw("  "), dim(heading)]));
    if r.recent.is_empty() {
        lines.push(Line::from(dim("  None yet.")));
    }
    // As many as the pane has lines left for.
    let room = (inner.height as usize).saturating_sub(lines.len());
    for row in latest_rows(&r.recent, room) {
        lines.push(latest_line(&row, width));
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
/// sides are one position and take one row.
fn latest_rows(recent: &[IntentRow], max: usize) -> Vec<LatestRow<'_>> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < recent.len() && rows.len() < max {
        match recent.get(i + 1) {
            // The older of the two was asked for first.
            Some(older) if same_quote(&recent[i], older) => {
                rows.push(LatestRow {
                    first: older,
                    second: Some(&recent[i]),
                });
                i += 2;
            }
            _ => {
                rows.push(LatestRow {
                    first: &recent[i],
                    second: None,
                });
                i += 1;
            }
        }
    }
    rows
}

fn status_color(status: &str) -> ratatui::style::Color {
    match status {
        "filled" | "partial" => theme::GREEN,
        "rejected" => theme::YELLOW,
        "unknown" => theme::ERROR,
        _ => theme::DIM,
    }
}

/// `row` on one line of `width` columns: when, mode, the order, what it is
/// in, what became of it and why. The question gives way first, then the
/// reason; neither ever takes a second line.
fn latest_line(row: &LatestRow, width: usize) -> Line<'static> {
    let text = Style::default().fg(theme::TEXT);
    let a = row.first;
    let chars = |s: &str| s.chars().count();
    // "2026-11-12T16:06:31…" → "11-12 16:06", or "16:06" where room is short.
    let when = if width >= 100 {
        a.ts.get(5..16).unwrap_or(&a.ts).replace('T', " ")
    } else {
        a.ts.get(11..16).unwrap_or(&a.ts).to_string()
    };
    let mut order = format!("{:<4} {:>7.2} @ {:.3}", a.side, a.size, a.limit_price);
    let mut label = a.label.clone();
    // What became of it, as (text, color) with " · " between.
    let mut outcome: Vec<(String, ratatui::style::Color)> =
        vec![(a.status.clone(), status_color(&a.status))];
    let mut reason = a.reason.clone();
    if let Some(b) = row.second {
        let name = |r: &IntentRow| truncate(&r.outcome, OUTCOME_W);
        order = format!("{order} {} / {:.3} {}", name(a), b.limit_price, name(b));
        // An intent is labelled "question — outcome".
        if let Some(question) = a.label.strip_suffix(&format!(" — {}", a.outcome)) {
            label = question.to_string();
        }
        if a.status != b.status {
            outcome = [a, b]
                .iter()
                .map(|r| (format!("{} {}", name(r), r.status), status_color(&r.status)))
                .collect();
        }
        reason = match (&a.reason, &b.reason) {
            (Some(x), Some(y)) if x != y => Some(format!("{}: {x} · {}: {y}", name(a), name(b))),
            (x, y) => x.clone().or_else(|| y.clone()),
        };
    }

    let outcome_w: usize =
        outcome.iter().map(|(s, _)| chars(s)).sum::<usize>() + 3 * (outcome.len() - 1);
    // Indent, when, mode and order with their gaps, then the gap before the
    // status; the label and the reason share what is left.
    let fixed = 2 + chars(&when) + 2 + 5 + 2 + chars(&order) + 2 + 2 + outcome_w;
    // One column stays free before the border.
    let room = width.saturating_sub(fixed + 1);
    // The question keeps this much before the reason is cut.
    let keep = chars(&label).min(24);
    // A reason cut down to a few letters says nothing: whole, or a good
    // part of it, or not at all — and then the question has the room.
    let reason = reason.filter(|r| room.saturating_sub(keep + 3) >= chars(r).min(12));
    let reason_w = reason.as_deref().map_or(0, |r| chars(r) + 3);
    let label_w = room
        .saturating_sub(reason_w)
        .max(keep.min(room))
        .max(8)
        .min(chars(&label));
    let reason_room = room.saturating_sub(label_w + 3);

    let mut spans = vec![
        Span::raw("  "),
        dim(format!("{when}  ")),
        mode_span(
            if a.mode == "live" {
                Mode::Live
            } else {
                Mode::Paper
            },
            5,
        ),
        Span::styled(format!("  {order}  {}  ", truncate(&label, label_w)), text),
    ];
    for (n, (status, color)) in outcome.into_iter().enumerate() {
        if n > 0 {
            spans.push(dim(" · "));
        }
        spans.push(Span::styled(status, Style::default().fg(color)));
    }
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
        assert!(text.contains("Engine running"), "{text}");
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
    fn rows_show_mode_verdict_and_record() {
        let mut proven = test_report("rabbit", Mode::Live);
        proven.stats = trail(40, 30, 39);
        proven.live = trail(3, 2, 2);
        let mut app = app_with(vec![proven, test_report("cohort", Mode::Off)]);
        let text = terminal_text(&mut app, 140, 30);
        let row = text.lines().find(|l| l.contains("▸ rabbit")).unwrap();
        for cell in ["follow", "LIVE", "proven", "40", "98%", "+34.00", "-3.00"] {
            assert!(row.contains(cell), "{cell} missing from {row}");
        }
        // The detail pane is the selected strategy's.
        assert!(
            text.contains("40 closed · 39 won · +34.00 USD on $200.00"),
            "{text}"
        );
        assert!(text.contains("$5 per order · 20 orders/day"));
        // Off strategies are hidden until asked for.
        assert!(!text.contains("cohort"), "{text}");
        assert!(text.contains("· 1 off hidden"), "{text}");
        app.strategies.show_off = true;
        let text = terminal_text(&mut app, 140, 30);
        let row = text.lines().find(|l| l.contains("cohort")).unwrap();
        assert!(row.contains("off") && row.contains("too short"), "{row}");
        assert!(!text.contains("off hidden"), "{text}");
    }

    #[test]
    fn only_off_strategies_left_says_how_to_show_them() {
        let mut app = app_with(vec![test_report("cohort", Mode::Off)]);
        let text = terminal_text(&mut app, 120, 30);
        assert!(text.contains("· 1 off hidden"), "{text}");
        assert!(
            text.contains("Every strategy is off — press o to show them."),
            "{text}"
        );
    }

    #[test]
    fn the_table_keeps_its_core_columns_at_80_columns() {
        let mut r = test_report("a-rather-long-strategy-name", Mode::Paper);
        r.stats = trail(40, 30, 40);
        let mut app = app_with(vec![r]);
        for w in [80, 100, 140] {
            let text = terminal_text(&mut app, w, 24);
            let head = text.lines().find(|l| l.contains("STRATEGY")).unwrap();
            for col in ["MODE", "VERDICT", "CLOSED", "PAPER P&L", "OPEN"] {
                assert!(head.contains(col), "{w}: {col} missing from {head}");
            }
            let row = text.lines().find(|l| l.contains("▸ a-rather")).unwrap();
            assert!(
                row.contains("paper") && row.contains("+40.00"),
                "{w}: {row}"
            );
        }
    }

    #[test]
    fn latest_intents_show_status_and_reason() {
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
        let text = terminal_text(&mut app, 140, 30);
        let row = text.lines().find(|l| l.contains("Fed hikes")).unwrap();
        assert!(row.contains("11-12 16:06"), "{row}");
        assert!(row.contains("BUY    10.00 @ 0.750"), "{row}");
        // The reason follows the status on the order's own line.
        assert!(
            row.contains("Fed hikes  rejected · order $7.50 exceeds the per-order cap $5.00"),
            "{row}"
        );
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
        let mut r = test_report("quotes", Mode::Paper);
        r.recent = recent;
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, w, h);
        text.lines()
            .skip_while(|l| !l.contains("Latest orders it asked for"))
            .skip(1)
            .take_while(|l| l.contains("BUY") || l.contains("no longer"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn the_two_sides_of_a_quote_take_one_row_at_every_width() {
        // Newest first, as the ledger hands them over: a requote at 19:52:40
        // over the pair of 19:52:10, which it cancelled.
        let recent = vec![
            quote("Lutnick", "No", 0.37, 40, "resting"),
            quote("Lutnick", "Yes", 0.57, 40, "resting"),
            quote("Lutnick", "No", 0.47, 10, "cancelled"),
            quote("Lutnick", "Yes", 0.47, 10, "cancelled"),
        ];
        for w in [80, 100, 140] {
            let rows = latest_text(recent.clone(), w);
            assert_eq!(rows.len(), 2, "{w}: {rows:#?}");
            assert!(
                rows[0].contains("BUY    50.00 @ 0.570 Yes / 0.370 No"),
                "{w}: {}",
                rows[0]
            );
            assert!(rows[0].contains("  resting"), "{w}: {}", rows[0]);
            assert!(
                rows[1].contains("BUY    50.00 @ 0.470 Yes / 0.470 No"),
                "{w}: {}",
                rows[1]
            );
            assert!(rows[1].contains("  cancelled"), "{w}: {}", rows[1]);
            // The outcome is in the order, not repeated after the question.
            assert!(!rows[0].contains("— Yes") && !rows[0].contains("— No"));
        }
        // With room, the question is whole and the reason follows the status.
        let wide = latest_text(recent, 160);
        assert!(
            wide[1].contains("before 2029?  cancelled · no longer quoted"),
            "{}",
            wide[1]
        );
        assert!(wide[0].contains("11-12 19:52"), "{}", wide[0]);
    }

    #[test]
    fn sides_that_fared_differently_are_each_named() {
        let mut refused = quote("Lutnick", "No", 0.37, 40, "rejected");
        refused.reason = Some("strategy exposure $9.40 + $9.40 exceeds the cap $10.00".into());
        let rows = latest_text(
            vec![refused, quote("Lutnick", "Yes", 0.57, 40, "resting")],
            160,
        );
        assert_eq!(rows.len(), 1, "{rows:#?}");
        assert!(
            rows[0].contains("Yes resting · No rejected · strategy exposure"),
            "{}",
            rows[0]
        );
    }

    #[test]
    fn only_the_two_sides_of_one_quote_are_merged() {
        // Two markets quoted in the same tick, and a lone order.
        let mut alone = quote("Bessent", "Yes", 0.60, 5, "filled");
        alone.label = "Bessent out?".into();
        let rows = latest_text(
            vec![
                quote("Rubio", "No", 0.26, 41, "resting"),
                quote("Rubio", "Yes", 0.64, 41, "resting"),
                quote("Lutnick", "No", 0.37, 40, "resting"),
                quote("Lutnick", "Yes", 0.57, 40, "resting"),
                alone,
            ],
            140,
        );
        assert_eq!(rows.len(), 3, "{rows:#?}");
        assert!(
            rows[0].contains("0.640 Yes / 0.260 No  Will Rubio"),
            "{}",
            rows[0]
        );
        assert!(
            rows[1].contains("0.570 Yes / 0.370 No  Will Lutnick"),
            "{}",
            rows[1]
        );
        assert!(
            rows[2].contains("BUY    50.00 @ 0.600  Bessent out?  filled"),
            "{}",
            rows[2]
        );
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
            // A taller terminal shows more of them, down to the border.
            let short = latest_text_at(recent.clone(), w, 30).len();
            let tall = latest_text_at(recent.clone(), w, 50);
            assert!(short >= 8, "{w}: {short}");
            assert_eq!(tall.len(), short + 20, "{w}");
            let text = terminal_text(&mut app_with_recent(recent.clone()), w, 50);
            let last = text.lines().rev().find(|l| l.contains('│')).unwrap();
            assert!(last.contains("BUY"), "{w}: {last}");
            let rows = tall;
            for row in &rows {
                assert!(row.contains("cancelled"), "{w}: {row}");
                // Inside the pane's border, with nothing cut off by it.
                assert!(row.trim_end().ends_with('│'), "{w}: {row}");
                assert!(row.chars().count() <= w as usize, "{w}: {row}");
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
        let row = text.lines().find(|l| l.contains("▸ quotes")).unwrap();
        assert!(row.contains("too short") && row.contains("+0.00"), "{row}");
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
        for (width, status, live_col) in [(80, 30, true), (140, 51, true), (72, 30, false)] {
            let text = terminal_text(&mut app, width, 40);
            let line = |part: &str| text.lines().find(|l| l.contains(part)).unwrap();
            // What it does stands where others show a betting record, and
            // the money columns stay in line with theirs.
            let at = |row: &str, part: &str| {
                let byte = row.find(part).unwrap_or_else(|| panic!("{part}\n{text}"));
                row[..byte].chars().count()
            };
            let (head, row) = (line("STRATEGY"), line("▸ pilot"));
            let doing = "quoting 1 · $0.13 of $1 today";
            assert_eq!(at(row, doing), at(head, "VERDICT"), "{text}");
            assert_eq!(at(row, "$18.60") + 6, at(head, "OPEN") + 4, "{text}");
            if live_col {
                // Rewards paid and fills, together.
                assert_eq!(at(row, "-4.43") + 5, at(head, "LIVE P&L") + 8, "{text}");
                let gap = at(head, "LIVE P&L") - at(head, "VERDICT");
                assert_eq!(gap, status + 2, "{text}");
            }
            let other = line("  bets");
            assert_eq!(at(other, "too short"), at(head, "VERDICT"), "{text}");

            assert!(
                text.contains("Now     quoting 1 market · $1.12/day"),
                "{text}"
            );
            assert!(text.contains("$1.12/day  4.0% of $28/day  Dune?"), "{text}");
            assert!(text.contains("Today   $0.13 estimated"), "{text}");
            assert!(text.contains("Latest orders it asked for (UTC)"), "{text}");
            for gone in ["Paper  ", "Payout", "Limits", "its own estimate"] {
                assert!(!text.contains(gone), "{gone}\n{text}");
            }
        }
    }

    #[test]
    fn a_pilots_row_says_what_keeps_it_from_quoting() {
        let mut app = app_with_a_pilot();
        let row = |app: &mut App| {
            let text = terminal_text(app, 100, 30);
            text.lines()
                .find(|l| l.contains("▸ pilot"))
                .unwrap()
                .to_string()
        };
        // The payouts not read, what it made is not known.
        let paid = app.strategies.rewards_paid.take();
        let unread = row(&mut app);
        assert!(unread.contains("—   $18.60"), "{unread}");
        app.strategies.rewards_paid = paid;

        app.strategies.running = false;
        assert!(row(&mut app).contains("stopped · $0.13 of $1 today"));
        app.strategies.running = true;

        let live = |app: &mut App| app.strategies.reports[0].live_rewards.clone().unwrap();
        let mut idle = live(&mut app);
        idle.quoting.clear();
        idle.committed = 0.0;
        app.strategies.reports[0].live_rewards = Some(idle.clone());
        assert!(row(&mut app).contains("idle · $0.13 of $1 today"));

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
        assert!(
            holding.contains("holding 1 · $0.13 of $1 today"),
            "{holding}"
        );
        assert!(holding.contains("-4.43    $2.80"), "{holding}");

        idle.held.clear();
        app.strategies.reports[0].live_rewards = Some(idle);
        app.strategies.reports[0].live_today = 1.61;
        assert!(row(&mut app).contains("done · $1.61 today"));

        // Taken off live trading, it is a strategy like any other.
        app.strategies.reports[0].mode = Mode::Paper;
        let text = terminal_text(&mut app, 100, 30);
        assert!(text.contains("Limits  "), "{text}");
        assert!(row(&mut app).contains("too short"));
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
        let text = terminal_text(&mut app, 140, 40);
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
