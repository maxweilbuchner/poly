use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    symbols,
    text::{Line, Span},
    widgets::{Axis, Block, Chart, Clear, Dataset, GraphType, Paragraph},
    Frame,
};

use crate::tui::widgets::order_book;
use crate::tui::{theme, App, CHART_RANGES};
use crate::types::{PricePoint, Side};
use ratatui::style::Color;

/// Rows the order-book ladders keep before the chart is allowed its panel:
/// borders, the column header, the spread row and four levels a side.
const MIN_BOOKS_HEIGHT: u16 = 12;
/// Rows a chart panel needs to be worth drawing: borders, the time axis and
/// its labels, and four rows of plot.
const MIN_CHART_HEIGHT: u16 = 8;
/// Narrowest ladder panel left beside the trades tape: whole prices, sizes
/// and the user's own resting size.
const MIN_LADDER_WIDTH: u16 = 26;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    // Split into header + price chart + order books and trades

    // Compute header height: borders + stats row + position strip +
    // description rows. The description is a preview capped at 20% of the
    // available height; 'e' opens the full text.
    let mut strip = position_strip(app, area.width);
    // The calibration line rides with the strip, so it too takes its row
    // from the description preview rather than from the chart and ladders.
    strip.extend(calibration_line(app, area.width));
    strip.extend(super::alerts::detail_strip(app));
    let desc_lines = description_line_count(app, area.width, area.height, strip.len());
    let desc_rows: u16 = if desc_lines > 0 {
        1 + desc_lines as u16 // blank + lines
    } else {
        0
    };
    let select_rows: u16 = if app.mouse_select_mode { 1 } else { 0 };
    let header_height =
        2 /* borders */ + 1 /* stats */ + strip.len() as u16 + desc_rows + select_rows;

    // The chart gets a panel only when the ladders keep a readable height
    // below it; shorter terminals collapse it to a one-line summary.
    let rest = area.height.saturating_sub(header_height);
    let chart_height = if rest >= MIN_BOOKS_HEIGHT + MIN_CHART_HEIGHT {
        (rest * 2 / 5).clamp(MIN_CHART_HEIGHT, 16)
    } else {
        1
    };

    let chunks = Layout::vertical([
        Constraint::Length(header_height),
        Constraint::Length(chart_height),
        Constraint::Min(0),
    ])
    .split(area);

    render_header(f, chunks[0], app, strip, desc_lines);
    render_chart(f, chunks[1], app);
    render_books(f, chunks[2], app);
}

/// Count how many lines the description will occupy in the header
/// (including the "..." indicator when truncated).
fn description_line_count(
    app: &App,
    area_width: u16,
    area_height: u16,
    strip_rows: usize,
) -> usize {
    let desc = match &app.selected_market {
        Some(m) => m.description.as_deref().unwrap_or(""),
        None => "",
    };
    if desc.is_empty() {
        return 0;
    }
    let usable = (area_width as usize).saturating_sub(4).max(1);
    let total = wrap_text(desc, usable).len();
    let fifth = (area_height as usize).saturating_sub(7) / 5;
    // The truncation indicator is now appended to the last visible line,
    // so it no longer needs its own row. The position strip takes its rows
    // from the preview, all of them on a short terminal: the full text is
    // one key away, and the chart and ladders below keep their height.
    let cap = fifth.max(2).saturating_sub(1);
    total.min(cap.saturating_sub(strip_rows))
}

/// The user's stake in this market, for the header: what they hold (outcome,
/// size, average and current price, P&L) and their resting orders (count and
/// size per side). One line when both fit `area_width`, two otherwise, none
/// when there is nothing to show.
fn position_strip(app: &App, area_width: u16) -> Vec<Line<'static>> {
    let Some(market) = app.selected_market.as_ref() else {
        return Vec::new();
    };
    let in_market =
        |token: &str| !token.is_empty() && market.outcomes.iter().any(|o| o.token_id == token);
    let dim = Style::default().fg(theme::DIM);
    let text = Style::default().fg(theme::TEXT);
    let sep = || Span::styled("  ·  ", Style::default().fg(theme::VERY_DIM));

    let mut held: Vec<Span<'static>> = Vec::new();
    for p in app
        .positions
        .iter()
        .filter(|p| p.size > 0.0 && in_market(&p.token_id))
    {
        if !held.is_empty() {
            held.push(sep());
        }
        let pnl = p.unrealized_pnl;
        let cost = p.size * p.avg_price;
        let pct = if cost > 0.0 {
            format!(" ({:+.1}%)", pnl / cost * 100.0)
        } else {
            String::new()
        };
        held.push(Span::styled(
            format!("{} ", truncate(&p.outcome, 12)),
            text.add_modifier(Modifier::BOLD),
        ));
        held.push(Span::styled(
            format!(
                "{:.2} @ {:.4} → {:.4}  ",
                p.size, p.avg_price, p.current_price
            ),
            text,
        ));
        held.push(Span::styled("P&L ", dim));
        held.push(Span::styled(
            format!(
                "{}${:.2}{}",
                if pnl < 0.0 { "-" } else { "+" },
                pnl.abs(),
                pct
            ),
            Style::default()
                .fg(change_color(pnl))
                .add_modifier(Modifier::BOLD),
        ));
    }

    let (mut count, mut buy, mut sell) = (0usize, 0.0, 0.0);
    for o in app.market_orders() {
        count += 1;
        match o.side {
            Side::Buy => buy += o.original_size - o.size_matched,
            Side::Sell => sell += o.original_size - o.size_matched,
        }
    }
    let mut resting: Vec<Span<'static>> = Vec::new();
    if count > 0 {
        let mut label = format!("{} resting", count);
        if buy > 0.0 {
            label.push_str(&format!(" · buy {:.2}", buy));
        }
        if sell > 0.0 {
            label.push_str(&format!(" · sell {:.2}", sell));
        }
        resting.push(Span::styled("Orders ", dim));
        resting.push(Span::styled(label, Style::default().fg(theme::BLUE)));
        // `E` amends them, as `[e]` beside the description opens the rules.
        resting.push(Span::styled(
            "  [E] amend",
            Style::default().fg(theme::VERY_DIM),
        ));
    }

    let width = |spans: &[Span]| -> usize { spans.iter().map(|s| s.content.chars().count()).sum() };
    let mut lines = Vec::new();
    if !held.is_empty() {
        let mut spans = vec![Span::raw("  "), Span::styled("Position ", dim)];
        spans.extend(held);
        // Both on one line when the orders fit after the position.
        if !resting.is_empty()
            && width(&spans) + 5 + width(&resting) <= (area_width as usize).saturating_sub(4)
        {
            spans.push(sep());
            spans.append(&mut resting);
        }
        lines.push(Line::from(spans));
    }
    if !resting.is_empty() {
        let mut spans = vec![Span::raw("  ")];
        spans.extend(resting);
        lines.push(Line::from(spans));
    }
    lines
}

/// A band with fewer resolved markets than this is stated as too small
/// rather than turned into a rate.
const MIN_CALIBRATION_SAMPLE: usize = 30;

/// The calibration band the outcome at `index` (of `outcomes`) falls in at
/// `price`: `(band, resolved_this_way, total)`, where `band` is the 10% band
/// of the outcome's own price.
///
/// The table is about the FIRST outcome: bucket `i` counts markets whose
/// first outcome was priced in `[i*10%, (i+1)*10%)` and how many resolved
/// YES. The first outcome reads its bucket directly. The second outcome of a
/// two-outcome market is the complement: priced `q`, the first outcome is at
/// `1 - q` in bucket `j`, so this outcome's band is `9 - j` and it resolved
/// this way whenever that bucket did NOT resolve YES (a No at 85% is a Yes
/// at 15%: band 80–90%, `total - yes` of the 10–20% bucket). Mirrored, the
/// second outcome's band includes its upper edge instead of its lower one:
/// a No at exactly 80% is a Yes at 20% and reads as 70–80%.
///
/// `None` where the table says nothing: any other outcome, and prices
/// outside the 1–99% it counts.
fn calibration_band(
    calibration: &[(usize, usize); 10],
    index: usize,
    outcomes: usize,
    price: f64,
) -> Option<(usize, usize, usize)> {
    match (index, outcomes) {
        (0, _) => {
            let bucket = crate::db::calibration_bucket(price)?;
            let (yes, total) = calibration[bucket];
            Some((bucket, yes, total))
        }
        (1, 2) => {
            let bucket = crate::db::calibration_bucket(1.0 - price)?;
            let (yes, total) = calibration[bucket];
            Some((9 - bucket, total - yes, total))
        }
        _ => None,
    }
}

/// One header line of context for the selected outcome: how often resolved
/// markets priced in its band `CALIBRATION_HOURS` before close went its way.
/// It is that figure and nothing more, so a market further from close than
/// that is told so rather than given an adjusted number. Shortened to fit
/// `area_width`; neutral colours, because it is context and not a signal.
fn calibration_line(app: &App, area_width: u16) -> Option<Line<'static>> {
    let market = app.selected_market.as_ref()?;
    let index = app
        .detail_outcome_index
        .min(market.outcomes.len().saturating_sub(1));
    let price = market.outcomes.get(index)?.price;
    let table = app.analytics_stats.as_ref().map(|s| s.calibration);
    let (band, hits, total) = calibration_band(
        &table.unwrap_or_default(),
        index,
        market.outcomes.len(),
        price,
    )?;

    let dim = Style::default().fg(theme::DIM);
    let mut spans = vec![Span::raw("  "), Span::styled("History ", dim)];
    if table.is_none() {
        // Not read yet: say so, never a rate out of an empty table.
        if !app.analytics_loading {
            return None;
        }
        spans.push(Span::styled("loading…", dim));
        return Some(Line::from(spans));
    }

    let band = format!("{}–{}%", band * 10, band * 10 + 10);
    let hours = crate::tui::CALIBRATION_HOURS;
    if total < MIN_CALIBRATION_SAMPLE {
        spans.push(Span::styled(
            format!("{band} {hours}h before close: not enough history (n={total})"),
            dim,
        ));
        return Some(Line::from(spans));
    }

    let rate = format!("{:.1}%", hits as f64 / total as f64 * 100.0);
    let long = format!(
        "markets priced {band} {hours}h before close resolved this way {rate} of the time (n={total})"
    );
    let short = format!("{band} {hours}h to close → this way {rate} (n={total})");
    let now = format!("  ·  now {:.4}", price);
    let far = seconds_left(market.end_date.as_deref().unwrap_or(""))
        .is_some_and(|secs| secs > hours as i64 * 3_600);
    let caveat = if far { "  ·  not a forecast" } else { "" };
    // Widest form that fits; the caveat outlasts the current price.
    let usable = (area_width as usize).saturating_sub(4 + "History ".len());
    let (body, now, caveat) = [
        (&long, now.as_str(), caveat),
        (&short, now.as_str(), caveat),
        (&short, "", caveat),
    ]
    .into_iter()
    .find(|(body, now, caveat)| {
        body.chars().count() + now.chars().count() + caveat.chars().count() <= usable
    })
    .unwrap_or((&short, "", ""));
    spans.push(Span::styled(body.clone(), Style::default().fg(theme::TEXT)));
    spans.push(Span::styled(now.to_string(), dim));
    spans.push(Span::styled(caveat.to_string(), dim));
    Some(Line::from(spans))
}

/// Truncate a string with an ellipsis to fit within `max` chars.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else if max == 0 {
        String::new()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

/// `desc_lines` is the number of description lines the caller reserved rows
/// for (from `description_line_count`), so the header draws exactly that many.
/// `strip` is the position strip (from `position_strip`), drawn under the
/// stats row.
fn render_header(
    f: &mut Frame,
    area: Rect,
    app: &App,
    strip: Vec<Line<'static>>,
    desc_lines: usize,
) {
    // Title text: the market question itself (the page identity), truncated
    // to fit. Falls back to "Market Detail" while loading.
    let title_text = match &app.selected_market {
        Some(m) => {
            // Reserve borders + side padding (4 chars) when sizing the title.
            let max = (area.width as usize).saturating_sub(4).max(8);
            format!(" {} ", truncate(&m.question, max))
        }
        None => " Market Detail ".to_string(),
    };

    let block = Block::bordered()
        .title(Span::styled(
            title_text,
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let mut lines = match &app.selected_market {
        None => vec![Line::from(Span::styled(
            "  Loading…",
            Style::default().fg(theme::DIM),
        ))],
        Some(m) => {
            let mut lines: Vec<Line> = Vec::new();
            let dim = Style::default().fg(theme::DIM);
            let text = Style::default().fg(theme::TEXT);
            let yellow = Style::default().fg(theme::YELLOW);
            let very_dim = Style::default().fg(theme::VERY_DIM);
            let sep = || Span::styled("  ·  ", very_dim);

            // Stats line: "<category>    Ends <countdown>  ·  Vol <v>  ·  Liq <l>"
            let mut stats: Vec<Span> = vec![Span::styled("  ", Style::default())];
            if let Some(cat) = m.category.as_deref().filter(|s| !s.is_empty()) {
                stats.push(Span::styled(cat.to_string(), text));
                stats.push(sep());
            }

            // Ends countdown (skip the absolute timestamp; the countdown is
            // what traders care about).
            let end = m.end_date.as_deref().unwrap_or("—");
            stats.push(Span::styled("Ends ", dim));
            if let Some((label, color)) = remaining_time(end) {
                stats.push(Span::styled(
                    label,
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ));
            } else {
                stats.push(Span::styled(end.to_string(), text));
            }
            stats.push(sep());
            stats.push(Span::styled("Vol ", dim));
            stats.push(Span::styled(format_volume(m.volume), yellow));
            stats.push(sep());
            stats.push(Span::styled("Liq ", dim));
            stats.push(Span::styled(format_volume(m.liquidity), yellow));
            lines.push(Line::from(stats));
            lines.extend(strip);

            // Description preview; `e` opens the full text
            let desc = m.description.as_deref().unwrap_or("");
            if !desc.is_empty() {
                lines.push(Line::from(""));
                let usable = (area.width as usize).saturating_sub(4).max(1);
                let wrapped = wrap_text(desc, usable);
                let total = wrapped.len();
                let max_desc = desc_lines.min(total);
                let truncated = max_desc < total;
                let visible: Vec<String> = wrapped.into_iter().take(max_desc).collect();
                let last_idx = visible.len().saturating_sub(1);
                for (i, line) in visible.into_iter().enumerate() {
                    if truncated && i == last_idx {
                        lines.push(Line::from(vec![
                            Span::styled("  ", Style::default()),
                            Span::styled(line, dim),
                            Span::styled("…", dim),
                            Span::styled("  [e]", very_dim),
                        ]));
                    } else {
                        lines.push(Line::from(vec![
                            Span::styled("  ", Style::default()),
                            Span::styled(line, dim),
                        ]));
                    }
                }
            }
            lines
        }
    };
    // Outside the description branch: markets without a description (or
    // still loading) must show it too. Its row is reserved in `header_height`.
    if app.mouse_select_mode {
        lines.push(Line::from(Span::styled(
            "  select mode — drag to select, copy with your terminal · v to exit",
            Style::default().fg(theme::YELLOW),
        )));
    }

    let para = Paragraph::new(lines).block(block);
    f.render_widget(para, area);
}

/// What the chart has to show for the selected outcome and range.
enum ChartData<'a> {
    Loading,
    Failed,
    /// Loaded, but fewer than two points: nothing to draw a line through.
    Empty,
    Series(&'a [PricePoint]),
}

impl ChartData<'_> {
    fn message(&self) -> (&'static str, Color) {
        match self {
            ChartData::Loading => ("Loading price history…", theme::DIM),
            ChartData::Failed => ("Price history failed to load — r to retry", theme::YELLOW),
            _ => ("No price history for this range", theme::DIM),
        }
    }
}

/// The selected outcome's name and its price history for the current range.
fn chart_data(app: &App) -> (String, ChartData<'_>) {
    let Some(market) = app.selected_market.as_ref() else {
        return ("Price".to_string(), ChartData::Loading);
    };
    let idx = app
        .detail_outcome_index
        .min(market.outcomes.len().saturating_sub(1));
    let selected = market.outcomes.get(idx).map(|o| o.name.as_str());
    let key = format!("{}:{}", market.condition_id, app.sparkline_interval);
    let Some(series) = app.price_history.get(&key) else {
        let state = if app.price_history_failed.contains(&key) {
            ChartData::Failed
        } else {
            ChartData::Loading
        };
        return (selected.unwrap_or("Price").to_string(), state);
    };
    // Every outcome has its own series: one without a series has nothing to
    // chart, never another outcome's line.
    let found = match selected {
        Some(selected) => series.iter().find(|(name, _)| name == selected),
        None => series.first(),
    };
    match found {
        Some((name, points)) if points.len() >= 2 => (name.clone(), ChartData::Series(points)),
        Some((name, _)) => (name.clone(), ChartData::Empty),
        None => (selected.unwrap_or("Price").to_string(), ChartData::Empty),
    }
}

/// Title spans shared by the chart panel and its one-line form: outcome,
/// last price, change over the range, and the range's high and low.
fn chart_summary(name: &str, points: &[PricePoint]) -> Vec<Span<'static>> {
    let first = points.first().map(|p| p.1).unwrap_or(0.0);
    let last = points.last().map(|p| p.1).unwrap_or(0.0);
    let high = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    let low = points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let change = last - first;
    let pct = if first > 0.0 {
        format!(" ({:+.1}%)", change / first * 100.0)
    } else {
        String::new()
    };
    let dim = Style::default().fg(theme::DIM);
    let text = Style::default().fg(theme::TEXT);
    vec![
        Span::styled(
            format!("{} ", truncate(name, 14)),
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{:.4} ", last), text.add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("{:+.4}{} ", change, pct),
            Style::default().fg(change_color(change)),
        ),
        Span::styled("H ", dim),
        Span::styled(format!("{:.4} ", high), text),
        Span::styled("L ", dim),
        Span::styled(format!("{:.4} ", low), text),
    ]
}

fn change_color(change: f64) -> Color {
    if change < 0.0 {
        theme::RED
    } else {
        theme::GREEN
    }
}

/// The six ranges with the current one highlighted.
fn range_spans(current: &str) -> Vec<Span<'static>> {
    CHART_RANGES
        .iter()
        .map(|r| {
            let style = if *r == current {
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::VERY_DIM)
            };
            Span::styled(format!("{} ", r), style)
        })
        .collect()
}

/// Price chart for the selected outcome: a panel with price and time axes
/// when `area` has the rows for one, a one-line summary otherwise.
fn render_chart(f: &mut Frame, area: Rect, app: &App) {
    let (name, data) = chart_data(app);
    let points = match &data {
        ChartData::Series(points) => Some(*points),
        _ => None,
    };
    let (message, message_color) = data.message();
    let mut ranges = vec![Span::raw(" ")];
    ranges.extend(range_spans(app.sparkline_interval));

    if area.height < MIN_CHART_HEIGHT {
        let mut spans = vec![Span::raw("  ")];
        match points {
            Some(points) => spans.extend(chart_summary(&name, points)),
            None => spans.push(Span::styled(
                format!("{}  {} ", truncate(&name, 14), message),
                Style::default().fg(message_color),
            )),
        }
        spans.extend(ranges);
        f.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    let mut title = vec![Span::raw(" ")];
    match points {
        Some(points) => title.extend(chart_summary(&name, points)),
        None => title.push(Span::styled(
            format!("{} ", truncate(&name, 14)),
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        )),
    }
    let block = Block::bordered()
        .title(Line::from(title))
        .title(Line::from(ranges).right_aligned())
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let Some(points) = points else {
        let para = Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(message, Style::default().fg(message_color)),
        ]))
        .block(block);
        f.render_widget(para, area);
        return;
    };

    let line: Vec<(f64, f64)> = points.iter().map(|&(t, p)| (t as f64, p)).collect();
    let x_min = line.first().map(|d| d.0).unwrap_or(0.0);
    let x_max = line.last().map(|d| d.0).unwrap_or(1.0);
    let mut y_lo = line.iter().map(|d| d.1).fold(f64::INFINITY, f64::min);
    let mut y_hi = line.iter().map(|d| d.1).fold(f64::NEG_INFINITY, f64::max);
    if y_hi - y_lo < 0.002 {
        // A flat range still needs a band to draw the line in.
        y_lo = (y_lo - 0.005).max(0.0);
        y_hi = (y_hi + 0.005).min(1.0);
    }

    // The price axis is labelled with the range's low, middle and high; the
    // time axis with its start, middle and end.
    let gridline_values = make_gridline_values(y_lo, y_hi, 3);
    let y_labels: Vec<Span<'static>> = gridline_values
        .iter()
        .map(|&v| Span::styled(format!("{:.3}", v), Style::default().fg(theme::VERY_DIM)))
        .collect();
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
    let change = line.last().map(|d| d.1).unwrap_or(0.0) - line.first().map(|d| d.1).unwrap_or(0.0);
    datasets.push(
        Dataset::default()
            .data(&line)
            .graph_type(GraphType::Line)
            .marker(symbols::Marker::Braille)
            .style(Style::default().fg(change_color(change))),
    );

    let chart = Chart::new(datasets)
        .block(block)
        .style(Style::default().bg(theme::PANEL_BG))
        .x_axis(
            Axis::default()
                .bounds([x_min, x_max])
                .labels(make_time_labels(x_min, x_max))
                .style(Style::default().fg(theme::VERY_DIM)),
        )
        .y_axis(
            Axis::default()
                .bounds([y_lo, y_hi])
                .labels(y_labels)
                .style(Style::default().fg(theme::VERY_DIM)),
        );

    f.render_widget(chart, area);
}

fn render_books(f: &mut Frame, area: Rect, app: &mut App) {
    // Check staleness: if the last update was more than 15s ago, show a warning.
    const STALE_SECS: u64 = 15;
    let stale_secs = app
        .order_book_updated_at
        .filter(|_| !app.order_books.is_empty())
        .map(|t| t.elapsed().as_secs())
        .filter(|&s| s >= STALE_SECS);

    // Reserve a warning row only when stale.
    let (warn_area, books_area) = if stale_secs.is_some() {
        let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
        (Some(rows[0]), rows[1])
    } else {
        (None, area)
    };

    if let (Some(warn), Some(secs)) = (warn_area, stale_secs) {
        let msg = format!(
            "  ⚠ order book data is {}s old — WS disconnected, polling every 10s  [r refresh]",
            secs
        );
        f.render_widget(
            Paragraph::new(Span::styled(
                msg,
                Style::default().fg(Color::Rgb(200, 140, 40)),
            )),
            warn,
        );
    }

    // The trades tape takes a column on the right while every ladder keeps
    // a usable width beside it.
    let n = app.order_books.len().clamp(1, 4) as u16;
    let tape_width: u16 = if books_area.width >= 96 { 34 } else { 24 };
    let books_area = if books_area.width.saturating_sub(tape_width) / n >= MIN_LADDER_WIDTH {
        let cols = Layout::horizontal([Constraint::Min(0), Constraint::Length(tape_width)])
            .split(books_area);
        render_tape(f, cols[1], app);
        cols[0]
    } else {
        books_area
    };

    if app.order_books.is_empty() {
        let block = Block::bordered()
            .title(Span::styled(
                " Order Books ",
                Style::default().fg(theme::CYAN),
            ))
            .border_style(Style::default().fg(theme::BORDER))
            .style(Style::default().bg(theme::PANEL_BG));
        let msg = if app.loading {
            "Loading…"
        } else {
            "No order book data."
        };
        let para = Paragraph::new(Span::styled(msg, Style::default().fg(theme::DIM))).block(block);
        f.render_widget(para, books_area);
        return;
    }

    // Split horizontally for each outcome
    let n = app.order_books.len().min(4) as u16;
    let constraints: Vec<Constraint> = (0..n).map(|_| Constraint::Ratio(1, n as u32)).collect();
    let cols = Layout::horizontal(constraints).split(books_area);

    for (i, (label, book)) in app.order_books.iter().enumerate() {
        if i >= cols.len() {
            break;
        }
        let selected = i == app.detail_outcome_index;
        order_book::render_with_selection(f, cols[i], Some(book), label, &app.orders, selected);
    }
}

/// Recent public trades on the selected outcome, newest first: time, taker
/// side, price and size. Loaded with the market, then fed by the WebSocket.
fn render_tape(f: &mut Frame, area: Rect, app: &App) {
    use chrono::{Local, TimeZone};

    let market = app.selected_market.as_ref();
    let outcome = market.and_then(|m| {
        m.outcomes.get(
            app.detail_outcome_index
                .min(m.outcomes.len().saturating_sub(1)),
        )
    });
    let condition_id = market.map(|m| m.condition_id.as_str()).unwrap_or("");
    let all = app.trades.get(condition_id);
    let failed = app.trades_failed.contains(condition_id);

    let mut title = vec![Span::styled(
        match outcome {
            Some(o) => format!(" Trades · {} ", truncate(&o.name, 8)),
            None => " Trades ".to_string(),
        },
        Style::default().fg(theme::CYAN),
    )];
    // A failed reload keeps the trades already on screen, marked.
    let stale = failed && all.is_some();
    if stale {
        title.push(Span::styled(
            "⚠ ",
            Style::default().fg(theme::BORDER_WARNING),
        ));
    }
    let block = Block::bordered()
        .title(Line::from(title))
        .border_style(Style::default().fg(if stale {
            theme::BORDER_WARNING
        } else {
            theme::BORDER
        }))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let token_id = outcome.map(|o| o.token_id.as_str()).unwrap_or("");
    let trades: Vec<&crate::types::Trade> = all
        .map(|t| t.iter().filter(|t| t.token_id == token_id).collect())
        .unwrap_or_default();
    if trades.is_empty() {
        // Two short lines: the narrow panel is 22 columns.
        let (msg, color) = match (all, failed) {
            (Some(_), _) => ("No recent trades", theme::DIM),
            (None, true) => ("Trades failed to load\nr to retry", theme::YELLOW),
            (None, false) => ("Loading trades…", theme::DIM),
        };
        let lines: Vec<Line> = msg
            .lines()
            .map(|l| Line::from(Span::styled(l, Style::default().fg(color))))
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }

    // Narrow panels shorten the time and show the side as an arrow.
    let wide = inner.width >= 32;
    let head = Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD);
    let mut lines = vec![Line::from(Span::styled(
        if wide {
            format!(
                " {:<8}  {:<4}  {:<6}  {:>7}",
                "Time", "Side", "Price", "Size"
            )
        } else {
            format!("{:<5}   {:<6} {:>7}", "Time", "Price", "Size")
        },
        head,
    ))];
    let now = chrono::Utc::now().timestamp();
    for t in trades
        .iter()
        .take((inner.height as usize).saturating_sub(1))
    {
        let ts = t.timestamp as i64;
        // Clock time for the last day, the date for anything older.
        let fmt = match (now - ts < 86_400, wide) {
            (true, true) => "%H:%M:%S",
            (true, false) => "%H:%M",
            (false, true) => "%b %d",
            (false, false) => "%m-%d",
        };
        let time = Local
            .timestamp_opt(ts, 0)
            .single()
            .map(|dt| dt.format(fmt).to_string())
            .unwrap_or_default();
        let (label, arrow, color) = match t.side {
            Some(Side::Buy) => ("BUY", "▲", theme::GREEN),
            Some(Side::Sell) => ("SELL", "▼", theme::RED),
            None => ("—", "·", theme::TEXT),
        };
        let size = crate::tui::widgets::order_book::fmt_size(t.size);
        let dim = Style::default().fg(theme::DIM);
        let side = Style::default().fg(color);
        let text = Style::default().fg(theme::TEXT);
        lines.push(Line::from(if wide {
            vec![
                Span::styled(format!(" {:<8}  ", time), dim),
                Span::styled(format!("{:<4}  {:.4}", label, t.price), side),
                Span::styled(format!("  {:>7}", size), text),
            ]
        } else {
            vec![
                Span::styled(format!("{:<5} ", time), dim),
                Span::styled(format!("{} {:.4}", arrow, t.price), side),
                Span::styled(format!(" {:>7}", size), text),
            ]
        }));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// The market's full rules/description as a scrollable overlay on top of the
/// detail screen. Clamps `app.rules_scroll` to the text.
pub fn render_rules(f: &mut Frame, area: Rect, app: &mut App) {
    let popup = crate::tui::ui::centered_rect(90, 90, area);
    f.render_widget(Clear, popup);

    let desc = app
        .selected_market
        .as_ref()
        .and_then(|m| m.description.as_deref())
        .unwrap_or("");
    let wrapped = wrap_text(desc, (popup.width as usize).saturating_sub(6).max(1));
    // Borders and the key-hint row.
    let visible = (popup.height as usize).saturating_sub(3);
    let max_scroll = wrapped.len().saturating_sub(visible);
    app.rules_scroll = app.rules_scroll.min(max_scroll as u16);
    let first = app.rules_scroll as usize;
    let last = (first + visible).min(wrapped.len());

    let block = Block::bordered()
        .title(Span::styled(
            " Rules ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .title(
            Line::from(Span::styled(
                format!(" {}–{} of {} ", first + 1, last, wrapped.len()),
                Style::default().fg(theme::DIM),
            ))
            .right_aligned(),
        )
        .border_style(Style::default().fg(theme::CYAN))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(popup);
    f.render_widget(block, popup);
    let rows = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(inner);

    let lines: Vec<Line> = wrapped[first..last]
        .iter()
        .map(|l| {
            Line::from(vec![
                Span::raw("  "),
                Span::styled(l.clone(), Style::default().fg(theme::TEXT)),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), rows[0]);
    f.render_widget(
        Paragraph::new(Span::styled(
            "  ↑↓ scroll  ·  PgUp/PgDn page  ·  Esc close",
            Style::default().fg(theme::HINT),
        )),
        rows[1],
    );
}

/// Seconds until `end_date` (negative once past); `None` if it cannot be parsed.
fn seconds_left(end_date: &str) -> Option<i64> {
    use chrono::{DateTime, NaiveDate, Utc};

    let end: DateTime<Utc> = DateTime::parse_from_rfc3339(end_date)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            NaiveDate::parse_from_str(&end_date[..end_date.len().min(10)], "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|ndt| ndt.and_utc())
        })?;

    Some(end.signed_duration_since(Utc::now()).num_seconds())
}

/// Returns `(label, color)` for the time remaining until `end_date`.
/// Returns `None` if the date cannot be parsed.
fn remaining_time(end_date: &str) -> Option<(String, Color)> {
    let secs = seconds_left(end_date)?;

    if secs <= 0 {
        return Some(("ended".to_string(), theme::DIM));
    }

    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;

    let label = if days > 0 {
        format!("{}d {}h", days, hours)
    } else if hours > 0 {
        format!("{}h {}m", hours, mins)
    } else {
        format!("{}m", mins)
    };

    let color = if secs < 3_600 {
        theme::RED
    } else if secs < 86_400 {
        theme::YELLOW
    } else {
        theme::DIM
    };

    Some((label, color))
}

fn format_volume(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("${:.1}M", v / 1_000_000.0)
    } else if v >= 1_000.0 {
        format!("${:.1}K", v / 1_000.0)
    } else {
        format!("${:.2}", v)
    }
}

/// Word-wrap `text` into lines of at most `max_width` characters.
fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        if paragraph.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            if current.is_empty() {
                current = word.to_string();
            } else if current.len() + 1 + word.len() <= max_width {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(current);
                current = word.to_string();
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    lines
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
    use super::*;
    use crate::tui::{test_app, test_market};
    use crate::types::{OrderStatus, Trade};
    use ratatui::{backend::TestBackend, Terminal};

    fn screen_text(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), app)).unwrap();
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

    #[test]
    fn select_mode_indicator_shows_with_and_without_description() {
        for desc in [None, Some("Resolves Yes if it happens.".to_string())] {
            let mut market = test_market("0xabc", "Will it happen?", 1000.0);
            market.description = desc.clone();
            let mut app = test_app();
            app.selected_market = Some(market);

            app.mouse_select_mode = true;
            assert!(
                screen_text(&mut app, 100, 30).contains("select mode"),
                "indicator missing (description: {desc:?})"
            );
            app.mouse_select_mode = false;
            assert!(!screen_text(&mut app, 100, 30).contains("select mode"));
        }
    }

    #[test]
    fn header_draws_every_description_row_it_reserves() {
        let mut market = test_market("0xabc", "Will it happen?", 1000.0);
        market.description = Some("word ".repeat(400));
        let mut app = test_app();
        app.selected_market = Some(market);

        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = screen_text(&mut app, w, h);
            let rows: Vec<&str> = text.lines().collect();
            let bottom = rows.iter().position(|r| r.starts_with('└')).unwrap();
            assert!(
                rows[bottom - 1].contains("word"),
                "blank row above the header border at {w}x{h}:\n{text}"
            );
        }
    }

    /// Any cell of a depth bar (full or partial block).
    fn is_bar(c: char) -> bool {
        ('\u{2588}'..='\u{258F}').contains(&c)
    }

    /// A book `levels` deep per side around 0.65: asks from 0.66 up, bids
    /// from 0.64 down, 100 shares more at each step away from the touch.
    fn test_book(token_id: &str, levels: usize) -> crate::types::OrderBook {
        let level = |i: usize, price: f64| crate::types::PriceLevel {
            price,
            size: 100.0 * (i + 1) as f64,
        };
        crate::types::OrderBook {
            token_id: token_id.to_string(),
            asks: (0..levels)
                .map(|i| level(i, 0.66 + 0.01 * i as f64))
                .collect(),
            bids: (0..levels)
                .map(|i| level(i, 0.64 - 0.01 * i as f64))
                .collect(),
        }
    }

    fn app_with_books(levels: usize) -> App {
        let mut app = test_app();
        app.selected_market = Some(test_market("0xabc", "Will it happen?", 1000.0));
        app.order_books = vec![
            ("Yes".to_string(), test_book("0xabc-yes", levels)),
            ("No".to_string(), test_book("0xabc-no", levels)),
        ];
        app
    }

    #[test]
    fn ladder_stacks_asks_over_spread_over_bids_at_every_size() {
        let mut app = app_with_books(30);
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = screen_text(&mut app, w, h);
            let rows: Vec<&str> = text.lines().collect();
            let row_of = |needle: &str| {
                rows.iter()
                    .position(|r| r.contains(needle))
                    .unwrap_or_else(|| panic!("{needle:?} missing at {w}x{h}:\n{text}"))
            };
            // Whole prices on both sides of the touch, in ladder order.
            let (ask, spread, bid) = (row_of("0.6600"), row_of("0.0200"), row_of("0.6400"));
            assert!(ask < spread && spread < bid, "order at {w}x{h}:\n{text}");
            assert!(rows[spread].contains("mid 0.6500"), "{w}x{h}:\n{text}");
            // The second ask sits above the best one: asks grow upwards.
            assert_eq!(row_of("0.6700"), ask - 1, "{w}x{h}:\n{text}");
            assert!(text.contains("▸ Yes"), "selection at {w}x{h}:\n{text}");
            // Size, cumulative size and a depth bar on the second bid level.
            let second_bid = rows[bid + 1];
            assert!(second_bid.contains("200.00"), "{w}x{h}:\n{text}");
            // Beside the trades tape an 80-column ladder has no room for the
            // cumulative column; the bar still shows the depth.
            assert_eq!(second_bid.contains("300.00"), w > 80, "{w}x{h}:\n{text}");
            assert!(second_bid.contains(is_bar), "bar at {w}x{h}:\n{text}");
        }
    }

    #[test]
    fn ladder_fills_the_panel_height() {
        let mut app = app_with_books(30);
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = screen_text(&mut app, w, h);
            let rows: Vec<&str> = text.lines().collect();
            let top = rows.iter().position(|r| r.contains("▸ Yes")).unwrap();
            // Every row inside the panel is used: a header, the spread row
            // and a level on each of the rest.
            let inner = rows.len() - 1 - (top + 1);
            let levels = rows[top..].iter().filter(|r| r.contains(is_bar)).count();
            assert_eq!(levels, inner - 2, "{w}x{h}:\n{text}");
            assert!(levels >= 8, "{levels} levels at {w}x{h}:\n{text}");
        }
    }

    #[test]
    fn ladder_marks_own_resting_orders_with_their_size() {
        let mut app = app_with_books(30);
        app.orders = vec![crate::types::Order {
            id: "o1".into(),
            asset_id: "0xabc-yes".into(),
            side: crate::types::Side::Buy,
            price: 0.63,
            original_size: 50.0,
            size_matched: 12.5,
            status: crate::types::OrderStatus::Live,
            outcome: "Yes".into(),
            market: "0xabc".into(),
            created_at: String::new(),
        }];
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = screen_text(&mut app, w, h);
            let marked: Vec<&str> = text.lines().filter(|r| r.contains('●')).collect();
            assert_eq!(marked.len(), 1, "{w}x{h}:\n{text}");
            // The Yes ladder is the left one: its 0.63 bid carries the marker
            // and the unfilled remainder.
            let left = marked[0].chars().take(w as usize / 2).collect::<String>();
            assert!(left.contains("0.6300"), "{w}x{h}:\n{text}");
            assert!(left.contains("● "), "{w}x{h}:\n{text}");
            assert!(left.contains("37.50"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn ladder_keeps_whole_prices_with_four_outcomes_at_80_columns() {
        let mut app = app_with_books(30);
        let extra: Vec<_> = ["A", "B"]
            .iter()
            .map(|n| (n.to_string(), test_book(n, 30)))
            .collect();
        app.order_books.extend(extra);
        let text = screen_text(&mut app, 80, 24);
        let best_ask = text.lines().find(|r| r.contains("0.6600")).unwrap();
        assert_eq!(best_ask.matches("0.6600").count(), 4, "{text}");
        assert_eq!(best_ask.matches("100.00").count(), 4, "{text}");
        // No room for the cumulative column or a bar: both are dropped.
        assert!(!text.contains("Cum") && !text.contains('█'), "{text}");
    }

    /// The detail screen as the app draws it, between the tab bar and the
    /// status bar of a `w`x`h` terminal.
    fn terminal_text(app: &mut App, w: u16, h: u16) -> String {
        app.screen_stack.push(crate::tui::Screen::MarketDetail);
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::render(f, app)).unwrap();
        app.screen_stack.pop();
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

    fn is_braille(c: char) -> bool {
        ('\u{2801}'..='\u{28FF}').contains(&c)
    }

    /// Books plus a 1d history of 30 points climbing from 0.40 to 0.65 for
    /// Yes (and its complement for No), with a wrapped description.
    fn app_with_history() -> App {
        let mut app = app_with_books(30);
        if let Some(m) = app.selected_market.as_mut() {
            m.description = Some("Resolves Yes if it happens. ".repeat(40));
        }
        let yes: Vec<PricePoint> = (0..30u64)
            .map(|i| (1_794_240_000 + i * 2_880, 0.40 + 0.25 * i as f64 / 29.0))
            .collect();
        let no = yes.iter().map(|&(t, p)| (t, 1.0 - p)).collect();
        app.price_history.insert(
            "0xabc:1d".to_string(),
            vec![("Yes".to_string(), yes), ("No".to_string(), no)],
        );
        app
    }

    const YES_SUMMARY: &str = "Yes 0.6500 +0.2500 (+62.5%) H 0.6500 L 0.4000";

    #[test]
    fn chart_spans_the_panel_with_price_and_time_axes() {
        use chrono::{Local, TimeZone};
        let mut app = app_with_history();
        let at = |ts: i64| {
            let t = Local.timestamp_opt(ts, 0).single().unwrap();
            t.format("%H:%M").to_string()
        };
        for (w, h) in [(140u16, 42u16), (100, 30)] {
            let text = terminal_text(&mut app, w, h);
            let rows: Vec<Vec<char>> = text.lines().map(|r| r.chars().collect()).collect();
            let top = text.lines().position(|r| r.contains(YES_SUMMARY));
            let top = top.unwrap_or_else(|| panic!("title missing at {w}x{h}:\n{text}"));
            let title: String = rows[top].iter().collect();
            assert!(title.contains("1h 6h 1d 1w 1m all"), "{w}x{h}:\n{text}");

            // The line reaches from the price axis to the right border even
            // though there are far fewer points than columns.
            let cols: Vec<usize> = rows
                .iter()
                .flat_map(|r| r.iter().enumerate())
                .filter(|(_, c)| is_braille(**c))
                .map(|(x, _)| x)
                .collect();
            let (left, right) = (*cols.iter().min().unwrap(), *cols.iter().max().unwrap());
            let axis_col = rows[top + 1].iter().rposition(|c| *c == '│').unwrap();
            let border = rows[top].iter().position(|c| *c == '┐').unwrap();
            assert!(
                left <= 12,
                "line starts at column {left} at {w}x{h}:\n{text}"
            );
            assert_eq!(right, border - 1, "{w}x{h}:\n{text}");
            assert_eq!(axis_col, border, "plot clipped at {w}x{h}:\n{text}");

            // Price axis: low, middle and high of the range. Time axis: the
            // first and last timestamps, at the two ends of one row.
            for label in ["0.400", "0.525", "0.650"] {
                let labelled = text.contains(&format!("│{label}│"));
                assert!(labelled, "{label} missing at {w}x{h}:\n{text}");
            }
            let (start, end) = (at(1_794_240_000), at(1_794_240_000 + 29 * 2_880));
            // Below the title: the clock in the tab bar can read the same.
            let axis = text
                .lines()
                .skip(top)
                .find(|r| r.trim_end().trim_end_matches('│').ends_with(&end));
            let axis = axis.unwrap_or_else(|| panic!("{end} missing at {w}x{h}:\n{text}"));
            assert!(axis.contains(&start), "{start} missing at {w}x{h}:\n{text}");

            // The ladders below keep their readable minimum.
            let levels = text.lines().filter(|r| r.contains("spread")).count();
            assert_eq!(levels, 1, "{w}x{h}:\n{text}");
            assert!(text.lines().filter(|r| r.contains(is_bar)).count() >= 8);
        }
    }

    #[test]
    fn chart_collapses_to_one_line_on_a_short_terminal() {
        let mut app = app_with_history();
        let text = terminal_text(&mut app, 80, 24);
        let row = text.lines().find(|r| r.contains(YES_SUMMARY));
        let row = row.unwrap_or_else(|| panic!("summary missing:\n{text}"));
        assert!(row.contains("1h 6h 1d 1w 1m all"), "{text}");
        assert!(!text.contains(is_braille), "{text}");
        // The rows go to the ladder instead.
        let levels = text.lines().filter(|r| r.contains(is_bar)).count();
        assert!(levels >= 8, "{levels} levels:\n{text}");
        // The key hints end whole at 80 columns.
        let hints = text.lines().find(|r| r.contains("t range")).unwrap();
        assert!(hints.contains("e rules  o open  ? help"), "{text}");
    }

    #[test]
    fn chart_follows_the_selected_outcome() {
        let mut app = app_with_history();
        app.detail_outcome_index = 1;
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = terminal_text(&mut app, w, h);
            assert!(
                text.contains("No 0.3500 -0.2500 (-41.7%) H 0.6000 L 0.3500"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn chart_follows_the_third_outcome_of_a_three_outcome_market() {
        let mut app = app_with_history();
        let market = app.selected_market.as_mut().unwrap();
        let mut draw = market.outcomes[1].clone();
        draw.name = "Draw".into();
        market.outcomes.push(draw);
        let line = |from: f64, to: f64| -> Vec<PricePoint> {
            (0..30u64)
                .map(|i| {
                    (
                        1_794_240_000 + i * 2_880,
                        from + (to - from) * i as f64 / 29.0,
                    )
                })
                .collect()
        };
        app.price_history.insert(
            "0xabc:1d".to_string(),
            vec![
                ("Yes".to_string(), line(0.40, 0.65)),
                ("No".to_string(), line(0.50, 0.25)),
                ("Draw".to_string(), line(0.10, 0.10)),
            ],
        );
        app.detail_outcome_index = 2;
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = terminal_text(&mut app, w, h);
            assert!(
                text.contains("Draw 0.1000 +0.0000 (+0.0%) H 0.1000 L 0.1000"),
                "{w}x{h}:\n{text}"
            );
            assert!(!text.contains(YES_SUMMARY), "{w}x{h}:\n{text}");
        }
        // An outcome the load has no series for charts nothing, not Yes.
        app.price_history.get_mut("0xabc:1d").unwrap().pop();
        let text = terminal_text(&mut app, 100, 30);
        assert!(text.contains("No price history for this range"), "{text}");
        assert!(!text.contains(YES_SUMMARY), "{text}");
    }

    #[test]
    fn chart_states_loading_failed_and_empty_at_every_size() {
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let mut app = app_with_history();
            app.sparkline_interval = "1w";
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("Loading price history…"), "{w}x{h}:\n{text}");

            app.price_history_failed.insert("0xabc:1w".to_string());
            let text = terminal_text(&mut app, w, h);
            assert!(
                text.contains("Price history failed to load — r to retry"),
                "{w}x{h}:\n{text}"
            );

            app.price_history
                .insert("0xabc:1w".to_string(), vec![("Yes".to_string(), vec![])]);
            let text = terminal_text(&mut app, w, h);
            assert!(
                text.contains("No price history for this range"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    fn trade(token: &str, age_secs: u64, side: Option<Side>, price: f64, size: f64) -> Trade {
        Trade {
            token_id: token.to_string(),
            timestamp: chrono::Utc::now().timestamp() as u64 - age_secs,
            price,
            size,
            side,
        }
    }

    /// `app_with_history` plus a Yes position, two resting orders and a
    /// loaded trade feed with fills on both outcomes.
    fn app_with_stake() -> App {
        let mut app = app_with_history();
        app.positions = vec![crate::types::Position {
            market_id: "0xabc".into(),
            market_question: "Will it happen?".into(),
            outcome: "Yes".into(),
            token_id: "0xabc-yes".into(),
            size: 120.0,
            avg_price: 0.45,
            current_price: 0.52,
            realized_pnl: 0.0,
            unrealized_pnl: 8.4,
            end_date: None,
            neg_risk: false,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        }];
        let order = |side, price, size, matched| crate::types::Order {
            id: "o".into(),
            asset_id: "0xabc-yes".into(),
            side,
            price,
            original_size: size,
            size_matched: matched,
            status: OrderStatus::Live,
            outcome: "Yes".into(),
            market: "0xabc".into(),
            created_at: String::new(),
        };
        app.orders = vec![
            order(Side::Buy, 0.63, 50.0, 12.5),
            order(Side::Sell, 0.70, 20.0, 0.0),
        ];
        app.trades.insert(
            "0xabc".to_string(),
            vec![
                trade("0xabc-yes", 5, Some(Side::Buy), 0.6512, 250.0),
                trade("0xabc-no", 30, Some(Side::Buy), 0.3511, 77.0),
                trade("0xabc-yes", 65, Some(Side::Sell), 0.6487, 1234.5),
                trade("0xabc-yes", 600, None, 0.6433, 15_000.0),
            ],
        );
        app
    }

    #[test]
    fn tape_lists_the_selected_outcomes_trades_at_every_size() {
        let mut app = app_with_stake();
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            app.detail_outcome_index = 0;
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("Trades · Yes"), "{w}x{h}:\n{text}");
            let row = |price: &str| {
                text.lines()
                    .find(|r| r.contains(price))
                    .unwrap_or_else(|| panic!("{price} missing at {w}x{h}:\n{text}"))
            };
            // Side, price and a whole size up against the panel border.
            let (buy, sell) = if w >= 100 {
                ("BUY", "SELL")
            } else {
                ("▲", "▼")
            };
            assert!(row("0.6512").contains(buy), "{w}x{h}:\n{text}");
            assert!(row("0.6512").contains(" 250.00│"), "{w}x{h}:\n{text}");
            assert!(row("0.6487").contains(sell), "{w}x{h}:\n{text}");
            assert!(row("0.6487").contains("1234.50│"), "{w}x{h}:\n{text}");
            assert!(row("0.6433").contains("15.0K│"), "{w}x{h}:\n{text}");
            // Newest first, and only this outcome's fills.
            let pos = |price: &str| text.find(price).unwrap();
            assert!(pos("0.6512") < pos("0.6487") && pos("0.6487") < pos("0.6433"));
            assert!(!text.contains("0.3511"), "{w}x{h}:\n{text}");
            // The ladders beside it keep whole prices and the spread row.
            assert_eq!(
                row("0.6600").matches("0.6600").count(),
                2,
                "{w}x{h}:\n{text}"
            );
            assert!(text.contains("0.0200"), "{w}x{h}:\n{text}");

            app.detail_outcome_index = 1;
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("Trades · No"), "{w}x{h}:\n{text}");
            assert!(text.contains("0.3511"), "{w}x{h}:\n{text}");
            assert!(!text.contains("0.6512"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn tape_states_loading_failed_and_empty_at_every_size() {
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let mut app = app_with_history();
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("Loading trades…"), "{w}x{h}:\n{text}");

            app.trades_failed.insert("0xabc".to_string());
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("│Trades failed to load "), "{w}x{h}:\n{text}");
            assert!(text.contains("│r to retry"), "{w}x{h}:\n{text}");

            app.trades_failed.clear();
            app.trades.insert("0xabc".to_string(), Vec::new());
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("No recent trades"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn position_strip_shows_holding_and_resting_orders() {
        const HELD: &str = "Position Yes 120.00 @ 0.4500 → 0.5200  P&L +$8.40 (+15.6%)";
        const RESTING: &str = "Orders 2 resting · buy 37.50 · sell 20.00";
        let mut app = app_with_stake();
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = terminal_text(&mut app, w, h);
            let held = text.lines().position(|r| r.contains(HELD));
            let held = held.unwrap_or_else(|| panic!("position missing at {w}x{h}:\n{text}"));
            let resting = text.lines().position(|r| r.contains(RESTING));
            let resting = resting.unwrap_or_else(|| panic!("orders missing at {w}x{h}:\n{text}"));
            // One line where both fit, two otherwise.
            assert_eq!(resting - held, usize::from(w < 140), "{w}x{h}:\n{text}");
            // The chart keeps its panel at the two larger sizes.
            assert_eq!(text.contains(is_braille), w > 80, "{w}x{h}:\n{text}");
            assert!(text.lines().filter(|r| r.contains("0.6600")).count() == 1);
        }
    }

    #[test]
    fn position_strip_is_hidden_without_a_stake_in_this_market() {
        let mut app = app_with_stake();
        // A stake in some other market is not this market's.
        app.positions[0].token_id = "0xother-yes".into();
        for o in &mut app.orders {
            o.asset_id = "0xother-yes".into();
        }
        for (w, h) in [(140, 42), (80, 24)] {
            let text = terminal_text(&mut app, w, h);
            assert!(!text.contains("Position Yes"), "{w}x{h}:\n{text}");
            assert!(!text.contains("resting"), "{w}x{h}:\n{text}");
        }
    }

    /// The Analytics table with a distinct count in every bucket.
    fn calibration_table() -> [(usize, usize); 10] {
        [
            (103, 2933),
            (94, 972),
            (175, 807),
            (182, 655),
            (429, 1950),
            (1487, 2771),
            (190, 236),
            (181, 209),
            (207, 223),
            (825, 834),
        ]
    }

    fn with_calibration(mut app: App) -> App {
        app.analytics_stats = Some(crate::tui::AnalyticsStats {
            calibration: calibration_table(),
            ..Default::default()
        });
        app
    }

    #[test]
    fn calibration_band_reads_the_first_outcome_and_complements_the_second() {
        let t = calibration_table();
        // First outcome: its own bucket and that bucket's YES count.
        assert_eq!(calibration_band(&t, 0, 2, 0.85), Some((8, 207, 223)));
        assert_eq!(calibration_band(&t, 0, 2, 0.15), Some((1, 94, 972)));
        // A band starts at its lower edge.
        assert_eq!(calibration_band(&t, 0, 2, 0.80), Some((8, 207, 223)));
        assert_eq!(calibration_band(&t, 0, 2, 0.7999), Some((7, 181, 209)));
        assert_eq!(calibration_band(&t, 0, 2, 0.99), Some((9, 825, 834)));
        assert_eq!(calibration_band(&t, 0, 2, 0.01), Some((0, 103, 2933)));
        // Second outcome: a No at 85% is a Yes at 15%, and went this way
        // whenever that bucket did not resolve YES.
        assert_eq!(calibration_band(&t, 1, 2, 0.85), Some((8, 972 - 94, 972)));
        assert_eq!(calibration_band(&t, 1, 2, 0.15), Some((1, 223 - 207, 223)));
        // Mirrored, its band ends at the upper edge: a No at exactly 80% is
        // a Yes at 20%.
        assert_eq!(calibration_band(&t, 1, 2, 0.80), Some((7, 807 - 175, 807)));
        assert_eq!(calibration_band(&t, 1, 2, 0.8001), Some((8, 972 - 94, 972)));
        // The table counts neither 0 nor 1, nor outcomes past the pair.
        for index in [0, 1] {
            assert_eq!(calibration_band(&t, index, 2, 0.0), None);
            assert_eq!(calibration_band(&t, index, 2, 1.0), None);
        }
        assert_eq!(calibration_band(&t, 1, 3, 0.85), None);
        assert_eq!(calibration_band(&t, 2, 3, 0.85), None);
        // The first outcome of any market is what the table is about.
        assert_eq!(calibration_band(&t, 0, 3, 0.85), Some((8, 207, 223)));
    }

    #[test]
    fn calibration_line_fits_every_size_and_keeps_the_ladder() {
        // The test market ends weeks from now: further out than the 3h the
        // figure was measured at, and the line says so.
        let mut app = with_calibration(app_with_stake());
        for (w, h, yes, no) in [
            (
                140,
                42,
                "History markets priced 60–70% 3h before close resolved this way 80.5% of the time \
                 (n=236)  ·  now 0.6500  ·  not a forecast",
                "History markets priced 30–40% 3h before close resolved this way 19.5% of the time \
                 (n=236)  ·  now 0.3500  ·  not a forecast",
            ),
            (
                100,
                30,
                "History 60–70% 3h to close → this way 80.5% (n=236)  ·  now 0.6500  ·  not a forecast",
                "History 30–40% 3h to close → this way 19.5% (n=236)  ·  now 0.3500  ·  not a forecast",
            ),
            (
                80,
                24,
                "History 60–70% 3h to close → this way 80.5% (n=236)  ·  not a forecast ",
                "History 30–40% 3h to close → this way 19.5% (n=236)  ·  not a forecast ",
            ),
        ] {
            for (index, line) in [(0, yes), (1, no)] {
                app.detail_outcome_index = index;
                let text = terminal_text(&mut app, w, h);
                assert!(text.contains(line), "{line:?} missing at {w}x{h}:\n{text}");
                // Under the position strip, inside the header.
                let row = text.lines().position(|r| r.contains("History")).unwrap();
                let orders = text.lines().position(|r| r.contains("resting")).unwrap();
                assert_eq!(row, orders + 1, "{w}x{h}:\n{text}");
                // The chart keeps its panel and the ladder its levels.
                assert_eq!(text.contains(is_braille), w > 80, "{w}x{h}:\n{text}");
                let levels = text.lines().filter(|r| r.contains(is_bar)).count();
                assert!(levels >= 8, "{levels} levels at {w}x{h}:\n{text}");
                assert!(text.contains("0.0200"), "spread at {w}x{h}:\n{text}");
            }
        }
    }

    #[test]
    fn calibration_line_drops_the_caveat_within_the_measured_horizon() {
        let mut app = with_calibration(app_with_history());
        let soon = chrono::Utc::now() + chrono::Duration::hours(2);
        app.selected_market.as_mut().unwrap().end_date = Some(soon.to_rfc3339());
        for (w, h, line) in [
            (
                140,
                42,
                "History markets priced 60–70% 3h before close resolved this way 80.5% of the time \
                 (n=236)  ·  now 0.6500 ",
            ),
            (100, 30, "History 60–70% 3h to close → this way 80.5% (n=236)  ·  now 0.6500 "),
            (80, 24, "History 60–70% 3h to close → this way 80.5% (n=236)  ·  now 0.6500 "),
        ] {
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains(line), "{line:?} missing at {w}x{h}:\n{text}");
            assert!(!text.contains("not a forecast"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn calibration_line_states_a_small_sample_instead_of_a_rate() {
        let mut app = with_calibration(app_with_history());
        app.analytics_stats.as_mut().unwrap().calibration[6] = (12, 12);
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let text = terminal_text(&mut app, w, h);
            assert!(
                text.contains("History 60–70% 3h before close: not enough history (n=12) "),
                "{w}x{h}:\n{text}"
            );
            assert!(!text.contains("100.0%"), "{w}x{h}:\n{text}");
        }
        // One short of the threshold is still too few; the threshold is not.
        let stats = app.analytics_stats.as_mut().unwrap();
        stats.calibration[6] = (29, MIN_CALIBRATION_SAMPLE - 1);
        assert!(terminal_text(&mut app, 100, 30).contains("not enough history (n=29)"));
        let stats = app.analytics_stats.as_mut().unwrap();
        stats.calibration[6] = (15, MIN_CALIBRATION_SAMPLE);
        assert!(terminal_text(&mut app, 100, 30).contains("this way 50.0% (n=30)"));
    }

    #[test]
    fn calibration_line_before_the_table_is_read_never_shows_a_rate() {
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            let mut app = app_with_history();
            // Nothing asked for yet, or the read failed: no line at all.
            let text = terminal_text(&mut app, w, h);
            assert!(!text.contains("History"), "{w}x{h}:\n{text}");

            app.analytics_loading = true;
            let text = terminal_text(&mut app, w, h);
            assert!(text.contains("History loading… "), "{w}x{h}:\n{text}");
            assert!(!text.contains("0.0%"), "{w}x{h}:\n{text}");

            // A third outcome has no band in the table.
            let mut app = with_calibration(app);
            let market = app.selected_market.as_mut().unwrap();
            let mut third = market.outcomes[1].clone();
            third.name = "Maybe".into();
            market.outcomes.push(third);
            app.detail_outcome_index = 2;
            let text = terminal_text(&mut app, w, h);
            assert!(!text.contains("History"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn rules_overlay_scrolls_the_full_text_and_clamps() {
        let mut app = app_with_stake();
        let rules: Vec<String> = (1..=60).map(|i| format!("Rule line {i}.")).collect();
        if let Some(m) = app.selected_market.as_mut() {
            m.description = Some(rules.join("\n"));
        }
        let overlay = |app: &mut App, w: u16, h: u16| {
            app.screen_stack.push(crate::tui::Screen::MarketDetail);
            app.screen_stack.push(crate::tui::Screen::MarketRules);
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| crate::tui::ui::render(f, app)).unwrap();
            app.screen_stack.truncate(1);
            let buf = t.backend().buffer();
            (0..h)
                .map(|y| {
                    (0..w)
                        .map(|x| buf[(x, y)].symbol().to_string())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        for (w, h) in [(140, 42), (100, 30), (80, 24)] {
            app.rules_scroll = 0;
            let text = overlay(&mut app, w, h);
            assert!(text.contains(" Rules "), "{w}x{h}:\n{text}");
            assert!(text.contains(" 1–"), "{w}x{h}:\n{text}");
            assert!(text.contains(" of 60 "), "{w}x{h}:\n{text}");
            assert!(text.contains("Rule line 1."), "{w}x{h}:\n{text}");
            assert!(!text.contains("Rule line 60."), "{w}x{h}:\n{text}");
            assert!(text.contains("Esc close"), "{w}x{h}:\n{text}");
            assert!(text.contains("PgUp/PgDn page"), "{w}x{h}:\n{text}");

            // Scrolling far past the end stops with the last line in view.
            app.rules_scroll = 999;
            let text = overlay(&mut app, w, h);
            assert!(text.contains("Rule line 60."), "{w}x{h}:\n{text}");
            assert!(!text.contains("Rule line 1."), "{w}x{h}:\n{text}");
            assert!(text.contains("–60 of 60 "), "{w}x{h}:\n{text}");
            assert!((1..60).contains(&app.rules_scroll), "{}", app.rules_scroll);
        }
    }

    #[test]
    fn select_mode_indicator_shows_while_loading() {
        let mut app = test_app();
        app.selected_market = None;
        app.mouse_select_mode = true;
        assert!(screen_text(&mut app, 100, 30).contains("select mode"));
    }
}
