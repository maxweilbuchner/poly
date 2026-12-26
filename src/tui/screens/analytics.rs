//! Research, snapshots: what the snapshot collector has gathered, and how well
//! market prices predicted outcomes. Deliberately simple — the data is kept
//! for later analysis; this tab only shows it is there and growing.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

use super::util::{pad_left, pad_right};
use crate::tui::{theme, AnalyticsStats, App, CALIBRATION_HOURS};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const BAR_W: usize = 20;

/// Height at which both panels fit with their spacer lines. Below it the
/// spacers go and the top panel shrinks to its content, so all ten calibration
/// buckets still fit an 80x24 terminal.
const ROOMY_H: u16 = 22;

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let compact = area.height < ROOMY_H;
    let collected = collected_lines(app, compact);
    let top = if compact {
        collected.len() as u16 + 2
    } else {
        8
    };
    let rows = Layout::vertical([Constraint::Length(top), Constraint::Min(0)]).split(area);
    render_collected(f, rows[0], collected);
    render_calibration(f, rows[1], app, compact);
}

/// The blank line that opens a panel when there is room for it.
fn lead(compact: bool) -> Vec<Line<'static>> {
    if compact {
        vec![]
    } else {
        vec![Line::from("")]
    }
}

fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .title(Span::styled(
            format!(" {} ", title),
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
}

fn spinner(app: &App) -> char {
    SPINNER[(app.tick / 4) as usize % SPINNER.len()]
}

fn row<'a>(label: &'a str, value: Vec<Span<'a>>) -> Line<'a> {
    let mut spans = vec![Span::styled(
        format!("  {:<13}", label),
        Style::default().fg(theme::DIM),
    )];
    spans.extend(value);
    Line::from(spans)
}

fn text(s: String) -> Span<'static> {
    Span::styled(s, Style::default().fg(theme::TEXT))
}

fn dim(s: String) -> Span<'static> {
    Span::styled(s, Style::default().fg(theme::VERY_DIM))
}

// ── Data collected ────────────────────────────────────────────────────────────

fn render_collected(f: &mut Frame, area: Rect, lines: Vec<Line<'static>>) {
    let block = panel("Data collected");
    let inner = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(lines), inner);
}

fn collected_lines(app: &App, compact: bool) -> Vec<Line<'static>> {
    let mut lines = lead(compact);
    match &app.analytics_stats {
        Some(s) => {
            let since = s
                .first_snapshot
                .as_deref()
                .and_then(|t| t.get(..10))
                .map(|d| format!(" · since {}", d))
                .unwrap_or_default();
            lines.push(row(
                "Snapshots",
                vec![
                    text(format!("≈{} rows", compact_count(s.snapshot_rows))),
                    dim(format!(
                        " · {} markets{}",
                        thousands(s.markets_tracked),
                        since
                    )),
                ],
            ));
            lines.push(row("Last pull", last_pull(app)));
            let resolved = s.res_yes + s.res_no + s.res_other;
            let yes_pct = if s.res_yes + s.res_no > 0 {
                format!(
                    " · {:.0}% YES",
                    100.0 * s.res_yes as f64 / (s.res_yes + s.res_no) as f64
                )
            } else {
                String::new()
            };
            let mut res = vec![text(thousands(resolved as u64)), dim(yes_pct)];
            if app.resolutions_new_last_run > 0 {
                res.push(Span::styled(
                    format!(" · +{} last pull", app.resolutions_new_last_run),
                    Style::default().fg(theme::GREEN),
                ));
            }
            lines.push(row("Resolutions", res));
            lines.push(row(
                "Database",
                vec![
                    text(format_bytes(s.db_bytes)),
                    dim(format!(" · {}", display_path(&app.db_path))),
                ],
            ));
        }
        None => {
            lines.push(row("Last pull", last_pull(app)));
            lines.push(Line::from(vec![Span::raw("  "), loading_or_empty(app)]));
        }
    }
    // One line for errors, so the panel keeps its height.
    let error = match (&app.analytics_error, &app.snapshot_error) {
        (Some(err), _) => Some(format!("  Database read failed: {}", err)),
        (None, Some(err)) => Some(format!("  Last pull failed: {}", err)),
        (None, None) => None,
    };
    if let Some(error) = error {
        lines.push(Line::from(Span::styled(
            error,
            Style::default().fg(theme::ERROR),
        )));
    }
    lines
}

fn last_pull(app: &App) -> Vec<Span<'static>> {
    if app.snapshot_in_progress {
        return vec![Span::styled(
            format!(
                "{} Pulling… {} markets",
                spinner(app),
                thousands(app.snapshot_fetched_so_far as u64)
            ),
            Style::default().fg(theme::YELLOW),
        )];
    }
    match app.snapshot_last_at {
        Some(t) => {
            let elapsed = (chrono::Utc::now() - t).num_seconds().max(0) as u64;
            let remaining = (crate::collect::SNAPSHOT_INTERVAL_SECS as u64).saturating_sub(elapsed);
            vec![
                text(format!("{} ago", duration(elapsed))),
                dim(format!(
                    " · {} markets · {}",
                    thousands(app.snapshot_last_count as u64),
                    if !app.hourly_snapshots {
                        "hourly pull off".to_string()
                    } else if remaining == 0 {
                        "next soon".to_string()
                    } else {
                        format!("next in {}", duration(remaining))
                    }
                )),
            ]
        }
        None => vec![dim("not yet this session · press p".to_string())],
    }
}

fn loading_or_empty(app: &App) -> Span<'static> {
    if app.analytics_loading {
        Span::styled(
            format!("{} Reading the database…", spinner(app)),
            Style::default().fg(theme::DIM),
        )
    } else if app.analytics_error.is_some() {
        dim("Could not read the database — press r to retry.".to_string())
    } else {
        dim("No data yet — press p to pull a market snapshot.".to_string())
    }
}

// ── Calibration ───────────────────────────────────────────────────────────────

fn render_calibration(f: &mut Frame, area: Rect, app: &App, compact: bool) {
    let mut title = format!("Calibration · price {}h before close", CALIBRATION_HOURS);
    // In the title rather than under the table, where a short terminal clips it.
    if app.calibration_fetch_total > 0 {
        title.push_str(&format!(
            " · {} pricing {}/{}",
            spinner(app),
            thousands(app.calibration_fetch_done as u64),
            thousands(app.calibration_fetch_total as u64)
        ));
    }
    let block = panel(&title);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(s) = &app.analytics_stats else {
        f.render_widget(
            Paragraph::new(
                [
                    lead(compact),
                    vec![Line::from(vec![Span::raw("  "), loading_or_empty(app)])],
                ]
                .concat(),
            ),
            inner,
        );
        return;
    };
    f.render_widget(Paragraph::new(calibration_lines(s, compact)), inner);
}

fn calibration_lines(s: &AnalyticsStats, compact: bool) -> Vec<Line<'static>> {
    let total: usize = s.calibration.iter().map(|b| b.1).sum();
    let mut lines = lead(compact);
    if total == 0 {
        lines.push(Line::from(vec![
            Span::raw("  "),
            dim("No resolved markets with a price yet.".to_string()),
        ]));
        return lines;
    }

    let header = Style::default().fg(theme::DIM);
    lines.push(Line::from(vec![
        Span::styled(format!("  {}", pad_right("Priced".into(), 10)), header),
        Span::styled(pad_left("Markets".into(), 9), header),
        Span::styled(
            format!("   {}", pad_left("Resolved YES".into(), 12)),
            header,
        ),
    ]));
    for (i, &(yes, n)) in s.calibration.iter().enumerate() {
        let label = format!("{}–{}%", i * 10, i * 10 + 10);
        let mut spans = vec![
            Span::styled(
                format!("  {}", pad_right(label, 10)),
                Style::default().fg(theme::TEXT),
            ),
            Span::styled(
                pad_left(thousands(n as u64), 9),
                Style::default().fg(theme::DIM),
            ),
        ];
        if n == 0 {
            spans.push(dim(format!("   {}", pad_left("—".into(), 12))));
        } else {
            let rate = yes as f64 / n as f64;
            // Calibrated when the YES rate lands inside the bucket's price range.
            let lo = i as f64 / 10.0;
            let color = if (lo..=lo + 0.1).contains(&rate) {
                theme::GREEN
            } else {
                theme::YELLOW
            };
            let filled = ((rate * BAR_W as f64).round() as usize).min(BAR_W);
            spans.push(Span::styled(
                format!("   {}", pad_left(format!("{:.1}%", rate * 100.0), 12)),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw("  "));
            spans.push(Span::styled("█".repeat(filled), Style::default().fg(color)));
            spans.push(dim("░".repeat(BAR_W - filled)));
        }
        lines.push(Line::from(spans));
    }

    lines
}

// ── Formatting ────────────────────────────────────────────────────────────────

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn compact_count(n: u64) -> String {
    match n {
        n if n >= 1_000_000_000 => format!("{:.1}B", n as f64 / 1e9),
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{:.1}K", n as f64 / 1e3),
        n => n.to_string(),
    }
}

fn format_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", b / 1024),
    }
}

fn duration(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h {}m", secs / 3600, secs % 3600 / 60)
    }
}

fn display_path(p: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|h| p.strip_prefix(h).ok().map(|r| r.to_path_buf())) {
        Some(rel) => format!("~/{}", rel.display()),
        None => p.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_formatting() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(48_118_598), "48,118,598");
        assert_eq!(compact_count(48_845_220), "48.8M");
        assert_eq!(format_bytes(31_778_795_520), "29.6 GB");
        assert_eq!(duration(3_000), "50m");
    }
}
