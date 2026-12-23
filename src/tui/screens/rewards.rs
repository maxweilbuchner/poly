//! `poly rewards` in a terminal: a full-screen view of the wallet's
//! liquidity rewards that keeps itself up to date. Today stands against the
//! payout floor, every UTC day has a bar, and the selected day lists its
//! markets. It runs on its own, outside the tabs.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
    Frame,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use super::live_rewards::{
    clock, end_of, fg, paid_for, toward_floor, Paid, PAYOUT_FLOOR_USD, PAYOUT_WAIT_HOURS,
};
use super::util::truncate_middle;
use crate::client::{self, PolyClient};
use crate::engine::ledger::{live_estimates_for, EstimatedReward};
use crate::error::AppError;
use crate::tui::state::RewardsPaid;
use crate::tui::theme;
use crate::types::RewardEarning;

/// Days shown when no range is asked for.
const RECENT_DAYS: i64 = 14;
const REFRESH_SECS: i64 = 30;
/// Payouts come once a day, so they are read less often.
const PAID_SECS: i64 = 300;
/// Condition ids in one request for market names.
const NAMES_PER_REQUEST: usize = 50;
/// Left of the bars, for the floor's label.
const AXIS_W: usize = 3;
/// Narrowest column of a day: "2.01" and a gap.
const DAY_W: usize = 5;

/// Which days the view shows.
pub enum Days {
    /// The latest, moving on at midnight UTC.
    Recent,
    /// Those up to a day, which is selected.
    Until(NaiveDate),
    Range(NaiveDate, NaiveDate),
}

impl Days {
    fn list(&self, now: DateTime<Utc>) -> Vec<NaiveDate> {
        let before = |last: NaiveDate| (last - Duration::days(RECENT_DAYS - 1), last);
        let (first, last) = match *self {
            Days::Recent => before(now.date_naive()),
            Days::Until(day) => before(day),
            Days::Range(a, b) => (a.min(b), a.max(b)),
        };
        first.iter_days().take_while(|d| *d <= last).collect()
    }
}

struct DayData {
    read_at: DateTime<Utc>,
    earned: Vec<RewardEarning>,
    estimated: Vec<EstimatedReward>,
}

impl DayData {
    fn usd(&self) -> f64 {
        // Folded from +0: an empty f64 sum is -0.
        self.earned.iter().fold(0.0, |sum, e| sum + e.usd)
    }
}

/// What a day came to, and how that is known. The exchange forgets a day's
/// earnings after about a week, while payouts and the engine's ledger stay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Amount {
    /// Counted by the exchange, or paid out.
    Usd(f64),
    /// The engine's estimate, for a day nothing else is known of.
    Estimate(f64),
}

impl Amount {
    /// Of a finished day, from the exchange's count, else the payout, else
    /// the engine's estimate.
    pub fn of(earned: &[RewardEarning], paid: Option<f64>, estimated: &[EstimatedReward]) -> Self {
        // Folded from +0: an empty f64 sum is -0.
        let estimate = estimated.iter().fold(0.0, |sum, e| sum + e.usd);
        match paid {
            _ if !earned.is_empty() => Amount::Usd(earned.iter().map(|e| e.usd).sum()),
            Some(paid) => Amount::Usd(paid),
            None if estimate > 0.0 => Amount::Estimate(estimate),
            None => Amount::Usd(0.0),
        }
    }

    fn usd(self) -> f64 {
        match self {
            Amount::Usd(v) | Amount::Estimate(v) => v,
        }
    }
}

/// What a refresh found out, piece by piece.
enum Update {
    Days(Vec<(NaiveDate, DayData)>),
    /// Market questions by condition id.
    Names(HashMap<String, String>),
    /// What each market's pool pays the wallet a day right now.
    Rates(HashMap<String, f64>),
    Paid(RewardsPaid),
    Failed(String),
    Done,
}

struct View {
    days: Days,
    data: BTreeMap<NaiveDate, DayData>,
    names: HashMap<String, String>,
    /// `None` until read.
    rates: Option<HashMap<String, f64>>,
    paid: Option<RewardsPaid>,
    /// `None` follows the latest day.
    selected: Option<NaiveDate>,
    scroll: usize,
    /// Rows the market list had room for when last drawn.
    page: usize,
    refreshing: bool,
    next_refresh: DateTime<Utc>,
    updated: Option<DateTime<Utc>>,
    /// Of the refresh under way, then of the last one.
    failing: Option<String>,
    failed: Option<String>,
}

/// One line of the market list.
#[derive(Debug, PartialEq)]
struct Row {
    question: String,
    /// `None` for a day the exchange has no count of.
    usd: Option<f64>,
    /// What it pays a day right now.
    rate: Option<f64>,
    estimated: Option<f64>,
}

impl View {
    fn new(days: Days, now: DateTime<Utc>) -> Self {
        View {
            days,
            data: BTreeMap::new(),
            names: HashMap::new(),
            rates: None,
            paid: None,
            selected: None,
            scroll: 0,
            page: 1,
            refreshing: false,
            next_refresh: now,
            updated: None,
            failing: None,
            failed: None,
        }
    }

    fn apply(&mut self, update: Update, now: DateTime<Utc>) {
        match update {
            Update::Days(days) => {
                self.data.extend(days);
                self.updated = Some(now);
            }
            Update::Names(names) => self.names.extend(names),
            Update::Rates(rates) => self.rates = Some(rates),
            Update::Paid(paid) => self.paid = Some(paid),
            Update::Failed(why) => self.failing = Some(why),
            Update::Done => {
                self.refreshing = false;
                self.failed = self.failing.take();
                self.next_refresh = now + Duration::seconds(REFRESH_SECS);
            }
        }
    }

    /// The days whose count can still have changed since they were read.
    fn stale_days(&self, now: DateTime<Utc>) -> Vec<NaiveDate> {
        let mut days = self.days.list(now);
        days.retain(|day| {
            *day <= now.date_naive() && self.data.get(day).is_none_or(|d| d.read_at < settled(*day))
        });
        days
    }

    /// Whether nothing shown can change any more.
    fn is_final(&self, now: DateTime<Utc>) -> bool {
        let last = self.days.list(now).last().copied();
        last.is_none_or(|day| {
            self.paid
                .as_ref()
                .is_some_and(|p| p.read_at >= settled(day))
        }) && self.stale_days(now).is_empty()
    }

    fn day(&self, now: DateTime<Utc>) -> NaiveDate {
        let days = self.days.list(now);
        self.selected
            .filter(|d| days.contains(d))
            .or(days.last().copied())
            .unwrap_or(now.date_naive())
    }

    fn move_day(&mut self, by: i64, now: DateTime<Utc>) {
        let days = self.days.list(now);
        let at = days.iter().position(|d| *d == self.day(now)).unwrap_or(0);
        let to = (at as i64 + by).clamp(0, days.len() as i64 - 1) as usize;
        self.selected = (to + 1 < days.len()).then(|| days[to]);
        self.scroll = 0;
    }

    /// `None` until the day is read.
    fn amount(&self, day: NaiveDate, now: DateTime<Utc>) -> Option<Amount> {
        let data = self.data.get(&day)?;
        if day >= now.date_naive() {
            return Some(Amount::Usd(data.usd()));
        }
        let paid = self.paid.as_ref().and_then(|p| p.by_day.get(&day));
        Some(Amount::of(&data.earned, paid.copied(), &data.estimated))
    }

    fn rate(&self) -> Option<f64> {
        let rates = self.rates.as_ref()?;
        (!rates.is_empty()).then(|| rates.values().sum())
    }

    /// The markets of `day`: those that earned, then those that were only
    /// estimated to or are only starting to.
    fn rows(&self, day: NaiveDate, now: DateTime<Utc>) -> Vec<Row> {
        let Some(data) = self.data.get(&day) else {
            return Vec::new();
        };
        let none = HashMap::new();
        let rates = match &self.rates {
            Some(rates) if day == now.date_naive() => rates,
            _ => &none,
        };
        let counted = !data.earned.is_empty() || day >= now.date_naive();
        let mut ids: Vec<(&String, Option<f64>)> = data
            .earned
            .iter()
            .map(|e| (&e.condition_id, Some(e.usd)))
            .collect();
        let mut rest: Vec<&String> = data
            .estimated
            .iter()
            .map(|e| &e.condition_id)
            .chain(rates.keys())
            .filter(|id| !data.earned.iter().any(|e| e.condition_id == **id))
            .collect();
        rest.sort();
        rest.dedup();
        ids.extend(rest.into_iter().map(|id| (id, counted.then_some(0.0))));
        ids.into_iter()
            .map(|(id, usd)| {
                let estimate = data.estimated.iter().find(|e| e.condition_id == *id);
                let question = self.names.get(id).or(estimate.map(|e| &e.question));
                Row {
                    question: question.unwrap_or(id).clone(),
                    usd,
                    rate: rates.get(id).copied(),
                    estimated: estimate.map(|e| e.usd),
                }
            })
            .collect()
    }

    /// Whether to quit.
    fn key(&mut self, key: KeyEvent, now: DateTime<Utc>) -> bool {
        let page = self.page.max(1);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('r') => self.next_refresh = now,
            KeyCode::Left | KeyCode::Char('h') => self.move_day(-1, now),
            KeyCode::Right | KeyCode::Char('l') => self.move_day(1, now),
            // Clamped to the list when drawn.
            KeyCode::Down | KeyCode::Char('j') => self.scroll += 1,
            KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll += page,
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
            _ => {}
        }
        false
    }
}

/// When the count and the payout of `day` are certain to be in.
fn settled(day: NaiveDate) -> DateTime<Utc> {
    end_of(day) + Duration::hours(PAYOUT_WAIT_HOURS)
}

// ── Running it ────────────────────────────────────────────────────────────────

/// Shows the view until the user quits it.
pub async fn run(client: PolyClient, days: Days) -> client::Result<()> {
    let client = Arc::new(client);
    let mut view = View::new(days, Utc::now());
    // Also restores the terminal on a panic.
    let mut terminal = ratatui::try_init().map_err(AppError::other)?;
    let result = watch(&mut terminal, &client, &mut view);
    ratatui::try_restore().map_err(AppError::other)?;
    result
}

fn watch(
    terminal: &mut ratatui::DefaultTerminal,
    client: &Arc<PolyClient>,
    view: &mut View,
) -> client::Result<()> {
    let (tx, mut rx) = unbounded_channel();
    loop {
        let now = Utc::now();
        while let Ok(update) = rx.try_recv() {
            view.apply(update, now);
        }
        if !view.refreshing && now >= view.next_refresh {
            view.refreshing = true;
            tokio::spawn(refresh(Arc::clone(client), Ask::of(view, now), tx.clone()));
        }
        terminal
            .draw(|f| render(f, f.area(), view, now))
            .map_err(AppError::other)?;
        // Waits for a key, or for the next look at what the refresh sent.
        let key = tokio::task::block_in_place(|| -> std::io::Result<Option<KeyEvent>> {
            if !event::poll(StdDuration::from_millis(200))? {
                return Ok(None);
            }
            Ok(match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => Some(key),
                _ => None,
            })
        })
        .map_err(AppError::other)?;
        if key.is_some_and(|key| view.key(key, now)) {
            return Ok(());
        }
    }
}

/// What a refresh reads.
struct Ask {
    days: Vec<NaiveDate>,
    rates: bool,
    paid: bool,
    /// Condition ids whose names are known.
    named: Vec<String>,
}

impl Ask {
    fn of(view: &View, now: DateTime<Utc>) -> Self {
        let paid_due = |p: &RewardsPaid| now - p.read_at >= Duration::seconds(PAID_SECS);
        let last = view.days.list(now).last().copied();
        Ask {
            days: view.stale_days(now),
            rates: last.is_some_and(|day| day >= now.date_naive()),
            paid: view.paid.as_ref().is_none_or(paid_due) && !view.is_final(now),
            named: view.names.keys().cloned().collect(),
        }
    }
}

/// Reads what `ask` wants and sends each piece as it arrives. A piece that
/// fails leaves the last one on screen.
async fn refresh(client: Arc<PolyClient>, ask: Ask, tx: UnboundedSender<Update>) {
    // A send fails only once the view is closed.
    let send = |update: client::Result<Update>| {
        let _ = tx.send(update.unwrap_or_else(|e| Update::Failed(e.to_string())));
    };
    let days = async {
        match read_days(&client, &ask.days).await {
            Ok(days) => {
                let mut ids: Vec<String> = Vec::new();
                for e in days.iter().rev().flat_map(|(_, d)| &d.earned) {
                    if !ask.named.contains(&e.condition_id) && !ids.contains(&e.condition_id) {
                        ids.push(e.condition_id.clone());
                    }
                }
                send(Ok(Update::Days(days)));
                for ids in ids.chunks(NAMES_PER_REQUEST) {
                    send(client.get_questions(ids).await.map(Update::Names));
                }
            }
            Err(e) => send(Err(e)),
        }
    };
    let rates = async {
        if ask.rates {
            send(read_rates(&client).await.map(Update::Rates));
        }
    };
    let paid = async {
        if ask.paid {
            let paid = client.get_rewards_paid().await;
            send(paid.map(|by_day| {
                Update::Paid(RewardsPaid {
                    by_day,
                    read_at: Utc::now(),
                })
            }));
        }
    };
    tokio::join!(days, rates, paid);
    send(Ok(Update::Done));
}

async fn read_days(
    client: &PolyClient,
    days: &[NaiveDate],
) -> client::Result<Vec<(NaiveDate, DayData)>> {
    let read_at = Utc::now();
    let names: Vec<String> = days.iter().map(|d| d.to_string()).collect();
    let earned =
        futures_util::future::try_join_all(names.iter().map(|d| client.get_reward_earnings(d)))
            .await?;
    let estimated = live_estimates_for(&crate::engine::EnginePaths::default().db, &names);
    Ok(days
        .iter()
        .zip(earned.into_iter().zip(estimated))
        .map(|(day, (earned, estimated))| {
            let data = DayData {
                read_at,
                earned,
                estimated,
            };
            (*day, data)
        })
        .collect())
}

/// The wallet's share of each pool it scores in, in USD a day.
async fn read_rates(client: &PolyClient) -> client::Result<HashMap<String, f64>> {
    let shares = client.get_reward_percentages().await?;
    let scoring = shares.into_iter().filter(|(_, percent)| *percent > 0.0);
    futures_util::future::try_join_all(scoring.map(|(id, percent)| async move {
        let pool = client.get_reward_rate(&id).await?;
        Ok((id, percent / 100.0 * pool))
    }))
    .await
    .map(|rates| rates.into_iter().collect())
}

// ── Drawing it ────────────────────────────────────────────────────────────────

fn panel(title: Vec<Span<'static>>) -> Block<'static> {
    let mut spans = vec![Span::raw(" ")];
    spans.extend(title);
    spans.push(Span::raw(" "));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(theme::BORDER))
        .title(Line::from(spans))
}

fn bold(color: ratatui::style::Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

fn render(f: &mut Frame, area: Rect, view: &mut View, now: DateTime<Utc>) {
    let days = view.days.list(now);
    let has_today = days.contains(&now.date_naive());
    let today_h = if has_today { 4 } else { 0 };
    // The market list keeps at least nine rows; the bars get up to seven of
    // the rest, and go when fewer than two are left (five rows go around them).
    let spare = area.height.saturating_sub(2 + today_h + 9);
    let bars = spare.saturating_sub(5).min(7);
    let chart_h = if bars >= 2 { bars + 5 } else { 0 };
    let [head, today, chart, markets, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(today_h),
        Constraint::Length(chart_h),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    render_head(f, head, view, now);
    if has_today {
        render_today(f, today, view, now);
    }
    if chart_h > 0 {
        render_chart(f, chart, view, &days, bars as usize, now);
    }
    render_markets(f, markets, view, now);
    render_keys(f, foot);
}

fn render_head(f: &mut Frame, area: Rect, view: &View, now: DateTime<Utc>) {
    let left = " Liquidity rewards";
    let time = |at: DateTime<Utc>| at.with_timezone(&Local).format("%H:%M:%S").to_string();
    let (status, color) = match (&view.failed, view.updated) {
        (Some(why), Some(at)) => (format!("as of {}: {why}", time(at)), theme::RED),
        (Some(why), None) => (why.clone(), theme::RED),
        (None, None) => ("loading…".to_string(), theme::DIM),
        (None, Some(_)) if view.is_final(now) => ("final".to_string(), theme::DIM),
        (None, Some(at)) if view.refreshing => {
            (format!("updated {} · updating…", time(at)), theme::DIM)
        }
        (None, Some(at)) => {
            let secs = (view.next_refresh - now).num_seconds().max(0);
            let text = format!("updated {} · next in {secs:>2}s", time(at));
            (text, theme::DIM)
        }
    };
    let room = (area.width as usize).saturating_sub(left.len() + 3).max(1);
    let status = super::util::truncate(&status.replace('\n', " "), room);
    let line = Line::from(Span::styled(format!("{status} "), fg(color))).right_aligned();
    f.render_widget(Paragraph::new(Span::styled(left, bold(theme::TEXT))), area);
    let right = (status.chars().count() as u16 + 1).min(area.width);
    let at = Rect {
        x: area.right() - right,
        width: right,
        ..area
    };
    f.render_widget(Paragraph::new(line), at);
}

fn render_today(f: &mut Frame, area: Rect, view: &View, now: DateTime<Utc>) {
    let today = now.date_naive();
    let block = panel(vec![
        Span::styled("Today", bold(theme::TEXT)),
        Span::styled(
            format!(" · {} UTC", today.format("%a %-d %b")),
            fg(theme::DIM),
        ),
    ]);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let Some(data) = view.data.get(&today) else {
        let text = Span::styled(" loading…", fg(theme::DIM));
        f.render_widget(Paragraph::new(text), inner);
        return;
    };
    let usd = data.usd();
    let reached = usd >= PAYOUT_FLOOR_USD;
    let color = if reached { theme::GREEN } else { theme::CYAN };

    let amount = format!(" ${usd:.2} ");
    let of = format!(" of the ${PAYOUT_FLOOR_USD:.2} payout ");
    let gauge = (inner.width as usize).saturating_sub(amount.len() + of.len());
    let full = ((usd / PAYOUT_FLOOR_USD).min(1.0) * gauge as f64) as usize;
    let progress = Line::from(vec![
        Span::styled(amount, bold(color)),
        Span::styled("━".repeat(full), fg(color)),
        Span::styled("━".repeat(gauge - full), fg(theme::VERY_DIM)),
        Span::styled(of, fg(theme::DIM)),
    ]);

    let mut parts = vec![match (&view.rates, view.rate()) {
        (None, _) => ("…".to_string(), fg(theme::DIM)),
        (_, None) => ("no order is scoring now".to_string(), fg(theme::YELLOW)),
        (Some(rates), Some(rate)) => {
            let n = rates.len();
            let s = if n == 1 { "" } else { "s" };
            let mut text = format!("earning ${rate:.2}/day");
            if inner.width >= 90 {
                text += &format!(" in {n} market{s}");
            }
            (text, fg(theme::TEXT))
        }
    }];
    parts.extend(if reached {
        let by = clock(end_of(today), now);
        vec![(format!("due after {by}"), fg(theme::GREEN))]
    } else if view.rates.is_some() {
        toward_floor(usd, view.rate(), now)
    } else {
        Vec::new()
    });
    // What doesn't fit goes whole, rather than half a sentence.
    let wide = |parts: &[(String, Style)]| -> usize {
        1 + parts
            .iter()
            .map(|(t, _)| t.chars().count() + 3)
            .sum::<usize>()
            - 3
    };
    while parts.len() > 1 && wide(&parts) > inner.width as usize {
        parts.pop();
    }
    let mut spans = vec![Span::raw(" ")];
    for (n, (text, style)) in parts.into_iter().enumerate() {
        if n > 0 {
            spans.push(Span::styled(" · ", fg(theme::DIM)));
        }
        spans.push(Span::styled(text, style));
    }
    f.render_widget(Paragraph::new(vec![progress, Line::from(spans)]), inner);
}

/// What became of a day, in a word, and its color.
fn outcome(view: &View, day: NaiveDate, usd: f64, now: DateTime<Utc>) -> (String, Style) {
    if day >= now.date_naive() {
        let color = if usd >= PAYOUT_FLOOR_USD {
            theme::GREEN
        } else {
            theme::CYAN
        };
        return ("so far".to_string(), fg(color));
    }
    match paid_for(day, usd, view.paid.as_ref()) {
        Paid::Usd(v) => (format!("paid ${v:.2}"), fg(theme::GREEN)),
        Paid::Nothing => ("nothing to pay".to_string(), fg(theme::DIM)),
        Paid::Forfeited => ("forfeited".to_string(), fg(theme::HINT)),
        Paid::Due => ("due".to_string(), fg(theme::YELLOW)),
        Paid::Missing => ("not paid".to_string(), fg(theme::RED)),
        Paid::Unknown => ("payout not read yet".to_string(), fg(theme::DIM)),
    }
}

fn render_chart(
    f: &mut Frame,
    area: Rect,
    view: &View,
    days: &[NaiveDate],
    bars: usize,
    now: DateTime<Utc>,
) {
    // Estimates are left out of the total.
    let earned = days.iter().fold(0.0, |sum, d| match view.amount(*d, now) {
        Some(Amount::Usd(usd)) => sum + usd,
        _ => sum,
    });
    let mut title = vec![
        Span::styled(format!("{} days", days.len()), bold(theme::TEXT)),
        Span::styled(format!(" · ${earned:.2} earned"), fg(theme::DIM)),
    ];
    if let Some(paid) = &view.paid {
        let paid = days
            .iter()
            .filter_map(|d| paid.by_day.get(d))
            .fold(0.0, |sum, usd| sum + usd);
        title.push(Span::styled(" · ", fg(theme::DIM)));
        title.push(Span::styled(format!("${paid:.2} paid"), fg(theme::GREEN)));
    }
    let key = |name: &'static str, color| {
        [
            Span::styled("■", fg(color)),
            Span::styled(format!(" {name} "), fg(theme::DIM)),
        ]
    };
    let legend: Vec<Span> = [Span::raw(" ")]
        .into_iter()
        .chain(key("paid", theme::GREEN))
        .chain(key("due", theme::YELLOW))
        .chain(key("forfeited", theme::HINT))
        .collect();
    let block = panel(title).title_bottom(Line::from(legend).right_aligned());
    let inner = block.inner(area);
    f.render_widget(block, area);

    let room = (inner.width as usize).saturating_sub(AXIS_W);
    let col = (room / days.len().max(1)).clamp(DAY_W, 9);
    let fit = (room / col).max(1);
    // Of a range too long to fit, the part around the selected day.
    let selected = view.day(now);
    let at = days.iter().position(|d| *d == selected).unwrap_or(0);
    let from = (at + 1 + fit / 2)
        .min(days.len())
        .max(fit.min(days.len()))
        .saturating_sub(fit);
    let shown = &days[from..days.len().min(from + fit)];
    let columns: Vec<Column> = shown
        .iter()
        .map(|day| {
            let amount = view.amount(*day, now);
            let usd = amount.map_or(0.0, Amount::usd);
            Column {
                day: *day,
                amount,
                style: outcome(view, *day, usd, now).1,
            }
        })
        .collect();
    let lines = chart_lines(&columns, selected, now.date_naive(), col, bars);
    f.render_widget(Paragraph::new(lines), inner);
}

struct Column {
    day: NaiveDate,
    /// `None` until read.
    amount: Option<Amount>,
    style: Style,
}

/// The bars with their amounts and the payout floor, the days under them,
/// and the months under those: `bars` rows and three more.
fn chart_lines(
    columns: &[Column],
    selected: NaiveDate,
    today: NaiveDate,
    col: usize,
    bars: usize,
) -> Vec<Line<'static>> {
    // Room above the floor even when no day reached it.
    let top = columns
        .iter()
        .filter_map(|c| c.amount.map(Amount::usd))
        .fold(1.25 * PAYOUT_FLOOR_USD, f64::max);
    let eighths = |usd: f64| (usd / top * (bars * 8) as f64).round() as usize;
    let floor_row = eighths(PAYOUT_FLOOR_USD) / 8;
    // At most four wide: "2.01", "12.3", and "~.21" or "~1.5" when estimated.
    let label = |amount: Amount| match amount {
        Amount::Usd(v) if v < 9.995 => format!("{v:.2}"),
        Amount::Usd(v) if v < 99.95 => format!("{v:.1}"),
        Amount::Usd(v) => format!("{v:.0}"),
        Amount::Estimate(v) if v < 0.995 => format!("~{v:.2}").replacen("0.", ".", 1),
        Amount::Estimate(v) if v < 9.95 => format!("~{v:.1}"),
        Amount::Estimate(v) => format!("~{v:.0}"),
    };
    let mut lines = Vec::new();
    // Counted from the bottom; the top row holds the tallest bar's amount.
    for row in (0..=bars).rev() {
        let (axis, back) = if row == floor_row {
            (
                format!("{:<AXIS_W$}", format!("${PAYOUT_FLOOR_USD:.0}")),
                "┄",
            )
        } else {
            (" ".repeat(AXIS_W), " ")
        };
        let mut spans = vec![Span::styled(axis, fg(theme::DIM))];
        for c in columns {
            // Anything earned shows.
            let usd = c.amount.map_or(0.0, Amount::usd);
            let height = eighths(usd).max(usize::from(usd > 0.0));
            let (text, style) = if height > row * 8 {
                let eighth = (height - row * 8).min(8);
                let block = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][eighth - 1];
                (block.repeat(col - 2), c.style)
            } else if height.div_ceil(8) == row {
                match c.amount {
                    Some(amount) if usd > 0.0 => (label(amount), c.style),
                    Some(_) => ("—".to_string(), fg(theme::DIM)),
                    None if c.day > today => (String::new(), Style::default()),
                    None => ("…".to_string(), fg(theme::DIM)),
                }
            } else {
                (String::new(), Style::default())
            };
            let blank = fg(theme::VERY_DIM);
            let pad = col - text.chars().count().min(col);
            let left = (pad / 2).min(pad);
            spans.push(Span::styled(back.repeat(left), blank));
            spans.push(Span::styled(text, style));
            spans.push(Span::styled(back.repeat(pad - left), blank));
        }
        lines.push(Line::from(spans));
    }
    let mut dates = vec![Span::raw(" ".repeat(AXIS_W))];
    let mut months = vec![Span::raw(" ".repeat(AXIS_W))];
    for (n, c) in columns.iter().enumerate() {
        let label = format!(" {:>2} ", c.day.format("%-d"));
        let style = match c.day {
            day if day == selected => bold(theme::TEXT).add_modifier(Modifier::REVERSED),
            day if day == today => fg(theme::TEXT),
            _ => fg(theme::DIM),
        };
        let pad = col - 4;
        dates.push(Span::raw(" ".repeat(pad / 2)));
        dates.push(Span::styled(label, style));
        dates.push(Span::raw(" ".repeat(pad - pad / 2)));
        let first = n == 0 || c.day.format("%d").to_string() == "01";
        let month = if first {
            c.day.format("%b").to_string()
        } else {
            String::new()
        };
        months.push(Span::styled(format!("{month:^col$}"), fg(theme::DIM)));
    }
    lines.push(Line::from(dates));
    lines.push(Line::from(months));
    lines
}

fn render_markets(f: &mut Frame, area: Rect, view: &mut View, now: DateTime<Utc>) {
    let day = view.day(now);
    let rows = view.rows(day, now);
    let amount = view.amount(day, now);
    let mut title = vec![Span::styled(
        day.format("%a %-d %b").to_string(),
        bold(theme::TEXT),
    )];
    if let Some(amount) = amount {
        let (text, style) = outcome(view, day, amount.usd(), now);
        let what = match amount {
            Amount::Usd(v) => format!(" · ${v:.2} earned · "),
            Amount::Estimate(v) => format!(" · ~${v:.2} estimated · "),
        };
        title.push(Span::styled(what, fg(theme::DIM)));
        title.push(Span::styled(text, style));
    }
    let mut block = panel(title);
    let inner = block.inner(area);
    let height = (inner.height as usize).saturating_sub(1);
    view.page = height;
    view.scroll = view.scroll.min(rows.len().saturating_sub(height));
    let shown = view.scroll..rows.len().min(view.scroll + height);
    if rows.len() > height && height > 0 {
        let text = format!(" {}–{} of {} ", shown.start + 1, shown.end, rows.len());
        let line = Line::from(Span::styled(text, fg(theme::DIM)));
        block = block.title_bottom(line.right_aligned());
    }
    f.render_widget(block, area);

    if rows.is_empty() {
        let text = match amount {
            Some(amount) if amount.usd() > 0.0 => {
                " The exchange no longer lists this day's markets."
            }
            Some(_) => " No market earned a reward.",
            None if day > now.date_naive() => " Not started yet.",
            None => " loading…",
        };
        let text = Span::styled(text, fg(theme::DIM));
        f.render_widget(Paragraph::new(text), inner);
        return;
    }

    let width = inner.width as usize;
    let rates = rows.iter().any(|r| r.rate.is_some());
    // The estimate goes first when the names get too short.
    let estimates = rows.iter().any(|r| r.estimated.is_some()) && width >= 70;
    let cells = |earned: String, rate: String, estimate: String| {
        let mut text = format!(" {earned:>7}");
        if rates {
            text += &format!("  {rate:>9}");
        }
        if estimates {
            text += &format!("  {estimate:>9}");
        }
        text + "  "
    };
    let head = cells("EARNED".into(), "NOW".into(), "ESTIMATED".into()) + "MARKET";
    let mut lines = vec![Line::from(Span::styled(head, bold(theme::DIM)))];
    for r in &rows[shown] {
        let usd = r.usd.map_or("—".into(), |v| format!("${v:.2}"));
        let earned = cells(usd.clone(), String::new(), String::new());
        let all = cells(
            usd,
            r.rate.map_or("—".into(), |v| format!("${v:.2}/day")),
            r.estimated.map_or("—".into(), |v| format!("${v:.2}")),
        );
        // The earned column stands out from the rest of the numbers.
        let split = earned.trim_end().len();
        let room = width.saturating_sub(all.chars().count() + 1).max(1);
        let strong = match r.usd {
            Some(v) if v < 0.005 => theme::DIM,
            _ => theme::TEXT,
        };
        lines.push(Line::from(vec![
            Span::styled(all[..split].to_string(), fg(strong)),
            Span::styled(all[split..].to_string(), fg(theme::DIM)),
            Span::styled(truncate_middle(&r.question, room), fg(strong)),
        ]));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn render_keys(f: &mut Frame, area: Rect) {
    let mut spans = Vec::new();
    for (key, what) in [
        ("←→", "day"),
        ("↑↓", "scroll"),
        ("r", "refresh"),
        ("q", "quit"),
    ] {
        spans.push(Span::styled(format!(" {key}"), fg(theme::CYAN)));
        spans.push(Span::styled(format!(" {what} "), fg(theme::DIM)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn now() -> DateTime<Utc> {
        "2026-12-23T12:00:00Z".parse().unwrap()
    }

    fn date(d: &str) -> NaiveDate {
        d.parse().unwrap()
    }

    fn earning(id: &str, usd: f64) -> RewardEarning {
        RewardEarning {
            condition_id: id.into(),
            question: String::new(),
            usd,
        }
    }

    fn day(earned: Vec<RewardEarning>, read_at: DateTime<Utc>) -> DayData {
        DayData {
            read_at,
            earned,
            estimated: Vec::new(),
        }
    }

    /// 21 Dec forfeited, 22 Dec paid, today at $0.40 and earning.
    fn view() -> View {
        let mut v = View::new(Days::Recent, now());
        v.apply(
            Update::Days(vec![
                (date("2026-12-21"), day(vec![earning("a", 0.6)], now())),
                (date("2026-12-22"), day(vec![earning("b", 2.01)], now())),
                (date("2026-12-23"), day(vec![earning("a", 0.4)], now())),
            ]),
            now(),
        );
        v.apply(
            Update::Paid(RewardsPaid {
                by_day: [(date("2026-12-22"), 2.01)].into(),
                read_at: now(),
            }),
            now(),
        );
        v.apply(
            Update::Rates([("a".to_string(), 1.0), ("new".to_string(), 0.4)].into()),
            now(),
        );
        v.apply(
            Update::Names([("a".to_string(), "Will it rain?".to_string())].into()),
            now(),
        );
        v.apply(Update::Done, now());
        v
    }

    fn draw(v: &mut View, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), v, now())).unwrap();
        let buffer = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn today_stands_against_the_payout_floor() {
        let screen = draw(&mut view(), 100, 30);
        assert!(screen.contains("$0.40"), "{screen}");
        assert!(
            screen.contains("earning $1.40/day in 2 markets"),
            "{screen}"
        );
        assert!(screen.contains("on course: passes $1.00"), "{screen}");
        assert!(screen.contains("$3.01 earned · $2.01 paid"), "{screen}");
        assert!(screen.contains("$1.00/day"), "{screen}");
        assert!(screen.contains("Will it rain?"), "{screen}");
    }

    #[test]
    fn a_day_says_what_became_of_it() {
        let mut v = view();
        let left = KeyEvent::from(KeyCode::Left);
        v.key(left, now());
        assert!(draw(&mut v, 100, 30).contains("$2.01 earned · paid $2.01"));
        v.key(left, now());
        assert!(draw(&mut v, 100, 30).contains("$0.60 earned · forfeited"));
        // The rate is only today's.
        assert_eq!(v.rows(date("2026-12-21"), now())[0].rate, None);
    }

    #[test]
    fn a_day_the_exchange_forgot_shows_its_payout_or_its_estimate() {
        let mut v = view();
        let (paid, guessed) = (date("2026-12-14"), date("2026-12-13"));
        let estimated = |usd| DayData {
            estimated: vec![EstimatedReward {
                condition_id: "x".into(),
                question: "Old market?".into(),
                usd,
            }],
            ..day(Vec::new(), now())
        };
        v.data.insert(paid, estimated(1.12));
        v.data.insert(guessed, estimated(0.96));
        v.paid.as_mut().unwrap().by_day.insert(paid, 1.09);
        assert_eq!(v.amount(paid, now()), Some(Amount::Usd(1.09)));
        assert_eq!(v.amount(guessed, now()), Some(Amount::Estimate(0.96)));
        // Not a market that earned nothing.
        assert_eq!(v.rows(guessed, now())[0].usd, None);
        v.selected = Some(guessed);
        let screen = draw(&mut v, 100, 30);
        assert!(screen.contains("~.96"), "{screen}");
        assert!(screen.contains("~$0.96 estimated · forfeited"), "{screen}");
        // The estimate is in neither total.
        assert!(screen.contains("$4.10 earned · $3.10 paid"), "{screen}");
    }

    #[test]
    fn only_days_that_can_still_change_are_read_again() {
        let mut v = view();
        let old = date("2026-12-10");
        assert!(v.stale_days(now()).contains(&old), "never read");
        for d in Days::Recent.list(now()) {
            v.data.insert(d, day(Vec::new(), now()));
        }
        assert_eq!(v.stale_days(now()), [date("2026-12-23")]);
        // Past midnight the new day joins, and the old one is read once more.
        let midnight = now() + Duration::hours(12);
        assert_eq!(
            v.stale_days(midnight),
            [date("2026-12-23"), date("2026-12-24")]
        );
        assert_eq!(v.day(midnight), date("2026-12-24"), "follows the latest");
    }

    #[test]
    fn a_finished_range_becomes_final() {
        let (a, b) = (date("2026-12-22"), date("2026-12-21"));
        let mut v = View {
            days: Days::Range(a, b),
            ..view()
        };
        assert!(v.is_final(now()));
        let screen = draw(&mut v, 100, 30);
        assert!(
            screen.contains("final") && !screen.contains("Today"),
            "{screen}"
        );
    }

    #[test]
    fn a_failed_refresh_keeps_the_last_numbers_until_one_works() {
        let mut v = view();
        v.apply(Update::Failed("no network".into()), now());
        v.apply(Update::Done, now());
        let screen = draw(&mut v, 100, 30);
        assert!(screen.contains("no network") && screen.contains("$0.40"));
        v.apply(Update::Done, now());
        assert!(!draw(&mut v, 100, 30).contains("no network"));
    }

    #[test]
    fn a_long_list_scrolls_to_its_end_and_no_further() {
        let mut v = view();
        let many = (0..40).map(|n| earning(&format!("m{n:02}"), 0.1)).collect();
        v.data.insert(date("2026-12-23"), day(many, now()));
        v.rates = None;
        assert!(draw(&mut v, 80, 24).contains("of 40"));
        for _ in 0..20 {
            v.key(KeyEvent::from(KeyCode::PageDown), now());
        }
        assert!(draw(&mut v, 80, 24).contains("m39"));
        assert_eq!(v.scroll + v.page, 40);
    }

    #[test]
    fn draws_at_any_size() {
        for (w, h) in [(1, 1), (20, 5), (40, 12), (60, 16), (80, 24), (250, 70)] {
            draw(&mut view(), w, h);
            draw(&mut View::new(Days::Recent, now()), w, h);
            let year = Days::Range(date("2026-01-01"), date("2026-12-31"));
            draw(
                &mut View {
                    days: year,
                    ..view()
                },
                w,
                h,
            );
        }
    }
}
