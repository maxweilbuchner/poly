//! Weather tab — forecast grid over Polymarket weather markets.
//!
//! Each weather market is a binary Yes/No bet on a single temperature value
//! (or 1° range), e.g. "Will the highest temperature in London be 14°C on
//! May 7?". This screen groups those binary markets by (city, date, metric,
//! unit), reconstructs the implied distribution from each group's Yes prices,
//! and renders one row per city for the active date — a forecast grid the user
//! can scan vertically the way you'd read a weather app.
//!
//! v1 ships only °C markets. The parser also identifies °F markets (so the
//! data is structurally correct) but the grid filter excludes them — mixing
//! units in one grid would be meaningless since the bucket axes don't share.

use chrono::NaiveDate;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

use crate::tui::{theme, App, WxMetric};
use crate::types::Market;
use crate::weather::{resolution_date, weather_location};

// ── Parsing ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TempUnit {
    Celsius,
    Fahrenheit,
}

#[derive(Debug, Clone)]
pub struct WxBucket {
    pub lo: f64,
    pub hi: f64,
    pub label: String,
    pub prob: f64,
    /// Yes-outcome token ID — kept for future bucket-targeted buy/sell flow.
    #[allow(dead_code)]
    pub token_id: String,
}

#[derive(Debug, Clone)]
pub struct WxGroup {
    pub city: String,
    pub date: NaiveDate,
    pub metric: WxMetric,
    pub unit: TempUnit,
    pub buckets: Vec<WxBucket>,
    pub volume: f64,
    /// First market.condition_id in the group — used as the drill-down target.
    pub representative_condition_id: String,
}

#[derive(Debug, Clone)]
struct ParsedMarket {
    city: String,
    date: NaiveDate,
    metric: WxMetric,
    unit: TempUnit,
    bucket: WxBucket,
    volume: f64,
    condition_id: String,
}

fn parse_market(m: &Market) -> Option<ParsedMarket> {
    let q = &m.question;
    let lower = q.to_lowercase();

    let metric = if lower.contains("highest temperature") {
        WxMetric::HighTemp
    } else if lower.contains("lowest temperature") {
        WxMetric::LowTemp
    } else {
        return None;
    };

    let unit = if q.contains("°C") {
        TempUnit::Celsius
    } else if q.contains("°F") {
        TempUnit::Fahrenheit
    } else {
        return None;
    };

    let loc = weather_location(m)?;
    let date = resolution_date(m)?;

    let (lo, hi, label) = parse_bucket(q, unit)?;
    let yes_price = m
        .outcomes
        .iter()
        .find(|o| o.name.eq_ignore_ascii_case("Yes"))
        .map(|o| o.price)?;
    let yes_token = m
        .outcomes
        .iter()
        .find(|o| o.name.eq_ignore_ascii_case("Yes"))
        .map(|o| o.token_id.clone())?;

    Some(ParsedMarket {
        city: loc.display,
        date,
        metric,
        unit,
        bucket: WxBucket {
            lo,
            hi,
            label,
            prob: yes_price,
            token_id: yes_token,
        },
        volume: m.volume,
        condition_id: m.condition_id.clone(),
    })
}

/// Parse the temperature value (or range) out of the question. Returns
/// `(lo, hi, display_label)`. For a single-value question like "be 16°C",
/// `lo == hi == 16`. The label always omits the unit symbol — that's shown
/// once in the column header.
fn parse_bucket(q: &str, unit: TempUnit) -> Option<(f64, f64, String)> {
    let unit_str = match unit {
        TempUnit::Celsius => "°C",
        TempUnit::Fahrenheit => "°F",
    };
    // Strip everything after the unit so the regex-like scan below has a
    // clean tail: "...be 16°C on May 1?" → "...be 16".
    let cut = q.find(unit_str)?;
    let head = &q[..cut];
    // Walk back from `cut` to find the numeric span(s).
    let token: String = head
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '.')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let token = token.trim_matches('-');
    if token.is_empty() {
        return None;
    }
    if let Some((a, b)) = token.split_once('-') {
        let lo: f64 = a.parse().ok()?;
        let hi: f64 = b.parse().ok()?;
        Some((lo, hi, format!("{:.0}-{:.0}°", lo, hi)))
    } else {
        let v: f64 = token.parse().ok()?;
        Some((v, v, format!("{:.0}°", v)))
    }
}

/// Group parsed markets into per-(city, date, metric, unit) forecast groups,
/// only keeping °C groups for v1.
pub fn build_groups(markets: &[Market]) -> Vec<WxGroup> {
    use std::collections::HashMap;
    let mut map: HashMap<(String, NaiveDate, WxMetric, TempUnit), WxGroup> = HashMap::new();
    for m in markets {
        if let Some(pm) = parse_market(m) {
            let key = (pm.city.clone(), pm.date, pm.metric, pm.unit);
            let entry = map.entry(key).or_insert_with(|| WxGroup {
                city: pm.city.clone(),
                date: pm.date,
                metric: pm.metric,
                unit: pm.unit,
                buckets: Vec::new(),
                volume: 0.0,
                representative_condition_id: pm.condition_id.clone(),
            });
            entry.buckets.push(pm.bucket);
            entry.volume += pm.volume;
        }
    }
    let mut groups: Vec<WxGroup> = map
        .into_values()
        .filter(|g| g.unit == TempUnit::Celsius)
        .collect();
    for g in &mut groups {
        g.buckets
            .sort_by(|a, b| a.lo.partial_cmp(&b.lo).unwrap_or(std::cmp::Ordering::Equal));
    }
    fn metric_ord(m: WxMetric) -> u8 {
        match m {
            WxMetric::HighTemp => 0,
            WxMetric::LowTemp => 1,
        }
    }
    groups.sort_by(|a, b| {
        a.date
            .cmp(&b.date)
            .then(a.city.cmp(&b.city))
            .then(metric_ord(a.metric).cmp(&metric_ord(b.metric)))
    });
    groups
}

// ── Stats ─────────────────────────────────────────────────────────────────────

fn norm(buckets: &[WxBucket]) -> Vec<f64> {
    let total: f64 = buckets.iter().map(|b| b.prob).sum();
    if total <= 0.0 {
        return vec![0.0; buckets.len()];
    }
    buckets.iter().map(|b| b.prob / total).collect()
}

fn implied_mean(buckets: &[WxBucket]) -> Option<f64> {
    if buckets.is_empty() {
        return None;
    }
    let weights = norm(buckets);
    if weights.iter().all(|w| *w == 0.0) {
        return None;
    }
    Some(
        buckets
            .iter()
            .zip(weights.iter())
            .map(|(b, w)| ((b.lo + b.hi) / 2.0) * w)
            .sum::<f64>(),
    )
}

/// Returns the bucket index whose cumulative weight first reaches `q`.
fn quantile_idx(buckets: &[WxBucket], q: f64) -> Option<usize> {
    let weights = norm(buckets);
    let mut acc = 0.0;
    for (i, w) in weights.iter().enumerate() {
        acc += w;
        if acc >= q {
            return Some(i);
        }
    }
    buckets.len().checked_sub(1)
}

fn modal_idx(buckets: &[WxBucket]) -> Option<usize> {
    buckets
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            a.prob
                .partial_cmp(&b.prob)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(i, _)| i)
}

// ── Render ────────────────────────────────────────────────────────────────────

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let groups = build_groups(&app.markets);
    let metric = app.weather.selected_metric;

    // Distinct dates across °C groups for the active metric.
    let mut dates: Vec<NaiveDate> = groups
        .iter()
        .filter(|g| g.metric == metric)
        .map(|g| g.date)
        .collect();
    dates.sort();
    dates.dedup();

    // Anchor selected_date if missing or stale.
    if app.weather.selected_date.is_none()
        || !dates.contains(&app.weather.selected_date.unwrap_or_default())
    {
        app.weather.selected_date = dates.first().copied();
    }

    // Visible rows: groups matching active (metric, date), with city filter.
    let active_date = app.weather.selected_date;
    let filter_lower = app.weather.city_filter.to_lowercase();
    let mut rows: Vec<&WxGroup> = groups
        .iter()
        .filter(|g| Some(g.date) == active_date && g.metric == metric)
        .filter(|g| filter_lower.is_empty() || g.city.to_lowercase().contains(&filter_lower))
        .collect();
    rows.sort_by(|a, b| a.city.cmp(&b.city));

    if app.weather.selected_city_idx >= rows.len() {
        app.weather.selected_city_idx = rows.len().saturating_sub(1);
    }

    let chunks = Layout::vertical([
        Constraint::Length(3), // header
        Constraint::Min(5),    // grid
        Constraint::Length(8), // detail panel
    ])
    .split(area);

    render_header(f, chunks[0], app, &dates);
    render_grid(f, chunks[1], app, &rows);
    render_detail(f, chunks[2], app, &rows);
}

fn render_header(f: &mut Frame, area: Rect, app: &App, dates: &[NaiveDate]) {
    let metric = app.weather.selected_metric;
    let date_label = match app.weather.selected_date {
        Some(d) => d.format("%a %b %-d, %Y").to_string(),
        None => "—".to_string(),
    };
    let total_dates = dates.len();
    let date_pos = app
        .weather
        .selected_date
        .and_then(|d| dates.iter().position(|x| *x == d))
        .map(|i| i + 1)
        .unwrap_or(0);

    let mut spans: Vec<Span> = vec![
        Span::styled(" Metric: ", Style::default().fg(theme::DIM)),
        Span::styled(
            format!("[{}]  ", metric.label()),
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("Date: ", Style::default().fg(theme::DIM)),
        Span::styled("◀ ", Style::default().fg(theme::HINT)),
        Span::styled(
            date_label,
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ▶", Style::default().fg(theme::HINT)),
        Span::styled(
            format!("  ({}/{})", date_pos, total_dates),
            Style::default().fg(theme::VERY_DIM),
        ),
    ];

    if !app.weather.city_filter.is_empty() || app.weather.city_filter_editing {
        spans.push(Span::styled("   /", Style::default().fg(theme::DIM)));
        spans.push(Span::styled(
            app.weather.city_filter.clone(),
            Style::default().fg(theme::YELLOW),
        ));
        if app.weather.city_filter_editing {
            spans.push(Span::styled("▌", Style::default().fg(theme::CYAN)));
        }
    }

    let block = Block::bordered()
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
        .title(Span::styled(
            " Weather ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ));
    f.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

const BAR_CHARS: &[char] = &[' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn bar_char(prob: f64) -> char {
    let idx = (prob.clamp(0.0, 1.0) * (BAR_CHARS.len() - 1) as f64).round() as usize;
    BAR_CHARS[idx.min(BAR_CHARS.len() - 1)]
}

fn render_grid(f: &mut Frame, area: Rect, app: &App, rows: &[&WxGroup]) {
    let block = Block::bordered()
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
        .title(Span::styled(
            " Forecast (°C) ",
            Style::default().fg(theme::DIM),
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);

    if rows.is_empty() {
        let msg = if app.markets.is_empty() {
            " loading markets… "
        } else {
            " no °C weather markets for the selected date "
        };
        f.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme::DIM))
                .alignment(Alignment::Center),
            inner,
        );
        return;
    }

    // Determine the global temperature axis across visible rows.
    let lo = rows
        .iter()
        .flat_map(|g| g.buckets.iter().map(|b| b.lo as i32))
        .min()
        .unwrap_or(0);
    let hi = rows
        .iter()
        .flat_map(|g| g.buckets.iter().map(|b| b.hi as i32))
        .max()
        .unwrap_or(0);
    let span = (hi - lo + 1).max(1) as usize;

    // City column width: longest visible name, capped at 14.
    let city_w = rows
        .iter()
        .map(|g| g.city.chars().count())
        .max()
        .unwrap_or(8)
        .clamp(6, 14);

    // Layout: [city] [axis bars] [modal °C(prob)] [vol]
    let bar_w = inner.width as usize;
    let extras_w = city_w + 2 + 16 + 8; // city + gap + modal + vol
    let usable = bar_w.saturating_sub(extras_w);
    let cell_w: usize = (usable / span).max(1);
    let bar_total: usize = cell_w * span;

    // Render axis labels (1 line)
    let mut axis_spans: Vec<Span> = vec![Span::raw(" ".repeat(city_w + 2))];
    for d in lo..=hi {
        let label = if cell_w >= 4 {
            format!("{:>3} ", d)
        } else if cell_w >= 3 {
            format!("{:>2} ", d)
        } else if cell_w == 2 {
            // alternating to avoid clutter
            if (d - lo) % 2 == 0 {
                format!("{:>2}", d)
            } else {
                "  ".to_string()
            }
        } else {
            // 1-char cells: just print last digit
            format!("{}", d.rem_euclid(10))
        };
        axis_spans.push(Span::styled(label, Style::default().fg(theme::VERY_DIM)));
    }
    let modal_w = 16;
    let vol_w = 8;
    let _ = (bar_total, modal_w, vol_w);

    let mut lines: Vec<Line> = Vec::with_capacity(rows.len() + 1);
    lines.push(Line::from(axis_spans));

    for (row_idx, g) in rows.iter().enumerate() {
        let is_sel_row = row_idx == app.weather.selected_city_idx;
        let mut spans: Vec<Span> = Vec::new();
        let city_label = truncate(&g.city, city_w);
        spans.push(Span::styled(
            format!("{:<width$}  ", city_label, width = city_w),
            Style::default()
                .fg(if is_sel_row { theme::CYAN } else { theme::TEXT })
                .add_modifier(if is_sel_row {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));

        // Map bucket lo (rounded) → prob
        let mut by_deg: std::collections::BTreeMap<i32, f64> = std::collections::BTreeMap::new();
        for b in &g.buckets {
            // For ranges, distribute the prob across all integer degrees in [lo, hi].
            let blo = b.lo.round() as i32;
            let bhi = b.hi.round() as i32;
            let n = (bhi - blo + 1).max(1) as f64;
            for d in blo..=bhi {
                *by_deg.entry(d).or_insert(0.0) += b.prob / n;
            }
        }
        let max_p = by_deg.values().copied().fold(0.0_f64, f64::max).max(1e-9);

        let modal_idx_local = modal_idx(&g.buckets);
        let modal_lo = modal_idx_local
            .and_then(|i| g.buckets.get(i))
            .map(|b| b.lo.round() as i32);
        for d in lo..=hi {
            let p = by_deg.get(&d).copied().unwrap_or(0.0);
            let intensity = p / max_p;
            let ch = bar_char(intensity);
            let fg = if is_sel_row && Some(d) == modal_lo {
                theme::YELLOW
            } else if is_sel_row {
                theme::CYAN
            } else {
                prob_color(p)
            };
            let cell: String = std::iter::repeat_n(ch, cell_w).collect();
            spans.push(Span::styled(cell, Style::default().fg(fg)));
        }

        // Modal label
        let modal_text = match modal_idx_local.and_then(|i| g.buckets.get(i)) {
            Some(b) => format!("  {:<5} {:>3.0}%", b.label, b.prob * 100.0),
            None => "  —              ".to_string(),
        };
        spans.push(Span::styled(modal_text, Style::default().fg(theme::DIM)));

        let vol_text = format!("  {:>5}", format_vol(g.volume));
        spans.push(Span::styled(vol_text, Style::default().fg(theme::VERY_DIM)));

        lines.push(Line::from(spans));
    }

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::PANEL_BG)),
        inner,
    );
}

fn render_detail(f: &mut Frame, area: Rect, app: &App, rows: &[&WxGroup]) {
    let title_label = " Distribution ";
    let block = Block::bordered()
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
        .title(Span::styled(title_label, Style::default().fg(theme::DIM)));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(g) = rows.get(app.weather.selected_city_idx) else {
        f.render_widget(
            Paragraph::new(" select a city above ").style(Style::default().fg(theme::DIM)),
            inner,
        );
        return;
    };

    let mean = implied_mean(&g.buckets);
    let p10 = quantile_idx(&g.buckets, 0.10).and_then(|i| g.buckets.get(i));
    let p50 = quantile_idx(&g.buckets, 0.50).and_then(|i| g.buckets.get(i));
    let p90 = quantile_idx(&g.buckets, 0.90).and_then(|i| g.buckets.get(i));

    let mut lines: Vec<Line> = Vec::new();

    let header = format!(
        "{} · {} · {}",
        g.city,
        g.date.format("%a %b %-d, %Y"),
        g.metric.label(),
    );
    lines.push(Line::from(Span::styled(
        header,
        Style::default()
            .fg(theme::CYAN)
            .add_modifier(Modifier::BOLD),
    )));

    // Bucket list, one Span pair per bucket.
    let mut bucket_spans: Vec<Span> = Vec::new();
    for (i, b) in g.buckets.iter().enumerate() {
        let is_sel = i == app.weather.selected_bucket_idx;
        let style = Style::default()
            .fg(prob_color(b.prob))
            .add_modifier(if is_sel {
                Modifier::REVERSED
            } else {
                Modifier::empty()
            });
        bucket_spans.push(Span::styled(
            format!(" {} {:>3.0}% ", b.label, b.prob * 100.0),
            style,
        ));
    }
    lines.push(Line::from(bucket_spans));

    let stats = format!(
        "Mean: {}    P10/P50/P90: {} / {} / {}    Σ vol: {}",
        mean.map(|v| format!("{:.1}°C", v))
            .unwrap_or_else(|| "—".into()),
        p10.map(|b| b.label.clone()).unwrap_or_else(|| "—".into()),
        p50.map(|b| b.label.clone()).unwrap_or_else(|| "—".into()),
        p90.map(|b| b.label.clone()).unwrap_or_else(|| "—".into()),
        format_vol(g.volume),
    );
    lines.push(Line::from(Span::styled(
        stats,
        Style::default().fg(theme::TEXT),
    )));

    let hint = " Tab/Shift-Tab pick bucket · b buy · Enter open market ";
    lines.push(Line::from(Span::styled(
        hint,
        Style::default().fg(theme::HINT),
    )));

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::PANEL_BG)),
        inner,
    );
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn prob_color(p: f64) -> Color {
    if p >= 0.30 {
        theme::GREEN
    } else if p >= 0.10 {
        theme::CYAN
    } else if p > 0.0 {
        theme::DIM
    } else {
        theme::VERY_DIM
    }
}

fn truncate(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn format_vol(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("${:.1}M", v / 1_000_000.0)
    } else if v >= 1_000.0 {
        format!("${:.0}k", v / 1_000.0)
    } else if v > 0.0 {
        format!("${:.0}", v)
    } else {
        "—".to_string()
    }
}

// ── Helpers exposed to keys.rs ───────────────────────────────────────────────

/// Returns the rows currently visible in the grid for the active metric/date,
/// after applying the city filter. Used by the key handler to drive selection
/// and bucket drill-down.
pub fn visible_rows(app: &App) -> Vec<WxGroup> {
    let groups = build_groups(&app.markets);
    let metric = app.weather.selected_metric;
    let active_date = app.weather.selected_date;
    let filter_lower = app.weather.city_filter.to_lowercase();
    let mut rows: Vec<WxGroup> = groups
        .into_iter()
        .filter(|g| Some(g.date) == active_date && g.metric == metric)
        .filter(|g| filter_lower.is_empty() || g.city.to_lowercase().contains(&filter_lower))
        .collect();
    rows.sort_by(|a, b| a.city.cmp(&b.city));
    rows
}

/// All distinct (sorted) dates with at least one °C weather group for the
/// active metric. Used to drive ←/→ date cycling.
pub fn visible_dates(app: &App) -> Vec<NaiveDate> {
    let groups = build_groups(&app.markets);
    let metric = app.weather.selected_metric;
    let mut dates: Vec<NaiveDate> = groups
        .iter()
        .filter(|g| g.metric == metric)
        .map(|g| g.date)
        .collect();
    dates.sort();
    dates.dedup();
    dates
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Market, MarketStatus, Outcome};

    fn mk(question: &str, slug: &str, yes_price: f64) -> Market {
        Market {
            condition_id: format!("c-{}", slug),
            question: question.to_string(),
            description: Some(
                "Resolution source: https://www.wunderground.com/history/daily/it/milan/LIMC"
                    .to_string(),
            ),
            slug: slug.to_string(),
            group_slug: String::new(),
            status: MarketStatus::Active,
            end_date: None,
            volume: 1000.0,
            liquidity: 0.0,
            outcomes: vec![
                Outcome {
                    name: "Yes".to_string(),
                    token_id: "tok-yes".to_string(),
                    price: yes_price,
                    bid: yes_price,
                    ask: yes_price,
                    bid_depth: 0.0,
                    ask_depth: 0.0,
                },
                Outcome {
                    name: "No".to_string(),
                    token_id: "tok-no".to_string(),
                    price: 1.0 - yes_price,
                    bid: 1.0 - yes_price,
                    ask: 1.0 - yes_price,
                    bid_depth: 0.0,
                    ask_depth: 0.0,
                },
            ],
            category: None,
            tags: vec![],
            neg_risk: false,
        }
    }

    #[test]
    fn parses_celsius_single_value() {
        let m = mk(
            "Will the highest temperature in Milan be 16°C on May 1?",
            "highest-temperature-in-milan-on-may-1-2026-16c",
            0.25,
        );
        let p = parse_market(&m).expect("celsius single should parse");
        assert_eq!(p.city, "Milan");
        assert_eq!(p.unit, TempUnit::Celsius);
        assert_eq!(p.metric, WxMetric::HighTemp);
        assert!((p.bucket.lo - 16.0).abs() < 1e-9);
        assert!((p.bucket.hi - 16.0).abs() < 1e-9);
        assert_eq!(p.bucket.label, "16°");
    }

    #[test]
    fn parses_fahrenheit_range() {
        let mut m = mk(
            "Will the highest temperature in Seattle be between 70-71°F on April 29?",
            "highest-temperature-in-seattle-on-april-29-2026-70-71f",
            0.10,
        );
        m.description = Some(
            "Resolution source: https://www.wunderground.com/history/daily/us/wa/seatac/KSEA"
                .to_string(),
        );
        let p = parse_market(&m).expect("fahrenheit range should parse");
        assert_eq!(p.unit, TempUnit::Fahrenheit);
        assert!((p.bucket.lo - 70.0).abs() < 1e-9);
        assert!((p.bucket.hi - 71.0).abs() < 1e-9);
        assert_eq!(p.bucket.label, "70-71°");
    }

    #[test]
    fn parses_lowest_metric() {
        let m = mk(
            "Will the lowest temperature in Miami be between 72-73°F on April 28?",
            "lowest-temperature-in-miami-on-april-28-2026-72-73f",
            0.05,
        );
        let p = parse_market(&m).expect("lowest should parse");
        assert_eq!(p.metric, WxMetric::LowTemp);
    }

    #[test]
    fn rejects_non_weather_market() {
        let m = mk("Will Bitcoin hit $100k by year end?", "btc-100k-eoy", 0.4);
        assert!(parse_market(&m).is_none());
    }

    #[test]
    fn build_groups_keeps_only_celsius() {
        let mkts = vec![
            mk(
                "Will the highest temperature in Milan be 14°C on May 1?",
                "highest-temperature-in-milan-on-may-1-2026-14c",
                0.20,
            ),
            mk(
                "Will the highest temperature in Milan be 15°C on May 1?",
                "highest-temperature-in-milan-on-may-1-2026-15c",
                0.30,
            ),
            mk(
                "Will the highest temperature in Seattle be between 70-71°F on May 1?",
                "highest-temperature-in-seattle-on-may-1-2026-70-71f",
                0.15,
            ),
        ];
        let groups = build_groups(&mkts);
        assert_eq!(groups.len(), 1, "fahrenheit group filtered out in v1");
        assert_eq!(groups[0].city, "Milan");
        assert_eq!(groups[0].buckets.len(), 2);
    }

    #[test]
    fn implied_mean_reasonable() {
        let buckets = vec![
            WxBucket {
                lo: 14.0,
                hi: 14.0,
                label: "14°".into(),
                prob: 0.2,
                token_id: String::new(),
            },
            WxBucket {
                lo: 15.0,
                hi: 15.0,
                label: "15°".into(),
                prob: 0.5,
                token_id: String::new(),
            },
            WxBucket {
                lo: 16.0,
                hi: 16.0,
                label: "16°".into(),
                prob: 0.3,
                token_id: String::new(),
            },
        ];
        let mean = implied_mean(&buckets).unwrap();
        assert!((mean - 15.1).abs() < 0.05);
    }
}
