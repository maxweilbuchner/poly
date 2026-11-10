use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
    Frame,
};

use super::util::{pad_left, pad_right, truncate};
use crate::tui::{market_category, theme, App, FilterPrompt, ListRow, RemoteSearch};
use crate::types::Market;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let bar = app.filter_prompt.is_some() || app.search_mode || !app.search_query.is_empty();
    let (list_area, search_area) = if bar {
        let chunks = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).split(area);
        (chunks[1], Some(chunks[0]))
    } else {
        (area, None)
    };

    if let Some(sa) = search_area {
        match &app.filter_prompt {
            Some(prompt) => render_filter_prompt(f, sa, prompt),
            None => render_search_bar(f, sa, app),
        }
    }

    render_market_list(f, list_area, app);
}

fn render_search_bar(f: &mut Frame, area: Rect, app: &App) {
    let cursor = if app.search_mode { "▏" } else { "" };
    let (status, status_color) = match app.remote_search {
        RemoteSearch::Idle => (String::new(), theme::DIM),
        RemoteSearch::Searching => ("searching Polymarket… ".to_string(), theme::YELLOW),
        RemoteSearch::Added(0) => ("nothing more found ".to_string(), theme::DIM),
        RemoteSearch::Added(n) => (format!("+{} from Polymarket ", n), theme::GREEN),
        RemoteSearch::Failed => ("Polymarket search failed ".to_string(), theme::RED),
    };
    let block = Block::bordered()
        .title(Line::from(vec![
            Span::styled(" Search ", Style::default().fg(theme::CYAN)),
            Span::styled(status, Style::default().fg(status_color)),
        ]))
        .border_style(Style::default().fg(if app.search_mode {
            theme::BORDER_ACTIVE
        } else {
            theme::BORDER
        }))
        .style(Style::default().bg(theme::PANEL_BG));

    let para = Paragraph::new(format!("{}{}", app.search_query, cursor))
        .style(Style::default().fg(theme::TEXT).bg(theme::PANEL_BG))
        .block(block);
    f.render_widget(para, area);
}

/// The `D` / `P` / `V` prompt: same bar as search, with the accepted forms in
/// the title and a rejected entry flagged after the input.
fn render_filter_prompt(f: &mut Frame, area: Rect, prompt: &FilterPrompt) {
    let block = Block::bordered()
        .title(Line::from(vec![
            Span::styled(
                format!(" {} ", prompt.kind.title()),
                Style::default().fg(theme::CYAN),
            ),
            Span::styled(
                format!("e.g. {} · empty clears ", prompt.kind.example()),
                Style::default().fg(theme::DIM),
            ),
        ]))
        .border_style(Style::default().fg(theme::BORDER_ACTIVE))
        .style(Style::default().bg(theme::PANEL_BG));

    let mut line = vec![Span::styled(
        format!("{}▏", prompt.input),
        Style::default().fg(theme::TEXT),
    )];
    if prompt.invalid {
        line.push(Span::styled(
            format!("  not valid — try {}", prompt.kind.example()),
            Style::default().fg(theme::RED),
        ));
    }
    let para = Paragraph::new(Line::from(line))
        .style(Style::default().bg(theme::PANEL_BG))
        .block(block);
    f.render_widget(para, area);
}

fn render_market_list(f: &mut Frame, area: Rect, app: &mut App) {
    // Build held-position lookup: condition_id → color (worst direction wins so a
    // losing leg of a multi-outcome hold isn't masked by a winning one).
    let held_color: std::collections::HashMap<String, Color> = {
        let mut map: std::collections::HashMap<String, Color> = std::collections::HashMap::new();
        for p in &app.positions {
            if p.size <= 0.0 {
                continue;
            }
            let color = if p.current_price > p.avg_price + 0.005 {
                theme::GREEN
            } else if p.current_price < p.avg_price - 0.005 {
                theme::RED
            } else {
                theme::CYAN
            };
            map.entry(p.market_id.clone())
                .and_modify(|c| {
                    // Prefer red > cyan > green so a losing leg surfaces.
                    if *c != theme::RED && (color == theme::RED || *c == theme::GREEN) {
                        *c = color;
                    }
                })
                .or_insert(color);
        }
        map
    };

    let count = app.filtered_indices.len();

    let title = if app.watchlist_only {
        format!(" Markets — ★ watchlist ({}) ", count)
    } else if app.search_query.is_empty() {
        format!(" Markets ({}) ", count)
    } else {
        format!(" Markets — {} results ", count)
    };

    let cat_label = app.category_filter.as_deref().unwrap_or("all");
    let cat_active = app.category_filter.is_some();
    let prob_active = app.prob_range().is_some();
    let vol_active = app.min_volume() > 0.0;
    let mut filters = vec![
        Span::styled("sort:", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{}  ", app.sort_mode.label()),
            Style::default().fg(theme::DIM),
        ),
        Span::styled("date:", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{}  ", app.date_label()),
            Style::default().fg(theme::DIM),
        ),
        Span::styled("prob:", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{}  ", app.prob_label()),
            Style::default().fg(if prob_active { theme::CYAN } else { theme::DIM }),
        ),
        Span::styled("vol:", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{}  ", app.volume_label()),
            Style::default().fg(if vol_active { theme::CYAN } else { theme::DIM }),
        ),
        Span::styled("cat:", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{}  ", cat_label),
            Style::default().fg(if cat_active { theme::CYAN } else { theme::DIM }),
        ),
    ];
    if app.group_events {
        filters.push(Span::styled("group:", Style::default().fg(theme::VERY_DIM)));
        filters.push(Span::styled("on  ", Style::default().fg(theme::CYAN)));
    }
    filters.extend([
        Span::styled("watch:", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{} ", if app.watchlist_only { "★" } else { "all" }),
            Style::default().fg(if app.watchlist_only {
                theme::YELLOW
            } else {
                theme::DIM
            }),
        ),
    ]);
    let filters = Line::from(filters);
    // .alignment(ratatui::layout::Alignment::Right);

    let mut block = Block::bordered()
        .title(Span::styled(
            title,
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));
    // Live feed down: say where the prices come from instead of staying silent.
    if app.list_ws_connected == Some(false) {
        block = block.title_top(
            Line::from(Span::styled(
                " prices from last reload ",
                Style::default().fg(theme::YELLOW),
            ))
            .right_aligned(),
        );
    }

    let inner_area = block.inner(area);
    f.render_widget(block, area);

    let content_chunks = if app.list_rows.is_empty() {
        ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Min(0),
        ])
        .split(inner_area)
    } else {
        ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Min(0),
        ])
        .split(inner_area)
    };

    f.render_widget(
        ratatui::widgets::Paragraph::new(filters).alignment(ratatui::layout::Alignment::Right),
        content_chunks[0],
    );

    if app.list_rows.is_empty() {
        let msg = if app.loading {
            "Loading markets…"
        } else if app.watchlist_only {
            "No starred markets. Press * to star a market, w to exit watchlist mode."
        } else if !app.search_query.is_empty() {
            "No markets match your search."
        } else if app.category_filter.is_some() || app.prob_range().is_some() {
            "No markets match the active filters."
        } else {
            "No markets found. Press r to refresh."
        };
        let para =
            ratatui::widgets::Paragraph::new(Span::styled(msg, Style::default().fg(theme::DIM)))
                .style(Style::default().bg(theme::PANEL_BG));
        f.render_widget(para, content_chunks[1]);
        return;
    }

    // ── Pre-pass: format every row's columns and measure widths ──────────────
    // One `MRow` per entry of `list_rows`, in order: the key handlers resolve
    // the selected index against the same rows. (`rebuild_filter` has already
    // dropped the markets whose close time has passed.)
    // The volume column follows the sort: lifetime volume when sorting by it,
    // 24h volume otherwise.
    let total_vol = app.sort_mode == crate::tui::SortMode::Volume;
    let vol_hdr = if total_vol { "Vol" } else { "24h Vol" };
    let vol_of = |m: &Market| if total_vol { m.volume } else { m.volume_24h };
    // `lead_idx`: the outcome the row prices. Plain rows lead with the
    // likeliest outcome; event members always show Yes, so a ladder reads as
    // one comparable column.
    let market_row = |m: &Market, lead_idx: Option<usize>| -> MRow {
        let lead = lead_idx.map(|i| lead_cell(&m.outcomes[i]));
        let quote_str = lead_idx
            .and_then(|i| m.quote(i))
            .map(|(bid, ask)| format!("{:.3}/{:.3}", bid, ask))
            .unwrap_or_else(|| "—".to_string());
        let (chg_str, chg_color) = format_change(lead_idx.and_then(|i| m.day_change_for(i)));
        let vol = vol_of(m);
        let vol_str = format_volume(vol);
        let vol_color = volume_color(vol);
        let (end_str, end_color) =
            format_end(m.end_date.as_deref()).unwrap_or_else(|| ("—".to_string(), theme::VERY_DIM));
        let cat_raw = market_category(m).unwrap_or("");
        let (cat_str, cat_color) = if cat_raw.is_empty() {
            ("—".to_string(), theme::VERY_DIM)
        } else {
            (cat_raw.to_string(), category_color(cat_raw))
        };
        MRow {
            question: m.question.clone(),
            tail: String::new(),
            starred: app.watchlist.contains(&m.condition_id),
            alert: app.has_active_alert(&m.condition_id),
            lead,
            quote_str,
            chg_str,
            chg_color,
            vol_str,
            vol_color,
            end_str,
            end_color,
            cat_str,
            cat_color,
            held: held_color.get(&m.condition_id).copied(),
        }
    };
    let mrows: Vec<MRow> = app
        .list_rows
        .iter()
        .map(|row| match row {
            ListRow::Market(i) => market_row(&app.markets[*i], lead_index(&app.markets[*i])),
            ListRow::Member(i) => {
                let m = &app.markets[*i];
                MRow {
                    question: format!("  {}", member_label(m)),
                    ..market_row(m, (!m.outcomes.is_empty()).then_some(0))
                }
            }
            ListRow::Event(members) => {
                let ms: Vec<&Market> = members.iter().map(|&i| &app.markets[i]).collect();
                // The event leads with the market most likely to resolve Yes.
                let yes = |m: &Market| m.outcomes.first().map_or(0.0, |o| o.price);
                let lead = ms[1..].iter().fold(
                    ms[0],
                    |best, &m| {
                        if yes(m) > yes(best) {
                            m
                        } else {
                            best
                        }
                    },
                );
                let id = ms[0].event_id.as_str();
                let open = app.expanded_events.contains(id);
                let vol: f64 = ms.iter().map(|&m| vol_of(m)).sum();
                let soonest = ms.iter().filter_map(|m| m.end_date.as_deref()).min();
                let (end_str, end_color) =
                    format_end(soonest).unwrap_or_else(|| ("—".to_string(), theme::VERY_DIM));
                let (chg_str, chg_color) = format_change(lead.day_change);
                MRow {
                    question: format!("{} {}", if open { "−" } else { "+" }, ms[0].event_title),
                    tail: format!(" ({})", ms.len()),
                    starred: ms.iter().any(|m| app.watchlist.contains(&m.condition_id)),
                    alert: ms.iter().any(|m| app.has_active_alert(&m.condition_id)),
                    lead: lead.outcomes.first().map(|o| LeadCell {
                        label: member_label(lead).to_string(),
                        ..lead_cell(o)
                    }),
                    // No single book to quote: the cell holds the overround.
                    quote_str: match app.event_price_sum(id) {
                        Some(sum) => format!("Σ {:.0}%", sum * 100.0),
                        None => "—".to_string(),
                    },
                    chg_str,
                    chg_color,
                    vol_str: format_volume(vol),
                    vol_color: volume_color(vol),
                    end_str,
                    end_color,
                    held: ms
                        .iter()
                        .filter_map(|m| held_color.get(&m.condition_id).copied())
                        .reduce(|a, b| if a == theme::RED { a } else { b }),
                    ..market_row(ms[0], lead_index(ms[0]))
                }
            }
        })
        .collect();

    const LABEL_CAP: usize = 10;
    let width_of = |f: fn(&MRow) -> &str, hdr: &str| -> usize {
        mrows
            .iter()
            .map(|r| f(r).chars().count())
            .max()
            .unwrap_or(0)
            .max(hdr.len())
    };
    let max_label = mrows
        .iter()
        .filter_map(|r| r.lead.as_ref().map(|l| l.label.chars().count()))
        .max()
        .unwrap_or(3)
        .min(LABEL_CAP)
        .max("Yes".len());
    let max_pct = 4; // "100%" / " 95%"
    let w = Widths {
        label: max_label,
        quote: width_of(|r| &r.quote_str, "Bid/Ask"),
        chg: width_of(|r| &r.chg_str, "24h"),
        vol: width_of(|r| &r.vol_str, vol_hdr),
        ends: width_of(|r| &r.end_str, "Ends"),
        cat: width_of(|r| &r.cat_str, "Category"),
    };
    // ── Responsive layout ────────────────────────────────────────────────────
    // Row left side: highlight "▸ "(2) + gutter "★●"(2) + " "(1) + q_width
    // Right cluster (flush-right against panel border), each column led by a
    // 4-char separator:
    //   prices_block  bid/ask  24h  vol  ends  category
    // As the window narrows the question truncates first, then columns go in
    // this order: probability bar, Ends, Category, 24h change, Bid/Ask.
    const Q_MIN: usize = 20;
    const Q_WITH_BAR: usize = 36;
    const Q_MAX: usize = 70;
    let max_q_content = mrows
        .iter()
        .map(|r| r.question.chars().count() + r.tail.chars().count())
        .max()
        .unwrap_or(20);

    let fixed_left = 2 /* borders */ + 2 /* highlight */ + 2 /* gutter */ + 1 /* gap */;
    let area_w = area.width as usize;

    let tiers = [
        Cols {
            bar: true,
            ends: true,
            cat: true,
            chg: true,
            quote: true,
        },
        Cols {
            bar: false,
            ends: true,
            cat: true,
            chg: true,
            quote: true,
        },
        Cols {
            bar: false,
            ends: false,
            cat: true,
            chg: true,
            quote: true,
        },
        Cols {
            bar: false,
            ends: false,
            cat: false,
            chg: true,
            quote: true,
        },
        Cols {
            bar: false,
            ends: false,
            cat: false,
            chg: false,
            quote: true,
        },
        Cols {
            bar: false,
            ends: false,
            cat: false,
            chg: false,
            quote: false,
        },
    ];
    let prices_w = |c: &Cols| -> usize {
        let bar = if c.bar { BAR_W + 2 } else { 0 };
        (w.label + 2 + bar + max_pct).max("Prices".len())
    };
    let right_width = |c: &Cols| -> usize {
        let col = |on: bool, width: usize| if on { 4 + width } else { 0 };
        4 + prices_w(c)
            + col(c.quote, w.quote)
            + col(c.chg, w.chg)
            + 4
            + w.vol
            + col(c.ends, w.ends)
            + col(c.cat, w.cat)
    };
    let cols = tiers
        .iter()
        .copied()
        .find(|c| {
            // The bar is decoration: it goes before the question gets short.
            let q_min = if c.bar { Q_WITH_BAR } else { Q_MIN };
            fixed_left + q_min + right_width(c) <= area_w
        })
        .unwrap_or(tiers[tiers.len() - 1]);
    let prices_col_w = prices_w(&cols);
    let right_w = right_width(&cols);

    let avail_for_q = area_w.saturating_sub(fixed_left + right_w);
    let q_width = avail_for_q
        .min(max_q_content + 2)
        .clamp(Q_MIN.min(avail_for_q), Q_MAX);
    let spacer = avail_for_q.saturating_sub(q_width);

    // ── Header row ────────────────────────────────────────────────────────────
    // Indent = highlight(2) + gutter(2) + gap(1) = 5 chars to align with question.
    let dim = Style::default().fg(theme::DIM);
    let mut header_spans = vec![
        Span::raw("     "),
        Span::styled(pad_right("Market".to_string(), q_width), dim),
    ];
    if spacer > 0 {
        header_spans.push(Span::raw(" ".repeat(spacer)));
    }
    let mut hdr = |text: String| {
        header_spans.push(Span::raw("    "));
        header_spans.push(Span::styled(text, dim));
    };
    hdr(pad_right("Prices".to_string(), prices_col_w));
    if cols.quote {
        hdr(pad_left("Bid/Ask".to_string(), w.quote));
    }
    if cols.chg {
        hdr(pad_left("24h".to_string(), w.chg));
    }
    hdr(pad_left(vol_hdr.to_string(), w.vol));
    if cols.ends {
        hdr(pad_left("Ends".to_string(), w.ends));
    }
    if cols.cat {
        hdr(pad_right("Category".to_string(), w.cat));
    }
    let header = Line::from(header_spans);

    f.render_widget(ratatui::widgets::Paragraph::new(header), content_chunks[1]);

    let items: Vec<ListItem> = mrows
        .into_iter()
        .map(|r| build_row(r, q_width, spacer, cols, &w, prices_col_w))
        .collect();

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(ratatui::style::Color::Rgb(32, 38, 72))
                .fg(ratatui::style::Color::Rgb(255, 255, 255))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    f.render_stateful_widget(list, content_chunks[2], &mut app.market_list_state);
}

struct LeadCell {
    label: String,
    pct: String,
    prob: f64,
    color: Color,
}

const BAR_W: usize = 12;

struct MRow {
    question: String,
    /// Shown after the question and never truncated — an event's market count.
    tail: String,
    starred: bool,
    /// Has a price alert waiting to fire; marked in the gap after the gutter.
    alert: bool,
    lead: Option<LeadCell>,
    quote_str: String,
    chg_str: String,
    chg_color: Color,
    vol_str: String,
    vol_color: Color,
    end_str: String,
    end_color: Color,
    cat_str: String,
    cat_color: Color,
    held: Option<Color>,
}

/// Which optional columns the current width has room for.
#[derive(Clone, Copy)]
struct Cols {
    bar: bool,
    ends: bool,
    cat: bool,
    chg: bool,
    quote: bool,
}

/// Measured column widths (widest cell or the header, whichever is longer).
struct Widths {
    label: usize,
    quote: usize,
    chg: usize,
    vol: usize,
    ends: usize,
    cat: usize,
}

fn build_row(
    r: MRow,
    q_width: usize,
    spacer: usize,
    cols: Cols,
    w: &Widths,
    prices_col_w: usize,
) -> ListItem<'static> {
    let tail_w = r.tail.chars().count();
    let q_truncated = truncate(&r.question, q_width.saturating_sub(tail_w)) + &r.tail;
    let q_pad = q_width.saturating_sub(q_truncated.chars().count());

    // ── Gutter: ★ for starred, ● colored by held P&L direction ──────────────
    let star_span = if r.starred {
        Span::styled("★", Style::default().fg(theme::YELLOW))
    } else {
        Span::raw(" ")
    };
    let held_span = match r.held {
        Some(c) => Span::styled("●", Style::default().fg(c)),
        None => Span::raw(" "),
    };

    let mut spans: Vec<Span> = vec![star_span, held_span, super::alerts::gutter_span(r.alert)];

    spans.push(Span::styled(
        q_truncated,
        Style::default()
            .fg(theme::TEXT)
            .add_modifier(Modifier::BOLD),
    ));
    if q_pad + spacer > 0 {
        spans.push(Span::raw(" ".repeat(q_pad + spacer)));
    }

    // Plain spacer (no orphan bullet) between Market and Prices.
    spans.push(Span::raw("    "));
    match r.lead {
        Some(l) => {
            let label = pad_right(truncate(&l.label, w.label), w.label);
            let pct = pad_left(l.pct.clone(), 4);
            spans.push(Span::styled(label, Style::default().fg(l.color)));
            spans.push(Span::raw("  "));
            if cols.bar {
                let (filled, empty) = bar_parts(l.prob, BAR_W);
                spans.push(Span::styled(filled, Style::default().fg(l.color)));
                spans.push(Span::styled(empty, Style::default().fg(theme::VERY_DIM)));
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(
                pct,
                Style::default().fg(l.color).add_modifier(Modifier::BOLD),
            ));
        }
        None => {
            spans.push(Span::raw(" ".repeat(prices_col_w)));
        }
    }

    let sep = || Span::styled("  · ", Style::default().fg(theme::VERY_DIM));
    if cols.quote {
        spans.push(sep());
        spans.push(Span::styled(
            pad_left(r.quote_str, w.quote),
            Style::default().fg(theme::TEXT),
        ));
    }
    if cols.chg {
        spans.push(sep());
        spans.push(Span::styled(
            pad_left(r.chg_str, w.chg),
            Style::default().fg(r.chg_color),
        ));
    }
    spans.push(sep());
    spans.push(Span::styled(
        pad_left(r.vol_str, w.vol),
        Style::default().fg(r.vol_color),
    ));
    if cols.ends {
        spans.push(sep());
        spans.push(Span::styled(
            pad_left(r.end_str, w.ends),
            Style::default().fg(r.end_color),
        ));
    }
    if cols.cat {
        spans.push(sep());
        spans.push(Span::styled(
            pad_right(r.cat_str, w.cat),
            Style::default().fg(r.cat_color),
        ));
    }

    ListItem::new(Line::from(spans))
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn format_volume(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("${:.1}M", v / 1_000_000.0)
    } else if v >= 1_000.0 {
        format!("${:.1}K", v / 1_000.0)
    } else {
        format!("${:.2}", v)
    }
}

/// A market's label under its event: Gamma's short title for it, else the
/// full question.
fn member_label(m: &Market) -> &str {
    if m.group_item_title.is_empty() {
        &m.question
    } else {
        &m.group_item_title
    }
}

/// Index of the outcome the row leads with: the highest-priced one.
pub(crate) fn lead_index(m: &Market) -> Option<usize> {
    m.outcomes
        .iter()
        .enumerate()
        .max_by(|a, b| {
            a.1.price
                .partial_cmp(&b.1.price)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(i, _)| i)
}

fn lead_cell(leader: &crate::types::Outcome) -> LeadCell {
    LeadCell {
        label: leader.name.clone(),
        pct: format!("{:.0}%", leader.price * 100.0),
        prob: leader.price,
        color: prob_color(leader.price),
    }
}

/// 24h price change in points ("+3.1", "-15.0"); "—" when Gamma sent none.
fn format_change(change: Option<f64>) -> (String, Color) {
    match change {
        None => ("—".to_string(), theme::VERY_DIM),
        Some(c) if c.abs() < 0.0005 => ("0.0".to_string(), theme::DIM),
        Some(c) => (
            format!("{:+.1}", c * 100.0),
            if c > 0.0 { theme::GREEN } else { theme::RED },
        ),
    }
}

/// Horizontal probability bar with eighth-cell precision.
/// Returns (filled, empty) so each can be styled separately. The two strings
/// concatenate to exactly `width` columns.
fn bar_parts(p: f64, width: usize) -> (String, String) {
    let p = p.clamp(0.0, 1.0);
    let total_eighths = (p * width as f64 * 8.0).round() as usize;
    let full = total_eighths / 8;
    let partial = total_eighths % 8;
    let partial_char = match partial {
        1 => "▏",
        2 => "▎",
        3 => "▍",
        4 => "▌",
        5 => "▋",
        6 => "▊",
        7 => "▉",
        _ => "",
    };
    let mut filled = "█".repeat(full);
    filled.push_str(partial_char);
    let used = full + if partial > 0 { 1 } else { 0 };
    let empty = "░".repeat(width.saturating_sub(used));
    (filled, empty)
}

/// Brighten the volume cell as the market gets bigger so high-volume rows
/// jump out at a glance. Log-step thresholds, not a true gradient.
fn volume_color(v: f64) -> Color {
    if v >= 10_000.0 {
        theme::TEXT
    } else if v >= 100.0 {
        theme::DIM
    } else {
        theme::VERY_DIM
    }
}

/// Color based on probability of the primary outcome.
fn prob_color(p: f64) -> Color {
    if p >= 0.70 {
        theme::GREEN
    } else if p <= 0.30 {
        theme::RED
    } else {
        theme::CYAN
    }
}

/// Color for a category label.
fn category_color(cat: &str) -> Color {
    match cat {
        "Sports" => theme::GREEN,
        "Crypto" => theme::YELLOW,
        "Politics" => theme::PURPLE,
        "Finance" => theme::BLUE,
        "Weather" => theme::CYAN,
        _ => theme::HINT,
    }
}

fn format_end(end_date: Option<&str>) -> Option<(String, Color)> {
    use chrono::{DateTime, NaiveDate, Utc};

    let s = end_date?;
    let end: DateTime<Utc> = DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            NaiveDate::parse_from_str(&s[..s.len().min(10)], "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|ndt| ndt.and_utc())
        })?;

    let secs = end.signed_duration_since(Utc::now()).num_seconds();

    if secs <= 0 {
        return Some(("ended".to_string(), theme::VERY_DIM));
    }

    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;

    let label = if days >= 30 {
        format!("{}mo", days / 30)
    } else if days > 0 {
        format!("{}d", days)
    } else if hours > 0 {
        format!("{}h", hours)
    } else {
        "< 1h".to_string()
    };

    let color = if secs < 86_400 {
        theme::RED // < 1 day — urgent
    } else if days < 7 {
        theme::YELLOW // < 1 week — soon
    } else {
        theme::HINT // distant
    };

    Some((label, color))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{test_app, test_market, SortMode};
    use ratatui::{backend::TestBackend, Terminal};

    fn screen_text(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
            .collect()
    }

    /// One market led by "No" at 0.65: Gamma quotes Yes, so the row must show
    /// the complement.
    fn app_with_quoted_market() -> App {
        let mut m = test_market("0xabc", "Will it happen?", 50_000.0);
        m.outcomes[0].price = 0.35;
        m.outcomes[1].price = 0.65;
        m.best_bid = Some(0.34);
        m.best_ask = Some(0.36);
        m.day_change = Some(0.031);
        m.volume_24h = 1_234.0;
        let mut app = test_app();
        app.markets = vec![m];
        app.rebuild_filter();
        app
    }

    #[test]
    fn row_shows_the_leading_outcomes_quote_and_change() {
        let text = screen_text(&mut app_with_quoted_market(), 140, 20);
        assert!(text.contains("Bid/Ask") && text.contains("24h"), "{text}");
        // No is the complement of the Yes quote, and moves the other way.
        assert!(text.contains("0.640/0.660"), "{text}");
        assert!(text.contains("-3.1"), "{text}");
        // Sorted by lifetime volume by default, so that is the volume shown.
        assert!(
            text.contains("$50.0K") && !text.contains("24h Vol"),
            "{text}"
        );
    }

    #[test]
    fn search_bar_shows_the_remote_search_state() {
        for (w, h) in [(80, 24), (140, 42)] {
            let mut app = app_with_quoted_market();
            app.search_query = "happen".into();
            app.rebuild_filter();
            for (state, shown) in [
                (RemoteSearch::Searching, " Search searching Polymarket… "),
                (RemoteSearch::Added(3), " Search +3 from Polymarket "),
                (RemoteSearch::Added(0), " Search nothing more found "),
                (RemoteSearch::Failed, " Search Polymarket search failed "),
            ] {
                app.remote_search = state;
                let text = screen_text(&mut app, w, h);
                assert!(text.contains(shown), "{w}x{h}:\n{text}");
            }
        }
    }

    #[test]
    fn filter_line_shows_typed_values() {
        for (w, h) in [(80, 24), (140, 42)] {
            let mut app = app_with_quoted_market();
            app.date_custom = Some(36);
            app.prob_custom = Some((20.0, 70.0));
            app.volume_custom = Some(25_000.0);
            app.rebuild_filter();
            let text = screen_text(&mut app, w, h);
            for shown in ["date:36h", "prob:20-70%", "vol:>25K", "watch:all"] {
                assert!(
                    text.contains(shown),
                    "{w}x{h} is missing {shown:?}:\n{text}"
                );
            }
        }
    }

    #[test]
    fn filter_prompt_shows_the_accepted_forms_and_a_rejected_entry() {
        for (w, h) in [(80, 24), (140, 42)] {
            let mut app = app_with_quoted_market();
            app.filter_prompt = Some(FilterPrompt {
                kind: crate::tui::FilterKind::Date,
                input: "soon".into(),
                invalid: false,
            });
            let text = screen_text(&mut app, w, h);
            assert!(
                text.contains(" Ends within e.g. 36h, 2d, 1w · empty clears "),
                "{w}x{h}:\n{text}"
            );
            assert!(
                text.contains("soon▏") && !text.contains("not valid"),
                "{text}"
            );

            app.filter_prompt.as_mut().unwrap().invalid = true;
            let text = screen_text(&mut app, w, h);
            assert!(
                text.contains("soon▏  not valid — try 36h, 2d, 1w"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    /// A solo market and a three-market neg-risk event, sorted by volume: each
    /// member trails the solo market, but the event row (combined volume)
    /// leads it.
    fn app_with_event() -> App {
        let mut app = app_with_quoted_market();
        for (id, label, yes, volume) in [
            ("0xe1", "No change", 0.90, 30_000.0),
            ("0xe2", "25 bps decrease", 0.08, 20_000.0),
            ("0xe3", "50+ bps decrease", 0.05, 10_000.0),
        ] {
            let mut m = test_market(id, &format!("Will the Fed: {label}?"), volume);
            m.event_id = "770450".into();
            m.event_title = "Fed Decision in December?".into();
            m.group_item_title = label.into();
            m.neg_risk = true;
            m.outcomes[0].price = yes;
            m.outcomes[1].price = 1.0 - yes;
            m.best_bid = Some(yes - 0.01);
            m.best_ask = Some(yes + 0.01);
            app.markets.push(m);
        }
        app.group_events = true;
        app.rebuild_filter();
        app.market_list_state.select(Some(0));
        app
    }

    /// Every list row ends at the right border with its volume cell intact.
    fn assert_rows_fit(text: &str, w: u16, h: u16) {
        for line in text.lines().filter(|l| l.contains('$')) {
            assert!(line.ends_with('│'), "{w}x{h} row is cut off:\n{text}");
            assert_eq!(line.chars().count(), w as usize, "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn grouped_list_shows_one_row_per_event() {
        for (w, h) in [(80, 24), (100, 30), (140, 42)] {
            let mut app = app_with_event();
            let text = screen_text(&mut app, w, h);
            assert!(text.contains("group:on") && text.contains("watch:all"));
            // Title, market count, leading market and the combined volume.
            let event = text
                .lines()
                .find(|l| l.contains("+ Fed Decision"))
                .unwrap_or_else(|| panic!("{w}x{h} has no event row:\n{text}"));
            for shown in ["(3)", "No change", "90%", "$60.0K"] {
                assert!(
                    event.contains(shown),
                    "{w}x{h} event row lacks {shown:?}:\n{text}"
                );
            }
            // The solo market keeps its own row, below the event's larger
            // combined volume; the members stay folded away.
            let solo = text.lines().position(|l| l.contains("Will it happen?"));
            let event_at = text.lines().position(|l| l.contains("+ Fed Decision"));
            assert!(solo > event_at, "{w}x{h}:\n{text}");
            assert!(!text.contains("25 bps decrease"), "{w}x{h}:\n{text}");
            // No sum while the event's own market list has not been fetched.
            assert!(!text.contains('Σ'), "{w}x{h}:\n{text}");
            assert_rows_fit(&text, w, h);
        }
    }

    #[test]
    fn expanded_event_lists_its_markets_and_the_price_sum() {
        for (w, h) in [(80, 24), (100, 30), (140, 42)] {
            let mut app = app_with_event();
            app.expanded_events.insert("770450".into());
            let fetched = app.markets[1..].to_vec();
            app.apply_event_markets("770450".into(), fetched);
            let text = screen_text(&mut app, w, h);

            let event = text.lines().find(|l| l.contains("− Fed Decision")).unwrap();
            assert!(
                event.contains("(3)") && event.contains("Σ 103%"),
                "{w}x{h}:\n{text}"
            );
            // Members: indented, labelled by group title, each priced on its
            // Yes side so the ladder reads as one column.
            for (label, quote) in [
                ("│       No change", "0.890/0.910"),
                ("│       25 bps decrease", "0.070/0.090"),
                ("│       50+ bps decrease", "0.040/0.060"),
            ] {
                let row = text
                    .lines()
                    .find(|l| l.contains(label))
                    .unwrap_or_else(|| panic!("{w}x{h} has no row {label:?}:\n{text}"));
                assert!(
                    row.contains(quote) && row.contains("Yes"),
                    "{w}x{h} {label:?} lacks Yes {quote}:\n{text}"
                );
            }
            assert!(!text.contains("Will the Fed"), "{w}x{h}:\n{text}");
            assert_rows_fit(&text, w, h);
        }
    }

    #[test]
    fn flat_list_ignores_events() {
        let mut app = app_with_event();
        app.group_events = false;
        app.rebuild_filter();
        let text = screen_text(&mut app, 140, 42);
        assert!(text.contains("Will the Fed: No change?"), "{text}");
        assert!(
            !text.contains("Fed Decision") && !text.contains("group:"),
            "{text}"
        );
    }

    #[test]
    fn volume_column_follows_the_sort() {
        let mut app = app_with_quoted_market();
        app.sort_mode = SortMode::Volume24h;
        let text = screen_text(&mut app, 140, 20);
        assert!(text.contains("24h Vol") && text.contains("$1.2K"), "{text}");
    }

    #[test]
    fn narrow_window_keeps_the_quote_and_drops_the_rest() {
        let text = screen_text(&mut app_with_quoted_market(), 80, 20);
        assert!(text.contains("0.640/0.660"), "{text}");
        assert!(text.contains("$50.0K"), "{text}");
        assert!(
            !text.contains("Category") && !text.contains("Ends"),
            "{text}"
        );
    }

    #[test]
    fn market_without_gamma_quote_shows_a_dash() {
        let mut app = app_with_quoted_market();
        app.markets[0].best_bid = None;
        app.markets[0].day_change = None;
        let text = screen_text(&mut app, 140, 20);
        assert!(!text.contains("0.640"), "{text}");
    }
}
