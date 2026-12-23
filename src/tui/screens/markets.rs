use chrono::{DateTime, NaiveDate, Utc};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, HighlightSpacing, List, ListItem, Paragraph},
    Frame,
};

use super::strategies::dim;
use super::util::{cents, pad_left, pad_right, truncate, truncate_middle};
use crate::tui::{theme, App, ListRow, RemoteSearch, SortMode};
use crate::types::Market;

/// From this width on the selected market is previewed beside the list.
const PREVIEW_FROM: u16 = 128;
/// Columns a market's name keeps before others give way.
const NAME_MIN: usize = 26;
const LEADS_MAX: usize = 12;
/// Longest label worth its space behind a cut name.
const LABEL_MAX: usize = 12;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    app.preview_shown = area.width >= PREVIEW_FROM;
    let mut list_area = area;
    if app.preview_shown {
        let pane = (area.width * 36 / 100).min(64);
        let columns = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Length(pane),
        ])
        .split(area);
        f.render_widget(
            Block::new()
                .borders(Borders::LEFT)
                .border_style(fg(theme::BORDER)),
            columns[1],
        );
        super::preview::render(f, columns[3], app);
        list_area = columns[0];
    }

    let rows = Layout::vertical([
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(list_area);
    f.render_widget(
        Paragraph::new(head_lines(app, list_area.width as usize)),
        rows[0],
    );
    if app.list_rows.is_empty() {
        let line = Line::from(dim(format!(" {}", nothing_listed(app))));
        f.render_widget(Paragraph::new(line), rows[2]);
        return;
    }
    render_rows(f, rows[1], rows[2], app);
}

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

fn chars(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

fn nothing_listed(app: &App) -> &'static str {
    if app.loading {
        "Loading markets…"
    } else if app.watchlist_only && app.watchlist.is_empty() {
        "No starred markets. Press * to star a market, w to leave the starred list."
    } else if !app.search_query.is_empty() {
        "No markets match your search."
    } else if app.list_filtered() {
        "No markets match the active filters. Esc clears them."
    } else {
        "No markets found. Press r to refresh."
    }
}

// ── Search, sort and filters ────────────────────────────────────────────────

/// The two lines over the list: what is being typed or searched, the sort and
/// the filters that are on, with the number of markets at the right. What
/// does not fit the first goes on the second.
fn head_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut parts = input_parts(app);
    let typing = app.search_mode || app.filter_prompt.is_some();
    parts.extend(filter_parts(app));
    if app.list_filtered() && !typing {
        parts.push(vec![key("Esc"), dim(" clear")]);
    }

    let count = app.filtered_indices.len();
    let first_right = vec![dim(match count {
        1 => "1 market ".to_string(),
        n => format!("{n} markets "),
    })];
    // Live feed down: say where the prices come from.
    let second_right = if app.list_ws_connected == Some(false) {
        vec![Span::styled("prices from last reload ", fg(theme::YELLOW))]
    } else {
        Vec::new()
    };

    let mut parts = parts.into_iter().peekable();
    [first_right, second_right]
        .into_iter()
        .map(|right| {
            let room = width.saturating_sub(chars(&right) + 1);
            let mut spans = vec![Span::raw(" ")];
            while let Some(part) = parts.next_if(|p| chars(&spans) + chars(p) <= room) {
                spans.extend(part);
                spans.push(Span::raw("   "));
            }
            let gap = width.saturating_sub(chars(&spans) + chars(&right));
            spans.push(Span::raw(" ".repeat(gap)));
            spans.extend(right);
            Line::from(spans)
        })
        .collect()
}

fn key(name: &'static str) -> Span<'static> {
    Span::styled(name, fg(theme::CYAN))
}

/// The filter prompt or the search, whichever is open; else how to search.
fn input_parts(app: &App) -> Vec<Vec<Span<'static>>> {
    if let Some(prompt) = &app.filter_prompt {
        let example = prompt.kind.example();
        let hint = if prompt.invalid {
            Span::styled(format!("not valid — try {example}"), fg(theme::RED))
        } else {
            dim(format!("e.g. {example} · empty clears"))
        };
        return vec![
            vec![
                Span::styled(format!("{} ", prompt.kind.title()), fg(theme::CYAN)),
                Span::styled(format!("{}▏", prompt.input), fg(theme::TEXT)),
            ],
            vec![hint],
        ];
    }
    if !app.search_mode && app.search_query.is_empty() {
        return vec![vec![key("/"), dim(" search")]];
    }
    let cursor = if app.search_mode { "▏" } else { "" };
    let mut parts = vec![vec![
        key("/ "),
        Span::styled(
            format!("{}{cursor}", app.search_query),
            fg(theme::TEXT).add_modifier(Modifier::BOLD),
        ),
    ]];
    match app.remote_search {
        RemoteSearch::Idle => {}
        RemoteSearch::Searching => {
            parts.push(vec![Span::styled("searching Polymarket…", fg(theme::CYAN))])
        }
        RemoteSearch::Added(0) => parts.push(vec![dim("nothing more found")]),
        RemoteSearch::Added(n) => parts.push(vec![dim(format!("+{n} from Polymarket"))]),
        RemoteSearch::Failed => parts.push(vec![Span::styled(
            "Polymarket search failed",
            fg(theme::RED),
        )]),
    }
    parts
}

/// The sort, and each filter that is on.
fn filter_parts(app: &App) -> Vec<Vec<Span<'static>>> {
    let part = |name: &str, value: String| {
        let name = if name.is_empty() {
            String::new()
        } else {
            format!("{name} ")
        };
        vec![dim(name), Span::styled(value, fg(theme::TEXT))]
    };
    let sort = match app.sort_mode {
        SortMode::Volume => "volume",
        SortMode::Volume24h => "24h volume",
        SortMode::Change24h => "24h change",
        SortMode::EndDate => "end date",
        SortMode::Probability => "price",
    };
    let mut parts = vec![part("sort", sort.to_string())];
    if app.date_hours().is_some() {
        parts.push(part("ends within", app.date_label()));
    }
    if app.prob_range().is_some() {
        parts.push(part("price", app.prob_label().replace('%', "¢")));
    }
    if app.min_volume() > 0.0 {
        parts.push(part("volume", app.volume_label()));
    }
    if let Some(category) = &app.category_filter {
        parts.push(part("in", category.clone()));
    }
    if app.group_events {
        parts.push(part("", "by event".to_string()));
    }
    if app.watchlist_only {
        parts.push(vec![Span::styled("★ starred", fg(theme::YELLOW))]);
    }
    parts
}

// ── The list ────────────────────────────────────────────────────────────────

/// One row of the list, its cells formatted.
struct MRow {
    question: String,
    /// Shown after the question and never cut: an event's market count.
    tail: String,
    /// What tells a market from the others of its event ("100,000"), shown
    /// as the tail when the question loses it by being cut.
    label: String,
    starred: bool,
    /// Has a price alert waiting to fire.
    alert: bool,
    held: Option<Color>,
    leads: String,
    /// In the order of `TITLES`.
    cells: [(String, Color); 5],
}

const TITLES: [&str; 5] = ["PRICE", "BID/ASK", "24H", "VOLUME", "ENDS"];
const BID_ASK: usize = 1;
/// The columns that give way in a narrow window, the first one first.
const DROP: [usize; 3] = [BID_ASK, 4, 2];

/// Per market held, the color of its worst position: a losing leg is not
/// masked by a winning one.
fn held_colors(app: &App) -> std::collections::HashMap<&str, Color> {
    let rank = |c: Color| {
        [theme::GREEN, theme::CYAN, theme::RED]
            .iter()
            .position(|x| *x == c)
    };
    let mut map = std::collections::HashMap::new();
    for p in app.positions.iter().filter(|p| p.size > 0.0) {
        let color = if p.current_price > p.avg_price + 0.005 {
            theme::GREEN
        } else if p.current_price < p.avg_price - 0.005 {
            theme::RED
        } else {
            theme::CYAN
        };
        let worst = map.entry(p.market_id.as_str()).or_insert(color);
        if rank(color) > rank(*worst) {
            *worst = color;
        }
    }
    map
}

/// `lead`: the outcome the row prices. Plain rows lead with the likeliest
/// outcome; event members always show Yes, so a ladder reads as one
/// comparable column.
fn market_row(
    app: &App,
    held: &std::collections::HashMap<&str, Color>,
    m: &Market,
    lead: Option<usize>,
) -> MRow {
    let outcome = lead.and_then(|i| m.outcomes.get(i));
    let quote = lead.and_then(|i| m.quote(i));
    let plain = |p: f64| cents(p).trim_end_matches('¢').to_string();
    MRow {
        question: m.question.clone(),
        tail: String::new(),
        label: m.group_item_title.clone(),
        starred: app.watchlist.contains(&m.condition_id),
        alert: app.has_active_alert(&m.condition_id),
        held: held.get(m.condition_id.as_str()).copied(),
        leads: outcome.map(|o| o.name.clone()).unwrap_or_default(),
        cells: [
            (
                outcome.map_or("—".to_string(), |o| row_price(o.price)),
                theme::TEXT,
            ),
            (
                quote.map_or("—".to_string(), |(b, a)| {
                    format!("{}/{}", plain(b), plain(a))
                }),
                theme::DIM,
            ),
            format_change(lead.and_then(|i| m.day_change_for(i))),
            (format_volume(volume_of(app, m)), theme::DIM),
            (
                format_end(m.end_date.as_deref()).unwrap_or_else(|| "—".to_string()),
                theme::DIM,
            ),
        ],
    }
}

/// The volume column follows the sort: lifetime volume when sorting by it,
/// 24h volume otherwise.
fn volume_of(app: &App, m: &Market) -> f64 {
    if app.sort_mode == SortMode::Volume {
        m.volume
    } else {
        m.volume_24h
    }
}

/// An event leads with the market most likely to resolve Yes.
fn event_row(app: &App, held: &std::collections::HashMap<&str, Color>, members: &[usize]) -> MRow {
    let ms: Vec<&Market> = members.iter().map(|&i| &app.markets[i]).collect();
    let yes = |m: &Market| m.outcomes.first().map_or(0.0, |o| o.price);
    let lead = ms[1..]
        .iter()
        .fold(ms[0], |best, &m| if yes(m) > yes(best) { m } else { best });
    let id = ms[0].event_id.as_str();
    let mark = if app.expanded_events.contains(id) {
        "⌄"
    } else {
        "›"
    };
    let mut tail = format!(" {}{mark}", ms.len());
    if let Some(sum) = app.event_price_sum(id) {
        tail += &format!(" Σ {:.0}%", sum * 100.0);
    }
    let mut row = market_row(app, held, lead, (!lead.outcomes.is_empty()).then_some(0));
    let soonest = ms.iter().filter_map(|m| m.end_date.as_deref()).min();
    // No single book to quote.
    row.cells[BID_ASK].0 = "—".to_string();
    row.cells[3].0 = format_volume(ms.iter().map(|m| volume_of(app, m)).sum());
    row.cells[4].0 = format_end(soonest).unwrap_or_else(|| "—".to_string());
    MRow {
        question: ms[0].event_title.clone(),
        tail,
        starred: ms.iter().any(|m| app.watchlist.contains(&m.condition_id)),
        alert: ms.iter().any(|m| app.has_active_alert(&m.condition_id)),
        held: ms
            .iter()
            .filter_map(|m| held.get(m.condition_id.as_str()).copied())
            .reduce(|a, b| if a == theme::RED { a } else { b }),
        leads: member_label(lead).to_string(),
        ..row
    }
}

fn render_rows(f: &mut Frame, head: Rect, body: Rect, app: &mut App) {
    // One `MRow` per entry of `list_rows`, in order: the key handlers resolve
    // the selected index against the same rows.
    let held = held_colors(app);
    let rows: Vec<MRow> = app
        .list_rows
        .iter()
        .map(|row| match row {
            ListRow::Market(i) => {
                let m = &app.markets[*i];
                market_row(app, &held, m, lead_index(m))
            }
            ListRow::Member(i) => {
                let m = &app.markets[*i];
                MRow {
                    question: format!("  {}", member_label(m)),
                    ..market_row(app, &held, m, (!m.outcomes.is_empty()).then_some(0))
                }
            }
            ListRow::Event(members) => event_row(app, &held, members),
        })
        .collect();

    let widest = |cell: &dyn Fn(&MRow) -> usize| rows.iter().map(cell).max().unwrap_or(0);
    let leads_w = widest(&|r| r.leads.chars().count())
        .min(LEADS_MAX)
        .max("LEADS".len());
    let widths: Vec<usize> = (0..TITLES.len())
        .map(|i| widest(&|r| r.cells[i].0.chars().count()).max(TITLES[i].len()) + 3)
        .collect();
    let name_need = widest(&|r| r.question.chars().count() + r.tail.chars().count());

    // Selection mark, star, holding, alert and a space, the name, two columns
    // of space, the leading outcome, the cells, and a free column at the end.
    let mut keep: Vec<usize> = (0..TITLES.len()).collect();
    if app.preview_shown {
        // The preview has the whole book.
        keep.retain(|i| *i != BID_ASK);
    }
    let room = |keep: &[usize]| {
        let cells: usize = keep.iter().map(|&i| widths[i]).sum();
        (head.width as usize).saturating_sub(5 + 2 + leads_w + cells + 1)
    };
    for d in DROP {
        if room(&keep) >= NAME_MIN {
            break;
        }
        keep.retain(|i| *i != d);
    }
    let name_w = room(&keep).min(name_need.max(NAME_MIN));
    let spare = room(&keep) - name_w;

    let mut titles = vec![dim(format!(
        "     {}  {}{}",
        pad_right("MARKET".to_string(), name_w),
        pad_right("LEADS".to_string(), leads_w),
        " ".repeat(spare)
    ))];
    for &i in &keep {
        titles.push(dim(pad_left(TITLES[i].to_string(), widths[i])));
    }
    f.render_widget(Paragraph::new(Line::from(titles)), head);

    let bold = |color: Color| fg(color).add_modifier(Modifier::BOLD);
    let items: Vec<ListItem> = rows
        .into_iter()
        .map(|mut r| {
            let lost = !truncate_middle(&r.question, name_w).contains(&r.label);
            if lost && r.tail.is_empty() && r.label.chars().count() <= LABEL_MAX {
                r.tail = format!(" · {}", r.label);
            }
            let tail_w = r.tail.chars().count();
            let name = truncate_middle(&r.question, name_w.saturating_sub(tail_w));
            let gap = name_w.saturating_sub(name.chars().count() + tail_w);
            let mut spans = vec![
                Span::styled(if r.starred { "★" } else { " " }, fg(theme::YELLOW)),
                Span::styled(
                    if r.held.is_some() { "●" } else { " " },
                    fg(r.held.unwrap_or(theme::DIM)),
                ),
                super::alerts::gutter_span(r.alert),
                Span::raw(" "),
                Span::styled(name, fg(theme::TEXT)),
                Span::styled(r.tail, fg(theme::VERY_DIM)),
                Span::raw(" ".repeat(gap + 2)),
                dim(pad_right(truncate(&r.leads, leads_w), leads_w + spare)),
            ];
            for &i in &keep {
                let (text, color) = &r.cells[i];
                let style = if i == 0 { bold(*color) } else { fg(*color) };
                spans.push(Span::styled(pad_left(text.clone(), widths[i]), style));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    let list = List::new(items)
        .highlight_spacing(HighlightSpacing::Always)
        .highlight_symbol(Line::styled("▌", fg(theme::CYAN)))
        .highlight_style(
            Style::default()
                .bg(theme::SELECTED_BG)
                .add_modifier(Modifier::BOLD),
        );
    f.render_stateful_widget(list, body, &mut app.market_list_state);
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Whole cents, and the exact price in the last cent on either side, where
/// the fraction is what tells.
pub(super) fn row_price(p: f64) -> String {
    if (0.01..=0.99).contains(&p) {
        format!("{:.0}¢", p * 100.0)
    } else {
        cents(p)
    }
}

pub(super) fn format_volume(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("${:.1}M", v / 1_000_000.0)
    } else if v >= 10_000.0 {
        format!("${:.0}K", v / 1_000.0)
    } else if v >= 1_000.0 {
        format!("${:.1}K", v / 1_000.0)
    } else {
        format!("${v:.0}")
    }
}

/// A market's label under its event: Gamma's short title for it, else the
/// full question.
pub(super) fn member_label(m: &Market) -> &str {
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

/// A price change in cents ("+4", "-0.6"); "—" when there is none to show.
pub(super) fn format_change(change: Option<f64>) -> (String, Color) {
    match change.map(|c| c * 100.0) {
        None => ("—".to_string(), theme::VERY_DIM),
        Some(c) if c.abs() < 0.05 => ("0".to_string(), theme::DIM),
        Some(c) => (
            if c.abs() < 0.95 {
                format!("{c:+.1}")
            } else {
                format!("{c:+.0}")
            },
            if c > 0.0 { theme::GREEN } else { theme::RED },
        ),
    }
}

/// How long until `end_date`: "4mo", "35d", "11h", "42m", or "ended".
pub(super) fn format_end(end_date: Option<&str>) -> Option<String> {
    let s = end_date?;
    let end: DateTime<Utc> = DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|ndt| ndt.and_utc())
        })?;
    let mins = end.signed_duration_since(Utc::now()).num_minutes();
    let (hours, days) = (mins / 60, mins / (24 * 60));
    Some(match mins {
        ..=0 => "ended".to_string(),
        _ if days >= 30 => format!("{}mo", days / 30),
        _ if days > 0 => format!("{days}d"),
        _ if hours > 0 => format!("{hours}h"),
        _ => format!("{mins}m"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{test_app, test_market, FilterPrompt};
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
        let row = text
            .lines()
            .find(|l| l.contains("Will it happen?"))
            .unwrap();
        // No is the complement of the Yes quote, and moves the other way.
        // Sorted by lifetime volume by default, so that is the volume shown.
        for shown in ["No", "65¢", "-3", "$50K"] {
            assert!(row.contains(shown), "{shown:?} missing:\n{text}");
        }
        // The preview has the book; without it the row has the quote.
        assert!(!text.contains("BID/ASK"), "{text}");
        let text = screen_text(&mut app_with_quoted_market(), 120, 20);
        assert!(text.contains("BID/ASK") && text.contains("64/66"), "{text}");
    }

    #[test]
    fn search_bar_shows_the_remote_search_state() {
        for (w, h) in [(80, 24), (140, 42)] {
            let mut app = app_with_quoted_market();
            app.search_query = "happen".into();
            app.rebuild_filter();
            for (state, shown) in [
                (RemoteSearch::Searching, "/ happen   searching Polymarket…"),
                (RemoteSearch::Added(3), "/ happen   +3 from Polymarket"),
                (RemoteSearch::Added(0), "/ happen   nothing more found"),
                (RemoteSearch::Failed, "/ happen   Polymarket search failed"),
            ] {
                app.remote_search = state;
                let text = screen_text(&mut app, w, h);
                assert!(text.contains(shown), "{w}x{h}:\n{text}");
            }
        }
    }

    #[test]
    fn head_shows_the_filters_that_are_on() {
        for (w, h) in [(80, 24), (140, 42)] {
            let mut app = app_with_quoted_market();
            let text = screen_text(&mut app, w, h);
            assert!(text.contains("/ search   sort volume "), "{w}x{h}:\n{text}");
            assert!(text.contains(" 1 market "), "{w}x{h}:\n{text}");
            for off in ["ends within", "price", "Esc", "starred", "by event"] {
                assert!(!text.contains(off), "{w}x{h} shows {off:?}:\n{text}");
            }

            app.watchlist_only = true;
            app.date_custom = Some(36);
            app.prob_custom = Some((20.0, 70.0));
            app.volume_custom = Some(25_000.0);
            app.rebuild_filter();
            let text = screen_text(&mut app, w, h);
            for shown in [
                "ends within 36h",
                "price 20-70¢",
                "volume >25K",
                "★ starred",
                "Esc clear",
            ] {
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
                text.contains("Ends within soon▏   e.g. 36h, 2d, 1w · empty clears"),
                "{w}x{h}:\n{text}"
            );
            assert!(!text.contains("not valid"), "{text}");

            app.filter_prompt.as_mut().unwrap().invalid = true;
            let text = screen_text(&mut app, w, h);
            assert!(
                text.contains("soon▏   not valid — try 36h, 2d, 1w"),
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

    /// Every list row ends under the last column title, with a free column
    /// behind it.
    fn assert_rows_fit(text: &str, w: u16, h: u16) {
        let list = |l: &str| l.split('│').next().unwrap().trim_end().chars().count();
        let head = text.lines().find(|l| l.contains("LEADS")).unwrap();
        for line in text
            .lines()
            .filter(|l| list(l) > 0 && l.contains('$') && !l.contains("today"))
        {
            assert_eq!(list(line), list(head), "{w}x{h} row is cut off:\n{text}");
        }
        assert!(list(head) < w as usize, "{w}x{h}:\n{text}");
    }

    #[test]
    fn grouped_list_shows_one_row_per_event() {
        for (w, h) in [(80, 24), (100, 30), (140, 42)] {
            let mut app = app_with_event();
            let text = screen_text(&mut app, w, h);
            assert!(text.contains("by event"), "{w}x{h}:\n{text}");
            // Title, market count, leading market and the combined volume.
            let event = text
                .lines()
                .find(|l| l.contains("Fed Decision in December? 3"))
                .unwrap_or_else(|| panic!("{w}x{h} has no event row:\n{text}"));
            for shown in ["December? 3›", "No change", "90¢", "$60K"] {
                assert!(
                    event.contains(shown),
                    "{w}x{h} event row lacks {shown:?}:\n{text}"
                );
            }
            // The solo market keeps its own row, below the event's larger
            // combined volume; the members stay folded away.
            let solo = text.lines().position(|l| l.contains("Will it happen?"));
            let event_at = text.lines().position(|l| l.contains("December? 3"));
            assert!(solo > event_at, "{w}x{h}:\n{text}");
            if w < 128 {
                assert!(!text.contains("25 bps decrease"), "{w}x{h}:\n{text}");
            }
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

            assert!(text.contains("December? 3⌄ Σ 103%"), "{w}x{h}:\n{text}");
            // Members: indented, labelled by group title, each priced on its
            // Yes side so the ladder reads as one column.
            for (label, price) in [
                ("       No change", "90¢"),
                ("       25 bps decrease", "8¢"),
                ("       50+ bps decrease", "5¢"),
            ] {
                let row = text
                    .lines()
                    .find(|l| l.starts_with(label))
                    .unwrap_or_else(|| panic!("{w}x{h} has no row {label:?}:\n{text}"));
                assert!(
                    row.contains(price) && row.contains("Yes"),
                    "{w}x{h} {label:?} lacks Yes {price}:\n{text}"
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
            !text.contains("Fed Decision") && !text.contains("by event"),
            "{text}"
        );
    }

    /// Markets of one ladder differ in the middle of long questions, which is
    /// what a narrow column cuts.
    #[test]
    fn cut_names_keep_what_tells_them_apart() {
        let mut app = test_app();
        app.markets = ["96,000", "98,000"]
            .map(|level| {
                let q = format!("Will the price of Bitcoin be above ${level} on December 23?");
                let mut m = test_market(level, &q, 9.0);
                m.group_item_title = level.into();
                m
            })
            .to_vec();
        app.rebuild_filter();
        for (w, h) in [(80, 24), (140, 42)] {
            let text = screen_text(&mut app, w, h);
            for level in ["23? · 96,000", "23? · 98,000"] {
                assert!(text.contains(level), "{w}x{h} lacks {level:?}:\n{text}");
            }
        }
        // Only what the cut takes away is added.
        app.markets[0].group_item_title = "December 23".into();
        assert!(!screen_text(&mut app, 80, 24).contains(" · December 23"));
        app.markets[0].group_item_title = "96,000".into();
        // A name that fits needs no label.
        assert!(!screen_text(&mut app, 127, 30).contains(" · 96,000"));
    }

    #[test]
    fn volume_column_follows_the_sort() {
        let mut app = app_with_quoted_market();
        app.sort_mode = SortMode::Volume24h;
        let text = screen_text(&mut app, 140, 20);
        assert!(text.contains("sort 24h volume"), "{text}");
        assert!(text.contains("$1.2K") && !text.contains("$50K"), "{text}");
    }

    #[test]
    fn narrow_window_keeps_price_and_volume() {
        let text = screen_text(&mut app_with_quoted_market(), 60, 20);
        for shown in ["Will it happen?", "No", "65¢", "$50K"] {
            assert!(text.contains(shown), "{shown:?} missing:\n{text}");
        }
        assert!(
            !text.contains("BID/ASK") && !text.contains("ENDS"),
            "{text}"
        );
    }

    #[test]
    fn market_without_gamma_quote_shows_a_dash() {
        let mut app = app_with_quoted_market();
        app.markets[0].best_bid = None;
        app.markets[0].day_change = None;
        let text = screen_text(&mut app, 120, 20);
        let row = text
            .lines()
            .find(|l| l.contains("Will it happen?"))
            .unwrap();
        assert!(!row.contains('/') && row.contains('—'), "{text}");
    }
}
