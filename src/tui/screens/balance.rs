use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    symbols,
    text::{Line, Span},
    widgets::{Axis, Block, Chart, Dataset, GraphType, Paragraph},
    Frame,
};

use crate::tui::{is_auth_error, theme, App};

/// Round to cents and collapse IEEE negative zero, so a tiny negative dust sum
/// (or an empty-positions `-0.0`) never renders as "$-0.00".
fn cents(v: f64) -> f64 {
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::vertical([Constraint::Length(4), Constraint::Min(0)]).split(area);

    render_summary_panel(f, chunks[0], app);
    render_net_worth_chart(f, chunks[1], app);
}

fn render_summary_panel(f: &mut Frame, area: Rect, app: &App) {
    let empty_block = Block::bordered()
        .title(Span::styled(
            " Summary ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    if app.loading && app.balance.is_none() {
        f.render_widget(
            Paragraph::new(Span::styled("  Loading…", Style::default().fg(theme::DIM)))
                .block(empty_block),
            area,
        );
        return;
    }

    if app.balance.is_none() {
        if let Some(err) = &app.last_error {
            if is_auth_error(err) {
                let err_str = err.to_string();
                let mut lines = vec![];
                for raw in err_str.lines() {
                    let line = raw.trim_start_matches("  ");
                    if line.starts_with("Hint:") {
                        lines.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(line.to_string(), Style::default().fg(theme::YELLOW)),
                        ]));
                    } else {
                        lines.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(
                                line.to_string(),
                                Style::default()
                                    .fg(theme::ERROR)
                                    .add_modifier(Modifier::BOLD),
                            ),
                        ]));
                    }
                }
                f.render_widget(Paragraph::new(lines).block(empty_block), area);
                return;
            }
        }
        f.render_widget(
            Paragraph::new(Span::styled(
                "  No data. Press r to refresh.",
                Style::default().fg(theme::DIM),
            ))
            .block(empty_block),
            area,
        );
        return;
    }

    let bal = app.balance.unwrap_or(0.0);

    let low_allowance = app.allowance.map(|a| a < 10.0).unwrap_or(false);

    // At the best bid, as the logged history is, so the change windows
    // compare like with like.
    let positions_value: f64 = app
        .positions
        .iter()
        .map(|p| p.value_at(app.position_bids.get(&p.token_id).copied()))
        .sum();
    let total_shares: f64 = app.positions.iter().map(|p| p.size).sum();
    let net_worth = cents(bal + positions_value);
    let max_payout = cents(bal + total_shares);
    let positions_value = cents(positions_value);

    let pos_count = app.positions.len();

    // Net-worth change over fixed windows, in place of an extrapolated
    // per-annum return. Deposits and withdrawals are NOT taken out: Data API
    // v2 does list DEPOSIT/WITHDRAWAL activity rows, but its own cumulative
    // `deposits`/`withdrawals`/`cashflow_net` fields come back null ("source
    // uncovered") and wallets with hundreds of trades show no deposit row at
    // all, so adjusting by them would be a guess. The panel title says so.
    let now = chrono::Utc::now().timestamp() as f64;
    let change = |window_days: f64| match net_worth_change(
        &app.net_worth_history,
        now,
        net_worth,
        window_days * 86400.0,
    ) {
        Some((usd, pct)) => (
            format!("{} ({:+.1}%)", crate::tui::format_signed_usd(usd), pct),
            if usd >= 0.0 { theme::GREEN } else { theme::RED },
        ),
        None => ("—".to_string(), theme::DIM),
    };
    let (d1_str, d1_color) = change(1.0);
    let (d7_str, d7_color) = change(7.0);
    let (d30_str, d30_color) = change(30.0);

    // Title with metadata
    let mut title_spans = vec![Span::styled(
        " Summary ",
        Style::default()
            .fg(theme::CYAN)
            .add_modifier(Modifier::BOLD),
    )];
    if low_allowance {
        title_spans.push(Span::styled(
            "· ⚠ low allowance ",
            Style::default().fg(theme::BORDER_WARNING),
        ));
    }
    title_spans.push(Span::styled(
        "· changes include deposits & withdrawals ",
        Style::default().fg(theme::VERY_DIM),
    ));

    let block = Block::bordered()
        .title(Line::from(title_spans))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let labels = [
        "Net Worth",
        "Cash",
        "Positions",
        "Max Payout",
        "1d change",
        "7d change",
        "30d change",
    ];
    let value_strs = [
        format!("${:.2}", net_worth),
        format!("${:.2}", bal),
        format!("${:.2} ({})", positions_value, pos_count),
        format!("${:.2}", max_payout),
        d1_str,
        d7_str,
        d30_str,
    ];
    let value_colors = [
        theme::GREEN,
        theme::TEXT,
        theme::TEXT,
        theme::BLUE,
        d1_color,
        d7_color,
        d30_color,
    ];
    let value_bold = [true, true, true, true, true, true, true];

    // Narrow windows drop the longer change windows (the ones the log is
    // least likely to cover), then Max Payout, then the positions value.
    let avail = (inner.width as usize).saturating_sub(2);
    let widths: Vec<usize> = labels
        .iter()
        .zip(&value_strs)
        .map(|(l, v)| l.chars().count().max(v.chars().count()))
        .collect();
    let keep = super::util::summary_columns_that_fit(&widths, &[6, 5, 3, 2], avail);
    let col_w = avail / keep.len().max(1);

    let mut label_spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    for &i in &keep {
        label_spans.push(Span::styled(
            pad_right(labels[i].to_string(), col_w),
            Style::default().fg(theme::DIM),
        ));
    }

    let mut val_spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    for &i in &keep {
        let val = &value_strs[i];
        let mut style = Style::default().fg(value_colors[i]);
        if value_bold[i] {
            style = style.add_modifier(Modifier::BOLD);
        }
        val_spans.push(Span::styled(pad_right(val.clone(), col_w), style));
    }

    f.render_widget(
        Paragraph::new(vec![Line::from(label_spans), Line::from(val_spans)]),
        inner,
    );
}

/// Net-worth change over the last `window` seconds as `(dollars, percent)`,
/// measured from the last logged point at or before the window's start.
/// `None` when there is no such point within half a window of that moment:
/// the log only grows while poly is running, and an older point would pass a
/// longer gap off as this window.
fn net_worth_change(
    history: &[(f64, f64)],
    now: f64,
    net_worth: f64,
    window: f64,
) -> Option<(f64, f64)> {
    let start = now - window;
    let &(t, then) = history.iter().rev().find(|&&(t, _)| t <= start)?;
    if t < start - window / 2.0 || then <= 0.0 {
        return None;
    }
    let usd = net_worth - then;
    Some((usd, usd / then * 100.0))
}

fn pad_right(s: String, width: usize) -> String {
    let len = s.chars().count();
    if len >= width {
        s
    } else {
        let mut out = s;
        out.extend(std::iter::repeat_n(' ', width - len));
        out
    }
}

// ── Net worth time-series chart ──────────────────────────────────────────────

fn render_net_worth_chart(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 4 {
        return;
    }

    let last_label = app
        .net_worth_last_at
        .map(|t| {
            let secs = (chrono::Utc::now() - t).num_seconds().max(0);
            if secs < 60 {
                format!(" last tick {}s ago ", secs)
            } else if secs < 3600 {
                format!(" last tick {}m ago ", secs / 60)
            } else {
                format!(" last tick {}h ago ", secs / 3600)
            }
        })
        .unwrap_or_else(|| " last tick — ".to_string());

    let range = app.net_worth_range;
    let block = Block::bordered()
        .title(Line::from(vec![
            Span::styled(
                " Net Worth ",
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("· {} ", range.label()),
                Style::default().fg(theme::DIM),
            ),
        ]))
        .title(
            Line::from(Span::styled(
                last_label,
                Style::default().fg(theme::VERY_DIM),
            ))
            .right_aligned(),
        )
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let logged: Vec<(f64, f64)> = app
        .net_worth_history
        .iter()
        .filter(|&&(_, y)| y > 0.0)
        .copied()
        .collect();
    let since = range
        .secs()
        .map(|s| chrono::Utc::now().timestamp() as f64 - s);
    let data: Vec<(f64, f64)> = logged
        .iter()
        .filter(|&&(t, _)| since.is_none_or(|s| t >= s))
        .copied()
        .collect();

    if data.len() < 3 {
        let msg = if logged.len() >= 3 {
            format!(
                "Only {} of {} logged points fall in the last {} — press t for a longer range",
                data.len(),
                logged.len(),
                range.label()
            )
        } else if data.is_empty() {
            "Collecting data… first log in ~30s".to_string()
        } else {
            format!("Collecting data… {}/3 points (logs every 5m)", data.len())
        };
        let inner = block.inner(area);
        f.render_widget(block, area);

        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("  "),
                Span::styled(msg, Style::default().fg(theme::VERY_DIM)),
            ])),
            inner,
        );
        return;
    }

    // Compute axis bounds.
    let x_min = data.first().map(|d| d.0).unwrap_or(0.0);
    let x_max = data.last().map(|d| d.0).unwrap_or(1.0);
    let y_min = data.iter().map(|d| d.1).fold(f64::INFINITY, f64::min);
    let y_max = data.iter().map(|d| d.1).fold(f64::NEG_INFINITY, f64::max);

    // Add 5% padding to Y axis.
    let y_range = (y_max - y_min).max(1.0);
    let y_lo = (y_min - y_range * 0.05).max(0.0);
    let y_hi = y_max + y_range * 0.05;

    let x_labels = make_time_labels(x_min, x_max);
    let gridline_values = make_gridline_values(y_lo, y_hi, 5);
    let y_labels: Vec<Span<'static>> = gridline_values
        .iter()
        .map(|&v| Span::styled(format!("${:.0}", v), Style::default().fg(theme::VERY_DIM)))
        .collect();

    // Horizontal gridlines, drawn behind the net-worth line.
    let gridline_data: Vec<Vec<(f64, f64)>> = gridline_values
        .iter()
        .map(|&y| vec![(x_min, y), (x_max, y)])
        .collect();

    let mut datasets: Vec<Dataset> = gridline_data
        .iter()
        .map(|d| {
            Dataset::default()
                .data(d)
                .graph_type(GraphType::Line)
                .marker(symbols::Marker::Dot)
                .style(Style::default().fg(theme::VERY_DIM))
        })
        .collect();
    datasets.push(
        Dataset::default()
            .data(&data)
            .graph_type(GraphType::Line)
            .marker(symbols::Marker::Braille)
            .style(Style::default().fg(theme::GREEN)),
    );

    let chart = Chart::new(datasets)
        .block(block)
        .style(Style::default().bg(theme::PANEL_BG))
        .x_axis(
            Axis::default()
                .bounds([x_min, x_max])
                .labels(x_labels)
                .style(Style::default().fg(theme::VERY_DIM)),
        )
        .y_axis(
            // No axis title: ratatui draws it inside the plot's top row,
            // and every label already carries its "$".
            Axis::default()
                .bounds([y_lo, y_hi])
                .labels(y_labels)
                .style(Style::default().fg(theme::VERY_DIM)),
        );

    f.render_widget(chart, area);
}

pub(super) fn make_time_labels(x_min: f64, x_max: f64) -> Vec<Span<'static>> {
    use chrono::{Local, TimeZone};
    let fmt = if (x_max - x_min) > 86400.0 {
        "%b %d"
    } else {
        "%H:%M"
    };
    let mid = (x_min + x_max) / 2.0;
    [x_min, mid, x_max]
        .iter()
        .map(|&ts| {
            let label = Local
                .timestamp_opt(ts as i64, 0)
                .single()
                .map(|dt| dt.format(fmt).to_string())
                .unwrap_or_default();
            Span::styled(label, Style::default().fg(theme::VERY_DIM))
        })
        .collect()
}

pub(super) fn make_gridline_values(y_lo: f64, y_hi: f64, n: usize) -> Vec<f64> {
    if n < 2 {
        return vec![y_lo, y_hi];
    }
    let step = (y_hi - y_lo) / (n - 1) as f64;
    (0..n).map(|i| y_lo + step * i as f64).collect()
}

#[cfg(test)]
mod tests {
    use super::{cents, net_worth_change};
    use crate::tui::{App, ChartRange, Tab};

    const DAY: f64 = 86400.0;

    #[test]
    fn net_worth_change_needs_a_point_at_the_window_start() {
        let now = 100.0 * DAY;
        // Logged 30h, 26h and 1h ago.
        let history = [
            (now - 30.0 * 3600.0, 80.0),
            (now - 26.0 * 3600.0, 100.0),
            (now - 3600.0, 120.0),
        ];
        // 1d: measured from the 26h point, the last one before the window.
        let (usd, pct) = net_worth_change(&history, now, 110.0, DAY).unwrap();
        assert!((usd - 10.0).abs() < 1e-9 && (pct - 10.0).abs() < 1e-9);
        // 7d and 30d: the log does not reach back that far. No figure.
        assert_eq!(net_worth_change(&history, now, 110.0, 7.0 * DAY), None);
        assert_eq!(net_worth_change(&history, now, 110.0, 30.0 * DAY), None);
        // A point far older than the window start must not stand in for it.
        let stale = [(now - 20.0 * DAY, 50.0), (now - 3600.0, 120.0)];
        assert_eq!(net_worth_change(&stale, now, 110.0, DAY), None);
        assert_eq!(net_worth_change(&[], now, 110.0, DAY), None);
    }

    /// The Balance tab as a `w`×`h` terminal shows it, right margin trimmed.
    fn window_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        app.active_tab = Tab::Balance;
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::render(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .map(|row| row.trim_end().to_string())
            .collect()
    }

    /// $100 cash, no positions, and a net-worth point every 6 hours for 40
    /// days that climbs from $60 to $100.
    fn app_with_history() -> App {
        let mut app = crate::tui::test_app();
        app.balance = Some(100.0);
        app.allowance = Some(1000.0);
        let now = chrono::Utc::now().timestamp() as f64;
        app.net_worth_history = (0..=160)
            .map(|i| (now - (160 - i) as f64 * DAY / 4.0, 60.0 + i as f64 * 0.25))
            .collect();
        app
    }

    const SIZES: [(u16, u16); 3] = [(80, 24), (100, 30), (140, 42)];

    #[test]
    fn summary_shows_net_worth_changes_not_annualized_returns() {
        for (w, h) in SIZES {
            let rows = window_rows(&mut app_with_history(), w, h);
            let text = rows.join("\n");
            assert!(
                text.contains("changes include deposits & withdrawals"),
                "{w}x{h}:\n{text}"
            );
            assert!(!text.contains("Return p."), "{w}x{h}:\n{text}");
            // 1d ago the log read $99.00: +$1.00 on $99.00.
            let i = rows.iter().position(|r| r.contains("1d change")).unwrap();
            assert!(
                rows[i + 1].contains("+$1.00 (+1.0%)"),
                "{w}x{h}: {}",
                rows[i + 1]
            );
            assert!(rows[i].contains("Net Worth  "), "{w}x{h}: {}", rows[i]);
        }
        // Wide windows carry all three; 30d ago the log read $70.00.
        let text = window_rows(&mut app_with_history(), 140, 42).join("\n");
        for cell in [
            "7d change",
            "30d change",
            "+$7.00 (+7.5%)",
            "+$30.00 (+42.9%)",
        ] {
            assert!(text.contains(cell), "missing {cell:?}:\n{text}");
        }
    }

    #[test]
    fn chart_title_names_the_range_and_the_plot_has_no_stray_dollar() {
        for (w, h) in SIZES {
            let mut app = app_with_history();
            for range in [
                ChartRange::All,
                ChartRange::Day,
                ChartRange::Week,
                ChartRange::Month,
            ] {
                app.net_worth_range = range;
                let rows = window_rows(&mut app, w, h);
                let text = rows.join("\n");
                let title = format!(" Net Worth · {} ", range.label());
                assert!(text.contains(&title), "{w}x{h} {title:?}:\n{text}");
                // Y labels sit left of the axis line; none leaks to its right.
                // (A chart row reads: border │ label │ plot.)
                let leaked = rows.iter().any(|r| {
                    r.splitn(3, '│')
                        .nth(2)
                        .is_some_and(|plot| plot.contains('$'))
                });
                assert!(text.contains("│$") && !leaked, "{w}x{h}:\n{text}");
            }
            // 1d holds 5 of the 161 points: the y axis starts near $99.
            app.net_worth_range = ChartRange::Day;
            let text = window_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains("$99") && !text.contains("$60"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn a_range_with_too_few_points_says_so() {
        let mut app = app_with_history();
        // Keep only points older than a day.
        app.net_worth_history.truncate(150);
        app.net_worth_range = ChartRange::Day;
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(
            text.contains("Only 0 of 150 logged points fall in the last 1d"),
            "{text}"
        );
    }

    #[test]
    fn cents_collapses_negative_zero_and_dust() {
        // Negative zero (empty positions sum) → "$0.00", not "$-0.00".
        assert_eq!(format!("{:.2}", cents(-0.0)), "0.00");
        // Sub-cent negative dust rounds to zero without a sign.
        assert_eq!(format!("{:.2}", cents(-0.0001)), "0.00");
        // Genuine values are preserved.
        assert_eq!(format!("{:.2}", cents(-0.01)), "-0.01");
        assert_eq!(format!("{:.2}", cents(75.18)), "75.18");
    }
}
