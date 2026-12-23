//! The market on the selected Markets row, beside the list: what the row has
//! no room for (chart, order book) and what you have in it. An event row
//! lists the event's markets.
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::markets::{format_change, format_end, format_volume, member_label, row_price};
use super::portfolio::{area_rows, qty};
use super::strategies::{dim, pnl_color};
use super::util::{cents, truncate, truncate_middle};
use crate::tui::{theme, App, ListRow};
use crate::types::{Market, OrderBook, PriceLevel, Side};

/// Most levels of each side of the book.
const LEVELS: usize = 6;
/// Fewest and most rows of the chart.
const CHART: (usize, usize) = (3, 8);

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let (width, height) = (area.width as usize, area.height as usize);
    let lines = match app.selected_row() {
        Some(ListRow::Event(members)) => event_lines(app, members, width, height),
        _ => match app.selected_row_lead() {
            Some((market, lead)) => market_lines(app, market, lead, width, height),
            None => Vec::new(),
        },
    };
    f.render_widget(Paragraph::new(lines), area);
}

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

fn text(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), fg(theme::TEXT))
}

fn bold(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), fg(theme::TEXT).add_modifier(Modifier::BOLD))
}

/// `p` to the tenth of a cent.
fn tenth(p: f64) -> f64 {
    (p * 1000.0).round() / 1000.0
}

/// `left` and `right` at the two ends of `width` columns.
fn ends(left: Vec<Span<'static>>, right: Span<'static>, width: usize) -> Line<'static> {
    let used: usize = left
        .iter()
        .chain([&right])
        .map(|s| s.content.chars().count())
        .sum();
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    spans.push(right);
    Line::from(spans)
}

/// `name` over at most two lines.
fn title(name: &str, width: usize) -> Vec<Line<'static>> {
    if name.chars().count() <= width {
        return vec![Line::from(bold(name))];
    }
    // Break at the last space that fits, or mid-word when there is none.
    let head: String = name.chars().take(width + 1).collect();
    let at = head
        .rfind(' ')
        .unwrap_or_else(|| head.char_indices().last().map_or(0, |(i, _)| i));
    let rest = name[at..].trim_start();
    vec![
        Line::from(bold(&name[..at])),
        Line::from(bold(truncate_middle(rest, width))),
    ]
}

fn ends_in(market_end: Option<&str>) -> Option<String> {
    format_end(market_end).map(|end| match end.as_str() {
        "ended" => end,
        _ => format!("ends in {end}"),
    })
}

fn market_lines(
    app: &App,
    market: &Market,
    lead: usize,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let outcome = market.outcomes.get(lead);
    let mut lines = title(&market.question, width);

    let mut facts: Vec<String> = ends_in(market.end_date.as_deref()).into_iter().collect();
    facts.push(format!("{} today", format_volume(market.volume_24h)));
    if let Some((bid, ask)) = market.quote(lead) {
        facts.push(format!("spread {}", cents(ask - bid)));
    }
    lines.push(Line::from(dim(truncate(&facts.join(" · "), width))));
    lines.push(Line::default());

    let you = you_lines(app, market, width);
    let keys = key_line(app, market);
    // The chart and the book share what the rest leaves: blank lines, the
    // outcome's line, the book's titles.
    let fixed = lines.len() + 1 + 1 + 1 + 1 + you.len() + 1 + 1;
    let room = height.saturating_sub(fixed);
    let chart_rows = (room / 2).clamp(CHART.0, CHART.1);
    let levels = room.saturating_sub(chart_rows).clamp(1, LEVELS);

    let name = outcome.map(|o| o.name.clone()).unwrap_or_default();
    let key = format!("{}:{}", market.condition_id, app.sparkline_interval);
    let series = app
        .price_history
        .get(&key)
        .and_then(|all| all.iter().find(|(n, _)| *n == name))
        .map(|(_, points)| points.as_slice());
    let mut head = vec![text(format!("{} ", truncate(&name, 24)))];
    if let Some(o) = outcome {
        head.push(bold(row_price(o.price)));
    }
    // Over the chart's range, so that the number and the picture agree.
    if let Some([first, .., last]) = series {
        let (change, color) = format_change(Some(last.1 - first.1));
        head.push(Span::styled(format!("  {change}"), fg(color)));
    }
    lines.push(ends(head, dim(app.sparkline_interval), width));
    lines.extend(match series {
        Some(points) if points.len() >= 2 => chart_lines(points, width, chart_rows),
        Some(_) => note("no trades in this range", chart_rows),
        None if app.price_history_failed.contains(&key) => {
            note("price history unavailable", chart_rows)
        }
        None => note("loading…", chart_rows),
    });
    lines.push(Line::default());

    lines.push(ends(vec![dim("BUYERS")], dim("SELLERS"), width));
    let token = outcome.map(|o| o.token_id.as_str()).unwrap_or_default();
    let preview = app.preview.as_ref().filter(|p| p.token_id == token);
    lines.extend(match preview {
        Some(p) => match &p.book {
            Some(book) => book_lines(book, levels, width),
            None if p.failed => note("order book unavailable, trying again", levels),
            None => note("loading…", levels),
        },
        None => note("loading…", levels),
    });
    lines.push(Line::default());

    lines.extend(you);
    lines.push(Line::default());
    lines.push(keys);
    lines
}

/// `message` in the first of `rows` lines, so that what is below stays put
/// when the data arrives.
fn note(message: &str, rows: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default(); rows];
    lines[0] = Line::from(dim(message));
    lines
}

/// The price as a filled area between its low and its high.
fn chart_lines(points: &[(u64, f64)], width: usize, rows: usize) -> Vec<Line<'static>> {
    let data: Vec<(f64, f64)> = points.iter().map(|&(t, p)| (t as f64, p)).collect();
    let low = data.iter().map(|d| d.1).fold(f64::INFINITY, f64::min);
    let high = data.iter().map(|d| d.1).fold(f64::NEG_INFINITY, f64::max);
    let labels = [cents(tenth(high)), cents(tenth(low))];
    let label_w = labels.iter().map(|l| l.chars().count()).max().unwrap_or(0) + 1;
    area_rows(&data, width.saturating_sub(label_w), rows)
        .into_iter()
        .enumerate()
        .map(|(row, filled)| {
            let label = match row {
                0 => labels[0].as_str(),
                r if r + 1 == rows => labels[1].as_str(),
                _ => "",
            };
            Line::from(vec![
                dim(format!("{label:<label_w$}")),
                Span::styled(filled, fg(theme::CHART)),
            ])
        })
        .collect()
}

/// Shares in at most five characters: "940", "4.7K", "1.2M".
fn short_size(v: f64) -> String {
    match v {
        v if v < 999.5 => format!("{v:.0}"),
        v if v < 999_950.0 => format!("{:.1}K", v / 1_000.0),
        v => format!("{:.1}M", v / 1_000_000.0),
    }
}

/// The best `levels` of both sides, back to back: size, bar, bid | ask, bar,
/// size. Bars are to one scale.
fn book_lines(book: &OrderBook, levels: usize, width: usize) -> Vec<Line<'static>> {
    if book.bids.is_empty() && book.asks.is_empty() {
        return note("no open orders", levels);
    }
    let shown = |side: &[PriceLevel]| side.iter().take(levels).cloned().collect::<Vec<_>>();
    let (bids, asks) = (shown(&book.bids), shown(&book.asks));
    let all = || bids.iter().chain(&asks);
    let most = all().map(|l| l.size).fold(0.0, f64::max);
    let price_w = all()
        .map(|l| cents(l.price).chars().count())
        .max()
        .unwrap_or(0);
    const SIZE_W: usize = 7;
    // Half the pane, less the size, the price and the space around the bar.
    let bar_w = (width / 2).saturating_sub(SIZE_W + price_w + 3);
    let bar = |l: &PriceLevel| {
        let share = if most > 0.0 { l.size / most } else { 0.0 };
        ((share * bar_w as f64).round() as usize).clamp(1, bar_w.max(1))
    };
    (0..levels)
        .map(|i| {
            let mut spans = match bids.get(i) {
                Some(l) => vec![
                    dim(format!("{:<SIZE_W$}", short_size(l.size))),
                    Span::raw(" ".repeat(bar_w.saturating_sub(bar(l)))),
                    Span::styled("█".repeat(bar(l)), fg(theme::BID_BAR)),
                    Span::styled(format!(" {:>price_w$}", cents(l.price)), fg(theme::GREEN)),
                ],
                None => vec![Span::raw(" ".repeat(SIZE_W + bar_w + 1 + price_w))],
            };
            spans.push(Span::raw("  "));
            let left = SIZE_W + bar_w + 1 + price_w + 2;
            if let Some(l) = asks.get(i) {
                spans.push(Span::styled(
                    format!("{:<price_w$} ", cents(l.price)),
                    fg(theme::RED),
                ));
                spans.push(Span::styled("█".repeat(bar(l)), fg(theme::ASK_BAR)));
                let size_w = width.saturating_sub(left + price_w + 1 + bar(l));
                spans.push(dim(format!("{:>size_w$}", short_size(l.size))));
            }
            Line::from(spans)
        })
        .collect()
}

/// What you hold, have on offer and are waiting for in this market.
fn you_lines(app: &App, market: &Market, width: usize) -> Vec<Line<'static>> {
    let id = &market.condition_id;
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let held = |p: &&crate::types::Position| p.market_id == *id && p.size > 0.0;
    for p in app.positions.iter().filter(held) {
        rows.push(vec![
            text(format!(
                "{} {} bought at {}",
                qty(p.size),
                truncate(&p.outcome, 12),
                cents(tenth(p.avg_price))
            )),
            Span::styled(
                format!("  {:+.2}", p.unrealized_pnl),
                fg(pnl_color(p.unrealized_pnl)),
            ),
        ]);
    }
    for o in app.orders.iter().filter(|o| o.market == *id) {
        let (verb, color) = match o.side {
            Side::Buy => ("buy", theme::GREEN),
            Side::Sell => ("sell", theme::RED),
        };
        rows.push(vec![
            Span::styled(verb, fg(color)),
            text(format!(
                " {} {} at {}",
                qty(o.original_size - o.size_matched),
                truncate(&o.outcome, 12),
                cents(o.price)
            )),
            dim(" open order"),
        ]);
    }
    let waiting = app.alerts.items.iter();
    for a in waiting.filter(|a| a.triggered_at.is_none() && a.condition_id == *id) {
        rows.push(vec![text(format!(
            "alert when {} is {} {}",
            truncate(&a.outcome, 12),
            a.direction.label(),
            cents(a.threshold)
        ))]);
    }

    let mut lines = vec![Line::from(dim("YOU"))];
    if rows.is_empty() {
        lines.push(Line::from(dim("no position, order or alert")));
    }
    let more = rows.len().saturating_sub(4);
    lines.extend(rows.into_iter().take(4).map(Line::from));
    if more > 0 {
        lines.push(Line::from(dim(truncate(&format!("+ {more} more"), width))));
    }
    lines
}

fn key_line(app: &App, market: &Market) -> Line<'static> {
    let sells = app
        .positions
        .iter()
        .any(|p| p.market_id == market.condition_id && p.size > 0.0 && !p.market_closed);
    let mut spans = Vec::new();
    for (key, label) in [
        ("b", "buy"),
        ("S", "sell"),
        ("a", "alert"),
        ("↵", "full view"),
    ] {
        if key == "S" && !sells {
            continue;
        }
        spans.push(Span::styled(key, fg(theme::CYAN)));
        spans.push(dim(format!(" {label}   ")));
    }
    Line::from(spans)
}

/// An event row: the event's markets, each with its Yes price.
fn event_lines(app: &App, members: &[usize], width: usize, height: usize) -> Vec<Line<'static>> {
    let markets: Vec<&Market> = members.iter().map(|&i| &app.markets[i]).collect();
    let first = markets[0];
    let mut lines = title(&first.event_title, width);
    let volume: f64 = markets.iter().map(|m| m.volume_24h).sum();
    let soonest = markets.iter().filter_map(|m| m.end_date.as_deref()).min();
    let mut facts: Vec<String> = ends_in(soonest).into_iter().collect();
    facts.push(format!("{} today", format_volume(volume)));
    facts.push(format!("{} markets", markets.len()));
    lines.push(Line::from(dim(truncate(&facts.join(" · "), width))));
    lines.push(Line::default());

    const PRICE_W: usize = 8;
    const CHANGE_W: usize = 7;
    let name_w = width.saturating_sub(PRICE_W + CHANGE_W);
    lines.push(Line::from(dim(format!(
        "{:<name_w$}{:>PRICE_W$}{:>CHANGE_W$}",
        "MARKET", "YES", "24H"
    ))));
    // The list, a line for what it leaves out, a blank one and the keys.
    let room = height.saturating_sub(lines.len() + 3).max(1);
    let yes = |m: &Market| m.outcomes.first().map_or(0.0, |o| o.price);
    let mut ranked = markets.clone();
    ranked.sort_by(|a, b| yes(b).total_cmp(&yes(a)));
    for m in ranked.iter().take(room) {
        let name = truncate_middle(member_label(m), name_w.saturating_sub(1));
        let (change, color) = format_change(m.day_change_for(0));
        lines.push(Line::from(vec![
            text(format!("{name:<name_w$}")),
            bold(format!("{:>PRICE_W$}", row_price(yes(m)))),
            Span::styled(format!("{change:>CHANGE_W$}"), fg(color)),
        ]));
    }
    if ranked.len() > room {
        lines.push(Line::from(dim(format!("+ {} more", ranked.len() - room))));
    }
    lines.push(Line::default());
    let open = app.expanded_events.contains(&first.event_id);
    lines.push(Line::from(vec![
        Span::styled("↵", fg(theme::CYAN)),
        dim(if open { " close" } else { " open in the list" }),
    ]));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::alerts::{Alert, Direction};
    use crate::tui::{test_app, test_market, ui, Preview};
    use ratatui::{backend::TestBackend, Terminal};
    use std::time::Instant;

    fn screen_text(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| ui::render(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
            .collect()
    }

    fn book() -> OrderBook {
        let side = |levels: &[(f64, f64)]| {
            let level = |&(price, size): &(f64, f64)| PriceLevel { price, size };
            levels.iter().map(level).collect()
        };
        OrderBook {
            token_id: "0xa-yes".into(),
            bids: side(&[(0.64, 4_700.0), (0.63, 940.0)]),
            asks: side(&[(0.655, 3_600.0)]),
        }
    }

    fn app() -> App {
        let mut app = test_app();
        let mut m = test_market("0xa", "Will the preview show this?", 9.0);
        m.volume_24h = 425_000.0;
        m.best_bid = Some(0.64);
        m.best_ask = Some(0.655);
        app.markets = vec![m];
        app.rebuild_filter();
        app.market_list_state.select(Some(0));
        app.preview = Some(Preview {
            token_id: "0xa-yes".into(),
            since: Instant::now(),
            asked_at: None,
            book: None,
            failed: false,
        });
        app
    }

    #[test]
    fn preview_needs_a_wide_window() {
        assert!(!screen_text(&mut app(), 129, 40).contains("BUYERS"));
        assert!(screen_text(&mut app(), 130, 40).contains("BUYERS"));
    }

    #[test]
    fn preview_shows_chart_book_and_what_you_have() {
        let mut app = app();
        let text = screen_text(&mut app, 150, 40);
        assert_eq!(text.matches("loading…").count(), 2, "{text}");
        assert!(text.contains("no position, order or alert"), "{text}");
        assert!(text.contains("$425K today · spread 1.5¢"), "{text}");

        app.price_history.insert(
            "0xa:1d".into(),
            vec![("Yes".into(), vec![(0, 0.60), (50, 0.70), (100, 0.65)])],
        );
        app.preview.as_mut().unwrap().book = Some(book());
        app.alerts.items = vec![Alert {
            condition_id: "0xa".into(),
            token_id: "0xa-yes".into(),
            outcome: "Yes".into(),
            question: String::new(),
            direction: Direction::Above,
            threshold: 0.7,
            created_at: 0,
            triggered_at: None,
        }];
        for (w, h) in [(130, 24), (150, 40), (220, 60)] {
            let text = screen_text(&mut app, w, h);
            for shown in [
                "Yes 65¢  +5",
                "70¢ ",
                "60¢ ",
                "4.7K",
                "64¢  65.5¢",
                "3.6K",
                "alert when Yes is above 70¢",
                "b buy   a alert   ↵ full view",
            ] {
                assert!(text.contains(shown), "{w}x{h} lacks {shown:?}:\n{text}");
            }
        }
    }

    #[test]
    fn preview_says_what_could_not_be_loaded() {
        let mut app = app();
        app.price_history_failed.insert("0xa:1d".into());
        app.preview.as_mut().unwrap().failed = true;
        let text = screen_text(&mut app, 150, 40);
        assert!(text.contains("price history unavailable"), "{text}");
        assert!(text.contains("order book unavailable"), "{text}");
    }

    #[test]
    fn preview_of_an_event_lists_its_markets() {
        let mut app = app();
        app.markets = [("0xe1", "Hold", 0.9), ("0xe2", "Cut", 0.08)]
            .map(|(id, label, yes)| {
                let mut m = test_market(id, label, 10.0);
                m.event_id = "E".into();
                m.event_title = "Fed decision".into();
                m.group_item_title = label.into();
                m.outcomes[0].price = yes;
                m
            })
            .to_vec();
        app.group_events = true;
        app.rebuild_filter();
        let text = screen_text(&mut app, 150, 40);
        for shown in ["2 markets", "Cut", "8¢", "↵ open in the list"] {
            assert!(text.contains(shown), "lacks {shown:?}:\n{text}");
        }
        assert!(!text.contains("BUYERS"), "{text}");
    }

    #[test]
    fn long_titles_break_between_words() {
        let lines = title("one two three four five six", 12);
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        assert_eq!(text, ["one two", "three…e six"]);
        assert_eq!(title("äöüäöüäöü", 4).len(), 2);
    }
}
