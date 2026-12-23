use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{HighlightSpacing, List, ListItem, ListState, Paragraph},
    Frame,
};

use super::live_rewards::{fg, signed};
use super::strategies::dim;
use super::util::{truncate, truncate_middle};
use crate::engine::ledger::IntentRow;
use crate::engine::{Mode, StrategyReport};
use crate::tui::{is_auth_error, theme, App, ChartRange};
use crate::types::{Fill, Order, Position, Side};

/// Rows over the chart: net worth, then what the positions made.
const HEAD: u16 = 2;
/// Rows of the net-worth chart, and the window height it needs to show.
const CHART: (u16, u16) = (3, 6);
const CHART_FROM: u16 = 16;
/// What a market name keeps before a column gives way to it.
const NAME_MIN: usize = 26;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let needs = (positions_need(app), bottom_need(app));
    let chart = chart_rows(area.height, needs.0 + 1 + needs.1);
    let left = area.height.saturating_sub(HEAD + chart + 1);
    let (top, _) = split_rows(left.saturating_sub(1), needs.0, needs.1);
    let rows = Layout::vertical([
        Constraint::Length(HEAD),
        Constraint::Length(chart),
        Constraint::Length(1),
        Constraint::Length(top),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .split(area);

    let width = area.width as usize;
    f.render_widget(
        Paragraph::new(vec![net_worth_line(app, width), pnl_line(app, width)]),
        rows[0],
    );
    render_chart(f, rows[1], app);
    render_positions(f, rows[3], app);
    if app.positions_show_history {
        render_history(f, rows[5], app, app.positions_focus_orders);
        return;
    }
    // What the orders leave free shows the latest fills.
    let orders = needs.1.min(rows[5].height);
    let below = Layout::vertical([
        Constraint::Length(orders),
        Constraint::Length((rows[5].height - orders).min(1)),
        Constraint::Min(0),
    ])
    .split(rows[5]);
    render_orders(f, below[0], app);
    if below[2].height >= 3 {
        render_history(f, below[2], app, false);
    }
}

// ── Sizing ──────────────────────────────────────────────────────────────────

/// Rows of the chart where the lists want `lists`: what they leave free,
/// within bounds. A short window has none.
fn chart_rows(h: u16, lists: u16) -> u16 {
    if h < CHART_FROM {
        return 0;
    }
    h.saturating_sub(HEAD + 1 + lists).clamp(CHART.0, CHART.1)
}

/// Splits `h` rows between the positions and what is under them by the rows
/// each needs to show everything. Where both do not fit, the one needing
/// fewer gets them (at most half) and the other the rest.
fn split_rows(h: u16, top_need: u16, bottom_need: u16) -> (u16, u16) {
    if top_need.saturating_add(bottom_need) <= h {
        return (top_need, h - top_need);
    }
    let half = h / 2;
    let bottom = if bottom_need <= top_need {
        bottom_need.min(half)
    } else {
        h - top_need.min(half)
    };
    (h - bottom, bottom)
}

/// The lines that say why nothing could be read, when that is credentials.
fn auth_error_lines(app: &App) -> Vec<Line<'static>> {
    let Some(err) = app.last_error.as_ref().filter(|e| is_auth_error(e)) else {
        return Vec::new();
    };
    err.to_string()
        .lines()
        .map(|raw| {
            let line = raw.trim().to_string();
            let color = if line.starts_with("Hint:") {
                theme::YELLOW
            } else {
                theme::ERROR
            };
            Line::from(Span::styled(format!(" {line}"), fg(color)))
        })
        .collect()
}

/// Rows, as many as a terminal could have.
fn rows_of(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX / 4).min(u16::MAX / 4)
}

/// Rows the positions need: a header, one line each, and one for what is
/// folded away.
fn positions_need(app: &App) -> u16 {
    let listed = match app.visible_positions().len() {
        0 if app.positions.is_empty() && !app.loading => auth_error_lines(app).len().max(1),
        n => n.max(1),
    };
    rows_of(1 + listed + folded_line(app).is_some() as usize)
}

/// Rows the open orders, or the history in their place, need.
fn bottom_need(app: &App) -> u16 {
    let listed = if app.positions_show_history {
        app.fills.len()
    } else {
        order_rows(app).len()
    };
    rows_of(1 + listed.max(1))
}

// ── Net worth ───────────────────────────────────────────────────────────────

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

fn chars(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

/// "$63.94   1d +1.97   7d -2.10   30d -8.44", and the chart's range at the
/// end of the line.
fn net_worth_line(app: &App, width: usize) -> Line<'static> {
    let bold = fg(theme::TEXT).add_modifier(Modifier::BOLD);
    let mut range = Vec::new();
    for r in ChartRange::ALL {
        let on = r == app.net_worth_range;
        let style = if on {
            fg(theme::CYAN).add_modifier(Modifier::BOLD)
        } else {
            fg(theme::DIM)
        };
        range.push(Span::styled(r.label(), style));
        range.push(Span::raw("  "));
    }
    range.pop();

    let mut spans = vec![Span::raw(" ")];
    let Some(cash) = app.balance else {
        spans.push(dim(if app.loading {
            "Loading…"
        } else {
            "No balance read · r refreshes"
        }));
        return Line::from(spans);
    };
    // At the best bid, as the logged history is, so the change windows
    // compare like with like.
    let net_worth = cents(cash + app.positions_value());
    spans.push(Span::styled(format!("${net_worth:.2}"), bold));

    // Deposits and withdrawals are NOT taken out: Data API v2 does list
    // DEPOSIT/WITHDRAWAL activity rows, but its own cumulative
    // `deposits`/`withdrawals`/`cashflow_net` fields come back null ("source
    // uncovered") and wallets with hundreds of trades show no deposit row at
    // all, so adjusting by them would be a guess. The line says so.
    let now = Utc::now().timestamp() as f64;
    let room = width.saturating_sub(chars(&range) + 1);
    let gap = if width < 90 { "  " } else { "   " };
    for (label, days) in [("1d", 1.0), ("7d", 7.0), ("30d", 30.0)] {
        let change = net_worth_change(&app.net_worth_history, now, net_worth, days * 86_400.0);
        let (text, style) = change.map_or(("—".to_string(), fg(theme::DIM)), signed);
        if chars(&spans) + 4 + label.len() + text.chars().count() < room {
            spans.push(dim(format!("{gap}{label} ")));
            spans.push(Span::styled(text, style));
        }
    }
    let note = format!("{gap}incl. deposits");
    if chars(&spans) + note.len() + 1 < room {
        spans.push(Span::styled(note, fg(theme::VERY_DIM)));
    }
    let gap = (width.saturating_sub(1)).saturating_sub(chars(&spans) + chars(&range));
    spans.push(Span::raw(" ".repeat(gap)));
    spans.extend(range);
    Line::from(spans)
}

/// Net-worth change in dollars over the last `window` seconds, measured from
/// the last logged point at or before the window's start. `None` when there
/// is no such point within half a window of that moment: the log only grows
/// while poly is running, and an older point would pass a longer gap off as
/// this window.
fn net_worth_change(history: &[(f64, f64)], now: f64, net_worth: f64, window: f64) -> Option<f64> {
    let start = now - window;
    let &(t, then) = history.iter().rev().find(|&&(t, _)| t <= start)?;
    (t >= start - window / 2.0 && then > 0.0).then_some(net_worth - then)
}

/// P&L of the open positions and of everything closed, and when the money
/// comes back: "P&L open +1.00 (+20.0%)  realized -7.04   Ends <24h $10 …".
fn pnl_line(app: &App, width: usize) -> Line<'static> {
    // A resolved position's P&L is final, so Polymarket books it as realized
    // when the market settles, redeemed or not; only open markets are
    // unrealized.
    let open = || app.positions.iter().filter(|p| p.won.is_none());
    let unrealized: f64 = open().map(|p| p.unrealized_pnl).sum();
    let settled: f64 = app
        .positions
        .iter()
        .filter(|p| p.won.is_some())
        .map(|p| p.unrealized_pnl)
        .sum();
    let cost: f64 = open().map(|p| p.size * p.avg_price).sum();
    let value: f64 = open().map(|p| p.size * p.current_price).sum();

    // Realized P&L is Polymarket's `realized_market_pnl` (`/v2/user-stats`):
    // the API's per-position `realized_pnl` (what sells and redemptions have
    // booked, net of fees) over the positions still held and the ones no
    // longer held (`closed_realized_pnl`, from `/v2/positions?status=CLOSED`),
    // plus the P&L of resolved positions still in the wallet — a lost one at
    // minus its cost. Combo (parlay) P&L is not included. It reads high
    // after a neg-risk conversion in an event with placeholder markets
    // ("Candidate A", "Other"): the API spreads the converted No shares' cost
    // over the Yes shares of every other market, but never lists the
    // placeholder ones, so their share of the cost is never booked as a loss
    // here, while `/v2/user-stats` books it. Shown as "—" until the closed
    // positions have loaded.
    let realized = app
        .closed_realized_pnl
        .map(|closed| closed + settled + app.positions.iter().map(|p| p.realized_pnl).sum::<f64>());

    let mut spans = vec![Span::raw(" ")];
    if app.allowance.is_some_and(|a| a < 10.0) && app.balance.is_some_and(|b| b > 0.0) {
        spans.push(Span::styled("⚠ low allowance   ", fg(theme::YELLOW)));
    }
    let (text, style) = signed(unrealized);
    spans.extend([dim("P&L open "), Span::styled(text, style)]);
    let after_open = spans.len();
    let (text, style) = realized.map_or(("—".to_string(), fg(theme::DIM)), signed);
    spans.extend([dim("  realized "), Span::styled(text, style)]);

    let ends: Vec<String> = exposure_by_expiry(app)
        .into_iter()
        .filter(|&(_, usd)| usd >= 0.5)
        .map(|(label, usd)| format!("{label} ${usd:.0}"))
        .collect();
    if !ends.is_empty() {
        let ends = ends.join(" · ");
        if chars(&spans) + 8 + ends.chars().count() < width {
            spans.extend([dim("   Ends "), Span::styled(ends, fg(theme::TEXT))]);
        }
    }
    if cost > 0.0 {
        let pct = format!(" ({:+.1}%)", (value / cost - 1.0) * 100.0);
        if chars(&spans) + pct.chars().count() < width {
            spans.insert(after_open, Span::styled(pct, signed(unrealized).1));
        }
    }
    Line::from(spans)
}

/// Net worth over the chosen range as a filled area, its highest and lowest
/// value beside it. The area starts at the lowest, not at zero.
fn render_chart(f: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 {
        return;
    }
    let range = app.net_worth_range;
    let logged: Vec<(f64, f64)> = app
        .net_worth_history
        .iter()
        .filter(|&&(_, usd)| usd > 0.0)
        .copied()
        .collect();
    let since = range.secs().map(|s| Utc::now().timestamp() as f64 - s);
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
        let line = Line::from(Span::styled(format!(" {msg}"), fg(theme::VERY_DIM)));
        f.render_widget(Paragraph::new(line), area);
        return;
    }

    let low = data.iter().map(|d| d.1).fold(f64::INFINITY, f64::min);
    let high = data.iter().map(|d| d.1).fold(f64::NEG_INFINITY, f64::max);
    let places = if high - low < 3.0 { 2 } else { 0 };
    let labels = [high, low].map(|v| format!("${v:.places$}"));
    let label_w = labels.iter().map(|l| l.len()).max().unwrap_or(0) + 2;
    let columns = (area.width as usize).saturating_sub(label_w + 2);
    let last = area.height as usize - 1;
    let lines: Vec<Line> = area_rows(&data, columns, area.height as usize)
        .into_iter()
        .enumerate()
        .map(|(row, filled)| {
            let label = match row {
                0 => labels[0].as_str(),
                r if r == last => labels[1].as_str(),
                _ => "",
            };
            Line::from(vec![
                dim(format!(" {label:<label_w$}")),
                Span::styled(filled, fg(theme::CHART)),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), area);
}

/// `data` as a filled area of `rows` lines, the top one first.
pub(super) fn area_rows(data: &[(f64, f64)], columns: usize, rows: usize) -> Vec<String> {
    let heights = column_heights(data, columns, rows * 8);
    (0..rows)
        .rev()
        .map(|below| {
            let part = |h: &usize| h.saturating_sub(below * 8).min(8);
            let cells = heights.iter().map(part);
            cells
                .map(|eighths| [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][eighths])
                .collect()
        })
        .collect()
}

/// The value at each of `columns` moments spread over `data`, as a height of
/// 1 (the lowest) to `full` (the highest). Between two points the earlier
/// one holds.
fn column_heights(data: &[(f64, f64)], columns: usize, full: usize) -> Vec<usize> {
    let (Some(first), Some(last)) = (data.first(), data.last()) else {
        return Vec::new();
    };
    let low = data.iter().map(|d| d.1).fold(f64::INFINITY, f64::min);
    let high = data.iter().map(|d| d.1).fold(f64::NEG_INFINITY, f64::max);
    (1..=columns)
        .map(|c| {
            let t = first.0 + (last.0 - first.0) * c as f64 / columns as f64;
            let at = data.partition_point(|d| d.0 <= t).max(1) - 1;
            let share = if high > low {
                (data[at].1 - low) / (high - low)
            } else {
                0.0
            };
            1 + (share * (full - 1) as f64).round() as usize
        })
        .collect()
}

// ── Tables ──────────────────────────────────────────────────────────────────

type Cell = (String, Style);

/// One line of a table: a name, the strategy it belongs to, and its cells.
struct Row {
    name: String,
    tag: Option<String>,
    cells: Vec<Cell>,
}

/// The columns of a table with their widths, and the ones shown.
struct Columns {
    titles: Vec<&'static str>,
    widths: Vec<usize>,
    keep: Vec<usize>,
    /// Columns left for the name.
    name_w: usize,
}

impl Columns {
    /// As wide as their widest cell needs. While the names have less than
    /// `NAME_MIN` columns, the next of `drop` gives way.
    fn fit(titles: &[&'static str], rows: &[Row], drop: &[usize], width: usize) -> Columns {
        let widths: Vec<usize> = titles
            .iter()
            .enumerate()
            .map(|(i, title)| {
                let cells = rows.iter().map(|r| r.cells[i].0.chars().count());
                cells.chain([title.chars().count()]).max().unwrap_or(0) + 3
            })
            .collect();
        let mut keep: Vec<usize> = (0..titles.len()).collect();
        // One column marks the selected row, one stays free at the end.
        let name_w = |keep: &[usize]| {
            width.saturating_sub(2 + keep.iter().map(|&i| widths[i]).sum::<usize>())
        };
        for d in drop {
            if name_w(&keep) >= NAME_MIN {
                break;
            }
            keep.retain(|i| i != d);
        }
        Columns {
            name_w: name_w(&keep).max(8),
            titles: titles.to_vec(),
            widths,
            keep,
        }
    }

    fn head(&self, title: Vec<Span<'static>>) -> Line<'static> {
        let mut spans = vec![Span::raw(" ")];
        spans.extend(title);
        let gap = (self.name_w + 1).saturating_sub(chars(&spans));
        spans.push(Span::raw(" ".repeat(gap)));
        for &i in &self.keep {
            spans.push(dim(format!("{:>1$}", self.titles[i], self.widths[i])));
        }
        Line::from(spans)
    }

    fn line(&self, row: Row) -> Line<'static> {
        let name = truncate_middle(&row.name, self.name_w);
        let mut spans = vec![Span::styled(name, fg(theme::TEXT))];
        if let Some(tag) = row.tag {
            if chars(&spans) + 2 + tag.chars().count() <= self.name_w {
                spans.push(Span::styled(format!("  {tag}"), fg(theme::VERY_DIM)));
            }
        }
        spans.push(Span::raw(
            " ".repeat(self.name_w.saturating_sub(chars(&spans))),
        ));
        for &i in &self.keep {
            let (text, style) = &row.cells[i];
            let pad = self.widths[i].saturating_sub(text.chars().count());
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(Span::styled(text.clone(), *style));
        }
        Line::from(spans)
    }
}

/// "POSITIONS 4", with what is wrong with it behind.
fn title(name: &str, count: usize, problem: Option<String>) -> Vec<Span<'static>> {
    let mut spans = vec![dim(match count {
        0 => name.to_string(),
        n => format!("{name} {n}"),
    })];
    if let Some(problem) = problem {
        spans.push(Span::styled(format!("  {problem}"), fg(theme::YELLOW)));
    }
    spans
}

/// `head`, and `lines` scrolled to the selected one, which is marked while
/// the keys act on this list.
fn render_list(
    f: &mut Frame,
    area: Rect,
    head: Line<'static>,
    lines: Vec<Line<'static>>,
    state: &mut ListState,
    focused: bool,
) {
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
    f.render_widget(Paragraph::new(head), rows[0]);
    let mut list = List::new(lines.into_iter().map(ListItem::new))
        .highlight_spacing(HighlightSpacing::Always)
        .highlight_symbol(" ");
    if focused {
        list = list
            .highlight_symbol(Line::styled("▌", fg(theme::CYAN)))
            .highlight_style(
                Style::default()
                    .bg(theme::SELECTED_BG)
                    .add_modifier(Modifier::BOLD),
            );
    }
    f.render_stateful_widget(list, rows[1], state);
}

/// `head` over one line that says why there is no list.
fn render_message(f: &mut Frame, area: Rect, head: Line<'static>, message: Vec<Line<'static>>) {
    let mut lines = vec![head];
    lines.extend(message);
    f.render_widget(Paragraph::new(lines), area);
}

fn message(text: &str) -> Vec<Line<'static>> {
    vec![Line::from(dim(format!(" {text}")))]
}

/// Shares without needless decimals: "20", "12.76".
pub(super) fn qty(shares: f64) -> String {
    let text = format!("{shares:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// A price to the tenth of a cent, or finer where its tick is.
fn price(p: f64) -> String {
    if ((p * 1000.0).round() / 1000.0 - p).abs() < 1e-6 {
        format!("{p:.3}")
    } else {
        format!("{p:.4}")
    }
}

/// Minutes as the one unit that tells: "42m", "18h", "35d", "5mo", "2y".
fn short(minutes: i64) -> String {
    let (hours, days) = (minutes / 60, minutes / (24 * 60));
    match minutes {
        ..=0 => "<1m".to_string(),
        1..=59 => format!("{minutes}m"),
        _ if hours < 48 => format!("{hours}h"),
        _ if days < 60 => format!("{days}d"),
        _ if days < 730 => format!("{}mo", days / 30),
        _ => format!("{}y", days / 365),
    }
}

// ── Whose it is ─────────────────────────────────────────────────────────────

fn live_strategies(app: &App) -> impl Iterator<Item = &StrategyReport> {
    let reports = app.strategies.reports.iter();
    reports.filter(|r| r.mode == Mode::Live)
}

/// Whether one of the latest live intents, in `status`, was for this outcome.
fn intent_for(r: &StrategyReport, status: &[&str], condition_id: &str, outcome: &str) -> bool {
    let matches = |i: &IntentRow| {
        i.mode == Mode::Live.as_str()
            && status.contains(&i.status.as_str())
            && i.condition_id == condition_id
            && i.outcome == outcome
    };
    r.recent.iter().any(matches)
}

/// The live strategy that holds or lately traded these shares, as far as its
/// books say.
fn trader(app: &App, condition_id: &str, token_id: &str, outcome: &str) -> Option<String> {
    live_strategies(app)
        .find(|r| {
            let held = r.live_rewards.iter().flat_map(|l| &l.held);
            held.into_iter().any(|h| h.token_id == token_id)
                || intent_for(r, &["filled", "partial"], condition_id, outcome)
        })
        .map(|r| r.id.clone())
}

/// The live strategy an open order belongs to, as far as its books say.
fn quoter(app: &App, o: &Order) -> Option<String> {
    live_strategies(app)
        .find(|r| {
            r.live_rewards.as_ref().is_some_and(|l| {
                l.quoting.iter().any(|q| q.condition_id == o.market)
                    || l.held.iter().any(|h| h.token_id == o.asset_id)
            }) || intent_for(r, &["resting"], &o.market, &o.outcome)
        })
        .map(|r| r.id.clone())
}

/// The question of an order's market. The exchange names only its condition
/// id; the name comes from whatever else is loaded.
fn market_name(app: &App, o: &Order) -> String {
    let id = &o.market;
    let positions = app.positions.iter();
    let quoted = live_strategies(app).filter_map(|r| r.live_rewards.as_ref());
    let held = positions
        .filter(|p| p.market_id == *id)
        .map(|p| &p.market_question);
    let listed = app.markets.iter().filter(|m| m.condition_id == *id);
    let quoted = quoted.flat_map(|l| &l.quoting);
    let quoted = quoted.filter(|q| q.condition_id == *id);
    held.chain(listed.map(|m| &m.question))
        .chain(quoted.map(|q| &q.question))
        .next()
        .cloned()
        .unwrap_or_else(|| if id.is_empty() { &o.id } else { id }.clone())
}

// ── Positions ───────────────────────────────────────────────────────────────

/// Current value (size × current price) of every position, grouped by the
/// time left until its market ends. "ended" is money in markets that are
/// closed or past their end date: waiting on resolution or redemption. A
/// position with no end date counts as "later".
fn exposure_by_expiry(app: &App) -> [(&'static str, f64); 4] {
    let now = Local::now();
    let mut buckets = [("<24h", 0.0), ("<7d", 0.0), ("later", 0.0), ("ended", 0.0)];
    for p in &app.positions {
        let hours_left = position_end_date(app, p)
            .as_deref()
            .and_then(parse_end)
            .map(|end| end.signed_duration_since(now).num_minutes() as f64 / 60.0);
        let i = match hours_left {
            _ if p.market_closed => 3,
            Some(h) if h <= 0.0 => 3,
            Some(h) if h < 24.0 => 0,
            Some(h) if h < 7.0 * 24.0 => 1,
            _ => 2,
        };
        buckets[i].1 += p.size * p.current_price;
    }
    buckets
}

/// End date of a position's market: the in-memory market list's full
/// timestamp while the market is still loaded, else the position's own
/// date-only `end_date`, which covers expired and low-volume markets.
fn position_end_date(app: &App, p: &Position) -> Option<String> {
    app.markets
        .iter()
        .find(|m| m.condition_id == p.market_id)
        .and_then(|m| m.end_date.clone())
        .or_else(|| p.end_date.clone())
}

/// Parse a market end date: a full RFC 3339 timestamp, or a bare date taken
/// as midnight UTC.
fn parse_end(end: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(end)
        .map(|dt| dt.with_timezone(&Local))
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(end.get(..10).unwrap_or(""), "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|ndt| Utc.from_utc_datetime(&ndt).with_timezone(&Local))
        })
}

/// How a position stands: the time its market has left, or its outcome.
///
/// Win/loss reads the actual market resolution (`Position::won`), never a
/// last-trade-price heuristic — a position that won but last traded below 1.0
/// must still show as won.
fn ends(p: &Position, end: Option<&str>) -> Cell {
    // There is money to collect, so the badge asks for it.
    let badge = Style::default()
        .fg(theme::BG)
        .bg(theme::YELLOW)
        .add_modifier(Modifier::BOLD);
    match (p.market_closed, p.won) {
        (true, Some(true)) if p.auto_redeems() => return ("won, auto".into(), fg(theme::GREEN)),
        (true, Some(true)) => return (" WON ".into(), badge),
        (true, Some(false)) => return ("lost".into(), fg(theme::RED)),
        // Closed but resolution not yet available — don't guess.
        (true, None) => return ("pending".into(), fg(theme::DIM)),
        (false, _) => {}
    }
    let left = end
        .and_then(parse_end)
        .map(|end| end.signed_duration_since(Local::now()).num_minutes());
    match left {
        // Past its end date but not yet flagged closed.
        Some(m) if m < 0 => ("pending".into(), fg(theme::DIM)),
        Some(m) if m < 24 * 60 => (short(m), fg(theme::YELLOW)),
        Some(m) => (short(m), fg(theme::DIM)),
        None => ("—".into(), fg(theme::DIM)),
    }
}

/// What the list leaves out, so that no row goes missing without a trace.
fn folded_line(app: &App) -> Option<Line<'static>> {
    let leftovers = app.positions.iter().filter(|p| p.is_leftover()).count();
    let losses = app.positions.iter().filter(|p| p.is_settled_loss()).count();
    let mut parts = Vec::new();
    match leftovers {
        0 => {}
        1 => parts.push("1 leftover worth under 1¢".to_string()),
        n => parts.push(format!("{n} leftovers worth under 1¢")),
    }
    match losses {
        0 => {}
        1 => parts.push("1 settled loss".to_string()),
        n => parts.push(format!("{n} settled losses")),
    }
    if parts.is_empty() {
        return None;
    }
    let (sign, act) = if app.show_settled_losses {
        ("incl.", " hide")
    } else {
        ("+", " show")
    };
    Some(Line::from(vec![
        Span::styled(
            format!(" {sign} {}  ", parts.join(", ")),
            fg(theme::VERY_DIM),
        ),
        Span::styled("l", fg(theme::CYAN)),
        dim(act),
    ]))
}

fn position_row(app: &App, p: &Position) -> Row {
    let quiet = fg(theme::DIM);
    let plain = fg(theme::TEXT);
    let settled = p.market_closed && p.won.is_some();
    let blank = || (String::new(), quiet);
    Row {
        name: p.market_question.clone(),
        tag: trader(app, &p.market_id, &p.token_id, &p.outcome),
        cells: vec![
            (truncate(&p.outcome, 14), plain),
            (qty(p.size), quiet),
            if settled {
                blank()
            } else {
                (format!("{:.3}", p.avg_price), quiet)
            },
            if settled {
                blank()
            } else {
                (price(p.current_price), plain)
            },
            (format!("${:.2}", p.size * p.current_price), plain),
            signed(p.unrealized_pnl),
            ends(p, position_end_date(app, p).as_deref()),
        ],
    }
}

fn render_positions(f: &mut Frame, area: Rect, app: &mut App) {
    // Read again every minute at least; older than that, a read has failed.
    let age = app.positions_refreshed_at.map(|t| t.elapsed().as_secs());
    let stale = age
        .filter(|&s| s >= 180)
        .map(|s| format!("read {} ago", short(s as i64 / 60)));
    let listed = app.visible_positions();
    let head = title("POSITIONS", listed.len(), stale);

    let rows: Vec<Row> = listed
        .iter()
        .map(|&i| position_row(app, &app.positions[i]))
        .collect();
    if rows.is_empty() {
        let mut lines = auth_error_lines(app);
        if app.loading && app.positions.is_empty() {
            lines = message("Loading…");
        } else if lines.is_empty() || !app.positions.is_empty() {
            lines = message("No open positions.");
        }
        lines.extend(folded_line(app));
        let mut line = vec![Span::raw(" ")];
        line.extend(head);
        render_message(f, area, Line::from(line), lines);
        return;
    }

    // Cost goes first: value and P&L imply it. Then shares, then value.
    const TITLES: [&str; 7] = ["SIDE", "SHARES", "COST", "NOW", "VALUE", "P&L", "ENDS"];
    let columns = Columns::fit(&TITLES, &rows, &[2, 1, 4], area.width as usize);
    let lines = rows.into_iter().map(|r| columns.line(r)).collect();
    let folded = folded_line(app);
    let parts = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(folded.is_some() as u16),
    ])
    .split(area);
    // Right under the list, not at the end of a taller area.
    render_list(
        f,
        parts[0],
        columns.head(head),
        lines,
        &mut app.positions_list_state,
        !app.positions_focus_orders,
    );
    if let Some(line) = folded {
        f.render_widget(Paragraph::new(line), parts[1]);
    }
}

// ── Open orders ─────────────────────────────────────────────────────────────

/// Orders shown on one line: the two buys of a two-sided quote are one while
/// the keys act on the positions. With the keys on the orders each has its
/// own line, because amending and cancelling act on one.
fn order_rows(app: &App) -> Vec<Vec<&Order>> {
    let mut rows: Vec<Vec<&Order>> = Vec::new();
    for o in &app.orders {
        let pairs = |row: &Vec<&Order>| {
            row.len() == 1
                && row[0].side == Side::Buy
                && o.side == Side::Buy
                && !o.market.is_empty()
                && row[0].market == o.market
                && row[0].outcome != o.outcome
                && row[0].original_size == o.original_size
        };
        let pair = rows.iter().position(pairs);
        match pair.filter(|_| !app.positions_focus_orders) {
            Some(i) => rows[i].push(o),
            None => rows.push(vec![o]),
        }
    }
    // Yes before No, whichever was placed first.
    for row in &mut rows {
        row.sort_by_key(|o| o.outcome == "No");
    }
    rows
}

fn order_row(app: &App, orders: &[&Order]) -> Row {
    let quiet = fg(theme::DIM);
    let first = orders[0];
    let outcome = |o: &Order| truncate(&o.outcome, 10);
    let side = match (orders.get(1), first.side) {
        (Some(second), _) => (
            format!("{}+{}", outcome(first), outcome(second)),
            fg(theme::TEXT),
        ),
        (None, Side::Buy) => (format!("buy {}", outcome(first)), fg(theme::GREEN)),
        (None, Side::Sell) => (format!("sell {}", outcome(first)), fg(theme::RED)),
    };
    let prices: Vec<String> = orders.iter().map(|o| price(o.price)).collect();
    let prices = match prices.len() {
        1 => prices.concat(),
        // "0.850 / 0.090" as ".85 / .09".
        _ => {
            let cut = |p: &String| p.trim_start_matches('0').trim_end_matches('0').to_string();
            prices.iter().map(cut).collect::<Vec<_>>().join(" / ")
        }
    };
    let matched: f64 = orders.iter().map(|o| o.size_matched).sum();
    let cash: f64 = orders
        .iter()
        .filter(|o| o.side == Side::Buy)
        .map(|o| (o.original_size - o.size_matched) * o.price)
        .sum();
    let age = orders
        .iter()
        .filter_map(|o| DateTime::parse_from_rfc3339(&o.created_at).ok())
        .map(|at| (Utc::now() - at.with_timezone(&Utc)).num_minutes())
        .max();
    Row {
        name: market_name(app, first),
        tag: quoter(app, first),
        cells: vec![
            side,
            (qty(first.original_size), quiet),
            (prices, fg(theme::TEXT)),
            (
                qty(matched),
                if matched > 0.0 {
                    fg(theme::CYAN)
                } else {
                    quiet
                },
            ),
            (
                if first.side == Side::Buy {
                    format!("${cash:.2}")
                } else {
                    "—".to_string()
                },
                quiet,
            ),
            (age.map_or("—".to_string(), short), quiet),
        ],
    }
}

fn render_orders(f: &mut Frame, area: Rect, app: &mut App) {
    let head = title("OPEN ORDERS", app.orders.len(), None);
    if app.orders.is_empty() {
        let text = if app.loading {
            "Loading…"
        } else if !auth_error_lines(app).is_empty() {
            "Not read."
        } else {
            "No open orders."
        };
        let mut line = vec![Span::raw(" ")];
        line.extend(head);
        render_message(f, area, Line::from(line), message(text));
        return;
    }
    let rows: Vec<Row> = order_rows(app)
        .iter()
        .map(|orders| order_row(app, orders))
        .collect();
    // Cash goes first: shares and price imply it. Then the shares.
    const TITLES: [&str; 6] = ["SIDE", "SHARES", "PRICE", "FILLED", "CASH", "AGE"];
    let columns = Columns::fit(&TITLES, &rows, &[4, 1], area.width as usize);
    let lines = rows.into_iter().map(|r| columns.line(r)).collect();
    let head = columns.head(head);
    if app.positions_focus_orders {
        render_list(f, area, head, lines, &mut app.orders_list_state, true);
    } else {
        // Folded rows are not the ones the cursor counts.
        render_list(f, area, head, lines, &mut ListState::default(), false);
    }
}

// ── History ─────────────────────────────────────────────────────────────────

/// The latest fills. `focused` while the keys scroll them.
fn render_history(f: &mut Frame, area: Rect, app: &mut App, focused: bool) {
    let mut head = vec![dim(" HISTORY")];
    if app.fills.is_empty() {
        let lines = match &app.fills_error {
            _ if !app.fills_loaded => message("Loading…"),
            Some(err) => {
                let first = err.lines().next().unwrap_or_default();
                vec![Line::from(Span::styled(
                    format!(" History unavailable — {first}"),
                    fg(theme::ERROR),
                ))]
            }
            None => message("No fills yet."),
        };
        render_message(f, area, Line::from(head), lines);
        return;
    }
    // A failed refresh keeps the fills already loaded and flags them.
    if app.fills_error.is_some() {
        head.push(Span::styled("  refresh failed", fg(theme::YELLOW)));
    } else if app.positions_show_history {
        let n = app.fills.len();
        head.push(Span::styled(
            if n >= crate::tui::tasks::HISTORY_FILLS {
                format!("  latest {n} fills")
            } else {
                format!("  {n} fills")
            },
            fg(theme::VERY_DIM),
        ));
    }
    let lines = fill_lines(app, area.width as usize);
    if app.positions_show_history {
        let state = &mut app.fills_list_state;
        render_list(f, area, Line::from(head), lines, state, focused);
    } else {
        // Under the orders: the latest, whatever the history was scrolled to.
        let state = &mut ListState::default();
        render_list(f, area, Line::from(head), lines, state, false);
    }
}

/// "Today 11:42  bought 20 No at 0.372  market  strategy        $7.44".
fn fill_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let today = Local::now().date_naive();
    let deal = |t: &Fill| {
        let verb = match t.side {
            Side::Buy => "bought",
            Side::Sell => "sold",
        };
        let outcome = truncate(&t.outcome, 10);
        (
            verb,
            format!(" {} {outcome} at {}", qty(t.size), price(t.price)),
        )
    };
    let deal_w = app
        .fills
        .iter()
        .map(|t| deal(t).0.len() + deal(t).1.chars().count())
        .max()
        .unwrap_or(0);
    const WHEN_W: usize = "19 Dec 14:03".len();
    const VALUE_W: usize = 9;
    // The marker, a gap after the time, one after the deal, a free column.
    let name_w = width
        .saturating_sub(1 + WHEN_W + 2 + deal_w + 2 + VALUE_W + 2)
        .max(8);
    app.fills
        .iter()
        .map(|t| {
            let at = Local.timestamp_opt(t.timestamp, 0).single();
            let when = at.map_or(String::new(), |at| {
                if at.date_naive() == today {
                    at.format("Today %H:%M").to_string()
                } else {
                    at.format("%-d %b %H:%M").to_string()
                }
            });
            let (verb, rest) = deal(t);
            let color = match t.side {
                Side::Buy => theme::GREEN,
                Side::Sell => theme::RED,
            };
            let rest_w = deal_w - verb.len();
            let mut name = vec![Span::styled(
                truncate_middle(&t.market, name_w),
                fg(theme::TEXT),
            )];
            let tag = trader(app, &t.condition_id, &t.token_id, &t.outcome);
            if let Some(tag) = tag.filter(|t| chars(&name) + 2 + t.len() <= name_w) {
                name.push(Span::styled(format!("  {tag}"), fg(theme::VERY_DIM)));
            }
            let pad = name_w.saturating_sub(chars(&name));
            let mut spans = vec![
                dim(format!("{when:<WHEN_W$}  ")),
                Span::styled(verb, fg(color)),
                Span::styled(format!("{rest:<rest_w$}  "), fg(theme::TEXT)),
            ];
            spans.extend(name);
            spans.push(Span::raw(" ".repeat(pad)));
            spans.push(dim(format!(
                "{:>VALUE_W$}",
                format!("${:.2}", t.size * t.price)
            )));
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::OrderStatus;

    const DAY: f64 = 86_400.0;
    const SIZES: [(u16, u16); 3] = [(80, 24), (100, 30), (140, 42)];

    fn pos(market_closed: bool, won: Option<bool>, current_price: f64) -> Position {
        Position {
            market_id: "0xabc".to_string(),
            market_question: "q".to_string(),
            outcome: "Yes".to_string(),
            token_id: "1".to_string(),
            size: 10.0,
            avg_price: 0.5,
            current_price,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed,
            won,
            redeemable: false,
            protocol_v2: false,
        }
    }

    /// A position resolved against its outcome: worthless, nothing to redeem.
    fn settled_loss(question: &str) -> Position {
        Position {
            market_question: question.to_string(),
            unrealized_pnl: -5.0,
            ..pos(true, Some(false), 0.0)
        }
    }

    fn held(outcome: &str, question: &str, pnl: f64) -> Position {
        // Half a day over, so the label does not change while the test runs.
        let end = Utc::now() + chrono::Duration::hours(35 * 24 + 12);
        Position {
            outcome: outcome.to_string(),
            market_question: question.to_string(),
            end_date: Some(end.to_rfc3339()),
            size: 12.76,
            avg_price: 0.8623,
            unrealized_pnl: pnl,
            ..pos(false, None, 0.54)
        }
    }

    fn app_with_positions() -> App {
        let mut app = crate::tui::test_app();
        app.positions = vec![
            held(
                "Tristan Schoolkate",
                "Brisbane 3: Tristan Schoolkate vs Cruz Hewitt",
                -10.9999,
            ),
            held("Yes", "Will ground beef hit $7 per pound in 2026?", 1.8965),
        ];
        app.positions_list_state.select(Some(0));
        app
    }

    fn fill(side: Side, outcome: &str, market: &str) -> Fill {
        Fill {
            timestamp: 1794327802,
            market: market.to_string(),
            outcome: outcome.to_string(),
            side,
            price: 0.42,
            size: 517.24,
            token_id: String::new(),
            condition_id: String::new(),
            event_slug: String::new(),
        }
    }

    fn app_with_history() -> App {
        let mut app = app_with_positions();
        app.positions_show_history = true;
        app.fills_loaded = true;
        app.fills = vec![
            fill(
                Side::Buy,
                "Gen.G",
                "Game Handicap: GEN (-1.5) vs Bilibili Gaming (+1.5)",
            ),
            fill(Side::Sell, "FURIA", "Counter-Strike: Legacy vs FURIA (BO3)"),
        ];
        app.fills_list_state.select(Some(0));
        app.closed_realized_pnl = Some(-3.5);
        app
    }

    fn order(market: &str) -> Order {
        Order {
            id: market.to_string(),
            asset_id: String::new(),
            side: Side::Buy,
            price: 0.5,
            original_size: 10.0,
            size_matched: 0.0,
            status: OrderStatus::Live,
            outcome: "Yes".to_string(),
            market: market.to_string(),
            created_at: String::new(),
        }
    }

    /// $100 cash, no positions, and a net-worth point every 6 hours for 40
    /// days that climbs from $60 to $100.
    fn app_with_net_worth() -> App {
        let mut app = crate::tui::test_app();
        app.balance = Some(100.0);
        app.allowance = Some(1000.0);
        let now = Utc::now().timestamp() as f64;
        app.net_worth_history = (0..=160)
            .map(|i| (now - (160 - i) as f64 * DAY / 4.0, 60.0 + i as f64 * 0.25))
            .collect();
        app
    }

    /// The Portfolio tab as a `w`×`h` terminal shows it, right margin trimmed.
    fn window_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        app.active_tab = crate::tui::Tab::Portfolio;
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::render(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .map(|row| row.trim_end().to_string())
            .collect()
    }

    fn row_with<'a>(rows: &'a [String], text: &str) -> &'a String {
        rows.iter()
            .find(|r| r.contains(text))
            .unwrap_or_else(|| panic!("no {text:?} in:\n{}", rows.join("\n")))
    }

    // ── How a position stands ───────────────────────────────────────────────

    #[test]
    fn a_resolved_position_shows_its_resolution_not_its_price() {
        // Genuinely won but last traded at 0.93 — must not read as lost.
        assert_eq!(ends(&pos(true, Some(true), 0.93), None).0, " WON ");
        let (label, style) = ends(&pos(true, Some(false), 0.07), None);
        assert_eq!((label.as_str(), style), ("lost", fg(theme::RED)));
        // High last-trade price must not be taken as a win when unresolved.
        assert_eq!(ends(&pos(true, None, 0.99), None).0, "pending");
        // Past its end date, not flagged closed yet.
        let past = Some("2020-01-01");
        assert_eq!(ends(&pos(false, None, 0.5), past).0, "pending");
        // Protocol V2 winnings are paid out by Polymarket: nothing to press.
        let auto = Position {
            protocol_v2: true,
            ..pos(true, Some(true), 1.0)
        };
        assert_eq!(ends(&auto, None).0, "won, auto");
    }

    #[test]
    fn time_left_is_one_short_unit() {
        let day = 24 * 60;
        for (minutes, want) in [
            (0, "<1m"),
            (59, "59m"),
            (60, "1h"),
            (47 * 60, "47h"),
            (35 * day, "35d"),
            (150 * day, "5mo"),
            (800 * day, "2y"),
        ] {
            assert_eq!(short(minutes), want);
        }
    }

    // ── Positions ───────────────────────────────────────────────────────────

    #[test]
    fn narrow_windows_drop_what_the_other_columns_imply() {
        let mut app = app_with_positions();
        let rows = window_rows(&mut app, 80, 24);
        let head = row_with(&rows, "POSITIONS 2");
        for col in ["SIDE", "NOW", "P&L", "ENDS"] {
            assert!(head.contains(col), "missing {col}: {head}");
        }
        assert!(!head.contains("COST"), "{head}");
        let row = row_with(&rows, "Brisbane");
        for cell in ["Tristan", "0.540", "-11.00", "35d"] {
            assert!(row.contains(cell), "missing {cell}: {row}");
        }

        // 12.76 shares × 0.54 = $6.89.
        let rows = window_rows(&mut app, 140, 42);
        let row = row_with(&rows, "Brisbane");
        for cell in [
            "Brisbane 3: Tristan Schoolkate vs Cruz Hewitt",
            "12.76",
            "0.862",
            "0.540",
            "$6.89",
            "-11.00",
            "35d",
        ] {
            assert!(row.contains(cell), "missing {cell}: {row}");
        }
        assert!(row_with(&rows, "ground beef").contains("+1.90"));
    }

    #[test]
    fn settled_losses_and_leftovers_are_folded_into_one_line() {
        for (w, h) in SIZES {
            let mut app = app_with_positions();
            app.positions.push(settled_loss("Will it rain in Graz?"));
            app.positions.push(settled_loss("Will it snow in Linz?"));
            app.positions.push(Position {
                market_question: "Dust?".into(),
                size: 0.4,
                ..pos(false, None, 0.01)
            });

            let text = window_rows(&mut app, w, h).join("\n");
            let folded = "+ 1 leftover worth under 1¢, 2 settled losses  l show";
            assert!(text.contains("POSITIONS 2"), "{w}x{h}:\n{text}");
            assert!(text.contains(folded), "{w}x{h}:\n{text}");
            assert!(
                !text.contains("Graz") && !text.contains("Dust?"),
                "{w}x{h}:\n{text}"
            );

            app.show_settled_losses = true;
            let text = window_rows(&mut app, w, h).join("\n");
            assert!(text.contains("POSITIONS 5"), "{w}x{h}:\n{text}");
            assert!(text.contains("l hide"), "{w}x{h}:\n{text}");
            assert!(
                text.contains("Graz") && text.contains("lost"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn a_sellable_or_priced_holding_is_no_leftover() {
        let holding = |size, price| Position {
            size,
            ..pos(false, None, price)
        };
        assert!(holding(0.4, 0.01).is_leftover());
        assert!(!holding(0.4, 0.5).is_leftover(), "worth 20¢");
        assert!(!holding(5.0, 0.001).is_leftover(), "can be sold");
        let won = Position {
            size: 0.004,
            ..pos(true, Some(true), 1.0)
        };
        assert!(!won.is_leftover(), "can be redeemed");
    }

    #[test]
    fn only_settled_losses_left_says_how_to_show_them() {
        let mut app = crate::tui::test_app();
        app.positions = vec![settled_loss("Will it rain in Graz?")];
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(text.contains("No open positions."), "{text}");
        assert!(text.contains("+ 1 settled loss  l show"), "{text}");
    }

    #[test]
    fn loading_empty_and_missing_credentials_each_say_so() {
        let mut app = crate::tui::test_app();
        app.loading = true;
        let text = window_rows(&mut app, 80, 24).join("\n");
        // Net worth, positions, orders and the history under them.
        assert_eq!(text.matches("Loading…").count(), 4, "{text}");

        app.loading = false;
        let text = window_rows(&mut app, 80, 24).join("\n");
        for want in [
            "No open positions.",
            "No open orders.",
            "No balance read · r refreshes",
        ] {
            assert!(text.contains(want), "missing {want:?}:\n{text}");
        }

        app.last_error = Some(crate::error::AppError::Auth("missing key".into()));
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(text.contains("missing key"), "{text}");
        assert!(text.contains("Hint:"), "{text}");
        assert!(!text.contains("No open"), "not known:\n{text}");
    }

    // ── Open orders ─────────────────────────────────────────────────────────

    fn app_with_quotes() -> App {
        let mut app = app_with_positions();
        let quote = |outcome: &str, price| Order {
            outcome: outcome.into(),
            price,
            original_size: 20.0,
            created_at: (Utc::now() - chrono::Duration::minutes(22)).to_rfc3339(),
            ..order("0xnord")
        };
        app.markets = vec![crate::tui::test_market("0xnord", "Le Pen in Nord?", 1.0)];
        app.orders = vec![
            quote("No", 0.09),
            quote("Yes", 0.85),
            Order {
                side: Side::Sell,
                ..quote("No", 0.39)
            },
        ];
        app.orders_list_state.select(Some(0));
        app
    }

    #[test]
    fn a_two_sided_quote_is_one_line_until_the_keys_act_on_orders() {
        for (w, h) in SIZES {
            let mut app = app_with_quotes();
            let rows = window_rows(&mut app, w, h);
            // Named, though the exchange only sends the market's id.
            let row = row_with(&rows, "Le Pen in Nord?");
            for cell in ["Yes+No", ".85 / .09", "22m"] {
                assert!(row.contains(cell), "{w}x{h} missing {cell}: {row}");
            }
            assert!(row_with(&rows, "sell No").contains("0.390"));

            app.positions_focus_orders = true;
            let rows = window_rows(&mut app, w, h);
            let text = rows.join("\n");
            assert!(!text.contains("Yes+No"), "{w}x{h}:\n{text}");
            for order in ["buy Yes", "buy No", "sell No"] {
                assert!(text.contains(order), "{w}x{h} missing {order}:\n{text}");
            }
            // The cursor's first row is the first order, whatever its side.
            let marked = row_with(&rows, "▌");
            assert!(marked.contains("buy No"), "{w}x{h}: {marked}");
        }
        // 20 × (0.85 + 0.09); a sell ties up no cash.
        let rows = window_rows(&mut app_with_quotes(), 140, 42);
        assert!(row_with(&rows, "Yes+No").contains("$18.80"));
        assert!(!row_with(&rows, "sell No").contains('$'));
    }

    #[test]
    fn a_live_strategys_positions_and_orders_carry_its_name() {
        use crate::engine::live_rewards::{Held, LiveRewards, QuotedNow};
        let mut app = app_with_quotes();
        app.positions[1].token_id = "beef".into();
        let mut r = crate::tui::screens::strategies::test_report("rewards-live", Mode::Live);
        r.recent.clear();
        r.live_rewards = Some(LiveRewards {
            quoting: vec![QuotedNow {
                condition_id: "0xnord".into(),
                question: "Le Pen in Nord?".into(),
                per_day: None,
                note: None,
                expires: Utc::now(),
            }],
            held: vec![Held {
                token_id: "beef".into(),
                condition_id: "0xabc".into(),
                question: "q".into(),
                outcome: "Yes".into(),
                shares: 12.76,
                cost: 0.86,
                offered: None,
            }],
            ..Default::default()
        });
        app.strategies.reports = vec![r];
        let rows = window_rows(&mut app, 140, 42);
        assert!(row_with(&rows, "Yes+No").contains("rewards-live"));
        assert!(row_with(&rows, "ground beef").contains("rewards-live"));
        // Bought by hand: nobody's.
        assert!(!row_with(&rows, "Brisbane").contains("rewards-live"));

        // On paper its books say nothing about the account.
        app.strategies.reports[0].mode = Mode::Paper;
        let text = window_rows(&mut app, 140, 42).join("\n");
        assert!(!text.contains("rewards-live"), "{text}");
    }

    // ── History ─────────────────────────────────────────────────────────────

    #[test]
    fn history_shows_every_part_of_a_fill_at_every_size() {
        for (w, h) in SIZES {
            let rows = window_rows(&mut app_with_history(), w, h);
            let text = rows.join("\n");
            assert!(text.contains("HISTORY  2 fills"), "{w}x{h}:\n{text}");
            assert!(!text.contains("OPEN ORDERS"), "{w}x{h}:\n{text}");
            // 517.24 shares × 0.42 = $217.24.
            let buy = row_with(&rows, "bought");
            for part in ["517.24 Gen.G at 0.420", "Game", "$217.24"] {
                assert!(buy.contains(part), "{w}x{h} missing {part}: {buy}");
            }
            assert!(text.contains("sold 517.24 FURIA"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn history_states_are_explicit() {
        let mut app = app_with_history();
        app.fills.clear();
        app.fills_loaded = false;
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(text.contains("Loading…"), "{text}");

        app.fills_loaded = true;
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(text.contains("No fills yet."), "{text}");

        app.fills_error = Some("HTTP 503: upstream\n  Hint: retry".to_string());
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(
            text.contains("History unavailable — HTTP 503: upstream"),
            "{text}"
        );

        // A failed refresh keeps the fills that were already there.
        let mut app = app_with_history();
        app.fills_error = Some("HTTP 503".to_string());
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(
            text.contains("refresh failed") && text.contains("bought"),
            "{text}"
        );
    }

    #[test]
    fn the_latest_fills_show_under_the_orders_where_there_is_room() {
        let mut app = app_with_history();
        app.positions_show_history = false;
        app.fills_list_state.select(Some(1));
        let text = window_rows(&mut app, 140, 42).join("\n");
        assert!(text.contains("No open orders."), "{text}");
        assert!(text.contains("bought 517.24 Gen.G"), "{text}");
        // They never take a row from the lists above.
        app.orders = (0..20).map(|i| order(&format!("Order {i}"))).collect();
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(!text.contains("HISTORY"), "{text}");
    }

    // ── Net worth and P&L ───────────────────────────────────────────────────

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
        let usd = net_worth_change(&history, now, 110.0, DAY).unwrap();
        assert!((usd - 10.0).abs() < 1e-9);
        // 7d and 30d: the log does not reach back that far. No figure.
        assert_eq!(net_worth_change(&history, now, 110.0, 7.0 * DAY), None);
        assert_eq!(net_worth_change(&history, now, 110.0, 30.0 * DAY), None);
        // A point far older than the window start must not stand in for it.
        let stale = [(now - 20.0 * DAY, 50.0), (now - 3600.0, 120.0)];
        assert_eq!(net_worth_change(&stale, now, 110.0, DAY), None);
        assert_eq!(net_worth_change(&[], now, 110.0, DAY), None);
    }

    #[test]
    fn net_worth_changes_fit_beside_the_ranges_at_every_size() {
        for (w, h) in SIZES {
            let rows = window_rows(&mut app_with_net_worth(), w, h);
            // 1d, 7d and 30d ago the log read $99, $93 and $70.
            let line = row_with(&rows, "1d +1.00");
            for part in [
                " $100.00",
                "7d +7.00",
                "30d +30.00",
                "incl. deposits",
                "1d  1w  1m  all",
            ] {
                assert!(line.contains(part), "{w}x{h} missing {part:?}: {line}");
            }
        }
    }

    #[test]
    fn the_chart_names_its_highest_and_lowest_value() {
        for (w, h) in SIZES {
            let mut app = app_with_net_worth();
            let text = window_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains("  $100 ") && text.contains("  $60 "),
                "{w}x{h}:\n{text}"
            );
            assert!(text.contains('█'), "{w}x{h}:\n{text}");
            // 1d holds the last points only: it starts near $99.
            app.net_worth_range = ChartRange::Day;
            let text = window_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains("$99.") && !text.contains("$60"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn the_chart_holds_each_value_until_the_next_point() {
        let data = [(0.0, 10.0), (5.0, 20.0), (10.0, 15.0)];
        assert_eq!(column_heights(&data, 10, 9), [1, 1, 1, 1, 9, 9, 9, 9, 9, 5]);
        // Nothing moved: a line at the bottom, not a division by zero.
        assert_eq!(column_heights(&[(0.0, 5.0), (1.0, 5.0)], 2, 9), [1, 1]);
        assert!(column_heights(&[], 5, 9).is_empty());
    }

    #[test]
    fn a_range_with_too_few_points_says_so() {
        let mut app = app_with_net_worth();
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

    #[test]
    fn realized_shows_a_dash_until_it_is_known() {
        for (w, h) in SIZES {
            let mut app = app_with_history();
            // Closed positions -3.50 plus 0 booked on the two still held.
            let rows = window_rows(&mut app, w, h);
            assert!(row_with(&rows, "P&L open").contains("realized -3.50"));
            // Never a zero that reads as a result.
            app.closed_realized_pnl = None;
            let rows = window_rows(&mut app, w, h);
            assert!(row_with(&rows, "P&L open").contains("realized —"));
        }
    }

    #[test]
    fn realized_books_resolved_positions_like_polymarket() {
        // A public wallet probed on 2026-11-10: four closed positions with
        // -0.6075 realized, five lost ones still in the wallet, and
        // `/v2/user-stats` `realized_pnl` -7.038. Plus one open position.
        let lost = [(-0.0204, -1.0), (0.0, -0.9999), (0.0, -1.4199)];
        let lost = lost.into_iter().chain([(0.0, -1.9899), (0.0, -1.0)]);
        let mut app = crate::tui::test_app();
        app.positions = lost
            .map(|(realized_pnl, unrealized_pnl)| Position {
                realized_pnl,
                unrealized_pnl,
                ..pos(true, Some(false), 0.0)
            })
            .chain([Position {
                unrealized_pnl: 1.25,
                ..pos(false, None, 0.6)
            }])
            .collect();
        app.closed_realized_pnl = Some(-0.6075);
        for (w, h) in SIZES {
            let rows = window_rows(&mut app, w, h);
            let line = row_with(&rows, "P&L open");
            assert!(line.contains("open +1.25"), "{w}x{h}: {line}");
            assert!(line.contains("realized -7.04"), "{w}x{h}: {line}");
        }
    }

    #[test]
    fn open_pnl_and_its_return_leave_settled_positions_out() {
        let mut app = crate::tui::test_app();
        // Open: 10 shares bought at 0.50, now 0.60. The settled loss and the
        // unredeemed winner are realized.
        app.positions = vec![
            Position {
                unrealized_pnl: 1.0,
                ..pos(false, None, 0.6)
            },
            settled_loss("q"),
            pos(true, Some(true), 1.0),
        ];
        let rows = window_rows(&mut app, 140, 42);
        assert!(row_with(&rows, "P&L open").contains("open +1.00 (+20.0%)"));
    }

    #[test]
    fn exposure_groups_current_value_by_time_to_market_end() {
        let in_hours = |h: i64| (Utc::now() + chrono::Duration::hours(h)).to_rfc3339();
        let mut app = crate::tui::test_app();
        // Each open position is 10 shares at 0.50 = $5.00.
        let open = |end: Option<String>| Position {
            end_date: end,
            ..pos(false, None, 0.5)
        };
        app.positions = vec![
            open(Some(in_hours(2))),
            open(Some(in_hours(23))),
            open(Some(in_hours(72))),
            open(Some("2099-01-01".to_string())),
            open(None),
            // Past its end date and a closed winner: both await a payout.
            open(Some(in_hours(-5))),
            pos(true, Some(true), 1.0),
            // A settled loss is worth nothing wherever it is counted.
            settled_loss("q"),
        ];
        let buckets = exposure_by_expiry(&app);
        let rounded: Vec<(&str, f64)> = buckets.iter().map(|&(l, v)| (l, v.round())).collect();
        assert_eq!(
            rounded,
            [
                ("<24h", 10.0),
                ("<7d", 5.0),
                ("later", 10.0),
                ("ended", 15.0)
            ]
        );
        for (w, h) in SIZES {
            let text = window_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains("Ends <24h $10 · <7d $5 · later $10 · ended $15"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    // ── Sizing ──────────────────────────────────────────────────────────────

    // protects: no row is lost or invented, everything shows when it fits,
    // and a short list is not squeezed by a long one; no_claim: needs outside
    // 2..=60 (all needs are at least 2: a header and a line).
    #[test]
    fn split_rows_holds_its_promises_for_every_size() {
        assert_eq!(split_rows(15, 5, 200), (5, 10));
        assert_eq!(split_rows(15, 200, 2), (13, 2));
        assert_eq!(split_rows(15, 20, 20), (8, 7));
        for h in 0..=60u16 {
            for a in 2..=60u16 {
                for b in 2..=60u16 {
                    let (top, bottom) = split_rows(h, a, b);
                    assert_eq!(top + bottom, h, "h={h} a={a} b={b}");
                    if a + b <= h {
                        assert!(top == a && bottom >= b, "h={h} a={a} b={b}");
                    }
                    assert!(
                        top >= a.min(h / 2) && bottom >= b.min(h / 2),
                        "h={h} a={a} b={b}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_chart_gives_way_to_the_lists() {
        assert_eq!(chart_rows(37, 10), 6);
        assert_eq!(chart_rows(20, 13), 4);
        assert_eq!(chart_rows(20, 60), 3);
        assert_eq!(chart_rows(12, 2), 0);
    }

    // protects: each need matches what its render branch draws.
    #[test]
    fn a_small_window_shows_every_row_of_two_short_lists() {
        let mut app = app_with_positions();
        app.positions.push(settled_loss("a"));
        app.orders = (1..=4).map(|i| order(&format!("Order {i}"))).collect();
        let rows = window_rows(&mut app, 80, 24);
        let text = rows.join("\n");
        for cell in [
            "Brisbane", "in 2026?", "l show", "Order 1", "Order 2", "Order 3", "Order 4",
        ] {
            assert!(text.contains(cell), "missing {cell}:\n{text}");
        }
    }

    #[test]
    fn a_long_list_scrolls_to_the_selected_row() {
        let mut app = app_with_positions();
        let first = app.positions[0].clone();
        app.positions = (1..=30)
            .map(|i| Position {
                market_question: format!("Market {i:02}"),
                ..first.clone()
            })
            .collect();
        app.positions_list_state.select(Some(29));
        let rows = window_rows(&mut app, 80, 24);
        assert!(row_with(&rows, "Market 30").contains('▌'));
        assert!(rows.join("\n").contains("No open orders."));
    }
}
