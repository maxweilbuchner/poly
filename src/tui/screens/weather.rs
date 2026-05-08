//! Weather tab — forecast matrix over Polymarket weather markets.
//!
//! Rows = cities (sorted by airport local time-of-day). Columns = integer
//! temperatures with at least one ≥1% market for the active filters. Cells =
//! the Yes-price for `(city, date, metric, unit, temp)`. Empty cells render
//! as `·`. Two cyclers in the header drive the visible slice:
//!
//! - `t` cycles unit:    metric → imperial → both
//! - `m` cycles mode:    high   → low      → both
//!
//! With either filter set to `both`, columns and rows partition along the
//! corresponding axis (temp columns gain a `C`/`F` suffix, city rows split
//! into one entry per metric).

use chrono::NaiveDate;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

use crate::tui::{theme, App, MetricFilter, TempUnit, UnitFilter, WxMetric};
use crate::types::Market;
use crate::weather::{lookup_airport, resolution_date, weather_location};

// ── Parsing ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct WxBucket {
    pub temp: i32,
    pub prob: f64,
    pub condition_id: String,
    #[allow(dead_code)]
    pub token_id: String,
}

#[derive(Debug, Clone)]
pub struct WxGroup {
    pub city: String,
    pub icao: String,
    pub date: NaiveDate,
    pub metric: WxMetric,
    pub unit: TempUnit,
    pub buckets: Vec<WxBucket>,
    pub volume: f64,
}

#[derive(Debug, Clone)]
struct ParsedMarket {
    city: String,
    icao: String,
    date: NaiveDate,
    metric: WxMetric,
    unit: TempUnit,
    bucket: WxBucket,
    volume: f64,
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
    let temp = parse_temp(q, unit)?;
    let yes = m
        .outcomes
        .iter()
        .find(|o| o.name.eq_ignore_ascii_case("Yes"))?;

    Some(ParsedMarket {
        city: loc.display,
        icao: loc.icao,
        date,
        metric,
        unit,
        bucket: WxBucket {
            temp,
            prob: yes.price,
            condition_id: m.condition_id.clone(),
            token_id: yes.token_id.clone(),
        },
        volume: m.volume,
    })
}

fn parse_temp(q: &str, unit: TempUnit) -> Option<i32> {
    let unit_str = match unit {
        TempUnit::Celsius => "°C",
        TempUnit::Fahrenheit => "°F",
    };
    let cut = q.find(unit_str)?;
    let head = &q[..cut];
    let token: String = head
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '.')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let token = token.trim_matches('-');
    let lo = token.split_once('-').map(|(a, _)| a).unwrap_or(token);
    lo.parse::<f64>().ok().map(|v| v.round() as i32)
}

pub fn build_groups(markets: &[Market]) -> Vec<WxGroup> {
    use std::collections::HashMap;
    let mut map: HashMap<(String, NaiveDate, WxMetric, TempUnit), WxGroup> = HashMap::new();
    for m in markets {
        if let Some(pm) = parse_market(m) {
            let key = (pm.city.clone(), pm.date, pm.metric, pm.unit);
            let entry = map.entry(key).or_insert_with(|| WxGroup {
                city: pm.city.clone(),
                icao: pm.icao.clone(),
                date: pm.date,
                metric: pm.metric,
                unit: pm.unit,
                buckets: Vec::new(),
                volume: 0.0,
            });
            entry.buckets.push(pm.bucket);
            entry.volume += pm.volume;
        }
    }
    let mut groups: Vec<WxGroup> = map.into_values().collect();
    for g in &mut groups {
        g.buckets.sort_by_key(|b| b.temp);
        g.buckets.dedup_by_key(|b| b.temp);
    }
    groups
}

// ── View model ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColKey {
    pub temp: i32,
    pub unit: TempUnit,
}

pub struct GridView {
    pub dates: Vec<NaiveDate>,
    pub date_idx: usize,
    pub rows: Vec<WxGroup>,
    pub cols: Vec<ColKey>,
    /// True when the unit filter is set to `Both`, so column labels need the
    /// C/F suffix to disambiguate.
    pub show_unit_suffix: bool,
    /// True when the metric filter is set to `Both`, so the row label needs
    /// to indicate which side (H/L) each entry belongs to.
    pub show_metric_col: bool,
}

pub fn build_view(app: &App) -> GridView {
    let groups = build_groups(&app.markets);
    let mf = app.weather.metric_filter;
    let uf = app.weather.unit_filter;

    let mut dates: Vec<NaiveDate> = groups
        .iter()
        .filter(|g| mf.matches(g.metric) && uf.matches(g.unit))
        .map(|g| g.date)
        .collect();
    dates.sort();
    dates.dedup();

    let date_idx = if dates.is_empty() {
        0
    } else {
        app.weather.selected_date_idx.min(dates.len() - 1)
    };
    let active_date = dates.get(date_idx).copied();

    let mut rows: Vec<WxGroup> = groups
        .into_iter()
        .filter(|g| mf.matches(g.metric) && uf.matches(g.unit) && Some(g.date) == active_date)
        .filter(|g| g.buckets.iter().any(|b| pct_round(b.prob) >= 1))
        .collect();
    rows.sort_by(|a, b| {
        utc_offset_minutes(&a.icao)
            .cmp(&utc_offset_minutes(&b.icao))
            .then(a.city.cmp(&b.city))
            .then(metric_ord(a.metric).cmp(&metric_ord(b.metric)))
    });

    // Columns = (temp, unit) pairs, sorted by unit (Celsius first) then temp.
    // Hide columns where every present cell rounds to 0% — those are
    // visually indistinguishable from "no value" and were just adding noise.
    use std::collections::BTreeSet;
    let mut col_set: BTreeSet<(u8, i32)> = BTreeSet::new();
    for g in &rows {
        for b in &g.buckets {
            if pct_round(b.prob) >= 1 {
                col_set.insert((unit_ord(g.unit), b.temp));
            }
        }
    }
    let cols: Vec<ColKey> = col_set
        .into_iter()
        .map(|(uo, temp)| ColKey {
            temp,
            unit: if uo == 0 {
                TempUnit::Celsius
            } else {
                TempUnit::Fahrenheit
            },
        })
        .collect();

    GridView {
        dates,
        date_idx,
        rows,
        cols,
        show_unit_suffix: uf == UnitFilter::Both,
        show_metric_col: mf == MetricFilter::Both,
    }
}

fn metric_ord(m: WxMetric) -> u8 {
    match m {
        WxMetric::HighTemp => 0,
        WxMetric::LowTemp => 1,
    }
}

fn unit_ord(u: TempUnit) -> u8 {
    match u {
        TempUnit::Celsius => 0,
        TempUnit::Fahrenheit => 1,
    }
}

fn pct_round(p: f64) -> i32 {
    (p * 100.0).round() as i32
}

fn utc_offset_minutes(icao: &str) -> i32 {
    let Some(ap) = lookup_airport(icao) else {
        return 0;
    };
    let Ok(tz): Result<chrono_tz::Tz, _> = ap.tz.parse() else {
        return 0;
    };
    use chrono::Offset;
    chrono::Utc::now()
        .with_timezone(&tz)
        .offset()
        .fix()
        .local_minus_utc()
        / 60
}

// ── Render ────────────────────────────────────────────────────────────────────

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let view = build_view(app);

    // Anchor selection inside current view.
    if view.rows.is_empty() {
        app.weather.selected_row = 0;
    } else if app.weather.selected_row >= view.rows.len() {
        app.weather.selected_row = view.rows.len() - 1;
    }
    if view.cols.is_empty() {
        app.weather.selected_col = 0;
    } else if app.weather.selected_col >= view.cols.len() {
        app.weather.selected_col = view.cols.len() - 1;
    }

    let chunks = Layout::vertical([
        Constraint::Length(3), // header bar
        Constraint::Min(3),    // forecast grid
    ])
    .split(area);

    render_header(f, chunks[0], app, &view);
    render_grid(f, chunks[1], app, &view);
}

fn render_header(f: &mut Frame, area: Rect, app: &App, view: &GridView) {
    let bold_cyan = Style::default()
        .fg(theme::CYAN)
        .add_modifier(Modifier::BOLD);
    let dim = Style::default().fg(theme::DIM);

    let mut spans: Vec<Span> = vec![
        Span::styled(" unit: ", dim),
        Span::styled(app.weather.unit_filter.label(), bold_cyan),
        Span::styled("    mode: ", dim),
        Span::styled(app.weather.metric_filter.label(), bold_cyan),
        Span::styled("    Date: ", dim),
    ];

    if view.dates.is_empty() {
        spans.push(Span::styled("—", Style::default().fg(theme::VERY_DIM)));
    } else {
        for (i, d) in view.dates.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" - ", Style::default().fg(theme::VERY_DIM)));
            }
            let label = d.format("%a %-d %b").to_string();
            let style = if i == view.date_idx {
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(theme::DIM)
            };
            spans.push(Span::styled(label, style));
        }
    }

    if let Some(t) = app.markets_refreshed_at {
        let secs = t.elapsed().as_secs();
        let stale = secs >= app.refresh_interval_secs * 3;
        let color = if stale { theme::RED } else { theme::VERY_DIM };
        spans.push(Span::styled(
            format!("    updated {}s ago", secs),
            Style::default().fg(color),
        ));
    }

    let block = Block::bordered()
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
        .title(Span::styled(" Weather ", bold_cyan));
    f.render_widget(Paragraph::new(Line::from(spans)).block(block), area);
}

const LEFT_PAD: usize = 1; // single-space indent inside the Forecast block
const TIME_W: usize = 9; // "12:34 am " — chrono format ≤8 chars + sep
const VOL_W: usize = 8;
const VOL_GAP: usize = 2;
const CITY_GAP: usize = 1; // guaranteed gap between longest city and the time col
const MIN_CELL_W: usize = 5; // 4-char content + 1-char gap

fn render_grid(f: &mut Frame, area: Rect, app: &App, view: &GridView) {
    let block = Block::bordered()
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG))
        .title(Span::styled(" Forecast ", Style::default().fg(theme::DIM)));
    let inner = block.inner(area);
    f.render_widget(block, area);

    if view.rows.is_empty() {
        let msg = if app.markets.is_empty() {
            " loading markets… "
        } else {
            " no markets for the selected filters "
        };
        f.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme::DIM))
                .alignment(Alignment::Center),
            inner,
        );
        return;
    }

    let city_w = view
        .rows
        .iter()
        .map(|g| g.city.chars().count())
        .max()
        .unwrap_or(8)
        .clamp(6, 18)
        + CITY_GAP;
    let metric_col_w = if view.show_metric_col { 3 } else { 0 }; // " H " / " L "
    let total_w = inner.width as usize;
    let reserved = LEFT_PAD + city_w + metric_col_w + TIME_W + VOL_GAP + VOL_W;
    let cells_area = total_w.saturating_sub(reserved);

    // Cell width grows to fill available width (min 5 = 4 content + 1 gap).
    let n_cols = view.cols.len().max(1);
    let cell_w = (cells_area / n_cols).max(MIN_CELL_W);

    let mut lines: Vec<Line> = Vec::new();

    // Header row.
    let mut hdr: Vec<Span> = vec![
        Span::raw(" ".repeat(LEFT_PAD)),
        Span::styled(
            format!("{:<width$}", "Location", width = city_w),
            Style::default().fg(theme::DIM),
        ),
    ];
    if view.show_metric_col {
        hdr.push(Span::styled(
            format!("{:<width$}", "M", width = metric_col_w),
            Style::default().fg(theme::DIM),
        ));
    }
    hdr.push(Span::styled(
        format!("{:<width$}", "", width = TIME_W),
        Style::default().fg(theme::DIM),
    ));
    for c in &view.cols {
        let label = if view.show_unit_suffix {
            format!("{:>3}°{}", c.temp, c.unit.short())
        } else {
            format!("{:>3}°", c.temp)
        };
        hdr.push(Span::styled(
            pad_right(label, cell_w),
            Style::default().fg(theme::DIM),
        ));
    }
    hdr.push(Span::styled(
        format!("{:<gap$}{:>w$}", "", "Volume", gap = VOL_GAP, w = VOL_W),
        Style::default().fg(theme::DIM),
    ));
    lines.push(Line::from(hdr));

    // Body rows.
    for (row_i, g) in view.rows.iter().enumerate() {
        let is_sel_row = row_i == app.weather.selected_row;
        let city_label = truncate(&g.city, city_w - CITY_GAP);
        let time_label = lookup_airport(&g.icao)
            .and_then(crate::weather::local_time_now)
            .unwrap_or_default();

        let mut spans: Vec<Span> = Vec::new();
        spans.push(Span::raw(" ".repeat(LEFT_PAD)));

        let city_style = if is_sel_row {
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::TEXT)
        };
        spans.push(Span::styled(
            format!("{:<width$}", city_label, width = city_w),
            city_style,
        ));
        if view.show_metric_col {
            let m_label = match g.metric {
                WxMetric::HighTemp => "H",
                WxMetric::LowTemp => "L",
            };
            spans.push(Span::styled(
                format!("{:<width$}", m_label, width = metric_col_w),
                Style::default().fg(theme::HINT),
            ));
        }
        spans.push(Span::styled(
            format!("{:<width$}", time_label, width = TIME_W),
            Style::default().fg(theme::VERY_DIM),
        ));

        // Build a per-row temp+unit → bucket lookup.
        let by_key: std::collections::HashMap<(i32, TempUnit), &WxBucket> =
            g.buckets.iter().map(|b| ((b.temp, g.unit), b)).collect();

        for (col_i, c) in view.cols.iter().enumerate() {
            let is_sel_cell = is_sel_row && col_i == app.weather.selected_col;
            let bkt = by_key.get(&(c.temp, c.unit));
            let pct = bkt.map(|b| pct_round(b.prob)).unwrap_or(0);
            let has_market = bkt.is_some() && pct >= 1;
            let content = if has_market {
                format!("{:>3}%", pct)
            } else {
                "   ·".to_string()
            };
            let fg = if has_market {
                prob_color(bkt.unwrap().prob)
            } else {
                theme::VERY_DIM
            };
            let mut content_style = Style::default().fg(fg);
            if is_sel_cell {
                content_style = Style::default()
                    .bg(theme::BORDER_ACTIVE)
                    .fg(if has_market { theme::TEXT } else { theme::HINT })
                    .add_modifier(Modifier::BOLD);
            }
            spans.push(Span::styled(content, content_style));
            // Gap between cells (cell_w - 4 chars of trailing space).
            spans.push(Span::raw(" ".repeat(cell_w - 4)));
        }

        spans.push(Span::styled(
            format!(
                "{:<gap$}{:>w$}",
                "",
                format_vol(g.volume),
                gap = VOL_GAP,
                w = VOL_W
            ),
            Style::default().fg(theme::VERY_DIM),
        ));

        lines.push(Line::from(spans));
    }

    f.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::PANEL_BG)),
        inner,
    );
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn prob_color(p: f64) -> Color {
    if p >= 0.50 {
        theme::GREEN
    } else if p >= 0.20 {
        theme::CYAN
    } else if p >= 0.05 {
        theme::TEXT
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

fn pad_right(mut s: String, width: usize) -> String {
    let n = s.chars().count();
    if n < width {
        s.extend(std::iter::repeat_n(' ', width - n));
    }
    s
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

pub fn selected_condition_id(app: &App) -> Option<String> {
    let view = build_view(app);
    let row = view.rows.get(app.weather.selected_row)?;
    let col = view.cols.get(app.weather.selected_col)?;
    if col.unit != row.unit {
        return None;
    }
    row.buckets
        .iter()
        .find(|b| b.temp == col.temp)
        .map(|b| b.condition_id.clone())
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
        let p = parse_market(&m).unwrap();
        assert_eq!(p.city, "Milan");
        assert_eq!(p.unit, TempUnit::Celsius);
        assert_eq!(p.metric, WxMetric::HighTemp);
        assert_eq!(p.bucket.temp, 16);
    }

    #[test]
    fn parses_fahrenheit_range_lower_edge() {
        let mut m = mk(
            "Will the highest temperature in Seattle be between 70-71°F on April 29?",
            "highest-temperature-in-seattle-on-april-29-2026-70-71f",
            0.10,
        );
        m.description = Some(
            "Resolution source: https://www.wunderground.com/history/daily/us/wa/seatac/KSEA"
                .to_string(),
        );
        let p = parse_market(&m).unwrap();
        assert_eq!(p.unit, TempUnit::Fahrenheit);
        assert_eq!(p.bucket.temp, 70);
    }

    #[test]
    fn parses_lowest_metric() {
        let m = mk(
            "Will the lowest temperature in Miami be between 72-73°F on April 28?",
            "lowest-temperature-in-miami-on-april-28-2026-72-73f",
            0.05,
        );
        let p = parse_market(&m).unwrap();
        assert_eq!(p.metric, WxMetric::LowTemp);
    }

    #[test]
    fn rejects_non_weather_market() {
        let m = mk("Will Bitcoin hit $100k?", "btc-100k", 0.4);
        assert!(parse_market(&m).is_none());
    }

    #[test]
    fn unit_filter_partitions() {
        let mkts = vec![
            mk(
                "Will the highest temperature in Milan be 14°C on May 1?",
                "highest-temperature-in-milan-on-may-1-2026-14c",
                0.20,
            ),
            mk(
                "Will the highest temperature in Seattle be between 70-71°F on May 1?",
                "highest-temperature-in-seattle-on-may-1-2026-70-71f",
                0.15,
            ),
        ];
        let groups = build_groups(&mkts);
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g.unit == TempUnit::Celsius));
        assert!(groups.iter().any(|g| g.unit == TempUnit::Fahrenheit));
    }
}
