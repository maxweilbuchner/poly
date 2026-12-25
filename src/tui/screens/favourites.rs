//! What the Strategies tab shows of a `favourites` strategy: whether its
//! wins beat the prices it pays, the games it buys next, and how each game
//! it bet on ended.

use chrono::{DateTime, Duration, Local, Utc};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

use super::live_rewards::{fg, signed};
use super::strategies::{
    dim, heading, labelled, latest_line, latest_rows, limits_parts, pnl_color, verdict_part,
    verdict_style, VALUE_COL,
};
use super::util::truncate;
use crate::engine::broker::FALLBACK_FEE_RATE;
use crate::engine::ledger::Game;
use crate::engine::stats::{Verdict, MIN_RESOLVED};
use crate::engine::strategy::Upcoming;
use crate::engine::{Mode, StrategyReport};
use crate::tui::theme;

/// Coming games listed at most, and in a short pane.
const COMING_ROWS: usize = 6;
const COMING_ROWS_SHORT: usize = 2;
/// Results a pane shows before anything else gives way to them.
const MIN_RESULTS: usize = 5;
/// Orders that bought nothing are listed for this long.
const MISSED_DAYS: i64 = 7;
/// Fewer closed games say nothing about luck.
const MIN_FOR_LUCK: usize = 5;
/// Cells of a bar, and the column it starts at.
const BAR_W: usize = 18;
const BAR_COL: usize = VALUE_COL + 48;
/// From these widths the tables have room for what a game would bring and
/// for the running total, and for the price at kick-off.
const FULL_FROM: usize = 76;
const KICKOFF_FROM: usize = 66;
const DATE_W: usize = 10;

/// The panel, in `width` columns and at most `height` rows.
pub(super) fn panel(
    r: &StrategyReport,
    now: DateTime<Utc>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    // What explains the answers gives way until the results have room.
    for short in 0..=3 {
        lines = head(r, now, width, short);
        if height >= lines.len() + 2 + MIN_RESULTS.min(r.games.len()) {
            break;
        }
    }
    let apart = !lines.is_empty() && height > lines.len() + 2;
    if apart {
        lines.push(Line::from(""));
    }
    let limits = labelled("Limits", &limits_parts(r), width, |_| fg(theme::VERY_DIM));
    let missed = missed_lines(r, now, width);
    let room = height.saturating_sub(lines.len());
    let results = 1 + r.games.len().max(1);
    let mut tail = Vec::new();
    for section in [missed, limits] {
        if !section.is_empty()
            && room >= results.min(1 + MIN_RESULTS) + tail.len() + 1 + section.len()
        {
            tail.push(Line::from(""));
            tail.extend(section);
        }
    }
    lines.extend(result_lines(r, now, width, room - tail.len()));
    lines.extend(tail);
    lines.truncate(height);
    lines
}

/// Everything above the results. `short` says how much has to go: the later
/// coming games, then the blank lines, then what explains the record.
fn head(r: &StrategyReport, now: DateTime<Utc>, width: usize, short: usize) -> Vec<Line<'static>> {
    let book = book(r, r.mode);
    let won = wins(&book);
    let mut lines = vec![heading(
        r,
        match book.is_empty() {
            true => vec![("no game closed yet".to_string(), fg(theme::DIM))],
            false => {
                let pnl: f64 = book.iter().filter_map(|g| g.pnl).sum();
                vec![
                    (format!("{won} of {} won", book.len()), fg(theme::TEXT)),
                    (usd(pnl), fg(pnl_color(pnl))),
                ]
            }
        },
        width,
    )];
    lines.extend(next_line(r, now, width));
    let gap = |lines: &mut Vec<Line>| {
        if short < 2 {
            lines.push(Line::from(""));
        }
    };
    gap(&mut lines);
    lines.extend(record_lines(r, &book, width, short >= 3));
    let coming = coming_lines(
        r,
        now,
        width,
        if short > 0 {
            COMING_ROWS_SHORT
        } else {
            COMING_ROWS
        },
    );
    if !coming.is_empty() {
        gap(&mut lines);
        lines.extend(coming);
    }
    lines
}

/// The closed bets made with the money `mode` trades: real, or on paper.
fn book(r: &StrategyReport, mode: Mode) -> Vec<&Game> {
    let live = mode == Mode::Live;
    let closed = r.games.iter().filter(|g| g.pnl.is_some());
    closed.filter(|g| is_live(g) == live).collect()
}

fn is_live(g: &Game) -> bool {
    g.mode == Mode::Live.as_str()
}

fn wins(games: &[&Game]) -> usize {
    games.iter().filter(|g| g.pnl > Some(0.0)).count()
}

/// "0.83", and "0.825" where a price lies between two cents.
fn price(p: f64) -> String {
    let text = format!("{p:.3}");
    text.strip_suffix('0').unwrap_or(&text).to_string()
}

/// "+$1.05", "-$5.13".
fn usd(v: f64) -> String {
    format!("{}${:.2}", if v < 0.0 { "-" } else { "+" }, v.abs())
}

fn local(ts: i64) -> DateTime<Local> {
    DateTime::from_timestamp(ts, 0)
        .unwrap_or_default()
        .with_timezone(&Local)
}

fn date(ts: i64) -> String {
    local(ts).format("%a %-d %b").to_string()
}

/// When it buys next, whom, and at what price.
fn next_line(r: &StrategyReport, now: DateTime<Utc>, width: usize) -> Vec<Line<'static>> {
    let next = match r.upcoming.iter().find(|u| u.skip.is_none()) {
        Some(u) => {
            let at = match u.acts_at <= now.timestamp() {
                true => "now".to_string(),
                false => local(u.acts_at).format("%a %H:%M").to_string(),
            };
            let price = u.price.map_or(String::new(), |p| format!(" at {p:.2}"));
            vec![at, format!("{}{price}", u.pick)]
        }
        None if r.upcoming.is_empty() => vec!["no coming game known".to_string()],
        None => vec!["none of the coming games is in its price band".to_string()],
    };
    let color = match r.upcoming.iter().any(|u| u.skip.is_none()) {
        true => theme::TEXT,
        false => theme::DIM,
    };
    labelled("Next", &next, width, |_| fg(color))
}

/// How likely `won` wins or more are when each bet wins as often as its
/// price says, and how likely that many or fewer.
fn luck(chances: &[f64], won: usize) -> (f64, f64) {
    // The chance of each number of wins, one bet at a time.
    let mut dist = vec![1.0];
    for p in chances {
        let mut next = vec![0.0; dist.len() + 1];
        for (n, d) in dist.iter().enumerate() {
            next[n] += d * (1.0 - p);
            next[n + 1] += d * p;
        }
        dist = next;
    }
    (dist[won..].iter().sum(), dist[..=won].iter().sum())
}

/// Whether the record beats the prices paid.
fn record_lines(
    r: &StrategyReport,
    book: &[&Game],
    width: usize,
    short: bool,
) -> Vec<Line<'static>> {
    let (text, quiet) = (fg(theme::TEXT), fg(theme::DIM));
    let mut lines = vec![Line::from(vec![Span::raw("  "), dim("IS IT WORKING?")])];
    let (n, won) = (book.len(), wins(book));
    // A share bought at 0.83, fee included, has to win 83 times in 100.
    let chances: Vec<f64> = book.iter().map(|g| g.cost / g.size).collect();
    let needed: f64 = chances.iter().sum();
    if n > 0 {
        let parts = [
            format!("{won} of {n}"),
            format!("the prices paid need {needed:.1}"),
        ];
        let color = if won as f64 >= needed {
            theme::GREEN
        } else {
            theme::RED
        };
        let mut wins = labelled("Wins", &parts, width, |_| text);
        add_bar(
            &mut wins,
            width,
            won as f64 / n as f64,
            color,
            Some(needed / n as f64),
        );
        lines.extend(wins);
    }
    if n >= MIN_FOR_LUCK && !short {
        let (up, down) = luck(&chances, won);
        let (chance, how) = if won as f64 >= needed {
            (up, "good")
        } else {
            (down, "bad")
        };
        let said = match chance {
            c if c > 1.0 / 3.0 => "nothing out of the ordinary at fair prices".to_string(),
            c if c < 0.01 => format!("at fair prices, a run this {how} is rarer than 1 in 100"),
            c => format!(
                "at fair prices, a run this {how} happens 1 time in {:.0}",
                1.0 / c
            ),
        };
        lines.extend(labelled("Luck", &[said], width, |_| text));
    }
    let mean = |won: bool| {
        let of: Vec<f64> = book
            .iter()
            .filter_map(|g| g.pnl)
            .filter(|v| (*v > 0.0) == won)
            .collect();
        (!of.is_empty()).then(|| of.iter().sum::<f64>() / of.len() as f64)
    };
    if let (Some(win), Some(loss), false) = (mean(true), mean(false), short) {
        let parts = [
            format!("a win brings ${win:.2}, a loss costs ${:.2}", -loss),
            format!("one loss undoes {:.1} wins", -loss / win),
        ];
        lines.extend(labelled("Payoff", &parts, width, |_| text));
    }
    let moves: Vec<f64> = book
        .iter()
        .filter_map(|g| Some(g.at_kickoff? - g.price))
        .collect();
    if !moves.is_empty() && !short {
        let cents = 100.0 * moves.iter().sum::<f64>() / moves.len() as f64;
        let moved = match cents {
            c if c >= 0.05 => format!("price {c:.1}¢ above what it paid"),
            c if c <= -0.05 => format!("price {:.1}¢ below what it paid", -c),
            _ => "price level with what it paid".to_string(),
        };
        let games = if moves.len() == 1 { "game" } else { "games" };
        let parts = [moved, format!("mean of {} {games}", moves.len())];
        lines.extend(labelled("Kickoff", &parts, width, |i| {
            if i == 0 {
                text
            } else {
                quiet
            }
        }));
    }
    let stats = if r.mode == Mode::Live {
        &r.live
    } else {
        &r.stats
    };
    let mut verdict = labelled("Verdict", &[verdict_part(stats)], width, |_| {
        verdict_style(stats.verdict)
    });
    if stats.verdict == Verdict::TooShort {
        let share = stats.resolved as f64 / MIN_RESOLVED as f64;
        add_bar(&mut verdict, width, share, theme::CYAN, None);
    }
    lines.extend(verdict);
    let (name, other) = match r.mode {
        Mode::Live => ("Paper", self::book(r, Mode::Paper)),
        _ => ("Live", self::book(r, Mode::Live)),
    };
    if !other.is_empty() && !short {
        let pnl: f64 = other.iter().filter_map(|g| g.pnl).sum();
        let parts = [format!("{} of {} won", wins(&other), other.len()), usd(pnl)];
        lines.extend(labelled(name, &parts, width, |i| {
            if i == 0 {
                text
            } else {
                fg(pnl_color(pnl))
            }
        }));
    }
    lines
}

/// Draws `share` as a bar behind a line's text, where there is room for one,
/// with a mark at `mark`.
fn add_bar(
    lines: &mut [Line<'static>],
    width: usize,
    share: f64,
    color: ratatui::style::Color,
    mark: Option<f64>,
) {
    let [line] = lines else { return };
    let used = line.width();
    if used + 2 > BAR_COL || width < BAR_COL + BAR_W {
        return;
    }
    line.push_span(Span::raw(" ".repeat(BAR_COL - used)));
    let cell = |share: f64| (share.clamp(0.0, 1.0) * BAR_W as f64).round() as usize;
    let (filled, mark) = (cell(share), mark.map(|m| cell(m).min(BAR_W - 1)));
    for i in 0..BAR_W {
        line.push_span(match (mark == Some(i), i < filled) {
            (true, _) => Span::styled("│", fg(theme::TEXT)),
            (_, true) => Span::styled("━", fg(color)),
            (_, false) => Span::styled("━", fg(theme::TRACK)),
        });
    }
}

/// A table's row: a date, a name that gets what room is left, and
/// right-aligned cells of the given widths.
fn row(
    date: &str,
    name: (String, Style),
    cells: Vec<(String, usize, Style)>,
    width: usize,
) -> Line<'static> {
    let used: usize = cells.iter().map(|(_, w, _)| w).sum();
    let room = name_width(used, width);
    let mut spans = vec![
        Span::raw("  "),
        dim(format!("{date:<DATE_W$}  ")),
        Span::styled(format!("{:<room$}", truncate(&name.0, room)), name.1),
    ];
    for (text, w, style) in cells {
        spans.push(Span::styled(format!("{text:>w$}"), style));
    }
    Line::from(spans)
}

/// A name's columns beside `cells` columns: no wider than names get, so that
/// the figures stay near them.
fn name_width(cells: usize, width: usize) -> usize {
    width
        .saturating_sub(2 + DATE_W + 2 + cells + 1)
        .clamp(8, 44)
}

/// The next games and what a win or a loss would come to.
fn coming_lines(
    r: &StrategyReport,
    now: DateTime<Utc>,
    width: usize,
    max: usize,
) -> Vec<Line<'static>> {
    if r.upcoming.is_empty() {
        return Vec::new();
    }
    let (text, quiet) = (fg(theme::TEXT), fg(theme::DIM));
    let full = width >= FULL_FROM;
    let cells = |start: &str, price: &str, won: (String, Style), lost: (String, Style)| {
        let mut cells = vec![(start.to_string(), 10, quiet), (price.to_string(), 8, text)];
        if full {
            cells.push((won.0, 9, won.1));
            cells.push((lost.0, 9, lost.1));
        }
        cells
    };
    // A list the engine has not renewed for an hour says how old it is.
    let stale = r
        .upcoming_at
        .as_deref()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .filter(|at| now.signed_duration_since(*at) > Duration::hours(1));
    let name = match stale {
        Some(at) => format!("as of {}", at.with_timezone(&Local).format("%m-%d %H:%M")),
        None => "GAME".to_string(),
    };
    let mut head = cells(
        "KICK-OFF",
        "PRICE",
        ("IF WON".into(), quiet),
        ("IF LOST".into(), quiet),
    );
    head[1].2 = quiet;
    let mut lines = vec![row("COMING UP", (name, quiet), head, width)];
    for u in r.upcoming.iter().take(max) {
        let start = local(u.start).format("%H:%M").to_string();
        let price = u.price.map_or("—".to_string(), |p| format!("{p:.2}"));
        let dash = || ("—".to_string(), quiet);
        let (won, lost) = match (outcomes(r, u), &u.skip) {
            (_, Some(_)) => (dash(), ("skips".to_string(), fg(theme::YELLOW))),
            (Some((won, lost)), None) => (signed(won), signed(lost)),
            (None, None) => (dash(), dash()),
        };
        let style = if u.skip.is_some() { quiet } else { text };
        lines.push(row(
            &date(u.start),
            (versus(&u.pick, Some(&u.game)), style),
            cells(&start, &price, won, lost),
            width,
        ));
    }
    if r.upcoming.len() > max {
        lines.push(Line::from(dim(format!(
            "  and {} more",
            r.upcoming.len() - max
        ))));
    }
    lines
}

/// What buying `u` at its last price would come to, won and lost.
fn outcomes(r: &StrategyReport, u: &Upcoming) -> Option<(f64, f64)> {
    let price = u.price.filter(|p| *p > 0.0)?;
    let size = r.risk.as_ref()?.per_order_usd / price;
    let cost = size * (price + FALLBACK_FEE_RATE * price * (1.0 - price));
    Some((size - cost, -cost))
}

/// The team bet on, first, and whom it plays: the whole of `game` when it
/// does not name the team as one side.
fn versus(team: &str, game: Option<&str>) -> String {
    let Some(game) = game else {
        return team.to_string();
    };
    match game.split_once(" vs. ") {
        Some((home, away)) if home == team => format!("{team} vs. {away}"),
        Some((home, away)) if away == team => format!("{team} at {home}"),
        _ => format!("{team} ({game})"),
    }
}

/// How each game ended, the latest first, in at most `room` rows. The total
/// is that of the money the strategy trades now.
fn result_lines(
    r: &StrategyReport,
    now: DateTime<Utc>,
    width: usize,
    room: usize,
) -> Vec<Line<'static>> {
    let (text, quiet) = (fg(theme::TEXT), fg(theme::DIM));
    let live = r.mode == Mode::Live;
    let mixed = r.games.iter().any(|g| is_live(g) != live);
    let (full, kickoff) = (width >= FULL_FROM, width >= KICKOFF_FROM);
    // Whose money, paid, at kick-off, result, P&L, total.
    let cells = |c: [(String, Style); 6]| -> Vec<(String, usize, Style)> {
        // Beside a total, that cell says whose money it was.
        let shown = [mixed && !full, true, kickoff, true, true, full];
        let widths = [6, 7, 9, 9, 8, 8];
        c.into_iter()
            .zip(widths)
            .zip(shown)
            .filter(|(_, shown)| *shown)
            .map(|(((text, style), w), _)| (text, w, style))
            .collect()
    };
    let head = ["", "PAID", "KICK-OFF", "RESULT", "P&L", "TOTAL"].map(|h| (h.to_string(), quiet));
    let mut lines = vec![row("RESULTS", ("TEAM".into(), quiet), cells(head), width)];
    if r.games.is_empty() {
        lines.push(Line::from(dim("  No game bought yet.")));
        return lines;
    }
    let mut total = 0.0;
    let mut rows: Vec<Line> = Vec::new();
    for g in &r.games {
        let own = is_live(g) == live;
        let dash = || ("—".to_string(), quiet);
        let (result, pnl) = match g.pnl {
            Some(v) if v > 0.0 => (("won".to_string(), fg(theme::GREEN)), signed(v)),
            Some(v) => (("lost".to_string(), fg(theme::RED)), signed(v)),
            None => (unsettled(g, now), dash()),
        };
        let money = match (own, is_live(g)) {
            (true, _) => (String::new(), quiet),
            (_, true) => ("LIVE".to_string(), fg(theme::YELLOW)),
            (_, false) => ("paper".to_string(), quiet),
        };
        let sum = match g.pnl {
            Some(v) if own => {
                total += v;
                signed(total)
            }
            None if own => dash(),
            _ => money.clone(),
        };
        let cells = cells([
            money,
            (price(g.price), text),
            g.at_kickoff.map_or_else(dash, |p| (price(p), quiet)),
            result,
            pnl,
            sum,
        ]);
        let name = (versus(&g.team, g.game.as_deref()), text);
        rows.push(row(&date(g.kickoff), name, cells, width));
    }
    rows.reverse();
    let room = room.saturating_sub(1);
    if rows.len() > room {
        let shown = room.saturating_sub(1);
        let more = rows.len() - shown;
        rows.truncate(shown);
        rows.push(Line::from(dim(format!("  and {more} earlier"))));
    }
    lines.extend(rows);
    lines
}

/// What a bet that has not been settled waits for.
fn unsettled(g: &Game, now: DateTime<Utc>) -> (String, Style) {
    // Two halves, the break and stoppage time.
    let over = g.kickoff + 2 * 3600;
    let (text, color) = match now.timestamp() {
        t if t < g.kickoff => ("bought", theme::TEXT),
        t if t < over => ("playing", theme::CYAN),
        _ => ("settling", theme::DIM),
    };
    (text.to_string(), fg(color))
}

/// The orders of the last days that bought nothing, and why.
fn missed_lines(r: &StrategyReport, now: DateTime<Utc>, width: usize) -> Vec<Line<'static>> {
    let recent: Vec<_> = r
        .recent
        .iter()
        .filter(|i| !matches!(i.status.as_str(), "filled" | "partial"))
        .filter(|i| {
            DateTime::parse_from_rfc3339(&i.ts)
                .is_ok_and(|at| now.signed_duration_since(at) < Duration::days(MISSED_DAYS))
        })
        .cloned()
        .collect();
    if recent.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![Line::from(vec![Span::raw("  "), dim("NOT BOUGHT")])];
    let rows = latest_rows(&recent, 3);
    lines.extend(rows.iter().map(|row| latest_line(row, r.mode, width)));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::{IntentRow, Position};
    use crate::tui::screens::strategies::test_report;

    fn now() -> DateTime<Utc> {
        "2026-12-24T09:00:00Z".parse().unwrap()
    }

    /// A $5 bet at `price`, `days` before now.
    fn bet(days: i64, team: &str, price: f64, won: Option<bool>) -> Game {
        let size = 5.0 / price;
        let cost = 5.0 + size * 0.05 * price * (1.0 - price);
        Game {
            mode: "paper".into(),
            team: team.into(),
            game: None,
            kickoff: (now() - Duration::days(days)).timestamp(),
            price,
            size,
            cost,
            at_kickoff: Some(price + 0.01),
            pnl: won.map(|won| if won { size - cost } else { -cost }),
        }
    }

    fn soccer(games: Vec<Game>) -> StrategyReport {
        let mut r = test_report("soccer", Mode::Paper);
        r.kind = Some("favourites".into());
        let positions: Vec<Position> = games
            .iter()
            .filter(|g| !is_live(g))
            .map(|g| Position {
                token_id: g.team.clone(),
                event_slug: g.kickoff.to_string(),
                label: g.team.clone(),
                cost: g.cost,
                exposure: 0.0,
                opened_at: "2026-12-02T17:00:00Z".into(),
                pnl: g.pnl,
                closed_at: None,
            })
            .collect();
        r.stats = crate::engine::stats::compute(&positions, now());
        r.games = games;
        let game = |hours: i64, game: &str, pick: &str, price: f64| Upcoming {
            start: (now() + Duration::hours(hours)).timestamp(),
            acts_at: (now() + Duration::hours(hours - 1)).timestamp(),
            game: game.into(),
            pick: pick.into(),
            price: Some(price),
            skip: None,
        };
        r.upcoming = vec![
            Upcoming {
                skip: Some("ask 0.970 is outside 0.50–0.95".into()),
                ..game(5, "Celtic FC vs. Hibernian FC", "Celtic FC", 0.97)
            },
            game(48, "Kilmarnock FC vs. Rangers FC", "Rangers FC", 0.76),
        ];
        r
    }

    /// Nine wins and a loss, the loss three games ago, then one being played.
    fn season() -> Vec<Game> {
        let mut games: Vec<Game> = (0..10)
            .map(|i| bet(20 - i, &format!("Team {i}"), 0.8, Some(i != 7)))
            .collect();
        let mut playing = bet(0, "FC Porto", 0.73, None);
        playing.kickoff -= 1800;
        playing.game = Some("FC Famalicão vs. FC Porto".into());
        playing.at_kickoff = None;
        games.push(playing);
        games
    }

    fn rows(r: &StrategyReport, width: usize, height: usize) -> Vec<String> {
        let lines = panel(r, now(), width, height);
        assert!(lines.len() <= height, "{} rows in {height}", lines.len());
        let rows: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        for row in &rows {
            assert!(row.chars().count() <= width, "{row:?} in {width} columns");
        }
        rows
    }

    fn find<'a>(rows: &'a [String], part: &str) -> &'a str {
        let found = rows.iter().find(|row| row.contains(part));
        found.unwrap_or_else(|| panic!("no {part:?} in {rows:#?}"))
    }

    #[test]
    fn the_record_is_held_against_the_prices_paid() {
        let rows = rows(&soccer(season()), 113, 50);
        assert!(rows[0].contains("9 of 10 won · +$5.75"), "{}", rows[0]);
        // 0.80 and the fee: 0.808 of a win a game.
        assert!(find(&rows, "Wins ").contains("9 of 10 · the prices paid need 8.1"));
        // 0.808^10 + 10 · 0.808^9 · 0.192 = 0.40.
        assert!(find(&rows, "Luck").contains("nothing out of the ordinary"));
        assert!(find(&rows, "Payoff")
            .contains("a win brings $1.20, a loss costs $5.05 · one loss undoes 4.2 wins"));
        assert!(find(&rows, "Kickoff").contains("1.0¢ above what it paid · mean of 10 games"));
        assert!(find(&rows, "Verdict").contains("20 more closed"));
    }

    #[test]
    fn luck_adds_up_the_chances_of_every_bet() {
        let (up, down) = luck(&[0.5, 0.5], 2);
        assert!((up - 0.25).abs() < 1e-9 && (down - 1.0).abs() < 1e-9);
        let (up, down) = luck(&[0.9, 0.6], 1);
        assert!((up - 0.96).abs() < 1e-9 && (down - 0.46).abs() < 1e-9);
    }

    #[test]
    fn every_game_says_how_it_ended() {
        let mut games = season();
        let mut live = bet(15, "Real Madrid CF", 0.63, Some(false));
        live.mode = "live".into();
        games.push(live);
        games.sort_by_key(|g| g.kickoff);
        let r = soccer(games);
        let rows = rows(&r, 113, 50);
        let cells = |part| -> Vec<String> {
            let row = find(&rows, part).split("  ").map(str::trim);
            row.filter(|c| !c.is_empty())
                .skip(1)
                .map(String::from)
                .collect()
        };
        assert_eq!(
            cells("Team 9"),
            ["Team 9", "0.80", "0.81", "won", "+1.20", "+5.75"]
        );
        assert_eq!(
            cells("Team 7"),
            ["Team 7", "0.80", "0.81", "lost", "-5.05", "+3.35"]
        );
        assert_eq!(
            cells("FC Porto"),
            ["FC Porto at FC Famalicão", "0.73", "—", "playing", "—", "—"]
        );
        // Real money is named, and kept out of the paper total.
        assert_eq!(
            cells("Real Madrid"),
            ["Real Madrid CF", "0.63", "0.64", "lost", "-5.09", "LIVE"]
        );
        assert!(find(&rows, "Live  ").contains("0 of 1 won · -$5.09"));
        // Without room for a total it still is.
        let narrow = self::rows(&r, 70, 50);
        assert!(find(&narrow, "Real Madrid").contains(" LIVE "));
        assert_eq!((price(0.825), price(0.7)), ("0.825".into(), "0.70".into()));
        // Latest first.
        let at = |part: &str| rows.iter().position(|r| r.contains(part)).unwrap();
        assert!(at("at FC Famalicão") < at("Team 9") && at("Team 9") < at("Team 0"));
    }

    #[test]
    fn a_bet_is_playing_only_while_the_game_is_on() {
        let mut g = bet(0, "A", 0.7, None);
        for (mins, said) in [(-10, "bought"), (10, "playing"), (150, "settling")] {
            g.kickoff = (now() - Duration::minutes(mins)).timestamp();
            assert_eq!(unsettled(&g, now()).0, said);
        }
    }

    #[test]
    fn coming_games_show_the_next_buy_and_what_is_at_stake() {
        let r = soccer(season());
        let shown = rows(&r, 113, 50);
        let at = local((now() + Duration::hours(47)).timestamp());
        assert!(
            find(&shown, "Next ")
                .contains(&format!("{} · Rangers FC at 0.76", at.format("%a %H:%M"))),
            "{shown:#?}"
        );
        let rangers = find(&shown, "Rangers FC at Kilmarnock FC");
        assert!(
            rangers.contains("+1.52") && rangers.contains("-5.06"),
            "{rangers}"
        );
        assert!(find(&shown, "Celtic FC vs. Hibernian").ends_with("skips"));
        // A list that was not renewed says how old it is.
        let mut old = r;
        old.upcoming_at = Some((now() - Duration::hours(3)).to_rfc3339());
        assert!(find(&rows(&old, 113, 50), "COMING UP").contains("as of "));
    }

    #[test]
    fn a_small_pane_keeps_the_answer_and_the_latest_results() {
        let r = soccer(season());
        for (w, h) in [(60, 18), (78, 18), (98, 24), (113, 34)] {
            let rows = rows(&r, w, h);
            for part in [
                "9 of 10 won",
                "Next ",
                "Wins ",
                "Verdict",
                "COMING UP",
                "Team 9",
                "won",
            ] {
                find(&rows, part);
            }
            let all = rows.iter().any(|r| r.contains("Team 0"));
            assert!(
                all || rows.iter().any(|r| r.contains(" earlier")),
                "{rows:#?}"
            );
        }
        assert!(!rows(&r, 60, 40).iter().any(|r| r.contains("TOTAL")));
    }

    #[test]
    fn without_a_game_it_says_so() {
        let mut r = soccer(Vec::new());
        r.upcoming.clear();
        let rows = rows(&r, 113, 40);
        assert!(rows[0].contains("no game closed yet"));
        find(&rows, "no coming game known");
        find(&rows, "No game bought yet.");
        assert!(!rows
            .iter()
            .any(|r| r.contains("Luck") || r.contains("Wins")));
    }

    #[test]
    fn an_order_that_bought_nothing_shows_for_a_week() {
        let mut r = soccer(season());
        let refused = |days| IntentRow {
            ts: (now() - Duration::days(days)).to_rfc3339(),
            mode: "paper".into(),
            condition_id: "c".into(),
            outcome: "Yes".into(),
            side: "BUY".into(),
            limit_price: 0.96,
            size: 5.2,
            label: "Will Benfica win on 2026-12-22? — Yes".into(),
            status: "rejected".into(),
            reason: Some("ask 0.960 is outside 0.50–0.95".into()),
        };
        r.recent = vec![refused(2)];
        let shown = rows(&r, 113, 50);
        find(&shown, "NOT BOUGHT");
        assert!(find(&shown, "refused").contains("Benfica"));
        r.recent = vec![refused(8)];
        assert!(!rows(&r, 113, 50).iter().any(|r| r.contains("NOT BOUGHT")));
    }
}
