use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Sparkline},
    Frame,
};

use crate::tui::widgets::order_book;
use crate::tui::{theme, App};
use ratatui::style::Color;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    // Split into header + sparklines + order books
    let condition_id = app
        .selected_market
        .as_ref()
        .map(|m| m.condition_id.as_str())
        .unwrap_or("");
    let history_key = format!("{}:{}", condition_id, app.sparkline_interval);
    let has_history = app.price_history.contains_key(&history_key);

    // Compute header height: borders + stats row + description rows. Description is capped at 20% of available height
    // unless 'e' was pressed to expand.
    let desc_lines = description_line_count(app, area.width, area.height);
    let desc_rows: u16 = if desc_lines > 0 {
        1 + desc_lines as u16 // blank + lines
    } else {
        0
    };
    let select_rows: u16 = if app.mouse_select_mode { 1 } else { 0 };
    let header_height = 2 /* borders */ + 1 /* stats */ + desc_rows + select_rows;

    let chunks = if has_history {
        Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(4),
            Constraint::Min(0),
        ])
        .split(area)
    } else {
        // No sparkline row — use a zero-height slot to keep the same 3-chunk indexing
        Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(0),
            Constraint::Min(0),
        ])
        .split(area)
    };

    render_header(f, chunks[0], app, desc_lines);
    if has_history {
        render_sparklines(f, chunks[1], app);
    }
    render_books(f, chunks[2], app);
}

/// Count how many lines the description will occupy in the header
/// (including the "..." indicator when truncated).
fn description_line_count(app: &App, area_width: u16, area_height: u16) -> usize {
    let desc = match &app.selected_market {
        Some(m) => m.description.as_deref().unwrap_or(""),
        None => "",
    };
    if desc.is_empty() {
        return 0;
    }
    let usable = (area_width as usize).saturating_sub(4).max(1);
    let total = wrap_text(desc, usable).len();
    if app.description_expanded {
        total
    } else {
        let fifth = (area_height as usize).saturating_sub(7) / 5;
        // The truncation indicator is now appended to the last visible line,
        // so it no longer needs its own row.
        total.min(fifth.max(2).saturating_sub(1))
    }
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
fn render_header(f: &mut Frame, area: Rect, app: &App, desc_lines: usize) {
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

            // Description, capped unless expanded
            let desc = m.description.as_deref().unwrap_or("");
            if !desc.is_empty() {
                lines.push(Line::from(""));
                let usable = (area.width as usize).saturating_sub(4).max(1);
                let wrapped = wrap_text(desc, usable);
                let total = wrapped.len();
                let max_desc = desc_lines.min(total);
                let truncated = !app.description_expanded && max_desc < total;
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

fn render_sparklines(f: &mut Frame, area: Rect, app: &App) {
    let condition_id = match app.selected_market.as_ref() {
        Some(m) => m.condition_id.as_str(),
        None => return,
    };
    let history_key = format!("{}:{}", condition_id, app.sparkline_interval);
    let series = match app.price_history.get(&history_key) {
        Some(s) => s,
        None => return,
    };

    let n = series.len().clamp(1, 4) as u16;
    let constraints: Vec<Constraint> = (0..n).map(|_| Constraint::Ratio(1, n as u32)).collect();
    let cols = Layout::horizontal(constraints).split(area);

    let outcome_colors = [theme::CYAN, theme::GREEN, theme::YELLOW, theme::RED];

    for (i, (name, points)) in series.iter().enumerate() {
        if i >= cols.len() {
            break;
        }
        let color = outcome_colors[i % outcome_colors.len()];

        // Scale prices 0.0–1.0 → 0–100 as u64 for Sparkline
        let data: Vec<u64> = points
            .iter()
            .map(|&(_, p)| (p * 100.0).round() as u64)
            .collect();

        // Show only as many points as fit in the column width
        let width = cols[i].width.saturating_sub(2) as usize;
        let data_slice: &[u64] = if data.len() > width && width > 0 {
            &data[data.len() - width..]
        } else {
            &data
        };

        let label = if points.is_empty() {
            format!(" {} (no data)", name)
        } else {
            let last_price = points.last().map(|&(_, p)| p).unwrap_or(0.0);
            format!(
                " {} {:.0}%  {}",
                name,
                last_price * 100.0,
                app.sparkline_interval
            )
        };

        let block = Block::bordered()
            .title(Span::styled(label, Style::default().fg(color)))
            .border_style(Style::default().fg(theme::BORDER))
            .style(Style::default().bg(theme::PANEL_BG));

        let spark = Sparkline::default()
            .block(block)
            .data(data_slice)
            .max(100)
            .style(Style::default().fg(color));

        f.render_widget(spark, cols[i]);
    }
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

/// Returns `(label, color)` for the time remaining until `end_date`.
/// Returns `None` if the date cannot be parsed.
fn remaining_time(end_date: &str) -> Option<(String, Color)> {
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

    let secs = end.signed_duration_since(Utc::now()).num_seconds();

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{test_app, test_market};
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
            assert!(second_bid.contains("300.00"), "cum at {w}x{h}:\n{text}");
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

    #[test]
    fn select_mode_indicator_shows_while_loading() {
        let mut app = test_app();
        app.selected_market = None;
        app.mouse_select_mode = true;
        assert!(screen_text(&mut app, 100, 30).contains("select mode"));
    }
}
