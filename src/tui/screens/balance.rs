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

    let positions_value: f64 = app.positions.iter().map(|p| p.size * p.current_price).sum();
    let total_shares: f64 = app.positions.iter().map(|p| p.size).sum();
    let net_worth = cents(bal + positions_value);
    let max_payout = cents(bal + total_shares);
    let positions_value = cents(positions_value);

    let pos_count = app.positions.len();

    // Return vs first net-worth log entry; annualized over the elapsed window.
    let (pd_str, pd_color, pm_str, pm_color, pa_str, pa_color) = match app.net_worth_history.first()
    {
        Some(&(t0, nw0)) if nw0 > 0.0 && app.net_worth_history.len() >= 2 => {
            let t1 = app.net_worth_history.last().map(|&(t, _)| t).unwrap_or(t0);
            let r = (net_worth - nw0) / nw0;
            let elapsed = (t1 - t0).max(1.0);

            let days = elapsed / 86400.0;
            let months = elapsed / (30.4375 * 86400.0);
            let years = elapsed / (365.25 * 86400.0);

            let calc_ret = |t: f64| {
                if t > 0.0 && (1.0 + r) > 0.0 {
                    (1.0 + r).powf(1.0 / t) - 1.0
                } else {
                    0.0
                }
            };

            let pd = calc_ret(days);
            let pm = calc_ret(months);
            let pa = calc_ret(years);

            let color = |v: f64| if v >= 0.0 { theme::GREEN } else { theme::RED };
            let sign = |v: f64| if v >= 0.0 { "+" } else { "" };
            (
                format!("{}{:.2}%", sign(pd), pd * 100.0),
                color(pd),
                format!("{}{:.2}%", sign(pm), pm * 100.0),
                color(pm),
                format!("{}{:.2}%", sign(pa), pa * 100.0),
                color(pa),
            )
        }
        _ => (
            "—".to_string(),
            theme::DIM,
            "—".to_string(),
            theme::DIM,
            "—".to_string(),
            theme::DIM,
        ),
    };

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
        "Return p.d.",
        "Return p.m.",
        "Return p.a.",
    ];
    let value_strs = [
        format!("${:.2}", net_worth),
        format!("${:.2}", bal),
        format!("${:.2} ({})", positions_value, pos_count),
        format!("${:.2}", max_payout),
        pd_str,
        pm_str,
        pa_str,
    ];
    let value_colors = [
        theme::GREEN,
        theme::TEXT,
        theme::TEXT,
        theme::BLUE,
        pd_color,
        pm_color,
        pa_color,
    ];
    let value_bold = [true, true, true, true, true, true, true];

    // Narrow windows drop the shorter return horizons, then Max Payout.
    let avail = (inner.width as usize).saturating_sub(2);
    let widths: Vec<usize> = labels
        .iter()
        .zip(&value_strs)
        .map(|(l, v)| l.chars().count().max(v.chars().count()))
        .collect();
    let keep = super::util::summary_columns_that_fit(&widths, &[4, 5, 3], avail);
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

    let block = Block::bordered()
        .title(Span::styled(
            " Net Worth ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .title(
            Line::from(Span::styled(
                last_label,
                Style::default().fg(theme::VERY_DIM),
            ))
            .right_aligned(),
        )
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let data: Vec<(f64, f64)> = app
        .net_worth_history
        .iter()
        .filter(|&&(_, y)| y > 0.0)
        .copied()
        .collect();

    if data.len() < 3 {
        let msg = if data.is_empty() {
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
            Axis::default()
                .title(Span::styled("$", Style::default().fg(theme::DIM)))
                .bounds([y_lo, y_hi])
                .labels(y_labels)
                .style(Style::default().fg(theme::VERY_DIM)),
        );

    f.render_widget(chart, area);
}

fn make_time_labels(x_min: f64, x_max: f64) -> Vec<Span<'static>> {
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

fn make_gridline_values(y_lo: f64, y_hi: f64, n: usize) -> Vec<f64> {
    if n < 2 {
        return vec![y_lo, y_hi];
    }
    let step = (y_hi - y_lo) / (n - 1) as f64;
    (0..n).map(|i| y_lo + step * i as f64).collect()
}

#[cfg(test)]
mod tests {
    use super::cents;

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
