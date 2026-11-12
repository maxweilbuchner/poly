use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

use super::util::truncate;
use crate::engine::stats::{Stats, Verdict};
use crate::engine::{Mode, StrategyReport};
use crate::tui::{theme, App};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let s = &app.strategies;
    // The table takes what its rows need, the detail pane the rest.
    let table_h = (s.reports.len() as u16 + 5).min(area.height / 2).max(6);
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

fn dim(text: impl Into<String>) -> Span<'static> {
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

fn pnl_span(pnl: f64, text: String) -> Span<'static> {
    let color = if pnl > 0.0 {
        theme::GREEN
    } else if pnl < 0.0 {
        theme::RED
    } else {
        theme::TEXT
    };
    Span::styled(text, Style::default().fg(color))
}

/// Whether the strategy has placed a real order that filled.
fn has_live_record(r: &StrategyReport) -> bool {
    r.live.resolved + r.live.open > 0
}

fn render_table(f: &mut Frame, area: Rect, app: &App) {
    let s = &app.strategies;
    let block = panel("Strategies".into());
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

    // Name, mode, verdict, resolved, paper P&L and open exposure always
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
    head += &format!("{:<5}  {:<9}  {:>8}  ", "MODE", "VERDICT", "RESOLVED");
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
    let first = (s.selected + 1).saturating_sub(room);
    for (i, r) in s.reports.iter().enumerate().skip(first).take(room) {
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

/// A trail in short clauses: "41 resolved", "93% won", "+9.40 USD", ….
fn trail_parts(st: &Stats) -> Vec<String> {
    if st.resolved + st.open == 0 {
        return vec!["nothing yet".into()];
    }
    let mut parts = vec![format!("{} resolved", st.resolved)];
    if st.resolved > 0 {
        parts.push(format!(
            "{:.0}% won",
            100.0 * st.wins as f64 / st.resolved as f64
        ));
        parts.push(format!("{:+.2} USD", st.pnl));
    }
    if let Some(r) = st.return_per_usd {
        parts.push(format!("{:+.1}% per $", 100.0 * r));
    }
    if let Some(t) = st.t {
        parts.push(format!("t {t:+.1}"));
    }
    if st.open > 0 {
        parts.push(format!("{} open", st.open));
    }
    parts.push(format!("{:.0} days", st.days_active.floor()));
    parts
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
const VALUE_COL: usize = 10;

/// `label` followed by `parts` joined with " · ", broken between parts onto
/// further lines that start under the first value, so nothing wraps back to
/// the left edge. `style(i)` styles part `i`.
fn labelled(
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
    let mut paper = trail_parts(&r.stats);
    paper.push(r.stats.verdict.label().into());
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
        parts.push("not in the record above".to_string());
        lines.extend(labelled("Markout", &parts, width, |i| {
            if i < readings {
                text
            } else {
                Style::default().fg(theme::DIM)
            }
        }));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw("  "),
        dim("Latest orders it asked for"),
    ]));
    if r.recent.is_empty() {
        lines.push(Line::from(dim("  None yet.")));
    }
    for row in &r.recent {
        // "2026-11-12T16:06:31…" → "11-12 16:06"
        let when = row.ts.get(5..16).unwrap_or(&row.ts).replace('T', " ");
        let status_color = match row.status.as_str() {
            "filled" | "partial" => theme::GREEN,
            "rejected" => theme::YELLOW,
            "unknown" => theme::ERROR,
            _ => theme::DIM,
        };
        // when(11) + mode(5) + order(24) + status and the gaps between.
        let order = format!("{:<4} {:>7.2} @ {:.3}", row.side, row.size, row.limit_price);
        let fixed = 2 + 11 + 2 + 5 + 2 + order.chars().count() + 2 + 2 + row.status.len();
        let label = truncate(&row.label, width.saturating_sub(fixed + 2).max(8));
        lines.push(Line::from(vec![
            Span::raw("  "),
            dim(format!("{when}  ")),
            mode_span(
                if row.mode == "live" {
                    Mode::Live
                } else {
                    Mode::Paper
                },
                5,
            ),
            Span::styled(format!("  {order}  {label}  "), text),
            Span::styled(row.status.clone(), Style::default().fg(status_color)),
        ]));
        if let Some(reason) = &row.reason {
            let indent = 2 + 11 + 2 + 5 + 2;
            lines.push(Line::from(dim(format!(
                "{}{}",
                " ".repeat(indent),
                truncate(reason, width.saturating_sub(indent).max(8))
            ))));
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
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
        markouts: Vec::new(),
        quoted: Vec::new(),
        quoting: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::{IntentRow, Position};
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
        let row = text.lines().find(|l| l.contains("cohort")).unwrap();
        assert!(row.contains("off") && row.contains("too short"), "{row}");
        // The detail pane is the selected strategy's.
        assert!(text.contains("40 resolved · 98% won · +34.00 USD"));
        assert!(text.contains("$5 per order · 20 orders/day"));
    }

    #[test]
    fn the_table_keeps_its_core_columns_at_80_columns() {
        let mut r = test_report("a-rather-long-strategy-name", Mode::Paper);
        r.stats = trail(40, 30, 40);
        let mut app = app_with(vec![r]);
        for w in [80, 100, 140] {
            let text = terminal_text(&mut app, w, 24);
            let head = text.lines().find(|l| l.contains("STRATEGY")).unwrap();
            for col in ["MODE", "VERDICT", "RESOLVED", "PAPER P&L", "OPEN"] {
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
        }];
        let mut app = app_with(vec![r]);
        let text = terminal_text(&mut app, 140, 30);
        let row = text.lines().find(|l| l.contains("Fed hikes")).unwrap();
        assert!(row.contains("11-12 16:06"), "{row}");
        assert!(row.contains("BUY    10.00 @ 0.750"), "{row}");
        assert!(row.contains("Fed hikes  rejected"), "{row}");
        assert!(!row.contains("exceeds"), "{row}");
        // The reason sits under the order, not wrapped to the left edge.
        let reason = text.lines().find(|l| l.contains("exceeds")).unwrap();
        assert!(
            reason.contains("                      order $7.50 exceeds the per-order cap $5.00"),
            "{reason}"
        );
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
            assert!(text.contains("not in the record above"), "{text}");
        }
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
        assert!(short.contains("• Only 12 resolved positions (30 needed)"));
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
