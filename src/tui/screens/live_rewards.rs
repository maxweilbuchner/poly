//! What the Strategies tab shows of a strategy quoting live for liquidity
//! rewards. The panel answers two questions first — is it quoting, and will
//! today pay — and then gives every UTC day a row, so that days compare down
//! a column. Estimates are called that; only payouts are called paid.

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, Utc};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::strategies::{dim, labelled, pnl_color, VALUE_COL};
use super::util::truncate;
use crate::engine::live_rewards::{LiveRewards, Reason};
use crate::engine::StrategyReport;
use crate::tui::state::{RewardsPaid, StrategiesState};
use crate::tui::theme;

/// Polymarket pays a day's liquidity rewards only from this much.
pub(super) const PAYOUT_FLOOR_USD: f64 = 1.0;
/// Payouts arrive within minutes of the day's end: one still missing this
/// many hours later is not coming.
pub(super) const PAYOUT_WAIT_HOURS: i64 = 1;
/// Quoted markets listed at most.
const MARKET_ROWS: usize = 4;
/// Past days a short pane keeps before what explains them.
const MIN_DAYS: usize = 3;
/// Columns of the day table, two apart: 73 with the indent, for a terminal
/// of 80.
const DAY_COLS: [usize; 8] = [11, 6, 8, 6, 9, 5, 6, 6];

pub(super) fn fg(color: ratatui::style::Color) -> Style {
    Style::default().fg(color)
}

/// "-$4.00", "+$0.60", "$0.00".
fn signed_usd(v: f64) -> String {
    let sign = match v {
        v if v >= 0.005 => "+",
        v if v <= -0.005 => "-",
        _ => "",
    };
    format!("{sign}${:.2}", v.abs())
}

/// `at` in local time, with its date when that is an earlier day's.
pub(super) fn clock(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let (at, now) = (at.with_timezone(&Local), now.with_timezone(&Local));
    let earlier = at.date_naive() < now.date_naive();
    at.format(if earlier { "%m-%d %H:%M" } else { "%H:%M" })
        .to_string()
}

/// The moment UTC day `day` ends.
pub(super) fn end_of(day: NaiveDate) -> DateTime<Utc> {
    day.and_time(NaiveTime::MIN).and_utc() + Duration::days(1)
}

/// A labelled line of parts that carry their own style, none wider than the
/// line.
fn line(label: &str, parts: Vec<(String, Style)>, width: usize) -> Vec<Line<'static>> {
    let room = width.saturating_sub(VALUE_COL).max(1);
    let (texts, styles): (Vec<String>, Vec<Style>) = parts
        .into_iter()
        .map(|(text, style)| (truncate(&text, room), style))
        .unzip();
    labelled(label, &texts, width, |i| styles[i])
}

/// The panel, in `width` columns and at most `height` rows. A short pane
/// keeps the answers and the latest days, and drops what explains them.
pub(super) fn panel(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    cash: Option<f64>,
    now: DateTime<Utc>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let mut lines = now_lines(r, live, s, now, width);
    lines.extend(held_lines(live, s, width));
    lines.extend(today_lines(r, live, s, now, width));

    let mut notes = vec![
        fills_lines(r, live, s, width),
        cap_lines(r, live, cash, width),
    ];
    let past = live.days.len().saturating_sub(1);
    // The table's head, today and the total always show.
    let fixed = lines.len() + 3;
    let room = |notes: &[Vec<Line>]| {
        height.saturating_sub(fixed + notes.iter().map(Vec::len).sum::<usize>())
    };
    while room(&notes) < past.min(MIN_DAYS) && !notes.is_empty() {
        notes.remove(0);
    }
    let room = room(&notes);
    // Set apart once every day fits.
    let apart = room >= past + 2;
    if apart {
        lines.push(Line::from(""));
    }
    lines.extend(day_lines(r, live, s, now, room.min(past)));
    if apart {
        lines.push(Line::from(""));
    }
    lines.extend(notes.into_iter().flatten());
    lines
}

/// What its quotes earn a day, all markets together, while the engine keeps
/// them up.
fn rate(live: &LiveRewards, s: &StrategiesState) -> Option<f64> {
    let rates: Vec<f64> = live.quoting.iter().filter_map(|q| q.per_day).collect();
    (s.running && !rates.is_empty()).then(|| rates.iter().sum())
}

/// Whether it is quoting, where and for how much a day — or why not, and
/// when it looks again.
fn now_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    width: usize,
) -> Vec<Line<'static>> {
    let (text, warn) = (fg(theme::TEXT), fg(theme::YELLOW));
    let n = live.quoting.len();
    let nothing = match live.idle_since {
        Some(at) => format!("quoting nothing since {}", clock(at, now)),
        None => "quoting nothing".to_string(),
    };
    let mut head = Vec::new();
    if !s.running {
        head.push(("engine not running".to_string(), warn));
        head.push(match live.quoting.iter().map(|q| q.expires).max() {
            Some(at) => (
                format!("its quotes leave the exchange by {}", clock(at, now)),
                text,
            ),
            None => (nothing, text),
        });
    } else if n > 0 {
        let markets = if n == 1 { "market" } else { "markets" };
        head.push((format!("quoting {n} {markets}"), fg(theme::GREEN)));
        head.push(match rate(live, s) {
            Some(usd) => (format!("${usd:.2}/day"), text),
            None => ("no share of a pool reported".to_string(), fg(theme::DIM)),
        });
    } else {
        head.push((nothing, warn));
        head.extend(why_idle(r, live, now).into_iter().map(|part| (part, text)));
    }
    let mut lines = line("Now", head, width);

    let mut markets: Vec<_> = live.quoting.iter().collect();
    markets.sort_by(|a, b| {
        b.per_day
            .unwrap_or(-1.0)
            .total_cmp(&a.per_day.unwrap_or(-1.0))
    });
    let rows: Vec<(String, String, &str)> = markets
        .iter()
        .take(MARKET_ROWS)
        .map(|q| {
            let rate = q.per_day.map(|usd| format!("${usd:.2}/day"));
            (
                rate.unwrap_or("—".to_string()),
                q.note
                    .as_deref()
                    .map_or("no share reported".to_string(), share),
                q.question.as_str(),
            )
        })
        .collect();
    let widest = |cell: fn(&(String, String, &str)) -> usize| rows.iter().map(cell).max();
    let rate_w = widest(|r| r.0.chars().count()).unwrap_or(0);
    let share_w = widest(|r| r.1.chars().count()).unwrap_or(0);
    let room = width
        .saturating_sub(VALUE_COL + rate_w + 2 + share_w + 2)
        .max(8);
    for (rate, share, question) in &rows {
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(VALUE_COL)),
            Span::styled(format!("{rate:<rate_w$}  "), text),
            dim(format!("{share:<share_w$}  ")),
            Span::styled(truncate(question, room), text),
        ]));
    }
    if n > rows.len() {
        lines.push(Line::from(dim(format!(
            "{}and {} more",
            " ".repeat(VALUE_COL),
            n - rows.len()
        ))));
    }
    // While it quotes, a fresh refusal says why it is not in another market.
    if let (true, Some(refused)) = (s.running && n > 0, &live.refused) {
        if is_fresh(refused, now) {
            let label = format!("refused at {}  ", clock(refused.at, now));
            let market = refused.question.as_deref().unwrap_or_default();
            let room = width.saturating_sub(VALUE_COL + label.len()).max(8);
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(VALUE_COL)),
                Span::styled(label, warn),
                dim(truncate(&format!("{} · {market}", refused.text), room)),
            ]));
        }
    }
    lines
}

/// Whether `reason` is from the last hour. A strategy with nothing to quote
/// looks, and says so, more often than that.
fn is_fresh(reason: &Reason, now: DateTime<Utc>) -> bool {
    now - reason.at < Duration::hours(1)
}

/// Why it quotes nothing and when it tries again, in parts.
fn why_idle(r: &StrategyReport, live: &LiveRewards, now: DateTime<Utc>) -> Vec<String> {
    if r.day_target.is_some_and(|target| r.live_today >= target) {
        let again = clock(end_of(now.date_naive()), now);
        return vec![
            "done for the UTC day".into(),
            format!("starts again at {again}"),
        ];
    }
    let Some(last) = live.note.iter().chain(&live.refused).max_by_key(|w| w.at) else {
        return vec!["it has not said why yet".into()];
    };
    let left = last.text.strip_prefix("leaving ");
    let mut parts = match (&last.question, left.and_then(|l| l.rsplit_once(": "))) {
        (Some(market), _) => vec![
            format!("refused: {}", last.text),
            market.clone(),
            match last.again {
                Some(at) => format!("asks again at {}", clock(at, now)),
                None => "it keeps asking".into(),
            },
        ],
        (None, Some((market, why))) => vec![
            format!("left its market: {why}"),
            market.to_string(),
            "looking for another".into(),
        ],
        (None, None) => {
            let again = last
                .again
                .map(|at| format!("quotes again at {}", clock(at, now)));
            let said = last.text.split("; ").map(str::to_string);
            said.chain(again).collect()
        }
    };
    if !is_fresh(last, now) {
        parts.push(format!("said at {}", clock(last.at, now)));
    }
    parts
}

/// "exchange: 4.0% of a $28/day pool (formula 3.3%)" as "4.0% of $28/day".
/// A share the exchange did not report but the formula gives is marked "~".
fn share(note: &str) -> String {
    let (share, _) = note.split_once(" (").unwrap_or((note, ""));
    let (mark, share) = match share.split_once(": ") {
        Some(("exchange", share)) => ("", share),
        Some(("estimate", share)) => ("~", share),
        _ => ("", share),
    };
    let share = share.trim_end_matches(" pool").replace(" a $", " $");
    format!("{mark}{share}")
}

/// The shares it holds: what they cost, what they are offered at, and what
/// selling them now would come to.
fn held_lines(live: &LiveRewards, s: &StrategiesState, width: usize) -> Vec<Line<'static>> {
    let count = |shares: f64| {
        let text = format!("{shares:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    let text = fg(theme::TEXT);
    let mut lines = Vec::new();
    for (n, h) in live.held.iter().enumerate() {
        let sale = match s.exits.get(&h.token_id) {
            Some(Some(fill)) => {
                let pnl = fill.price * fill.size - fill.fee - h.cost * fill.size;
                let mut part = format!("{} if sold now", signed_usd(pnl));
                if fill.size < h.shares - crate::engine::ledger::SOLD_OUT_SHARES {
                    part += &format!(", {} of them", count(fill.size));
                }
                (part, fg(pnl_color(pnl)))
            }
            Some(None) => ("no bids to sell to".to_string(), fg(theme::YELLOW)),
            None => ("… if sold now".to_string(), fg(theme::DIM)),
        };
        let parts = vec![
            (
                format!(
                    "{} {} at {:.3}",
                    count(h.shares),
                    truncate(&h.outcome, 12),
                    h.cost
                ),
                text,
            ),
            match h.offered {
                Some(price) => (format!("offered at {price:.3}"), text),
                None => ("not offered".to_string(), fg(theme::YELLOW)),
            },
            sale,
            (h.question.clone(), fg(theme::DIM)),
        ];
        lines.extend(line(if n == 0 { "Held" } else { "" }, parts, width));
    }
    lines
}

/// Whether today gets paid: the estimate so far against the payout floor,
/// and where the current rate takes it by the end of the UTC day.
fn today_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    width: usize,
) -> Vec<Line<'static>> {
    let (good, quiet) = (fg(theme::GREEN), fg(theme::DIM));
    let (earned, floor) = (r.live_today, PAYOUT_FLOOR_USD);
    let by = clock(end_of(now.date_naive()), now);

    let reached = earned >= floor;
    let mut parts = vec![(
        format!("${earned:.2} estimated"),
        if reached { good } else { fg(theme::TEXT) },
    )];
    match r.day_target {
        Some(target) if earned >= target => {
            parts.push((format!("at its ${target:.2} target"), good));
            parts.push((format!("due after {by}"), good));
        }
        target if reached => {
            parts.push((format!("past ${floor:.2}: due after {by}"), good));
            if let Some(target) = target {
                parts.push((format!("stops at ${target:.2}"), quiet));
            }
        }
        _ => parts.extend(toward_floor(earned, rate(live, s), now)),
    }
    line("Today", parts, width)
}

/// Where `rate` USD a day takes a day short of the payout floor.
pub(super) fn toward_floor(
    earned: f64,
    rate: Option<f64>,
    now: DateTime<Utc>,
) -> Vec<(String, Style)> {
    let (good, warn, quiet) = (fg(theme::GREEN), fg(theme::YELLOW), fg(theme::DIM));
    let floor = PAYOUT_FLOOR_USD;
    let end = end_of(now.date_naive());
    let by = clock(end, now);
    let days_left = ((end - now).num_seconds() as f64 / 86_400.0).max(1.0 / 86_400.0);
    let needs = (floor - earned) / days_left;
    match rate {
        Some(rate) if rate >= needs => {
            let secs = (floor - earned) / rate * 86_400.0;
            let at = clock(now + Duration::seconds(secs as i64), now);
            let part = format!("on course: passes ${floor:.2} at {at} at this rate");
            vec![(part, good)]
        }
        Some(rate) => {
            let ends_at = earned + rate * days_left;
            let part = format!("falls short: ${ends_at:.2} by {by} at this rate");
            vec![(part, warn), (format!("needs ${needs:.2}/day"), quiet)]
        }
        None => {
            let part = format!("needs ${needs:.2}/day to pass ${floor:.2} by {by}");
            vec![(part, warn)]
        }
    }
}

/// What became of a finished day's rewards.
pub(super) enum Paid {
    Usd(f64),
    /// Nothing was earned, or it was under the floor and is never paid.
    Nothing,
    Forfeited,
    /// Should be paid, and may still be on its way.
    Due,
    /// Should have been paid, and was not.
    Missing,
    /// The payouts have not been read.
    Unknown,
}

/// `usd` is what `day` earned, `paid` the payouts once read.
pub(super) fn paid_for(day: NaiveDate, usd: f64, paid: Option<&RewardsPaid>) -> Paid {
    match (paid.and_then(|p| p.by_day.get(&day)), paid) {
        (Some(usd), _) => Paid::Usd(*usd),
        (None, _) if usd <= 0.0 => Paid::Nothing,
        (None, _) if usd < PAYOUT_FLOOR_USD => Paid::Forfeited,
        (None, None) => Paid::Unknown,
        (None, Some(p)) if p.read_at < end_of(day) + Duration::hours(PAYOUT_WAIT_HOURS) => {
            Paid::Due
        }
        (None, Some(_)) => Paid::Missing,
    }
}

/// What the wallet was paid for the days since the strategy's first estimate,
/// and how many of them paid. `None` until the payouts are read. They are
/// the whole wallet's: one strategy earns rewards on it at a time.
fn paid_since(r: &StrategyReport, s: &StrategiesState) -> Option<(f64, usize)> {
    let by_day = &s.rewards_paid.as_ref()?.by_day;
    let first: Option<NaiveDate> = r.live_since.as_deref().and_then(|day| day.parse().ok());
    let Some(first) = first else {
        return Some((0.0, 0));
    };
    let days = by_day.range(first..);
    Some(days.fold((0.0, 0), |(sum, n), (_, usd)| (sum + usd, n + 1)))
}

/// A row per UTC day: today, the `past` latest before it, and the total
/// since the first. A day's own column says what it had by this time of day,
/// so today can be read against the ones before it.
fn day_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    past: usize,
) -> Vec<Line<'static>> {
    let (text, quiet) = (fg(theme::TEXT), fg(theme::DIM));
    let row = |cells: [(String, Style); 8]| {
        let mut spans = vec![Span::raw("  ")];
        for (n, ((cell, style), w)) in cells.into_iter().zip(DAY_COLS).enumerate() {
            spans.push(match n {
                0 => Span::styled(format!("{cell:<w$}"), style),
                _ => Span::styled(format!("  {cell:>w$}"), style),
            });
        }
        Line::from(spans)
    };
    let dash = || ("—".to_string(), quiet);
    let usd = |v: f64, style: Style| (format!("${v:.2}"), style);
    let signed = |v: f64| {
        // A loss of nothing is not a loss.
        let v = if v.abs() < 0.005 { 0.0 } else { v };
        let text = if v == 0.0 {
            "0.00".to_string()
        } else {
            format!("{v:+.2}")
        };
        (text, fg(pnl_color(v)))
    };
    let pnl = |v: f64| if v == 0.0 { dash() } else { signed(v) };
    let fills = |n: u64| (n.to_string(), if n > 0 { text } else { quiet });
    // Payouts not read yet, or not readable.
    let unread = || {
        if s.rewards_paid_failed {
            ("unread".to_string(), fg(theme::YELLOW))
        } else {
            ("…".to_string(), quiet)
        }
    };

    let by = format!("BY {}", now.with_timezone(&Local).format("%H:%M"));
    let head = [
        "UTC DAY", "QUOTED", &by, "EST", "PAID", "FILLS", "P&L", "NET",
    ];
    let bold = quiet.add_modifier(Modifier::BOLD);
    let mut lines = vec![row(head.map(|name| (name.to_string(), bold)))];

    let today = now.date_naive();
    for day in live.days.iter().take(past + 1) {
        let quoted = (format!("{:.0}%", 100.0 * day.quoted), text);
        let by_now = usd(day.by_now, text);
        if day.day == today {
            lines.push(row([
                ("today".to_string(), text),
                quoted,
                by_now,
                dash(),
                dash(),
                fills(day.fills),
                pnl(day.pnl),
                dash(),
            ]));
            continue;
        }
        let (paid, reward) = match paid_for(day.day, day.estimated, s.rewards_paid.as_ref()) {
            Paid::Usd(v) => (usd(v, fg(theme::GREEN)), Some(v)),
            Paid::Nothing => (dash(), Some(0.0)),
            Paid::Forfeited => (("forfeited".to_string(), quiet), Some(0.0)),
            Paid::Due => (("due".to_string(), fg(theme::YELLOW)), None),
            Paid::Missing => (("not paid".to_string(), fg(theme::RED)), Some(0.0)),
            Paid::Unknown => (unread(), None),
        };
        lines.push(row([
            (day.day.format("%m-%d").to_string(), text),
            quoted,
            by_now,
            usd(day.estimated, text),
            paid,
            fills(day.fills),
            pnl(day.pnl),
            reward.map_or_else(dash, |v| signed(v + day.pnl)),
        ]));
    }

    let since = r.live_since.as_deref().and_then(|day| day.get(5..));
    let paid = paid_since(r, s);
    lines.push(row([
        (
            since.map_or("total".to_string(), |day| format!("since {day}")),
            text.add_modifier(Modifier::BOLD),
        ),
        (String::new(), text),
        (String::new(), text),
        usd(r.live_accrued, text),
        paid.map_or_else(unread, |(sum, _)| usd(sum, fg(theme::GREEN))),
        fills(live.fills),
        pnl(live.pnl),
        net(r, live, s).map_or_else(dash, signed),
    ]));
    lines
}

/// Rewards paid and the P&L of shares sold or settled, once the payouts are
/// read.
fn net(r: &StrategyReport, live: &LiveRewards, s: &StrategiesState) -> Option<f64> {
    paid_since(r, s).map(|(paid, _)| paid + live.pnl)
}

/// What a fill comes to on average, next to what a paid day brings, and the
/// worst so far. Nothing before the first is sold or settled.
fn fills_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    width: usize,
) -> Vec<Line<'static>> {
    if live.closed_fills == 0 {
        return Vec::new();
    }
    let text = fg(theme::TEXT);
    let each = live.pnl / live.closed_fills as f64;
    let mut parts = vec![(format!("{} each", signed_usd(each)), fg(pnl_color(each)))];
    if let Some((paid, n @ 1..)) = paid_since(r, s) {
        let day = paid / n as f64;
        parts.push((format!("a paid day brings ${day:.2}"), text));
    }
    if let Some((label, pnl)) = &r.live_worst {
        let used: usize = parts.iter().map(|(p, _)| p.chars().count() + 3).sum();
        let room = width.saturating_sub(VALUE_COL + used).max(20);
        let worst = format!("worst {} {label}", signed_usd(*pnl));
        parts.push((truncate(&worst, room), text));
    }
    line("Fills", parts, width)
}

/// How much of the strategy's total limit is taken, and by what.
fn cap_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    cash: Option<f64>,
    width: usize,
) -> Vec<Line<'static>> {
    let held: f64 = live.held.iter().map(|h| h.shares * h.cost).sum();
    let taken = live.committed + held;
    let mut parts = vec![match &r.risk {
        Some(risk) => format!("${taken:.2} of ${:.2}", risk.max_total_exposure_usd),
        None => format!("${taken:.2} taken"),
    }];
    parts.push(format!("${:.2} in quotes", live.committed));
    if held > 0.0 {
        parts.push(format!("${held:.2} held"));
    }
    if let Some(cash) = cash {
        parts.push(format!("${cash:.2} cash"));
    }
    let style = |n: usize| fg(if n == 0 { theme::TEXT } else { theme::DIM });
    line(
        "Cap",
        parts
            .into_iter()
            .enumerate()
            .map(|(n, p)| (p, style(n)))
            .collect(),
        width,
    )
}

/// Its cells in the strategies table after the mode: what it is doing and
/// what today has earned, over the `status_w` columns where other
/// strategies show a betting record; rewards paid plus closed fills
/// (`live_col`); and the money it has in quotes and shares.
pub(super) fn row_cells(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    status_w: usize,
    live_col: bool,
) -> Vec<Span<'static>> {
    let reached = r.live_today >= PAYOUT_FLOOR_USD;
    let (doing, color) = match (live.quoting.len(), live.held.len()) {
        _ if !s.running => ("stopped".to_string(), theme::YELLOW),
        (0, 0) if r.day_target.is_some_and(|t| r.live_today >= t) => {
            ("done".to_string(), theme::GREEN)
        }
        (0, 0) => ("idle".to_string(), theme::YELLOW),
        (0, held) => (format!("holding {held}"), theme::YELLOW),
        (n, _) => (format!("quoting {n}"), theme::GREEN),
    };
    let today = if reached {
        format!("${:.2} today", r.live_today)
    } else {
        format!("${:.2} of ${PAYOUT_FLOOR_USD:.0} today", r.live_today)
    };
    let used = doing.chars().count() + 3;
    let today_w = status_w.saturating_sub(used).max(1);
    let today = truncate(&today, today_w);
    let mut spans = vec![
        Span::styled(doing, fg(color)),
        dim(" · "),
        Span::styled(
            format!("{today:<today_w$}  "),
            fg(if reached { theme::GREEN } else { theme::TEXT }),
        ),
    ];
    if live_col {
        spans.push(match net(r, live, s) {
            Some(v) => Span::styled(format!("{v:>+8.2}  "), fg(pnl_color(v))),
            None => dim(format!("{:>8}  ", "—")),
        });
    }
    let held: f64 = live.held.iter().map(|h| h.shares * h.cost).sum();
    spans.push(Span::styled(
        format!("{:>7}", format!("${:.2}", live.committed + held)),
        fg(theme::TEXT),
    ));
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::broker::Fill;
    use crate::engine::live_rewards::{Held, QuotedNow, RewardDay};
    use crate::engine::Mode;
    use crate::tui::screens::strategies::test_report;
    use crate::tui::state::RewardsPaid;

    fn at(ts: &str) -> DateTime<Utc> {
        ts.parse().unwrap()
    }

    fn date(day: &str) -> NaiveDate {
        day.parse().unwrap()
    }

    /// The morning all of these look at: 17.5 hours of the UTC day are left.
    fn now() -> DateTime<Utc> {
        at("2026-12-17T06:30:00Z")
    }

    /// A time of day as the panel writes it, in the zone the test runs in.
    fn local(ts: &str) -> String {
        clock(at(ts), now())
    }

    fn quoted(question: &str, per_day: Option<f64>, note: &str) -> QuotedNow {
        QuotedNow {
            condition_id: question.into(),
            question: question.into(),
            per_day,
            note: per_day.map(|_| note.to_string()),
            expires: at("2026-12-17T07:22:11Z"),
        }
    }

    fn reason(ts: &str, text: &str, question: Option<&str>) -> Reason {
        Reason {
            at: at(ts),
            text: text.into(),
            question: question.map(str::to_string),
            again: None,
        }
    }

    fn past(day: &str, estimated: f64, fills: u64, pnl: f64) -> RewardDay {
        RewardDay {
            day: date(day),
            estimated,
            by_now: estimated / 4.0,
            quoted: 0.85,
            fills,
            pnl,
        }
    }

    fn paid(days: &[(&str, f64)], read_at: &str) -> Option<RewardsPaid> {
        Some(RewardsPaid {
            by_day: days.iter().map(|(day, usd)| (date(day), *usd)).collect(),
            read_at: at(read_at),
        })
    }

    /// A pilot quoting two markets on its fifth day: one day paid, one
    /// forfeited with a loss, one forfeited, and every fill sold.
    fn pilot() -> (StrategyReport, LiveRewards, StrategiesState) {
        let mut r = test_report("pilot", Mode::Live);
        r.risk.as_mut().unwrap().max_total_exposure_usd = 50.0;
        r.day_target = Some(1.6);
        r.live_since = Some("2026-12-13".into());
        r.live_today = 0.13;
        r.live_accrued = 3.28;
        r.live_worst = Some(("Sandbox escape — Yes".into(), -4.0));
        let live = LiveRewards {
            quoting: vec![
                quoted(
                    "Highest-scoring RB?",
                    Some(0.84),
                    "exchange: 2.1% of a $40/day pool",
                ),
                quoted(
                    "Dune: Part Three gross between $250M and $275M by January 31, 2027?",
                    Some(1.12),
                    "exchange: 4.0% of a $28/day pool (formula 3.3%)",
                ),
            ],
            committed: 38.6,
            fills: 2,
            closed_fills: 2,
            pnl: -4.4,
            days: vec![
                RewardDay {
                    by_now: 0.13,
                    quoted: 0.63,
                    ..past("2026-12-17", 0.13, 0, 0.0)
                },
                past("2026-12-16", 1.04, 1, -0.4),
                past("2026-12-15", 0.33, 1, -4.0),
                past("2026-12-14", 0.96, 0, 0.0),
                past("2026-12-13", 0.82, 0, 0.0),
            ],
            ..Default::default()
        };
        let s = StrategiesState {
            running: true,
            loaded: true,
            rewards_paid: paid(&[("2026-12-16", 1.09)], "2026-12-17T06:29:00Z"),
            ..Default::default()
        };
        (r, live, s)
    }

    /// The panel's rows as text, `width`x`height`.
    fn rows(
        (r, live, s): &(StrategyReport, LiveRewards, StrategiesState),
        width: usize,
        height: usize,
    ) -> Vec<String> {
        let lines = panel(r, live, s, Some(38.12), now(), width, height);
        let text = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect();
        let rows: Vec<String> = lines.iter().map(text).collect();
        for row in &rows {
            assert!(row.chars().count() <= width, "{row:?} in {width} columns");
        }
        rows
    }

    fn row<'a>(rows: &'a [String], start: &str) -> &'a str {
        let found = rows.iter().find(|row| row.trim_start().starts_with(start));
        found.unwrap_or_else(|| panic!("no row {start:?} in {rows:#?}"))
    }

    #[test]
    fn it_says_where_it_quotes_what_that_pays_and_whether_today_gets_there() {
        let panel = rows(&pilot(), 74, 30);
        assert_eq!(panel[0], "  Now     quoting 2 markets · $1.96/day");
        // Best paid first, the share of the pool without the formula's.
        assert_eq!(
            panel[1],
            "          $1.12/day  4.0% of $28/day  Dune: Part Three gross between $250…"
        );
        assert_eq!(
            panel[2],
            "          $0.84/day  2.1% of $40/day  Highest-scoring RB?"
        );
        // $0.87 more at $1.96 a day is 10h 39m.
        let passes = local("2026-12-17T17:09:11Z");
        assert_eq!(
            panel[3],
            format!("  Today   $0.13 estimated · on course: passes $1.00 at {passes} at this rate")
        );
        assert_eq!(
            row(&panel, "Fills"),
            "  Fills   -$2.20 each · a paid day brings $1.09 · worst -$4.00 Sandbox es…"
        );
        assert_eq!(
            row(&panel, "Cap"),
            "  Cap     $38.60 of $50.00 · $38.60 in quotes · $38.12 cash"
        );
    }

    #[test]
    fn today_is_held_against_the_payout_floor() {
        let midnight = local("2026-12-18T00:00:00Z");
        let cases = [
            (
                0.13,
                Some(0.5),
                format!("falls short: $0.49 by {midnight} at this rate · needs $1.19/day"),
            ),
            (
                0.13,
                None,
                format!("needs $1.19/day to pass $1.00 by {midnight}"),
            ),
            (
                1.04,
                Some(0.5),
                format!("past $1.00: due after {midnight} · stops at $1.60"),
            ),
            (
                1.61,
                None,
                format!("at its $1.60 target · due after {midnight}"),
            ),
        ];
        for (earned, rate, expected) in cases {
            let (mut r, mut live, s) = pilot();
            r.live_today = earned;
            live.quoting = vec![quoted("A?", rate, "estimate: 1% of a $50/day pool")];
            let panel = rows(&(r, live, s), 140, 30);
            let today = format!("  Today   ${earned:.2} estimated · {expected}");
            assert_eq!(row(&panel, "Today"), today);
        }
    }

    #[test]
    fn a_share_is_shown_as_the_exchanges_or_as_an_estimate() {
        assert_eq!(
            share("exchange: 4.0% of a $28/day pool (formula 3.3%)"),
            "4.0% of $28/day"
        );
        assert_eq!(share("estimate: 6% of a $40/day pool"), "~6% of $40/day");
        let (r, mut live, s) = pilot();
        live.quoting = vec![quoted("A?", None, "")];
        let panel = rows(&(r, live, s), 74, 30);
        assert_eq!(
            panel[0],
            "  Now     quoting 1 market · no share of a pool reported"
        );
        assert_eq!(panel[1], "          —  no share reported  A?");
    }

    #[test]
    fn a_finished_day_is_paid_only_when_a_payout_says_so() {
        // Estimate, payout, when the payouts were read, and what PAID and
        // NET then say for a day that lost $0.40 on a fill.
        let in_time = "2026-12-17T00:59:00Z";
        let later = "2026-12-17T01:00:00Z";
        for (estimated, payout, read_at, paid_cell, net) in [
            (1.04, Some(1.09), in_time, "$1.09", "+0.69"),
            // The estimate fell short of the floor and the earnings did not.
            (0.97, Some(1.02), in_time, "$1.02", "+0.62"),
            (0.97, None, in_time, "forfeited", "-0.40"),
            (1.04, None, in_time, "due", "—"),
            (1.04, None, later, "not paid", "-0.40"),
            (0.0, None, later, "—", "-0.40"),
        ] {
            let (r, mut live, mut s) = pilot();
            live.days[1].estimated = estimated;
            let payouts: Vec<_> = payout.iter().map(|usd| ("2026-12-16", *usd)).collect();
            s.rewards_paid = paid(&payouts, read_at);
            let panel = rows(&(r, live, s), 74, 30);
            let cells: Vec<&str> = row(&panel, "12-16").split("  ").collect();
            let cells: Vec<&str> = cells
                .iter()
                .map(|c| c.trim())
                .filter(|c| !c.is_empty())
                .collect();
            assert_eq!(
                cells[4..],
                [paid_cell, "1", "-0.40", net],
                "{estimated} {payout:?} {read_at}"
            );
        }
    }

    #[test]
    fn payouts_not_read_are_not_taken_for_none() {
        for (failed, cell) in [(false, "…"), (true, "unread")] {
            let (r, live, mut s) = pilot();
            s.rewards_paid = None;
            s.rewards_paid_failed = failed;
            let panel = rows(&(r, live, s), 74, 30);
            let day: Vec<&str> = row(&panel, "12-16").split_whitespace().collect();
            assert_eq!(day[4..], [cell, "1", "-0.40", "—"]);
            // Under the floor there is nothing to wait for.
            assert!(row(&panel, "12-15").contains("forfeited"), "{panel:#?}");
            let total: Vec<&str> = row(&panel, "since").split_whitespace().collect();
            assert_eq!(total[2..], ["$3.28", cell, "2", "-4.40", "—"]);
        }
    }

    #[test]
    fn every_day_has_a_row_and_the_total_counts_what_was_paid() {
        let (r, live, mut s) = pilot();
        // What it was paid before its first live day is not its own.
        s.rewards_paid = paid(
            &[("2026-12-01", 7.0), ("2026-12-16", 1.09)],
            "2026-12-17T06:29:00Z",
        );
        let panel = rows(&(r, live, s), 74, 30);
        let head = panel
            .iter()
            .position(|row| row.contains("UTC DAY"))
            .unwrap();
        let by = format!("BY {}", now().with_timezone(&Local).format("%H:%M"));
        assert_eq!(
            panel[head..head + 7],
            [
                format!("  UTC DAY      QUOTED  {by}     EST       PAID  FILLS     P&L     NET"),
                "  today           63%     $0.13       —          —      0       —       —".into(),
                "  12-16           85%     $0.26   $1.04      $1.09      1   -0.40   +0.69".into(),
                "  12-15           85%     $0.08   $0.33  forfeited      1   -4.00   -4.00".into(),
                "  12-14           85%     $0.24   $0.96  forfeited      0       —    0.00".into(),
                "  12-13           85%     $0.20   $0.82  forfeited      0       —    0.00".into(),
                "  since 12-13                     $3.28      $1.09      2   -4.40   -3.31".into(),
            ]
        );
    }

    #[test]
    fn quoting_nothing_it_says_why_and_when_it_looks_again() {
        let since = local("2026-12-17T06:20:00Z");
        let no_market = "no market qualifies (entry floor $1.00/day); looking again at 07:52";
        let left = "leaving Dune: Part Three?: the exchange puts our share at $0.42/day";
        let cap = "strategy exposure $38.46 + $12.20 exceeds the cap $50.00";
        let early = "2026-12-17T06:20:00Z";
        let late = "2026-12-17T06:25:00Z";
        let paused = |text: &str, question| Reason {
            again: Some(at("2026-12-17T06:31:00Z")),
            ..reason(late, text, question)
        };
        let until = local("2026-12-17T06:31:00Z");
        for (note, refused, expected) in [
            (
                Some(reason(early, no_market, None)),
                None,
                "no market qualifies (entry floor $1.00/day) · looking again at 07:52".to_string(),
            ),
            (
                Some(reason(early, left, None)),
                None,
                "left its market: the exchange puts our share at $0.42/day · Dune: Part Three? \
                 · looking for another"
                    .into(),
            ),
            // The later of the two is why.
            (
                Some(reason(early, left, None)),
                Some(reason(late, cap, Some("Lutnick out?"))),
                format!("refused: {cap} · Lutnick out? · it keeps asking"),
            ),
            (
                Some(reason(late, no_market, None)),
                Some(reason(early, cap, Some("Lutnick out?"))),
                "no market qualifies (entry floor $1.00/day) · looking again at 07:52".into(),
            ),
            // A market kept out of for a while says until when.
            (
                Some(paused("guard: a trade at 0.140", None)),
                None,
                format!("guard: a trade at 0.140 · quotes again at {until}"),
            ),
            (
                None,
                Some(paused("no balance", Some("Lutnick out?"))),
                format!("refused: no balance · Lutnick out? · asks again at {until}"),
            ),
            // Old news says how old it is.
            (
                Some(reason("2026-12-17T04:10:00Z", left, None)),
                None,
                format!(
                    "left its market: the exchange puts our share at $0.42/day · Dune: Part \
                     Three? · looking for another · said at {}",
                    local("2026-12-17T04:10:00Z")
                ),
            ),
            (None, None, "it has not said why yet".into()),
        ] {
            let (r, mut live, s) = pilot();
            live.quoting.clear();
            live.idle_since = Some(at("2026-12-17T06:20:00Z"));
            live.note = note;
            live.refused = refused;
            let panel = rows(&(r, live, s), 240, 30);
            assert_eq!(
                panel[0],
                format!("  Now     quoting nothing since {since} · {expected}")
            );
        }
        // Done for the day is done, whatever was said before.
        let (mut r, mut live, s) = pilot();
        live.quoting.clear();
        live.note = Some(reason(early, left, None));
        r.live_today = 1.62;
        let midnight = local("2026-12-18T00:00:00Z");
        assert_eq!(
            rows(&(r, live, s), 140, 30)[0],
            format!(
                "  Now     quoting nothing · done for the UTC day · starts again at {midnight}"
            )
        );
    }

    #[test]
    fn a_fresh_refusal_shows_beside_the_quotes() {
        let refused = |ts| Some(reason(ts, "over the cap", Some("Lutnick out?")));
        let (r, mut live, s) = pilot();
        live.refused = refused("2026-12-17T06:20:00Z");
        let at = local("2026-12-17T06:20:00Z");
        let mut shown = (r, live, s);
        assert_eq!(
            rows(&shown, 74, 30)[3],
            format!("          refused at {at}  over the cap · Lutnick out?")
        );
        shown.1.refused = refused("2026-12-17T05:20:00Z");
        assert!(rows(&shown, 74, 30)[3].starts_with("  Today"));
    }

    #[test]
    fn without_an_engine_nothing_is_called_quoting() {
        let (r, live, mut s) = pilot();
        s.running = false;
        let mut stopped = (r, live, s);
        let panel = rows(&stopped, 100, 30);
        assert_eq!(
            panel[0],
            format!(
                "  Now     engine not running · its quotes leave the exchange by {}",
                local("2026-12-17T07:22:11Z")
            )
        );
        // Quotes nobody renews are no rate to reach the floor at.
        let today = row(&panel, "Today");
        assert!(today.contains("needs $1.19/day to pass $1.00"), "{today}");

        stopped.1.quoting.clear();
        stopped.1.idle_since = Some(at("2026-12-16T21:05:00Z"));
        assert_eq!(
            rows(&stopped, 100, 30)[0],
            format!(
                "  Now     engine not running · quoting nothing since {}",
                local("2026-12-16T21:05:00Z")
            )
        );
    }

    #[test]
    fn held_shares_show_what_selling_them_now_comes_to() {
        let held = |shares, offered| Held {
            token_id: "t".into(),
            condition_id: "c".into(),
            question: "Dune?".into(),
            outcome: "Yes".into(),
            shares,
            cost: 0.14,
            offered,
        };
        let fill = |price, size, fee| Some(Some(Fill { price, size, fee }));
        for (shares, offered, exit, expected) in [
            (
                20.0,
                Some(0.14),
                None,
                "20 Yes at 0.140 · offered at 0.140 · … if sold now",
            ),
            (
                20.0,
                Some(0.145),
                fill(0.12, 20.0, 0.1),
                "20 Yes at 0.140 · offered at 0.145 · -$0.50 if sold now",
            ),
            (
                12.5,
                None,
                fill(0.16, 10.0, 0.0),
                "12.5 Yes at 0.140 · not offered · +$0.20 if sold now, 10 of them",
            ),
            (
                20.0,
                None,
                Some(None),
                "20 Yes at 0.140 · not offered · no bids to sell to",
            ),
        ] {
            let (r, mut live, mut s) = pilot();
            live.held = vec![held(shares, offered)];
            s.exits = exit.map(|e| ("t".to_string(), e)).into_iter().collect();
            let panel = rows(&(r, live, s), 100, 30);
            assert_eq!(row(&panel, "Held"), format!("  Held    {expected} · Dune?"));
            let cap = row(&panel, "Cap");
            assert!(
                cap.contains(&format!("${:.2} held", shares * 0.14)),
                "{cap}"
            );
        }
    }

    #[test]
    fn a_short_pane_keeps_the_answers_and_the_latest_days() {
        for height in 8..40 {
            let panel = rows(&pilot(), 74, height);
            assert!(panel.len() <= height, "{height}: {panel:#?}");
            row(&panel, "Now");
            row(&panel, "Today");
            row(&panel, "today");
            row(&panel, "since 12-13");
            let days = panel.iter().filter(|row| row.starts_with("  12-")).count();
            assert!(days >= (height - 7).min(3), "{height}: {panel:#?}");
            let explained = panel.iter().any(|row| row.starts_with("  Fills"));
            assert_eq!(explained, height >= 12, "{height}: {panel:#?}");
        }
    }

    #[test]
    fn a_pilot_that_has_earned_nothing_yet_says_so() {
        let mut r = test_report("pilot", Mode::Live);
        r.day_target = Some(1.6);
        let live = LiveRewards {
            days: vec![RewardDay {
                by_now: 0.0,
                quoted: 0.0,
                ..past("2026-12-17", 0.0, 0, 0.0)
            }],
            ..Default::default()
        };
        let s = StrategiesState {
            running: true,
            rewards_paid: paid(&[("2026-12-01", 7.0)], "2026-12-17T06:29:00Z"),
            ..Default::default()
        };
        let panel = rows(&(r, live, s), 74, 30);
        assert_eq!(
            panel[0],
            "  Now     quoting nothing · it has not said why yet"
        );
        let total: Vec<&str> = row(&panel, "total").split_whitespace().collect();
        assert_eq!(total, ["total", "$0.00", "$0.00", "0", "—", "0.00"]);
        assert!(!panel.iter().any(|row| row.contains("Fills")), "{panel:#?}");
    }
}
