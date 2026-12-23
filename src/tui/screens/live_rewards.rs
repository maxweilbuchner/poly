//! What the Strategies tab shows of a strategy quoting live for liquidity
//! rewards. The panel answers two questions first — is it quoting, and will
//! today pay — and then gives every UTC day a bar against the payout floor. Estimates are called that; only payouts are called paid.

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveTime, Utc};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::strategies::{dim, heading, labelled, pnl_color, VALUE_COL};
use super::util::{truncate, truncate_middle};
use crate::engine::live_rewards::{LiveRewards, Reason, RewardDay};
use crate::engine::StrategyReport;
use crate::tui::state::{RewardsPaid, StrategiesState};
use crate::tui::theme;
use crate::tui::widgets::account_strip::bar;

/// Polymarket pays a day's liquidity rewards only from this much.
pub(in crate::tui) const PAYOUT_FLOOR_USD: f64 = 1.0;
/// Payouts arrive within minutes of the day's end: one still missing this
/// many hours later is not coming.
pub(super) const PAYOUT_WAIT_HOURS: i64 = 1;
/// Quoted markets listed at most.
const MARKET_ROWS: usize = 4;
/// Past days a short pane keeps before what explains them.
const MIN_DAYS: usize = 3;
/// Shares the exchange takes an order for at least: fewer can't be sold.
const MIN_ORDER_SHARES: f64 = 5.0;
/// Columns of the tables' right-hand cells.
const CELL_W: usize = 10;
/// Columns of the day table beside its bars: day, time quoted, earned and a
/// gap before them; paid, fills and net after.
const DAY_COLS: usize = 7 + 5 + 8 + 2 + 11 + 7 + 8;
/// Narrowest day bar worth drawing.
const MIN_BAR_W: usize = 12;

pub(super) fn fg(color: ratatui::style::Color) -> Style {
    Style::default().fg(color)
}

/// What a day earned (`StrategiesState::earned_on`): "~$0.83" while that is
/// only the strategy's estimate. Nothing needs no mark.
pub(in crate::tui) fn earned_usd((usd, counted): (f64, bool)) -> String {
    let mark = if counted || usd < 0.005 { "" } else { "~" };
    format!("{mark}${usd:.2}")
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

/// One row of a table: a name, cut in the middle where it does not fit, and
/// right-aligned cells at the end of the line.
fn table_row(name: (String, Style), cells: &[(String, Style)], width: usize) -> Line<'static> {
    let room = width.saturating_sub(2 + cells.len() * CELL_W + 1);
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            format!("{:<room$}", truncate_middle(&name.0, room.max(8))),
            name.1,
        ),
    ];
    for (text, style) in cells {
        spans.push(Span::styled(format!("{text:>CELL_W$}"), *style));
    }
    Line::from(spans)
}

fn table_head(name: &str, cells: &[&str], width: usize) -> Line<'static> {
    let quiet = fg(theme::DIM);
    let cells: Vec<_> = cells.iter().map(|c| (c.to_string(), quiet)).collect();
    table_row((name.to_string(), quiet), &cells, width)
}

/// The panel, in `width` columns and at most `height` rows. A short pane
/// keeps the answers and the latest days, and drops what explains them.
pub(super) fn panel(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let mut head = vec![heading(r, status(live, s, now), width)];
    head.extend(why_lines(r, live, s, now, width));
    head.extend(today_lines(r, live, s, now, width));
    let quotes = quote_lines(live, s, now, width);
    let held = held_lines(live, s, width);
    let mut notes = fills_lines(r, live, s, width);
    notes.push(limit_line(r, live, width));

    let past = live.days.len().saturating_sub(1);
    // The day table's head, today and the total always show.
    let fixed = head.len() + quotes.len() + held.len() + 3;
    let mut spare = height.saturating_sub(fixed);
    let mut days = past.min(MIN_DAYS).min(spare);
    spare -= days;
    if notes.len() > spare {
        notes.clear();
    }
    spare -= notes.len();
    let more = (past - days).min(spare);
    days += more;
    spare -= more;

    let mut lines = head;
    // Sections are set apart as far as the rows go, the days first.
    let mut apart = [false; 3];
    for (n, wanted) in [(2, true), (0, !quotes.is_empty()), (1, !held.is_empty())] {
        if wanted && spare > 0 {
            apart[n] = true;
            spare -= 1;
        }
    }
    let sections = [quotes, held, day_lines(r, live, s, now, days, width)];
    for (section, apart) in sections.into_iter().zip(apart) {
        if apart {
            lines.push(Line::from(""));
        }
        lines.extend(section);
    }
    lines.extend(notes);
    lines.truncate(height);
    lines
}

/// What its quotes earn a day, all markets together, while the engine keeps
/// them up.
fn rate(live: &LiveRewards, s: &StrategiesState) -> Option<f64> {
    rate_of(live, s.running)
}

fn rate_of(live: &LiveRewards, running: bool) -> Option<f64> {
    let rates: Vec<f64> = live.quoting.iter().filter_map(|q| q.per_day).collect();
    (running && !rates.is_empty()).then(|| rates.iter().sum())
}

/// Whether it is quoting and for how much a day, for the panel's heading.
fn status(live: &LiveRewards, s: &StrategiesState, now: DateTime<Utc>) -> Vec<(String, Style)> {
    let (text, warn) = (fg(theme::TEXT), fg(theme::YELLOW));
    let n = live.quoting.len();
    if !s.running {
        let mut parts = vec![("engine not running".to_string(), warn)];
        if let Some(at) = live.quoting.iter().map(|q| q.expires).max() {
            parts.push((format!("its quotes end by {}", clock(at, now)), text));
        }
        return parts;
    }
    if n == 0 {
        return vec![(
            match live.idle_since {
                Some(at) => format!("quoting nothing since {}", clock(at, now)),
                None => "quoting nothing".to_string(),
            },
            warn,
        )];
    }
    let markets = if n == 1 { "market" } else { "markets" };
    vec![
        (format!("quoting {n} {markets}"), fg(theme::GREEN)),
        match rate(live, s) {
            Some(usd) => (format!("${usd:.2}/day"), text),
            None => ("no share of a pool reported".to_string(), fg(theme::DIM)),
        },
    ]
}

/// Why a running strategy quotes nothing, and when it looks again.
fn why_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    width: usize,
) -> Vec<Line<'static>> {
    if !s.running || !live.quoting.is_empty() {
        return Vec::new();
    }
    let text = fg(theme::TEXT);
    let why = why_idle(r, live, s, now);
    line("Why", why.into_iter().map(|p| (p, text)).collect(), width)
}

/// The markets it quotes, the best paid first.
fn quote_lines(
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    width: usize,
) -> Vec<Line<'static>> {
    if live.quoting.is_empty() {
        return Vec::new();
    }
    let (text, quiet) = (fg(theme::TEXT), fg(theme::DIM));
    let mut lines = vec![table_head("QUOTING", &["PER DAY", "SHARE", "POOL"], width)];
    let mut markets: Vec<_> = live.quoting.iter().collect();
    markets.sort_by(|a, b| {
        b.per_day
            .unwrap_or(-1.0)
            .total_cmp(&a.per_day.unwrap_or(-1.0))
    });
    for q in markets.iter().take(MARKET_ROWS) {
        let dash = || "—".to_string();
        let (share, pool) = match q.note.as_deref().map(share) {
            Some(note) => match note.split_once(" of ") {
                Some((share, pool)) => {
                    let pool = pool.trim_end_matches("/day");
                    (share.to_string(), pool.to_string())
                }
                None => (note, dash()),
            },
            None => (dash(), dash()),
        };
        let per_day = q.per_day.map_or_else(dash, |usd| format!("${usd:.2}"));
        lines.push(table_row(
            (q.question.clone(), text),
            &[
                (per_day, text),
                (truncate(&share, CELL_W - 1), quiet),
                (truncate(&pool, CELL_W - 1), quiet),
            ],
            width,
        ));
    }
    if live.quoting.len() > MARKET_ROWS {
        let more = live.quoting.len() - MARKET_ROWS;
        lines.push(Line::from(dim(format!("  and {more} more"))));
    }
    // A fresh refusal says why it is not in another market.
    if let (true, Some(refused)) = (s.running, &live.refused) {
        if is_fresh(refused, now) {
            let label = format!("refused at {}  ", clock(refused.at, now));
            let market = refused.question.as_deref().unwrap_or_default();
            let room = width.saturating_sub(3 + label.len()).max(8);
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(label, fg(theme::YELLOW)),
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

/// Whether today has earned what the strategy stops at.
fn at_target(r: &StrategyReport, s: &StrategiesState, now: DateTime<Utc>) -> bool {
    let (earned, _) = s.earned_on(now.date_naive(), r.live_today);
    r.day_target.is_some_and(|target| earned >= target)
}

/// Why it quotes nothing and when it tries again, in parts.
fn why_idle(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
) -> Vec<String> {
    if at_target(r, s, now) {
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
/// selling them now would come to. What is left of a sale and too small for
/// another order is only counted.
fn held_lines(live: &LiveRewards, s: &StrategiesState, width: usize) -> Vec<Line<'static>> {
    let count = |shares: f64| {
        let text = format!("{shares:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    let (text, quiet, warn) = (fg(theme::TEXT), fg(theme::DIM), fg(theme::YELLOW));
    let (held, left): (Vec<_>, Vec<_>) = live
        .held
        .iter()
        .partition(|h| h.shares >= MIN_ORDER_SHARES || h.offered.is_some());
    let mut lines = Vec::new();
    if !held.is_empty() {
        lines.push(table_head(
            "HOLDING",
            &["COST", "OFFERED", "IF SOLD"],
            width,
        ));
    }
    for h in held {
        let mut name = format!("{} {}", count(h.shares), truncate(&h.outcome, 12));
        let sale = match s.exits.get(&h.token_id) {
            Some(Some(fill)) => {
                let pnl = fill.price * fill.size - fill.fee - h.cost * fill.size;
                if fill.size < h.shares - crate::engine::ledger::SOLD_OUT_SHARES {
                    name += &format!(" (bids for {})", count(fill.size));
                }
                (signed_usd(pnl), fg(pnl_color(pnl)))
            }
            Some(None) => ("no bids".to_string(), warn),
            None => ("…".to_string(), quiet),
        };
        let offered = match h.offered {
            Some(price) => (format!("{price:.3}"), text),
            None => ("no".to_string(), warn),
        };
        lines.push(table_row(
            (format!("{name}  {}", h.question), text),
            &[(format!("{:.3}", h.cost), quiet), offered, sale],
            width,
        ));
    }
    if !left.is_empty() {
        lines.push(Line::from(Span::styled(
            format!(
                "  + {} leftover{} too small to sell",
                left.len(),
                if left.len() == 1 { "" } else { "s" }
            ),
            fg(theme::VERY_DIM),
        )));
    }
    lines
}

/// Where the current rate takes a UTC day that is short of the floor.
enum Course {
    Passes(DateTime<Utc>),
    /// What it comes to by the end of the day, and the daily rate it takes.
    Short {
        ends_at: f64,
        needs: f64,
    },
    /// Nothing is known to be earning; the daily rate it takes.
    Unknown {
        needs: f64,
    },
}

fn course(earned: f64, rate: Option<f64>, now: DateTime<Utc>) -> Course {
    let left = (end_of(now.date_naive()) - now).num_seconds() as f64 / 86_400.0;
    let left = left.max(1.0 / 86_400.0);
    let missing = PAYOUT_FLOOR_USD - earned;
    let needs = missing / left;
    match rate {
        Some(rate) if rate >= needs => {
            Course::Passes(now + Duration::seconds((missing / rate * 86_400.0) as i64))
        }
        Some(rate) => Course::Short {
            ends_at: earned + rate * left,
            needs,
        },
        None => Course::Unknown { needs },
    }
}

/// Whether today gets paid, in a few words for the account strip. Green only
/// once the exchange's count has passed the floor: until then nothing is
/// earned.
pub(in crate::tui) fn outlook(
    (earned, counted): (f64, bool),
    live: &LiveRewards,
    running: bool,
    now: DateTime<Utc>,
) -> (String, ratatui::style::Color) {
    if earned >= PAYOUT_FLOOR_USD {
        let by = clock(end_of(now.date_naive()), now);
        return match counted {
            true => (format!("paid after {by}"), theme::GREEN),
            false => (format!("likely paid after {by}"), theme::TEXT),
        };
    }
    match course(earned, rate_of(live, running), now) {
        Course::Passes(at) => (format!("passes {}", clock(at, now)), theme::TEXT),
        Course::Short { ends_at, .. } => (format!("falls short: ${ends_at:.2}"), theme::YELLOW),
        Course::Unknown { .. } => ("not earning".to_string(), theme::YELLOW),
    }
}

/// Whether today gets paid: what it has earned against the payout floor, and
/// where the current rate takes it by the end of the UTC day.
fn today_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    width: usize,
) -> Vec<Line<'static>> {
    let (good, text, quiet) = (fg(theme::GREEN), fg(theme::TEXT), fg(theme::DIM));
    let today = s.earned_on(now.date_naive(), r.live_today);
    let ((earned, counted), floor) = (today, PAYOUT_FLOOR_USD);
    if earned >= floor {
        let (paid, _) = outlook(today, live, s.running, now);
        let color = if counted { good } else { text };
        let mut parts = vec![(earned_usd(today), color), (paid, text)];
        match r.day_target {
            Some(target) if earned >= target => {
                parts.push((format!("at its ${target:.2} target"), quiet))
            }
            Some(target) => parts.push((format!("stops at ${target:.2}"), quiet)),
            None => {}
        }
        return line("Today", parts, width);
    }
    let mut parts = vec![(format!("{} of ${floor:.2}", earned_usd(today)), text)];
    parts.extend(toward_floor(earned, rate(live, s), now));
    line("Today", parts, width)
}

/// Where `rate` USD a day takes a day short of the payout floor.
pub(super) fn toward_floor(
    earned: f64,
    rate: Option<f64>,
    now: DateTime<Utc>,
) -> Vec<(String, Style)> {
    let (warn, quiet) = (fg(theme::YELLOW), fg(theme::DIM));
    let floor = PAYOUT_FLOOR_USD;
    let by = clock(end_of(now.date_naive()), now);
    match course(earned, rate, now) {
        Course::Passes(at) => {
            let at = clock(at, now);
            let part = format!("on course: passes ${floor:.2} at {at} at this rate");
            vec![(part, fg(theme::CYAN))]
        }
        Course::Short { ends_at, needs } => {
            let part = format!("falls short: ${ends_at:.2} by {by} at this rate");
            vec![(part, warn), (format!("needs ${needs:.2}/day"), quiet)]
        }
        Course::Unknown { needs } => {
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

/// A row per UTC day, today first, with a bar that shows whether it got to
/// the payout floor, and the total since the first live day.
fn day_lines(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
    past: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let (text, quiet, faint) = (fg(theme::TEXT), fg(theme::DIM), fg(theme::VERY_DIM));
    let today = now.date_naive();
    let earned = |day: &RewardDay| {
        let is_today = day.day == today;
        s.earned_on(
            day.day,
            if is_today {
                r.live_today
            } else {
                day.estimated
            },
        )
    };
    let shown = || live.days.iter().take(past + 1);

    let bar_w = width.saturating_sub(2 + DAY_COLS + 1);
    let bar_w = if bar_w >= MIN_BAR_W { bar_w } else { 0 };
    let scale = shown()
        .map(|d| earned(d).0)
        .fold(2.0 * PAYOUT_FLOOR_USD, f64::max);
    let floor_at = (PAYOUT_FLOOR_USD / scale * bar_w as f64) as usize;
    let bars = |usd: f64, style: Style| -> Vec<Span<'static>> {
        if bar_w == 0 {
            return Vec::new();
        }
        let filled = ((usd / scale * bar_w as f64).round() as usize).min(bar_w);
        // Rounding must not carry a day over a floor it missed, or short of
        // one it reached.
        let filled = if usd < PAYOUT_FLOOR_USD {
            filled.min(floor_at)
        } else {
            filled.max(floor_at + 1).min(bar_w)
        };
        let mut spans = vec![Span::styled("▇".repeat(filled), style)];
        if filled <= floor_at {
            spans.push(Span::raw(" ".repeat(floor_at - filled)));
            spans.push(Span::styled("│", quiet));
            spans.push(Span::raw(" ".repeat(bar_w - floor_at - 1)));
        } else {
            spans.push(Span::raw(" ".repeat(bar_w - filled)));
        }
        spans
    };
    let row = |head: [(String, Style); 3], bar: Vec<Span<'static>>, tail: [(String, Style); 3]| {
        let [day, up, earned] = head;
        let [paid, fills, net] = tail;
        let mut spans = vec![
            Span::raw("  "),
            Span::styled(format!("{:<7}", day.0), day.1),
            Span::styled(format!("{:>5}", up.0), up.1),
            Span::styled(format!("{:>8}  ", earned.0), earned.1),
        ];
        spans.extend(bar);
        spans.push(Span::styled(format!("{:>11}", paid.0), paid.1));
        spans.push(Span::styled(format!("{:>7}", fills.0), fills.1));
        spans.push(Span::styled(format!("{:>8}", net.0), net.1));
        Line::from(spans)
    };
    let dash = || ("—".to_string(), quiet);

    let floor_label = format!("${PAYOUT_FLOOR_USD:.0}");
    let axis = match bar_w {
        0 => Vec::new(),
        w => vec![Span::styled(
            format!("{:<w$}", format!("{:>1$}", floor_label, floor_at + 1)),
            quiet,
        )],
    };
    let name = |s: &str| (s.to_string(), quiet);
    let mut lines = vec![row(
        [name("DAY"), name("UP"), name("EARNED")],
        axis,
        [name("PAID"), name("FILLS"), name("NET")],
    )];

    for day in shown() {
        let (usd, counted) = earned(day);
        let is_today = day.day == today;
        let (paid, reward) = if is_today {
            (dash(), None)
        } else {
            match paid_for(day.day, usd, s.rewards_paid.as_ref()) {
                Paid::Usd(v) => ((format!("${v:.2}"), fg(theme::GREEN)), Some(v)),
                Paid::Nothing => (dash(), Some(0.0)),
                Paid::Forfeited => ((format!("under {floor_label}"), quiet), Some(0.0)),
                Paid::Due => (("due".to_string(), fg(theme::YELLOW)), None),
                Paid::Missing => (("not paid".to_string(), fg(theme::RED)), Some(0.0)),
                Paid::Unknown => (unread(s), None),
            }
        };
        let label = match is_today {
            true => ("today".to_string(), text.add_modifier(Modifier::BOLD)),
            false => (day.day.format("%a %d").to_string(), text),
        };
        let up = if day.quoted < 0.5 {
            theme::YELLOW
        } else {
            theme::DIM
        };
        // A payout is what the day earned, whatever was estimated.
        let passed = usd >= PAYOUT_FLOOR_USD || reward.is_some_and(|v| v > 0.0);
        // Nobody but the exchange can say that today will be paid.
        let sure = counted || !is_today;
        let bar_usd = if passed {
            usd.max(PAYOUT_FLOOR_USD)
        } else {
            usd
        };
        let color = match (passed, is_today) {
            (true, _) if sure => theme::GREEN,
            (_, true) => theme::CYAN,
            _ => theme::VERY_DIM,
        };
        lines.push(row(
            [
                label,
                (format!("{:.0}%", 100.0 * day.quoted), fg(up)),
                (earned_usd((usd, counted)), text),
            ],
            bars(bar_usd, fg(color)),
            [
                paid,
                (
                    day.fills.to_string(),
                    if day.fills > 0 { text } else { faint },
                ),
                reward.map_or_else(dash, |v| signed(v + day.pnl)),
            ],
        ));
    }
    lines.push(total_line(r, live, s));
    lines
}

/// "+2.00", "-0.40" or "0.00", in its color. A loss of nothing is not a loss.
pub(super) fn signed(v: f64) -> (String, Style) {
    if v.abs() < 0.005 {
        return ("0.00".to_string(), fg(theme::DIM));
    }
    (format!("{v:+.2}"), fg(pnl_color(v)))
}

/// In place of payouts not read yet, or not readable.
fn unread(s: &StrategiesState) -> (String, Style) {
    if s.rewards_paid_failed {
        ("unread".to_string(), fg(theme::YELLOW))
    } else {
        ("…".to_string(), fg(theme::DIM))
    }
}

/// What it all came to: rewards paid, what the fills cost, and the two
/// together.
fn total_line(r: &StrategyReport, live: &LiveRewards, s: &StrategiesState) -> Line<'static> {
    let since = r.live_since.as_deref().and_then(|d| d.parse().ok());
    let label = since.map_or("Total".to_string(), |day: NaiveDate| {
        format!("Since {}", day.format("%-d %b"))
    });
    let bold = |(text, style): (String, Style)| Span::styled(text, style.bold());
    let paid = paid_since(r, s).map_or_else(|| unread(s), |(sum, _)| signed(sum));
    let net = net(r, live, s).map_or(("—".to_string(), fg(theme::DIM)), signed);
    let fills = signed(live.pnl);
    Line::from(vec![
        Span::raw("  "),
        bold((label, fg(theme::TEXT))),
        dim("   rewards paid "),
        Span::styled(paid.0, paid.1),
        dim("   fills "),
        Span::styled(fills.0, fills.1),
        dim("   net "),
        bold(net),
    ])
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
    let mut parts = vec![(
        format!("{} each on average", signed_usd(each)),
        fg(pnl_color(each)),
    )];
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

/// How much of the strategy's total limit is taken.
fn limit_line(r: &StrategyReport, live: &LiveRewards, width: usize) -> Line<'static> {
    let taken = taken(live);
    let mut spans = vec![
        Span::raw("  "),
        dim("Limit   "),
        Span::styled(format!("${taken:.2}"), fg(theme::TEXT)),
    ];
    match &r.risk {
        Some(risk) => {
            let limit = risk.max_total_exposure_usd;
            spans.push(dim(format!(" of ${limit:.2} used  ")));
            if width >= 60 && limit > 0.0 {
                spans.extend(bar(taken / limit, 20, theme::CYAN));
            }
        }
        None => spans.push(dim(" taken")),
    }
    Line::from(spans)
}

/// The money in its quotes and in the shares it holds.
fn taken(live: &LiveRewards) -> f64 {
    live.committed + live.held.iter().map(|h| h.shares * h.cost).sum::<f64>()
}

/// Its entry in the list of strategies: what it is doing, and what rewards
/// paid and closed fills come to (`None` until the payouts are read).
pub(super) fn entry(
    r: &StrategyReport,
    live: &LiveRewards,
    s: &StrategiesState,
    now: DateTime<Utc>,
) -> (Vec<Span<'static>>, Option<f64>) {
    let (doing, color) = match (live.quoting.len(), live.held.len()) {
        _ if !s.running => ("stopped".to_string(), theme::YELLOW),
        (0, 0) if at_target(r, s, now) => ("done for today".to_string(), theme::GREEN),
        (0, 0) => ("idle".to_string(), theme::YELLOW),
        (0, held) => (format!("holding {held}"), theme::YELLOW),
        (n, _) => (format!("quoting {n}"), theme::GREEN),
    };
    let mut spans = vec![Span::styled(doing, fg(color))];
    if let Some(usd) = rate(live, s) {
        spans.push(dim(format!(" · ${usd:.2}/day")));
    }
    (spans, net(r, live, s))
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
            rewards_counted: live.days.iter().map(|d| (d.day, d.estimated)).collect(),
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
        let lines = panel(r, live, s, now(), width, height);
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
        assert_eq!(panel[0], "  pilot   LIVE   quoting 2 markets · $1.96/day");
        // $0.87 more at $1.96 a day is 10h 39m.
        let passes = local("2026-12-17T17:09:11Z");
        assert_eq!(
            panel[1],
            format!("  Today   $0.13 of $1.00 · on course: passes $1.00 at {passes} at this rate")
        );
        // Best paid first, names cut in the middle, the share of the pool
        // without the formula's.
        let at = panel.iter().position(|r| r.contains("QUOTING")).unwrap();
        let cells = |row: &str| -> Vec<String> {
            let cells = row.split("  ").map(str::trim);
            cells
                .filter(|c| !c.is_empty())
                .map(str::to_string)
                .collect()
        };
        assert_eq!(cells(&panel[at]), ["QUOTING", "PER DAY", "SHARE", "POOL"]);
        let dune = cells(&panel[at + 1]);
        assert!(dune[0].starts_with("Dune: Part") && dune[0].ends_with("31, 2027?"));
        assert_eq!(dune[1..], ["$1.12", "4.0%", "$28"]);
        assert_eq!(
            cells(&panel[at + 2]),
            ["Highest-scoring RB?", "$0.84", "2.1%", "$40"]
        );
        let fills = row(&panel, "Fills");
        assert!(
            fills.contains("-$2.20 each on average · a paid day brings $1.09"),
            "{fills}"
        );
        assert!(row(&panel, "Limit").contains("$38.60 of $50.00 used"));
    }

    #[test]
    fn today_is_held_against_the_payout_floor() {
        let midnight = local("2026-12-18T00:00:00Z");
        let cases = [
            (
                0.13,
                Some(0.5),
                format!(
                    "$0.13 of $1.00 · falls short: $0.49 by {midnight} at this rate · needs \
                     $1.19/day"
                ),
            ),
            (
                0.13,
                None,
                format!("$0.13 of $1.00 · needs $1.19/day to pass $1.00 by {midnight}"),
            ),
            (
                1.04,
                Some(0.5),
                format!("$1.04 · paid after {midnight} · stops at $1.60"),
            ),
            (
                1.61,
                None,
                format!("$1.61 · paid after {midnight} · at its $1.60 target"),
            ),
        ];
        for (earned, rate, expected) in cases {
            let (r, mut live, mut s) = pilot();
            s.rewards_counted.insert(now().date_naive(), earned);
            live.quoting = vec![quoted("A?", rate, "estimate: 1% of a $50/day pool")];
            let panel = rows(&(r, live, s), 140, 30);
            assert_eq!(row(&panel, "Today"), format!("  Today   {expected}"));
        }
    }

    /// The exchange pays on its own count, which the strategy's estimate can
    /// miss by a quarter either way.
    #[test]
    fn a_day_is_what_the_exchange_counted_and_an_estimate_says_so() {
        let midnight = local("2026-12-18T00:00:00Z");
        let (mut r, mut live, mut s) = pilot();
        r.live_today = 0.83;
        live.days[2].estimated = 0.91;
        s.rewards_counted = [("2026-12-17", 1.09), ("2026-12-15", 1.02)]
            .map(|(day, usd)| (date(day), usd))
            .into();
        let mut shown = (r, live, s);
        let panel = rows(&shown, 74, 30);
        assert_eq!(
            row(&panel, "Today"),
            format!("  Today   $1.09 · paid after {midnight} · stops at $1.60")
        );
        assert!(row(&panel, "today").contains(" $1.09 "), "{panel:#?}");
        // Counted past the floor, a day without a payout is not forfeited.
        let tue = row(&panel, "Tue 15");
        assert!(tue.contains(" $1.02 ") && tue.contains("not paid"), "{tue}");
        // No count for this one, and none needed for a day without quotes.
        assert_eq!(earned_usd((0.0, false)), "$0.00");
        assert!(row(&panel, "Mon 14").contains("~$0.96"), "{panel:#?}");

        shown.2.rewards_counted.clear();
        let panel = rows(&shown, 74, 30);
        assert!(row(&panel, "Today").contains("~$0.83 of $1.00"));
        assert!(row(&panel, "today").contains("~$0.83"), "{panel:#?}");
        // An estimate past the floor promises nothing.
        shown.0.live_today = 1.04;
        let panel = rows(&shown, 74, 30);
        assert!(row(&panel, "Today").contains(&format!("~$1.04 · likely paid after {midnight}")));
        let lines = panel_lines(&shown);
        let today = lines
            .iter()
            .find(|l| l.to_string().contains("  today "))
            .unwrap();
        assert!(today.spans.iter().all(|s| s.style.fg != Some(theme::GREEN)));
    }

    fn panel_lines(
        (r, live, s): &(StrategyReport, LiveRewards, StrategiesState),
    ) -> Vec<Line<'static>> {
        panel(r, live, s, now(), 113, 30)
    }

    #[test]
    fn a_bar_reaches_the_floor_only_when_the_day_did() {
        // Column of the floor's mark, and the bar's length, for a day.
        let bar = |usd: f64, width| {
            let (r, mut live, mut s) = pilot();
            live.days[1].estimated = usd;
            s.rewards_counted.clear();
            s.rewards_paid = paid(&[], "2026-12-17T06:29:00Z");
            let panel = rows(&(r, live, s), width, 30);
            let mark = row(&panel, "DAY").find("$1").unwrap() + 1;
            let day = row(&panel, "Wed 16").to_string();
            let start = 2 + 7 + 5 + 8 + 2;
            let filled = day.chars().filter(|c| *c == '▇').count();
            (start + filled, mark, day)
        };
        for width in [66, 74, 113] {
            for usd in [0.96, 0.999] {
                let (end, mark, day) = bar(usd, width);
                assert!(end <= mark, "{width} {usd}: {day}");
                assert!(day.contains('│'), "{day}");
            }
            for usd in [1.0, 1.01, 3.0] {
                let (end, mark, day) = bar(usd, width);
                assert!(end > mark, "{width} {usd}: {day}");
                assert!(!day.contains('│'), "{day}");
            }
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
        assert!(
            panel[0].ends_with("quoting 1 market · no share of a pool reported"),
            "{}",
            panel[0]
        );
        let cells: Vec<&str> = row(&panel, "A?").split_whitespace().collect();
        assert_eq!(cells, ["A?", "—", "—", "—"]);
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
            (0.97, None, in_time, "under $1", "-0.40"),
            (1.04, None, in_time, "due", "—"),
            (1.04, None, later, "not paid", "-0.40"),
            (0.0, None, later, "—", "-0.40"),
        ] {
            let (r, mut live, mut s) = pilot();
            live.days[1].estimated = estimated;
            s.rewards_counted.clear();
            let payouts: Vec<_> = payout.iter().map(|usd| ("2026-12-16", *usd)).collect();
            s.rewards_paid = paid(&payouts, read_at);
            let panel = rows(&(r, live, s), 74, 30);
            let day = tail(row(&panel, "Wed 16"));
            assert_eq!(
                day,
                [paid_cell, "1", net],
                "{estimated} {payout:?} {read_at}"
            );
        }
    }

    /// The cells right of a day's bar: PAID, FILLS and NET.
    fn tail(row: &str) -> Vec<String> {
        let chars: Vec<char> = row.chars().collect();
        let tail: String = chars[chars.len() - 26..].iter().collect();
        let cells = tail.split("  ").map(str::trim);
        cells
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn payouts_not_read_are_not_taken_for_none() {
        for (failed, cell) in [(false, "…"), (true, "unread")] {
            let (r, live, mut s) = pilot();
            s.rewards_paid = None;
            s.rewards_paid_failed = failed;
            let panel = rows(&(r, live, s), 74, 30);
            assert_eq!(tail(row(&panel, "Wed 16")), [cell, "1", "—"]);
            // Under the floor there is nothing to wait for.
            assert!(row(&panel, "Tue 15").contains("under $1"), "{panel:#?}");
            assert_eq!(
                row(&panel, "Since"),
                format!("  Since 13 Dec   rewards paid {cell}   fills -4.40   net —")
            );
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
        let shown = (r, live, s);
        // Too narrow for bars, the figures still line up.
        let panel = rows(&shown, 62, 30);
        let head = panel.iter().position(|r| r.contains("EARNED")).unwrap();
        let days = &panel[head..];
        assert_eq!(
            days[..7],
            [
                "  DAY       UP  EARNED         PAID  FILLS     NET",
                "  today    63%   $0.13            —      0       —",
                "  Wed 16   85%   $1.04        $1.09      1   +0.69",
                "  Tue 15   85%   $0.33     under $1      1   -4.00",
                "  Mon 14   85%   $0.96     under $1      0    0.00",
                "  Sun 13   85%   $0.82     under $1      0    0.00",
                "  Since 13 Dec   rewards paid +1.09   fills -4.40   net -3.31",
            ]
        );
        // With room for bars every row is as long as the head.
        let panel = rows(&shown, 113, 30);
        let long = |start| row(&panel, start).chars().count();
        for day in ["today", "Wed 16", "Sun 13"] {
            assert_eq!(long(day), long("DAY"), "{panel:#?}");
        }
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
                format!("  pilot   LIVE   quoting nothing since {since}")
            );
            assert_eq!(panel[1], format!("  Why     {expected}"));
        }
        // Done for the day is done, whatever was said before.
        let (r, mut live, mut s) = pilot();
        live.quoting.clear();
        live.note = Some(reason(early, left, None));
        s.rewards_counted.insert(now().date_naive(), 1.62);
        let midnight = local("2026-12-18T00:00:00Z");
        assert_eq!(
            rows(&(r, live, s), 140, 30)[1],
            format!("  Why     done for the UTC day · starts again at {midnight}")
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
            row(&rows(&shown, 74, 30), "refused"),
            format!("  refused at {at}  over the cap · Lutnick out?")
        );
        shown.1.refused = refused("2026-12-17T05:20:00Z");
        assert!(!rows(&shown, 74, 30).iter().any(|r| r.contains("refused")));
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
                "  pilot   LIVE   engine not running · its quotes end by {}",
                local("2026-12-17T07:22:11Z")
            )
        );
        // Quotes nobody renews are no rate to reach the floor at.
        let today = row(&panel, "Today");
        assert!(today.contains("needs $1.19/day to pass $1.00"), "{today}");

        stopped.1.quoting.clear();
        assert_eq!(
            rows(&stopped, 100, 30)[0],
            "  pilot   LIVE   engine not running"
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
        for (shares, offered, exit, name, cells) in [
            (
                20.0,
                Some(0.14),
                None,
                "20 Yes  Dune?",
                ["0.140", "0.140", "…"],
            ),
            (
                20.0,
                Some(0.145),
                fill(0.12, 20.0, 0.1),
                "20 Yes  Dune?",
                ["0.140", "0.145", "-$0.50"],
            ),
            (
                12.5,
                None,
                fill(0.16, 10.0, 0.0),
                "12.5 Yes (bids for 10)  Dune?",
                ["0.140", "no", "+$0.20"],
            ),
            (
                20.0,
                None,
                Some(None),
                "20 Yes  Dune?",
                ["0.140", "no", "no bids"],
            ),
        ] {
            let (r, mut live, mut s) = pilot();
            live.held = vec![held(shares, offered)];
            s.exits = exit.map(|e| ("t".to_string(), e)).into_iter().collect();
            let panel = rows(&(r, live, s), 100, 30);
            let at = panel.iter().position(|r| r.contains("HOLDING")).unwrap();
            let shown = panel[at + 1].trim();
            let rest = shown
                .strip_prefix(name)
                .unwrap_or_else(|| panic!("{shown}"));
            let found: Vec<&str> = rest
                .split("  ")
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .collect();
            assert_eq!(found, cells);
            let taken = format!("${:.2} of $50.00", 38.6 + shares * 0.14);
            assert!(row(&panel, "Limit").contains(&taken), "{panel:#?}");
        }

        // What is left of a sale can't be sold: no row, and no warning that
        // it is not offered.
        let (r, mut live, s) = pilot();
        live.held = vec![held(0.4, None), held(4.99, None)];
        let panel = rows(&(r, live, s), 100, 30);
        assert!(!panel.iter().any(|r| r.contains("HOLDING")), "{panel:#?}");
        row(&panel, "+ 2 leftovers too small to sell");
    }

    #[test]
    fn a_short_pane_keeps_the_answers_and_the_latest_days() {
        for height in 8..40 {
            let panel = rows(&pilot(), 74, height);
            assert!(panel.len() <= height, "{height}: {panel:#?}");
            row(&panel, "pilot");
            row(&panel, "Today");
            row(&panel, "today");
            row(&panel, "Since 13 Dec");
            let past = ["Wed 16", "Tue 15", "Mon 14", "Sun 13"];
            let shown = |day: &&&str| panel.iter().any(|r| r.contains(**day));
            let days = past.iter().filter(shown).count();
            assert!(days >= (height - 8).min(3), "{height}: {panel:#?}");
            // All that explains the answers, or none of it.
            let has = |start: &str| panel.iter().any(|r| r.trim_start().starts_with(start));
            assert_eq!(has("Fills"), has("Limit"), "{height}: {panel:#?}");
            assert!(has("Limit") || height < 15, "{height}: {panel:#?}");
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
        assert_eq!(panel[0], "  pilot   LIVE   quoting nothing");
        assert_eq!(panel[1], "  Why     it has not said why yet");
        assert_eq!(
            row(&panel, "Total"),
            "  Total   rewards paid 0.00   fills 0.00   net 0.00"
        );
        assert!(!panel.iter().any(|row| row.contains("Fills")), "{panel:#?}");
    }
}
