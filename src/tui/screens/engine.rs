//! Engine tab — a read-only audit window on the strategy engine (`poly engine`).
//!
//! The engine runs headless; until now its only window was `poly engine status`.
//! This tab shows the same ledger performance summary plus the two things a
//! status printout cannot: whether the trailing-EV kill switch is armed right
//! now, and the recent decision trail — including the intents the risk manager
//! *refused* and why. Nothing here mutates engine state; the panels are built
//! from a snapshot loaded off the render thread (`tasks::spawn_engine_status`).
//!
//! Panels drop from the bottom of the priority list as the terminal shrinks:
//! the decisions table always survives, then the ledger summary, then risk,
//! then the sparkline.

use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Row, Sparkline, Table},
    Frame,
};

use crate::engine::ledger::{metrics, portfolio_state, EngineAuditKind, EngineTrade, TradeStatus};
use crate::tui::state::EngineSnapshot;
use crate::tui::{theme, App};

/// How many resolved trades the sparkline plots (most recent last).
const SPARK_POINTS: usize = 60;
/// Bar height resolution the normalized series is scaled into.
const SPARK_SCALE: u64 = 100;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let block = Block::bordered()
        .title(Span::styled(
            " Engine ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let Some(snapshot) = app.engine_snapshot.clone() else {
        render_empty(f, inner);
        return;
    };

    let series = trailing_ev_series(
        &snapshot.trades,
        snapshot.risk.kill_trailing_n,
        SPARK_POINTS,
    );

    // Panel budget: 4 rows of summary, 4 of risk, 3 of sparkline. Each is
    // dropped rather than squeezed once the window can no longer afford it.
    let show_summary = inner.height >= 8;
    let show_risk = inner.height >= 12;
    let show_spark = inner.height >= 17 && series.len() >= 2;

    let mut constraints: Vec<Constraint> = Vec::new();
    if show_summary {
        constraints.push(Constraint::Length(4));
    }
    if show_risk {
        constraints.push(Constraint::Length(4));
    }
    if show_spark {
        constraints.push(Constraint::Length(3));
    }
    constraints.push(Constraint::Min(0));
    let chunks = Layout::vertical(constraints).split(inner);

    let mut next = 0usize;
    if show_summary {
        render_summary(f, chunks[next], &snapshot);
        next += 1;
    }
    if show_risk {
        render_risk(f, chunks[next], &snapshot);
        next += 1;
    }
    if show_spark {
        render_sparkline(f, chunks[next], &series, snapshot.risk.kill_min_ev);
        next += 1;
    }
    render_decisions(f, chunks[next], app);
}

// ── Panels ────────────────────────────────────────────────────────────────────

fn render_empty(f: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Reading the engine ledger…",
                Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Nothing appears until `poly engine run <strategy>` has traded at least once.",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_summary(f: &mut Frame, area: Rect, snapshot: &EngineSnapshot) {
    let m = metrics(&snapshot.trades);
    let pnl_style = Style::default().fg(if m.realized >= 0.0 {
        theme::GREEN
    } else {
        theme::RED
    });

    let mut first: Vec<Span> = vec![Span::raw("  ")];
    first.extend(field("trades", format!("{} ({} open)", m.trades, m.open)));
    first.extend(field("wins/losses", format!("{}/{}", m.wins, m.losses)));
    first.extend(field("win rate", opt_pct(m.win_rate)));
    first.extend(field("avg PnL", opt_usd(m.avg_pnl)));

    let mut second: Vec<Span> = vec![
        Span::raw("  "),
        Span::styled("realized ", Style::default().fg(theme::DIM)),
        Span::styled(usd(m.realized), pnl_style),
        Span::raw("   "),
    ];
    second.extend(field("profit factor", opt_ratio(m.profit_factor)));
    second.extend(field("max drawdown", usd(m.max_drawdown)));
    second.extend(field("open exposure", usd(m.open_exposure)));

    let lines = vec![
        section_title("Ledger"),
        Line::from(first),
        Line::from(second),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_risk(f: &mut Frame, area: Rect, snapshot: &EngineSnapshot) {
    let cfg = &snapshot.risk;
    let p = portfolio_state(&snapshot.trades, cfg.kill_trailing_n);

    // Mirrors `RiskManager::approve`: no verdict until the window has filled,
    // and the switch trips strictly below the configured minimum EV.
    let (state_label, state_style, ev_text) = match p.trailing_ev {
        None => (
            "NO VERDICT",
            Style::default().fg(theme::DIM),
            format!(
                "fewer than {} resolved trades — trading allowed",
                cfg.kill_trailing_n
            ),
        ),
        Some(ev) if ev < cfg.kill_min_ev => (
            "TRIPPED",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
            format!(
                "trailing EV {} < min {}",
                usd_precise(ev),
                usd_precise(cfg.kill_min_ev)
            ),
        ),
        Some(ev) => (
            "ARMED",
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
            format!(
                "trailing EV {} ≥ min {}",
                usd_precise(ev),
                usd_precise(cfg.kill_min_ev)
            ),
        ),
    };

    let mut second: Vec<Span> = vec![Span::raw("  ")];
    second.extend(field(
        "exposure",
        format!(
            "{} / {}",
            usd(p.total_exposure),
            usd(cfg.max_total_exposure_usd)
        ),
    ));
    second.extend(field(
        "orders today",
        format!("{}/{}", p.orders_today, cfg.max_orders_per_day),
    ));
    second.extend(field(
        "realized today",
        format!(
            "{} (limit −{})",
            usd(p.realized_today),
            usd(cfg.max_daily_loss_usd)
        ),
    ));
    if let Some(err) = &snapshot.config_error {
        second.push(Span::styled(
            format!("engine.toml: {}", err),
            Style::default().fg(theme::ERROR),
        ));
    }

    let lines = vec![
        section_title("Kill switch"),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(state_label, state_style),
            Span::raw("  "),
            Span::styled(ev_text, Style::default().fg(theme::TEXT)),
            Span::styled(
                format!("  (window {})", cfg.kill_trailing_n),
                Style::default().fg(theme::VERY_DIM),
            ),
        ]),
        Line::from(second),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn render_sparkline(f: &mut Frame, area: Rect, series: &[f64], min_ev: f64) {
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).split(area);
    let last = series.last().copied().unwrap_or(0.0);
    let color = if last < min_ev {
        theme::RED
    } else {
        theme::GREEN
    };

    let header = Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "Trailing EV",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  rolling mean net PnL over {} resolved trades  ·  now {}",
                series.len(),
                usd_precise(last)
            ),
            Style::default().fg(theme::VERY_DIM),
        ),
    ]);
    f.render_widget(Paragraph::new(header), rows[0]);

    // Indent the bars to the same 2-column gutter as every other panel.
    let bars = Layout::horizontal([Constraint::Length(2), Constraint::Min(0)]).split(rows[1])[1];
    let data = normalize(series);
    f.render_widget(
        Sparkline::default()
            .data(&data)
            .max(SPARK_SCALE)
            .style(Style::default().fg(color).bg(theme::PANEL_BG)),
        bars,
    );
}

fn render_decisions(f: &mut Frame, area: Rect, app: &mut App) {
    let Some(snapshot) = &app.engine_snapshot else {
        return;
    };
    if area.height < 2 {
        return;
    }

    // Newest first: the recent end of the trail is what a human checks.
    let records: Vec<_> = snapshot.audit.iter().rev().collect();
    if records.is_empty() {
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    "No engine decisions recorded yet.",
                    Style::default().fg(theme::VERY_DIM),
                ),
            ])),
            area,
        );
        return;
    }

    let cols = Columns::for_width(area.width);
    let mut header: Vec<Span> = vec![Span::raw("time"), Span::raw("kind")];
    let mut widths: Vec<Constraint> = vec![Constraint::Length(8), Constraint::Length(14)];
    if cols.show_strategy {
        header.push(Span::raw("strategy"));
        widths.push(Constraint::Length(13));
    }
    header.push(Span::raw("market"));
    widths.push(Constraint::Min(14));
    if cols.show_context {
        header.push(Span::raw("context"));
        widths.push(Constraint::Min(20));
    }

    let header_row = Row::new(header).style(Style::default().fg(theme::DIM));
    let rows: Vec<Row> = records
        .iter()
        .map(|r| {
            let (kind_label, kind_color) = kind_display(&r.kind);
            let mut cells = vec![
                Span::styled(
                    r.ts.format("%H:%M:%S").to_string(),
                    Style::default().fg(theme::VERY_DIM),
                ),
                Span::styled(kind_label, Style::default().fg(kind_color)),
            ];
            if cols.show_strategy {
                cells.push(Span::styled(
                    r.strategy.clone(),
                    Style::default().fg(theme::DIM),
                ));
            }
            cells.push(Span::styled(
                r.label.clone(),
                Style::default().fg(theme::TEXT),
            ));
            if cols.show_context {
                cells.push(Span::styled(
                    context_summary(&r.kind, &r.details),
                    Style::default().fg(theme::DIM),
                ));
            }
            Row::new(cells)
        })
        .collect();

    let table = Table::new(rows, widths)
        .header(header_row)
        .column_spacing(1)
        .row_highlight_style(Style::default().bg(theme::BORDER).fg(theme::TEXT))
        .highlight_symbol("▸ ");

    // The table renders newest-first while the snapshot is oldest-first, so the
    // stored index is flipped for display. `TableState` is `Copy`, so the
    // widget's scroll offset is derived from the selection each frame rather
    // than written back — the selection is the only state the keys own.
    let n = records.len();
    let mut state = app.engine_table_state;
    state.select(state.selected().map(|i| n - 1 - i.min(n - 1)));
    f.render_stateful_widget(table, area, &mut state);
}

// ── Responsive column geometry ────────────────────────────────────────────────

struct Columns {
    show_strategy: bool,
    show_context: bool,
}

impl Columns {
    /// Time + kind + market are the irreducible core; strategy and gate context
    /// are added back highest-value-first as the window widens.
    fn for_width(width: u16) -> Self {
        Self {
            show_context: width >= 74,
            show_strategy: width >= 96,
        }
    }
}

// ── Pure helpers ──────────────────────────────────────────────────────────────

/// Rolling mean of the fee-adjusted PnL of resolved trades — the exact quantity
/// the kill switch judges — sampled at each of the last `points` resolutions.
///
/// The window is clamped to the number of resolved trades so a young ledger
/// still plots something; with `window` or more resolutions the last value is
/// literally `PortfolioState::trailing_ev`.
pub fn trailing_ev_series(trades: &[EngineTrade], window: usize, points: usize) -> Vec<f64> {
    let mut settled: Vec<&EngineTrade> = trades
        .iter()
        .filter(|t| t.status != TradeStatus::Open)
        .collect();
    if settled.is_empty() || points == 0 {
        return Vec::new();
    }
    settled.sort_by_key(|t| t.settled_at);
    let pnl: Vec<f64> = settled.iter().map(|t| t.pnl).collect();
    let w = window.clamp(1, pnl.len());
    let first_end = (pnl.len() + 1).saturating_sub(points).max(w);
    (first_end..=pnl.len())
        .map(|end| pnl[end - w..end].iter().sum::<f64>() / w as f64)
        .collect()
}

/// Scale a signed series into sparkline bar heights, preserving shape. A flat
/// series renders as a half-height band rather than an invisible zero line.
fn normalize(series: &[f64]) -> Vec<u64> {
    let min = series.iter().copied().fold(f64::INFINITY, f64::min);
    let max = series.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !min.is_finite() || !max.is_finite() || (max - min).abs() < f64::EPSILON {
        return vec![SPARK_SCALE / 2; series.len()];
    }
    series
        .iter()
        .map(|v| (((v - min) / (max - min)) * SPARK_SCALE as f64).round() as u64)
        .collect()
}

fn kind_display(kind: &EngineAuditKind) -> (&'static str, ratatui::style::Color) {
    match kind {
        EngineAuditKind::Intent => ("intent", theme::DIM),
        EngineAuditKind::RiskRejected => ("REJECTED", theme::RED),
        EngineAuditKind::PaperFill => ("paper fill", theme::BLUE),
        EngineAuditKind::OrderSubmitted => ("submitted", theme::YELLOW),
        EngineAuditKind::Fill => ("LIVE FILL", theme::GREEN),
        EngineAuditKind::NotFilled => ("not filled", theme::YELLOW),
        EngineAuditKind::Settled => ("settled", theme::CYAN),
        EngineAuditKind::MakerPosted => ("maker post", theme::DIM),
        EngineAuditKind::MakerRepriced => ("repriced", theme::DIM),
        EngineAuditKind::MakerFilled => ("MAKER FILL", theme::GREEN),
        EngineAuditKind::MakerExpired => ("expired", theme::YELLOW),
        EngineAuditKind::Redeemed => ("redeemed", theme::GREEN),
        EngineAuditKind::RedeemFailed => ("redeem failed", theme::YELLOW),
    }
}

/// Flatten an audit record's `details` into one line. A rejection leads with
/// the control that fired ("refused: …"); everything else lists its fields, so
/// a strategy's gate context (ask, headroom, hours-to-resolution) stays visible
/// without this screen knowing any strategy's schema.
fn context_summary(kind: &EngineAuditKind, details: &serde_json::Value) -> String {
    if let Some(reason) = details.get("reason").and_then(|v| v.as_str()) {
        let verb = if *kind == EngineAuditKind::RiskRejected {
            "refused"
        } else {
            "reason"
        };
        return format!("{}: {}", verb, reason);
    }
    let Some(map) = details.as_object() else {
        return json_scalar(details);
    };
    map.iter()
        .flat_map(|(k, v)| {
            // `context` is a nested object; splice its fields in at top level.
            match v.as_object() {
                Some(inner) => inner
                    .iter()
                    .map(|(ik, iv)| format!("{}={}", ik, json_scalar(iv)))
                    .collect::<Vec<_>>(),
                None => vec![format!("{}={}", k, json_scalar(v))],
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn json_scalar(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() != 0.0 => format!("{:.3}", f),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

// ── Formatting ────────────────────────────────────────────────────────────────

fn section_title(text: &'static str) -> Line<'static> {
    Line::from(vec![
        Span::raw("  "),
        Span::styled(
            text,
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
    ])
}

fn field(label: &'static str, value: String) -> Vec<Span<'static>> {
    vec![
        Span::styled(format!("{} ", label), Style::default().fg(theme::DIM)),
        Span::styled(value, Style::default().fg(theme::TEXT)),
        Span::raw("   "),
    ]
}

fn usd(v: f64) -> String {
    format!("${:.2}", v)
}

fn usd_precise(v: f64) -> String {
    format!("${:+.4}", v)
}

fn opt_usd(v: Option<f64>) -> String {
    v.map(|x| format!("${:+.2}", x))
        .unwrap_or_else(|| "—".into())
}

fn opt_pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.1}%", x * 100.0))
        .unwrap_or_else(|| "—".into())
}

fn opt_ratio(v: Option<f64>) -> String {
    v.map(|x| format!("{:.2}", x)).unwrap_or_else(|| "—".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::TradeMode;
    use crate::types::Side;
    use chrono::{TimeZone, Utc};

    fn settled(pnl: f64, secs: i64) -> EngineTrade {
        let at = Utc.timestamp_opt(1_780_000_000 + secs, 0).unwrap();
        EngineTrade {
            strategy: "lock-harvest".into(),
            mode: TradeMode::Paper,
            token_id: format!("tok{}", secs),
            condition_id: "0xc".into(),
            side: Side::Buy,
            outcome: crate::engine::ledger::Outcome::Yes,
            label: "Madrid H 34°C".into(),
            price: 0.98,
            size: 5.0,
            fee: 0.01,
            entered_at: at,
            status: TradeStatus::Won,
            pnl,
            settled_at: Some(at),
            order_id: None,
        }
    }

    #[test]
    fn trailing_ev_series_is_a_rolling_mean_of_resolved_pnl() {
        let trades: Vec<EngineTrade> = [1.0, 2.0, 3.0, 4.0]
            .iter()
            .enumerate()
            .map(|(i, p)| settled(*p, i as i64))
            .collect();

        // Window 2 → means of (1,2), (2,3), (3,4).
        let s = trailing_ev_series(&trades, 2, 10);
        assert_eq!(s, vec![1.5, 2.5, 3.5]);

        // `points` caps the number of samples, keeping the most recent.
        assert_eq!(trailing_ev_series(&trades, 2, 2), vec![2.5, 3.5]);

        // Window wider than the ledger clamps, so a young ledger still plots.
        let s = trailing_ev_series(&trades, 40, 10);
        assert_eq!(s, vec![2.5]);

        // Open trades never enter the series; no resolutions → nothing to plot.
        let mut open = settled(9.0, 9);
        open.status = TradeStatus::Open;
        open.settled_at = None;
        assert_eq!(trailing_ev_series(&[open], 2, 10), Vec::<f64>::new());
        assert_eq!(trailing_ev_series(&[], 2, 10), Vec::<f64>::new());
    }

    #[test]
    fn normalize_scales_and_survives_a_flat_series() {
        assert_eq!(normalize(&[-1.0, 0.0, 1.0]), vec![0, 50, 100]);
        assert_eq!(normalize(&[2.0, 2.0]), vec![50, 50]);
        assert!(normalize(&[]).is_empty());
    }

    /// Drawing must not panic at any size: the panels drop out one by one as
    /// the window shrinks, and the table must survive a one-row viewport.
    #[test]
    fn engine_screen_renders_at_every_size() {
        use crate::engine::ledger::{EngineAuditKind, EngineAuditRecord};
        use crate::tui::test_app;
        use ratatui::{backend::TestBackend, Terminal};

        let mut open = settled(0.0, 100);
        open.status = TradeStatus::Open;
        open.settled_at = None;
        let mut trades: Vec<EngineTrade> = (0..5).map(|i| settled(0.09, i)).collect();
        trades.push(settled(-4.91, 6));
        trades.push(open);

        let audit = vec![
            EngineAuditRecord {
                version: 1,
                ts: Utc::now(),
                strategy: "lock-harvest".into(),
                kind: EngineAuditKind::RiskRejected,
                token_id: "tok".into(),
                label: "Madrid H 34°C".into(),
                details: serde_json::json!({ "reason": "ask 0.94 < floor 0.97" }),
            },
            EngineAuditRecord {
                version: 1,
                ts: Utc::now(),
                strategy: "lock-harvest".into(),
                kind: EngineAuditKind::PaperFill,
                token_id: "tok2".into(),
                label: "Shanghai H 29°C".into(),
                details: serde_json::json!({ "price": 0.98, "size": 5.0 }),
            },
        ];

        for (w, h) in [(120, 40), (80, 20), (60, 10), (40, 5), (20, 3), (8, 1)] {
            let mut app = test_app();
            app.active_tab = crate::tui::state::Tab::Engine;
            app.engine_snapshot = Some(Box::new(EngineSnapshot {
                trades: trades.clone(),
                audit: audit.clone(),
                risk: crate::engine::risk::RiskConfig::default(),
                config_error: Some("bad table".into()),
            }));
            app.engine_table_state.select(Some(0));
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal
                .draw(|f| render(f, f.area(), &mut app))
                .unwrap_or_else(|e| panic!("render panicked at {w}x{h}: {e}"));

            // …and with no snapshot loaded yet.
            let mut empty = test_app();
            empty.active_tab = crate::tui::state::Tab::Engine;
            terminal.draw(|f| render(f, f.area(), &mut empty)).unwrap();
        }
    }

    #[test]
    fn context_summary_leads_with_the_refusal_reason() {
        let d = serde_json::json!({ "reason": "kill switch: trailing 40-trade net EV $-0.01 < $0.0000" });
        assert!(
            context_summary(&EngineAuditKind::RiskRejected, &d).starts_with("refused: kill switch")
        );

        let d = serde_json::json!({ "price": 0.98, "context": { "ask": 0.94, "hours_to_resolution": 5 } });
        let s = context_summary(&EngineAuditKind::Intent, &d);
        assert!(s.contains("ask=0.940"), "gate context spliced in: {}", s);
        assert!(s.contains("hours_to_resolution=5"), "{}", s);
    }
}
