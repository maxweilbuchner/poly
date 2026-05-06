//! Weather tab — forecast grid over Polymarket weather markets.
//!
//! Each weather market is a binary Yes/No bet on a single temperature value
//! (or 1° range), e.g. "Will the highest temperature in London be 14°C on
//! May 7?". This screen groups those binary markets by (city, date, metric,
//! unit) and renders one row per city with one column per integer temperature
//! that has at least one market — a flat probability matrix with cell-level
//! selection.
//!
//! The user toggles between °C (metric) and °F (imperial) markets with `t`,
//! between high-temp and low-temp markets with `m`, cycles through dates
//! with `d`, and drills into any cell with arrow keys + Enter.

use chrono::NaiveDate;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

use crate::tui::{theme, App, TempUnit, WxMetric};
use crate::types::Market;
use crate::weather::{lookup_airport, resolution_date, weather_location};

// ── Parsing ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct WxBucket {
    /// Lower edge of the temperature bucket, in the question's stated unit.
    pub temp: i32,
    pub prob: f64,
    pub condition_id: String,
    /// Yes-outcome token ID — kept for future bucket-targeted buy/sell flow.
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
    /// One bucket per binary market in the group, sorted by temp ascending.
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

/// Extract the lower-edge integer temperature from a question. For ranges like
/// "between 70-71°F" we use the lower edge.
fn parse_temp(q: &str, unit: TempUnit) -> Option<i32> {
    let unit_str = unit.label();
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

/// Group parsed markets into per-(city, date, metric, unit) groups.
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

// ── Selection model ──────────────────────────────────────────────────────────

/// The slice of `WxGroup`s currently visible in the grid (one per city) along
/// with the column axis (sorted distinct integer temps with ≥1 market).
pub struct GridView {
    pub dates: Vec<NaiveDate>,
    pub date_idx: usize,
    pub rows: Vec<WxGroup>,
    pub cols: Vec<i32>,
}

pub fn build_view(app: &App) -> GridView {
    let groups = build_groups(&app.markets);
    let metric = app.weather.selected_metric;
    let unit = app.weather.selected_unit;

    // Distinct dates across the active (metric, unit).
    let mut dates: Vec<NaiveDate> = groups
        .iter()
        .filter(|g| g.metric == metric && g.unit == unit)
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
        .filter(|g| g.metric == metric && g.unit == unit && Some(g.date) == active_date)
        .collect();
    rows.sort_by(|a, b| {
        utc_offset_minutes(&a.icao)
            .cmp(&utc_offset_minutes(&b.icao))
            .then(a.city.cmp(&b.city))
    });

    // Columns = union of integer temps across visible rows, sorted ascending.
    use std::collections::BTreeSet;
    let mut col_set: BTreeSet<i32> = BTreeSet::new();
    for g in &rows {
        for b in &g.buckets {
            col_set.insert(b.temp);
        }
    }
    let cols: Vec<i32> = col_set.into_iter().collect();

    GridView {
        dates,
        date_idx,
        rows,
        cols,
    }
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
    let metric = app.weather.selected_metric;
    let unit = app.weather.selected_unit;

    let bold_cyan = Style::default()
        .fg(theme::CYAN)
        .add_modifier(Modifier::BOLD);
    let mut spans: Vec<Span> = vec![
        Span::styled(" metric mode: ", Style::default().fg(theme::DIM)),
        Span::styled(metric.label(), bold_cyan),
        Span::styled("    unit: ", Style::default().fg(theme::DIM)),
        Span::styled(unit.label(), bold_cyan),
        Span::styled("    Date: ", Style::default().fg(theme::DIM)),
    ];

    if view.dates.is_empty() {
        spans.push(Span::styled("—", Style::default().fg(theme::VERY_DIM)));
    } else {
        for (i, d) in view.dates.iter().enumerate() {
            if i > 0 {
                spans.push(Span::styled(" - ", Style::default().fg(theme::VERY_DIM)));
            }
            let label = d.format("%a %-d %b").to_string();
            let is_active = i == view.date_idx;
            let style = if is_active {
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(theme::DIM)
            };
            spans.push(Span::styled(label, style));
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
            " no markets for the selected metric/unit/date "
        };
        f.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme::DIM))
                .alignment(Alignment::Center),
            inner,
        );
        return;
    }

    // Each temp column renders 4 chars of content ("  8°", " 31%", "100%",
    // "   ·") followed by a 1-char gap, so headers and data line up vertically.
    let city_w = view
        .rows
        .iter()
        .map(|g| g.city.chars().count())
        .max()
        .unwrap_or(8)
        .clamp(6, 18);
    let time_w = 9; // "12:34 am " — chrono format is `h:mm am/pm` (≤8 chars) + sep
    let vol_w = 8;

    let mut lines: Vec<Line> = Vec::new();

    // Header row: "Location  hh:mm xm  T°  T° ...  Volume"
    let mut hdr: Vec<Span> = vec![
        Span::styled(
            format!("{:<width$}", "Location", width = city_w),
            Style::default().fg(theme::DIM),
        ),
        Span::styled(
            format!("{:<width$}", "", width = time_w),
            Style::default().fg(theme::DIM),
        ),
    ];
    for &t in &view.cols {
        // 3-char temperature, then ° char, then trailing space → 5 chars total
        // (the ° glyph is 1 column wide in monospace terminals).
        let cell = format!("{:>3}° ", t);
        hdr.push(Span::styled(cell, Style::default().fg(theme::DIM)));
    }
    hdr.push(Span::styled(
        format!("  {:>w$}", "Volume", w = vol_w),
        Style::default().fg(theme::DIM),
    ));
    lines.push(Line::from(hdr));

    // Body: one line per city.
    for (row_i, g) in view.rows.iter().enumerate() {
        let is_sel_row = row_i == app.weather.selected_row;
        let city_label = truncate(&g.city, city_w);
        let time_label = lookup_airport(&g.icao)
            .and_then(crate::weather::local_time_now)
            .unwrap_or_default();

        let mut spans: Vec<Span> = Vec::new();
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
        spans.push(Span::styled(
            format!("{:<width$}", time_label, width = time_w),
            Style::default().fg(theme::VERY_DIM),
        ));

        // Build a temp → bucket map for this row.
        let by_temp: std::collections::HashMap<i32, &WxBucket> =
            g.buckets.iter().map(|b| (b.temp, b)).collect();

        for (col_i, &t) in view.cols.iter().enumerate() {
            let is_sel_cell =
                is_sel_row && col_i == app.weather.selected_col && !view.cols.is_empty();
            // 4-char content cell aligned with the 4-char header label
            // (e.g. "  8°"). Cells: " 31%", "100%", "  0%", "   ·".
            let (content, has_market) = match by_temp.get(&t) {
                Some(b) => (format!("{:>3}%", (b.prob * 100.0).round() as i32), true),
                None => ("   ·".to_string(), false),
            };
            let fg = match by_temp.get(&t) {
                Some(b) => prob_color(b.prob),
                None => theme::VERY_DIM,
            };
            let mut content_style = Style::default().fg(fg);
            if is_sel_cell {
                content_style = Style::default()
                    .bg(theme::BORDER_ACTIVE)
                    .fg(if has_market { theme::TEXT } else { theme::HINT })
                    .add_modifier(Modifier::BOLD);
            }
            // Render content + separating space. Selection background covers
            // only the 4-char content, not the trailing gap.
            spans.push(Span::styled(content, content_style));
            spans.push(Span::raw(" "));
        }

        spans.push(Span::styled(
            format!("  {:>w$}", format_vol(g.volume), w = vol_w),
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

/// The condition_id of the cell currently selected by `(row, col)`, or None
/// when the cell has no market. Used by the Enter key handler.
pub fn selected_condition_id(app: &App) -> Option<String> {
    let view = build_view(app);
    let row = view.rows.get(app.weather.selected_row)?;
    let temp = view.cols.get(app.weather.selected_col).copied()?;
    row.buckets
        .iter()
        .find(|b| b.temp == temp)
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
        let p = parse_market(&m).expect("celsius single should parse");
        assert_eq!(p.city, "Milan");
        assert_eq!(p.unit, TempUnit::Celsius);
        assert_eq!(p.metric, WxMetric::HighTemp);
        assert_eq!(p.bucket.temp, 16);
    }

    #[test]
    fn parses_fahrenheit_range_picks_lower_edge() {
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
        assert_eq!(p.bucket.temp, 70);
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
    fn build_groups_partitions_by_unit() {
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
        assert_eq!(groups.len(), 2, "celsius + fahrenheit are separate groups");
        let milan = groups.iter().find(|g| g.city == "Milan").unwrap();
        assert_eq!(milan.unit, TempUnit::Celsius);
        assert_eq!(milan.buckets.len(), 2);
    }
}
