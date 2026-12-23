use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListItem, Paragraph},
    Frame,
};

use super::util::{pad_left, pad_right, truncate};
use crate::tui::{is_auth_error, theme, App};
use crate::types::{Fill, Order, OrderStatus, Position, Side};

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    let (top, bottom) = split_panels(
        area.height.saturating_sub(5),
        positions_need(app),
        bottom_need(app),
    );
    let chunks = Layout::vertical([
        Constraint::Length(5),
        Constraint::Length(top),
        Constraint::Length(bottom),
    ])
    .split(area);

    render_summary(f, chunks[0], app);
    render_positions(f, chunks[1], app);
    if app.positions_show_history {
        render_history(f, chunks[2], app);
    } else {
        render_orders(f, chunks[2], app);
    }
}

// ── Panel sizing ────────────────────────────────────────────────────────────

/// Splits `h` rows between the Positions panel and the bottom panel by the
/// rows each needs to show everything: 50/50 when both fit in half, otherwise
/// the panel needing fewer rows gets them (at most half) and the other the rest.
fn split_panels(h: u16, top_need: u16, bottom_need: u16) -> (u16, u16) {
    let half = h / 2;
    let bottom = if top_need.max(bottom_need) <= half {
        half
    } else if bottom_need <= top_need {
        bottom_need.min(half)
    } else {
        h - top_need.min(half)
    };
    (h - bottom, bottom)
}

/// Rows, borders included, for `n` lines inside a bordered panel.
fn panel_rows(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX).saturating_add(2)
}

/// Rows the empty Positions/Orders panel needs: its one-line message, or the
/// auth error paragraph (a blank line, then one line per error line).
fn empty_panel_need(app: &App) -> u16 {
    match &app.last_error {
        Some(err) if !app.loading && is_auth_error(err) => {
            panel_rows(1 + err.to_string().lines().count())
        }
        _ => panel_rows(1),
    }
}

/// Rows the Positions panel needs to show every visible position.
fn positions_need(app: &App) -> u16 {
    if app.positions.is_empty() {
        return empty_panel_need(app);
    }
    match app.visible_positions().len() {
        0 => panel_rows(1),
        n => panel_rows(1 + n), // column header + one line each
    }
}

/// Rows the bottom panel (Open Orders, or History) needs to show everything.
fn bottom_need(app: &App) -> u16 {
    if app.positions_show_history {
        match app.fills.len() {
            0 => panel_rows(1),
            n => panel_rows(1 + n), // column header + one line each
        }
    } else if app.orders.is_empty() {
        empty_panel_need(app)
    } else {
        panel_rows(2 * app.orders.len()) // two lines each, no header
    }
}

// ── Portfolio summary panel ─────────────────────────────────────────────────

fn render_summary(f: &mut Frame, area: Rect, app: &App) {
    let empty_block = Block::bordered()
        .title(Span::styled(
            " Summary ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    if app.positions.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled(
                "  No positions loaded.",
                Style::default().fg(theme::DIM),
            ))
            .block(empty_block),
            area,
        );
        return;
    }

    // A resolved position's P&L is final, so Polymarket books it as realized
    // when the market settles, redeemed or not; only open markets are
    // unrealized.
    let total_unreal: f64 = app
        .positions
        .iter()
        .filter(|p| p.won.is_none())
        .map(|p| p.unrealized_pnl)
        .sum();
    let settled: f64 = app
        .positions
        .iter()
        .filter(|p| p.won.is_some())
        .map(|p| p.unrealized_pnl)
        .sum();
    // Value, Cost and Return cover the same open positions as Unrealized, so
    // Value − Cost is the unrealized P&L; unredeemed winnings show under
    // "ended" in the expiry line.
    let open = || app.positions.iter().filter(|p| p.won.is_none());
    let cost_basis: f64 = open().map(|p| p.size * p.avg_price).sum();
    let portfolio_value: f64 = open().map(|p| p.size * p.current_price).sum();
    let return_pct = if cost_basis > 0.0 {
        (portfolio_value - cost_basis) / cost_basis * 100.0
    } else {
        0.0
    };
    let count = app.positions.len();

    let pnl_color = |v: f64| if v >= 0.0 { theme::GREEN } else { theme::RED };
    let sign = |v: f64| if v >= 0.0 { "+" } else { "-" };

    let title = Span::styled(
        " Summary ",
        Style::default()
            .fg(theme::CYAN)
            .add_modifier(Modifier::BOLD),
    );

    let block = Block::bordered()
        .title(title)
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(area);
    f.render_widget(block, area);

    // Build columns: label on top, value below
    let mut labels: Vec<(&str, Color)> = Vec::new();
    let mut values: Vec<(String, Color, bool)> = Vec::new();

    labels.push(("Positions", theme::DIM));
    values.push((count.to_string(), theme::TEXT, true));

    labels.push(("Value", theme::DIM));
    values.push((format!("${:.2}", portfolio_value), theme::TEXT, true));

    labels.push(("Cost", theme::DIM));
    values.push((format!("${:.2}", cost_basis), theme::TEXT, false));

    labels.push(("Unrealized P&L", theme::DIM));
    values.push((
        crate::tui::format_signed_usd(total_unreal),
        pnl_color(total_unreal),
        true,
    ));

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
    labels.push(("Realized P&L", theme::DIM));
    values.push(match realized {
        Some(r) => (crate::tui::format_signed_usd(r), pnl_color(r), true),
        None => ("—".to_string(), theme::DIM, false),
    });

    labels.push(("Return", theme::DIM));
    values.push((
        format!("{}{:.1}%", sign(return_pct), return_pct.abs()),
        pnl_color(return_pct),
        true,
    ));

    // Narrow windows drop Cost (index 2; value and P&L imply it), then the
    // position count (the list below shows it), then Return.
    let avail = (inner.width as usize).saturating_sub(2);
    let widths: Vec<usize> = labels
        .iter()
        .zip(&values)
        .map(|((l, _), (v, _, _))| l.chars().count().max(v.chars().count()))
        .collect();
    let keep = super::util::summary_columns_that_fit(&widths, &[2, 0, 5], avail);
    let col_w = avail / keep.len().max(1);

    let mut label_spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    for &i in &keep {
        let (lbl, color) = &labels[i];
        label_spans.push(Span::styled(
            pad_right(lbl.to_string(), col_w),
            Style::default().fg(*color),
        ));
    }

    let mut value_spans: Vec<Span<'static>> = vec![Span::raw("  ")];
    for &i in &keep {
        let (val, color, bold) = &values[i];
        let mut style = Style::default().fg(*color);
        if *bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        value_spans.push(Span::styled(pad_right(val.clone(), col_w), style));
    }

    f.render_widget(
        Paragraph::new(vec![
            Line::from(label_spans),
            Line::from(value_spans),
            exposure_line(app),
        ]),
        inner,
    );
}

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

fn exposure_line(app: &App) -> Line<'static> {
    let mut spans = vec![Span::styled("  Expiry  ", Style::default().fg(theme::DIM))];
    for (i, (label, value)) in exposure_by_expiry(app).into_iter().enumerate() {
        // The three horizons always show; "ended" only when it holds money.
        if i == 3 && value < 0.5 {
            continue;
        }
        if i > 0 {
            spans.push(Span::styled(" · ", Style::default().fg(theme::VERY_DIM)));
        }
        spans.push(Span::styled(
            format!("{} ", label),
            Style::default().fg(theme::DIM),
        ));
        spans.push(Span::styled(
            format!("${:.0}", value),
            Style::default().fg(theme::TEXT),
        ));
    }
    Line::from(spans)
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

// ── Positions list ──────────────────────────────────────────────────────────

fn render_positions(f: &mut Frame, area: Rect, app: &mut App) {
    let focused = !app.positions_focus_orders;
    let border_color = if focused {
        theme::BORDER_ACTIVE
    } else {
        theme::BORDER
    };

    let age_str = match app.positions_refreshed_at {
        Some(t) => {
            let secs = t.elapsed().as_secs();
            if secs < 5 {
                " [just now] ".to_string()
            } else if secs < 60 {
                format!(" [{}s ago] ", secs)
            } else if secs < 3600 {
                format!(" [{}m ago] ", secs / 60)
            } else {
                format!(" [{}h ago] ", secs / 3600)
            }
        }
        None => String::new(),
    };

    // Settled losses are hidden unless asked for; the title says how many,
    // so a row never goes missing without a trace.
    let visible = app.visible_positions();
    let hidden = app.positions.len() - visible.len();
    let mut title_spans = vec![
        Span::styled(
            " Positions",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if age_str.is_empty() {
                " ".to_string()
            } else {
                age_str
            },
            Style::default().fg(theme::VERY_DIM),
        ),
    ];
    if hidden > 0 {
        title_spans.push(Span::styled(
            format!("· {} settled hidden ", hidden),
            Style::default().fg(theme::YELLOW),
        ));
    }
    let title = Line::from(title_spans);

    let block = Block::bordered()
        .title(title)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme::PANEL_BG));

    if app.positions.is_empty() {
        if app.loading {
            f.render_widget(
                Paragraph::new(Span::styled("Loading…", Style::default().fg(theme::DIM)))
                    .block(block),
                area,
            );
        } else if let Some(err) = &app.last_error {
            let err_str = err.to_string();
            if is_auth_error(err) {
                f.render_widget(auth_error_paragraph(&err_str, block), area);
            } else {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        "No open positions.",
                        Style::default().fg(theme::DIM),
                    ))
                    .block(block),
                    area,
                );
            }
        } else {
            f.render_widget(
                Paragraph::new(Span::styled(
                    "No open positions.",
                    Style::default().fg(theme::DIM),
                ))
                .block(block),
                area,
            );
        }
        return;
    }

    if visible.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled(
                "No open positions — press l to show the settled losses.",
                Style::default().fg(theme::DIM),
            ))
            .block(block),
            area,
        );
        return;
    }

    // Render block shell first, then split the inner area.
    let inner = block.inner(area);
    f.render_widget(block, area);

    let inner_chunks = Layout::vertical([
        Constraint::Length(1), // column header
        Constraint::Min(0),    // list
    ])
    .split(inner);

    let listed: Vec<&Position> = visible.iter().map(|&i| &app.positions[i]).collect();
    let end_dates: Vec<Option<String>> = listed.iter().map(|p| position_end_date(app, p)).collect();

    let (header, items) = build_position_items(&listed, area.width as usize, &end_dates);
    f.render_widget(Paragraph::new(header), inner_chunks[0]);

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(32, 38, 72))
                .fg(Color::Rgb(255, 255, 255))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    f.render_stateful_widget(list, inner_chunks[1], &mut app.positions_list_state);
}

fn build_position_items(
    positions: &[&Position],
    area_width: usize,
    end_dates: &[Option<String>],
) -> (Line<'static>, Vec<ListItem<'static>>) {
    // ── Pre-pass: compute max expiry label width so we can reserve space on line1 ─

    struct PRow {
        question: String,
        outcome: String,
        size_num: String,
        avg_str: String,
        cur_str: String,
        value_str: String,
        return_str: String,
        pnl_str: String,
        pnl_color: Color,
        cur_color: Color,
        redeemable: bool,
        /// A won Protocol V2 holding: Polymarket's AutoRedeemer pays it out.
        auto_redeem: bool,
        /// Single unified status: "won"/"lost"/"pending"/"Xd Yh left"/"Xh Ym left"/...
        status: String,
        status_color: Color,
    }

    let status_width: usize = positions
        .iter()
        .zip(end_dates.iter())
        .map(|(p, ed)| compute_status(p, ed.as_deref()).0.len())
        .max()
        .unwrap_or(7);

    // Reserve space for the [R] / [auto] badge if any row carries one.
    let badge_width = if positions.iter().any(|p| p.auto_redeems()) {
        8
    } else if positions.iter().any(|p| p.redeemable) {
        5
    } else {
        0
    };

    // ── Pass 1: format every field, measure column widths ─────────────────────

    let rows: Vec<PRow> = positions
        .iter()
        .zip(end_dates.iter())
        .map(|(p, ed)| {
            let pnl_str = crate::tui::format_signed_usd(p.unrealized_pnl);
            let (status, status_color) = compute_status(p, ed.as_deref());
            PRow {
                question: p.market_question.clone(),
                outcome: p.outcome.clone(),
                size_num: format!("{:.2}", p.size),
                avg_str: format!("{:.4}", p.avg_price),
                cur_str: format!("{:.4}", p.current_price),
                value_str: format!("${:.2}", p.size * p.current_price),
                // Price move since entry; no entry price, no percentage.
                return_str: if p.avg_price > 0.0 {
                    format!("{:+.1}%", (p.current_price / p.avg_price - 1.0) * 100.0)
                } else {
                    "—".to_string()
                },
                pnl_str,
                pnl_color: if p.unrealized_pnl >= 0.0 {
                    theme::GREEN
                } else {
                    theme::RED
                },
                cur_color: if p.current_price > p.avg_price + 0.01 {
                    theme::GREEN
                } else if p.current_price < p.avg_price - 0.01 {
                    theme::RED
                } else {
                    theme::TEXT
                },
                redeemable: p.redeemable,
                auto_redeem: p.auto_redeems(),
                status,
                status_color,
            }
        })
        .collect();

    // Each column width is max(header label, widest data value) so the header
    // labels never overflow into the next column when data is narrower.
    let max_outcome = rows
        .iter()
        .map(|r| r.outcome.chars().count())
        .max()
        .unwrap_or(3)
        .max("Outcome".len());
    let max_size = rows.iter().map(|r| r.size_num.len()).max().unwrap_or(4);
    let max_avg = rows
        .iter()
        .map(|r| r.avg_str.len())
        .max()
        .unwrap_or(10)
        .max("Avg".len());
    let max_cur = rows
        .iter()
        .map(|r| r.cur_str.len())
        .max()
        .unwrap_or(10)
        .max("Cur".len());
    let max_value = rows
        .iter()
        .map(|r| r.value_str.len())
        .max()
        .unwrap_or(0)
        .max("Value".len());
    let max_return = rows
        .iter()
        .map(|r| r.return_str.chars().count())
        .max()
        .unwrap_or(0)
        .max("Return".len());
    let max_pnl = rows
        .iter()
        .map(|r| r.pnl_str.len())
        .max()
        .unwrap_or(11)
        .max("P&L".len());
    // ── Responsive layout ────────────────────────────────────────────────────
    // Line content is indent(2) + columns joined by a separator; borders(2) and
    // the highlight symbol "▸ "(2) come off the panel width. As the window
    // narrows: drop Value (Shares × Cur) → drop Avg → drop Return → compact
    // (2-space separators, Outcome capped, status without " left") → drop
    // Shares → drop Status. Cur and P&L always stay. Value and Return are
    // extras: they only show while the market name keeps Q_MIN_EXTRAS columns.
    const Q_MIN: usize = 20;
    const Q_MIN_EXTRAS: usize = 36;
    const OUTCOME_CAP: usize = 10;
    let short_status = |s: &str| s.trim_end_matches(" left").to_string();
    let status_w_full = status_width.max("Status".len());
    let status_w_short = rows
        .iter()
        .map(|r| short_status(&r.status).len())
        .max()
        .unwrap_or(0)
        .max("Status".len());
    let size_hdr_w = max_size.max("Shares".len());
    let avail = area_width.saturating_sub(4);

    // (show_value, show_return, show_avg, compact, show_shares, show_status)
    type Tier = (bool, bool, bool, bool, bool, bool);
    let tiers: [Tier; 7] = [
        (true, true, true, false, true, true),
        (false, true, true, false, true, true),
        (false, true, false, false, true, true),
        (false, false, false, false, true, true),
        (false, false, false, true, true, true),
        (false, false, false, true, false, true),
        (false, false, false, true, false, false),
    ];
    let fixed_for = |&(value, ret, avg, compact, shares, status): &Tier| -> usize {
        let sep = if compact { 2 } else { 4 };
        let outcome_w = if compact {
            max_outcome.min(OUTCOME_CAP)
        } else {
            max_outcome
        };
        let status_w = if compact {
            status_w_short
        } else {
            status_w_full
        };
        let mut w = 2 + outcome_w + sep /* question */ + sep + max_cur + sep + max_pnl;
        if status {
            w += sep + status_w;
        }
        if shares {
            w += sep + size_hdr_w;
        }
        if avg {
            w += sep + max_avg;
        }
        if value {
            w += sep + max_value;
        }
        if ret {
            w += sep + max_return;
        }
        w + badge_width
    };
    let tier = tiers
        .iter()
        .find(|t| fixed_for(t) + if t.0 || t.1 { Q_MIN_EXTRAS } else { Q_MIN } <= avail)
        .unwrap_or(&tiers[tiers.len() - 1]);
    let &(show_value, show_return, show_avg, compact, show_shares, show_status) = tier;
    let q_width = avail.saturating_sub(fixed_for(tier)).max(8);
    let outcome_w = if compact {
        max_outcome.min(OUTCOME_CAP)
    } else {
        max_outcome
    };
    let status_w = if compact {
        status_w_short
    } else {
        status_w_full
    };
    let (sep, hdr_sep) = if compact {
        ("  ", "  ")
    } else {
        ("  · ", "    ")
    };
    let dim = Style::default().fg(theme::DIM);
    let very_dim = Style::default().fg(theme::VERY_DIM);

    // ── Column header ─────────────────────────────────────────────────────────
    let mut header_spans = vec![
        Span::raw("    "),
        Span::styled(pad_right("Outcome".to_string(), outcome_w), dim),
        Span::raw(hdr_sep),
        Span::styled(pad_right("Market".to_string(), q_width), dim),
    ];
    if show_status {
        header_spans.push(Span::raw(hdr_sep));
        header_spans.push(Span::styled(pad_right("Status".to_string(), status_w), dim));
    }
    if show_shares {
        header_spans.push(Span::raw(hdr_sep));
        header_spans.push(Span::styled(
            pad_left("Shares".to_string(), size_hdr_w),
            dim,
        ));
    }
    if show_avg {
        header_spans.push(Span::raw(hdr_sep));
        header_spans.push(Span::styled(pad_left("Avg".to_string(), max_avg), dim));
    }
    header_spans.push(Span::raw(hdr_sep));
    header_spans.push(Span::styled(pad_left("Cur".to_string(), max_cur), dim));
    if show_value {
        header_spans.push(Span::raw(hdr_sep));
        header_spans.push(Span::styled(pad_left("Value".to_string(), max_value), dim));
    }
    if show_return {
        header_spans.push(Span::raw(hdr_sep));
        header_spans.push(Span::styled(
            pad_left("Return".to_string(), max_return),
            dim,
        ));
    }
    header_spans.push(Span::raw(hdr_sep));
    header_spans.push(Span::styled(pad_left("P&L".to_string(), max_pnl), dim));
    let header = Line::from(header_spans);

    // ── Pass 2: build ListItems with padded columns ───────────────────────────

    let items = rows
        .into_iter()
        .map(|r| {
            let outcome_cell = pad_right(truncate(&r.outcome, outcome_w), outcome_w);
            let question_cell = pad_right(truncate(&r.question, q_width), q_width);
            let status = if compact {
                short_status(&r.status)
            } else {
                r.status
            };

            let mut spans = vec![
                Span::raw("  "),
                Span::styled(outcome_cell, Style::default().fg(theme::CYAN)),
                Span::styled(sep, very_dim),
                Span::styled(question_cell, Style::default().fg(theme::TEXT)),
            ];
            if show_status {
                spans.push(Span::styled(sep, very_dim));
                spans.push(Span::styled(
                    pad_right(status, status_w),
                    Style::default()
                        .fg(r.status_color)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if show_shares {
                spans.push(Span::styled(sep, very_dim));
                spans.push(Span::styled(
                    pad_left(r.size_num, size_hdr_w),
                    Style::default().fg(theme::TEXT),
                ));
            }
            if show_avg {
                spans.push(Span::styled(sep, very_dim));
                spans.push(Span::styled(pad_left(r.avg_str, max_avg), dim));
            }
            spans.push(Span::styled(sep, very_dim));
            spans.push(Span::styled(
                pad_left(r.cur_str, max_cur),
                Style::default().fg(r.cur_color),
            ));
            if show_value {
                spans.push(Span::styled(sep, very_dim));
                spans.push(Span::styled(
                    pad_left(r.value_str, max_value),
                    Style::default().fg(theme::TEXT),
                ));
            }
            if show_return {
                spans.push(Span::styled(sep, very_dim));
                spans.push(Span::styled(
                    pad_left(r.return_str, max_return),
                    Style::default().fg(r.pnl_color),
                ));
            }
            spans.push(Span::styled(sep, very_dim));
            spans.push(Span::styled(
                pad_left(r.pnl_str, max_pnl),
                Style::default()
                    .fg(r.pnl_color)
                    .add_modifier(Modifier::BOLD),
            ));
            if r.redeemable {
                spans.push(Span::styled(
                    "  [R]",
                    Style::default()
                        .fg(theme::GREEN)
                        .add_modifier(Modifier::BOLD),
                ));
            } else if r.auto_redeem {
                spans.push(Span::styled("  [auto]", Style::default().fg(theme::DIM)));
            }

            ListItem::new(Line::from(spans))
        })
        .collect();

    (header, items)
}

/// Unified status for a position: "won"/"lost" once resolved, "pending" once past
/// close but unresolved, otherwise the time-to-expiry label ("exp 3h" etc.).
///
/// Win/loss reads the actual market resolution (`Position::won`), never a
/// last-trade-price heuristic — a position that won but last traded below 1.0
/// must still show "won".
fn compute_status(p: &Position, end: Option<&str>) -> (String, Color) {
    if p.market_closed {
        return match p.won {
            Some(true) => ("won".to_string(), theme::GREEN),
            Some(false) => ("lost".to_string(), theme::RED),
            // Closed but resolution not yet available — don't guess.
            None => ("pending".to_string(), theme::YELLOW),
        };
    }
    match end {
        Some(s) => {
            let (label, color) = format_expiry(s);
            // Past end_date but market not yet flagged closed → pending resolution.
            if label == "expired" {
                ("pending".to_string(), theme::YELLOW)
            } else {
                (label, color)
            }
        }
        None => ("pending".to_string(), theme::YELLOW),
    }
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

/// Parse an end-date string and return a human-readable "Xd Yh left" / "Xh Ym left" / "Ym left" label plus its colour.
fn format_expiry(end: &str) -> (String, Color) {
    match parse_end(end) {
        None => (String::new(), theme::VERY_DIM),
        Some(dt) => {
            let now = Local::now();
            if dt <= now {
                return ("expired".to_string(), theme::RED);
            }
            let dur = dt.signed_duration_since(now);
            let total_mins = dur.num_minutes();
            let days = total_mins / (60 * 24);
            let hours_rem = (total_mins / 60) % 24;
            let mins_rem = total_mins % 60;
            let total_hours = dur.num_hours();
            let label = if days >= 1 {
                format!("{}d {}h left", days, hours_rem)
            } else if total_hours >= 1 {
                format!("{}h {}m left", total_hours, mins_rem)
            } else if total_mins >= 1 {
                format!("{}m left", total_mins)
            } else {
                "<1m left".to_string()
            };
            let color = if days >= 7 {
                theme::DIM
            } else if days >= 2 {
                theme::TEXT
            } else if total_hours >= 2 {
                theme::YELLOW
            } else {
                theme::RED
            };
            (label, color)
        }
    }
}

fn render_orders(f: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.positions_focus_orders;
    let border_color = if focused {
        theme::BORDER_ACTIVE
    } else {
        theme::BORDER
    };

    let block = Block::bordered()
        .title(Span::styled(
            " Open Orders ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme::PANEL_BG));

    if app.orders.is_empty() {
        if app.loading {
            f.render_widget(
                Paragraph::new(Span::styled("Loading…", Style::default().fg(theme::DIM)))
                    .block(block),
                area,
            );
        } else if let Some(err) = &app.last_error {
            let err_str = err.to_string();
            if is_auth_error(err) {
                f.render_widget(auth_error_paragraph(&err_str, block), area);
            } else {
                f.render_widget(
                    Paragraph::new(Span::styled(
                        "No open orders.",
                        Style::default().fg(theme::DIM),
                    ))
                    .block(block),
                    area,
                );
            }
        } else {
            f.render_widget(
                Paragraph::new(Span::styled(
                    "No open orders.",
                    Style::default().fg(theme::DIM),
                ))
                .block(block),
                area,
            );
        }
        return;
    }

    let items = build_order_items(&app.orders, area.width as usize);
    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(32, 38, 72))
                .fg(Color::Rgb(255, 255, 255))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    f.render_stateful_widget(list, area, &mut app.orders_list_state);
}

fn build_order_items(orders: &[Order], area_width: usize) -> Vec<ListItem<'static>> {
    // ── Pass 1: format every field, measure column widths ─────────────────────

    struct ORow {
        question: String,
        side_str: String,
        outcome: String,
        price_str: String,
        size_num: String,
        filled_str: String, // empty if not partially filled
        status_str: String,
        side_color: Color,
        status_color: Color,
    }

    let q_width = area_width.saturating_sub(6);

    let rows: Vec<ORow> = orders
        .iter()
        .map(|o| {
            let label = if o.market.is_empty() {
                &o.id
            } else {
                &o.market
            };
            let remaining = o.original_size - o.size_matched;
            ORow {
                question: truncate(label, q_width),
                side_str: format!("{}", o.side),
                outcome: o.outcome.clone(),
                price_str: format!("@{:.4}", o.price),
                size_num: format!("{:.2}", o.original_size),
                filled_str: if o.size_matched > 0.0 {
                    format!("filled {:.2}  rem {:.2}", o.size_matched, remaining)
                } else {
                    String::new()
                },
                status_str: format!("[{}]", o.status),
                side_color: match o.side {
                    Side::Buy => theme::GREEN,
                    Side::Sell => theme::RED,
                },
                status_color: match o.status {
                    OrderStatus::Live => theme::BLUE,
                    OrderStatus::Filled => theme::GREEN,
                    OrderStatus::Cancelled => theme::RED,
                    OrderStatus::PartiallyFilled => theme::YELLOW,
                    OrderStatus::Unknown => theme::VERY_DIM,
                },
            }
        })
        .collect();

    let max_side = rows.iter().map(|r| r.side_str.len()).max().unwrap_or(4);
    let max_size = rows.iter().map(|r| r.size_num.len()).max().unwrap_or(4);
    let max_price = rows.iter().map(|r| r.price_str.len()).max().unwrap_or(7);
    let max_filled = rows.iter().map(|r| r.filled_str.len()).max().unwrap_or(0);
    let max_status = rows.iter().map(|r| r.status_str.len()).max().unwrap_or(6);
    let has_outcome = rows.iter().any(|r| !r.outcome.is_empty());
    let has_filled = rows.iter().any(|r| !r.filled_str.is_empty());

    // Fixed overhead: indent(2) + side + sep(4) + price + sep(4) + " shares"(7) + size + sep(4) + status
    //   + if outcome column exists: sep(4)
    //   + if filled column exists:  sep(4) + filled
    // Subtract 4 extra for borders(2) + highlight symbol "▸ "(2) not in line content.
    let fixed = 2
        + max_side
        + 4
        + max_price
        + 4
        + max_size
        + 7
        + 4
        + max_status
        + if has_outcome { 4 } else { 0 }
        + if has_filled { 4 + max_filled } else { 0 };
    let area_width = area_width.saturating_sub(4);
    let outcome_width = if has_outcome {
        area_width.saturating_sub(fixed).max(4)
    } else {
        0
    };

    // ── Pass 2: build ListItems with padded columns ───────────────────────────

    rows.into_iter()
        .map(|r| {
            let line1 = Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    r.question,
                    Style::default()
                        .fg(theme::TEXT)
                        .add_modifier(Modifier::BOLD),
                ),
            ]);

            let side_cell = pad_right(r.side_str, max_side);
            let price_cell = pad_right(r.price_str, max_price);
            let size_cell = format!("{:>width$} shares", r.size_num, width = max_size);
            let status_cell = pad_right(r.status_str, max_status);

            let mut spans = vec![
                Span::raw("  "),
                Span::styled(
                    side_cell,
                    Style::default()
                        .fg(r.side_color)
                        .add_modifier(Modifier::BOLD),
                ),
            ];
            if has_outcome {
                let outcome_cell = pad_right(truncate(&r.outcome, outcome_width), outcome_width);
                spans.push(Span::styled("  · ", Style::default().fg(theme::VERY_DIM)));
                spans.push(Span::styled(outcome_cell, Style::default().fg(theme::DIM)));
            }
            spans.extend([
                Span::styled("  · ", Style::default().fg(theme::VERY_DIM)),
                Span::styled(price_cell, Style::default().fg(theme::DIM)),
                Span::styled("  · ", Style::default().fg(theme::VERY_DIM)),
                Span::styled(size_cell, Style::default().fg(theme::DIM)),
            ]);
            if has_filled {
                let filled_cell = pad_right(r.filled_str, max_filled);
                spans.push(Span::styled("  · ", Style::default().fg(theme::VERY_DIM)));
                spans.push(Span::styled(filled_cell, Style::default().fg(theme::DIM)));
            }
            spans.extend([
                Span::styled("  · ", Style::default().fg(theme::VERY_DIM)),
                Span::styled(status_cell, Style::default().fg(r.status_color)),
            ]);

            let line2 = Line::from(spans);
            ListItem::new(vec![line1, line2])
        })
        .collect()
}

// ── Trade history ───────────────────────────────────────────────────────────

fn render_history(f: &mut Frame, area: Rect, app: &mut App) {
    // A failed refresh keeps the fills already loaded and flags them.
    let stale = app.fills_error.is_some() && !app.fills.is_empty();
    let border_color = if stale {
        theme::BORDER_WARNING
    } else if app.positions_focus_orders {
        theme::BORDER_ACTIVE
    } else {
        theme::BORDER
    };

    let mut title = vec![Span::styled(
        " History ",
        Style::default()
            .fg(theme::CYAN)
            .add_modifier(Modifier::BOLD),
    )];
    if stale {
        title.push(Span::styled(
            "· refresh failed ",
            Style::default().fg(theme::BORDER_WARNING),
        ));
    } else if !app.fills.is_empty() {
        let n = app.fills.len();
        let count = if n >= crate::tui::tasks::HISTORY_FILLS {
            format!("· latest {} fills ", n)
        } else {
            format!("· {} fills ", n)
        };
        title.push(Span::styled(count, Style::default().fg(theme::VERY_DIM)));
    }

    let block = Block::bordered()
        .title(Line::from(title))
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme::PANEL_BG));

    if app.fills.is_empty() {
        let (msg, color) = if !app.fills_loaded {
            ("Loading…".to_string(), theme::DIM)
        } else if let Some(err) = &app.fills_error {
            let first = err.lines().next().unwrap_or_default();
            (format!("History unavailable — {}", first), theme::ERROR)
        } else {
            ("No fills yet.".to_string(), theme::DIM)
        };
        f.render_widget(
            Paragraph::new(Span::styled(msg, Style::default().fg(color))).block(block),
            area,
        );
        return;
    }

    let inner = block.inner(area);
    f.render_widget(block, area);
    let inner_chunks = Layout::vertical([
        Constraint::Length(1), // column header
        Constraint::Min(0),    // list
    ])
    .split(inner);

    let (header, items) = build_fill_items(&app.fills, area.width as usize);
    f.render_widget(Paragraph::new(header), inner_chunks[0]);

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(Color::Rgb(32, 38, 72))
                .fg(Color::Rgb(255, 255, 255))
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    f.render_stateful_widget(list, inner_chunks[1], &mut app.fills_list_state);
}

fn build_fill_items(fills: &[Fill], area_width: usize) -> (Line<'static>, Vec<ListItem<'static>>) {
    const TIME_W: usize = "Nov 10 14:03".len();
    const SIDE_W: usize = "SELL".len();

    let cells: Vec<(String, String, String)> = fills
        .iter()
        .map(|t| {
            (
                format!("{:.4}", t.price),
                format!("{:.2}", t.size),
                format!("${:.2}", t.size * t.price),
            )
        })
        .collect();
    let price_w = cells.iter().map(|c| c.0.len()).max().unwrap_or(0).max(5);
    let size_w = cells.iter().map(|c| c.1.len()).max().unwrap_or(0).max(4);
    let value_w = cells.iter().map(|c| c.2.len()).max().unwrap_or(0).max(5);

    // Narrow windows cap the outcome harder; the market takes what is left.
    let outcome_cap = if area_width < 100 { 8 } else { 16 };
    let outcome_w = fills
        .iter()
        .map(|t| t.outcome.chars().count())
        .max()
        .unwrap_or(0)
        .clamp("Outcome".len(), outcome_cap);
    // Borders(2) and the highlight symbol "▸ "(2) come off the panel width.
    let fixed =
        2 + TIME_W + 2 + SIDE_W + 2 + outcome_w + 2 + 2 + price_w + 2 + size_w + 2 + value_w;
    let market_w = area_width.saturating_sub(4 + fixed).max(8);

    let dim = Style::default().fg(theme::DIM);
    let header = Line::from(vec![
        Span::raw("    "),
        Span::styled(pad_right("Time".to_string(), TIME_W), dim),
        Span::raw("  "),
        Span::styled(pad_right("Side".to_string(), SIDE_W), dim),
        Span::raw("  "),
        Span::styled(pad_right("Outcome".to_string(), outcome_w), dim),
        Span::raw("  "),
        Span::styled(pad_right("Market".to_string(), market_w), dim),
        Span::raw("  "),
        Span::styled(pad_left("Price".to_string(), price_w), dim),
        Span::raw("  "),
        Span::styled(pad_left("Size".to_string(), size_w), dim),
        Span::raw("  "),
        Span::styled(pad_left("Value".to_string(), value_w), dim),
    ]);

    let items = fills
        .iter()
        .zip(cells)
        .map(|(t, (price, size, value))| {
            let time = Local
                .timestamp_opt(t.timestamp, 0)
                .single()
                .map(|dt| dt.format("%b %d %H:%M").to_string())
                .unwrap_or_default();
            let side_color = match t.side {
                Side::Buy => theme::GREEN,
                Side::Sell => theme::RED,
            };
            ListItem::new(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    pad_right(time, TIME_W),
                    Style::default().fg(theme::VERY_DIM),
                ),
                Span::raw("  "),
                Span::styled(
                    pad_right(t.side.to_string(), SIDE_W),
                    Style::default().fg(side_color).add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    pad_right(truncate(&t.outcome, outcome_w), outcome_w),
                    Style::default().fg(theme::CYAN),
                ),
                Span::raw("  "),
                Span::styled(
                    pad_right(truncate(&t.market, market_w), market_w),
                    Style::default().fg(theme::TEXT),
                ),
                Span::raw("  "),
                Span::styled(pad_left(price, price_w), dim),
                Span::raw("  "),
                Span::styled(pad_left(size, size_w), dim),
                Span::raw("  "),
                Span::styled(pad_left(value, value_w), Style::default().fg(theme::TEXT)),
            ]))
        })
        .collect();

    (header, items)
}

/// Build a Paragraph that shows an auth/credentials error persistently inside a panel.
fn auth_error_paragraph<'a>(err: &'a str, block: Block<'a>) -> Paragraph<'a> {
    let mut lines = vec![Line::from("")];
    for raw in err.lines() {
        let line = raw.trim_start_matches("  ");
        if line.starts_with("Hint:") {
            lines.push(Line::from(vec![
                Span::styled("  ", Style::default()),
                Span::styled(line.to_string(), Style::default().fg(theme::YELLOW)),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled("  ", Style::default()),
                Span::styled(
                    line.to_string(),
                    Style::default()
                        .fg(theme::ERROR)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
        }
    }
    Paragraph::new(lines).block(block)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn won_position_below_threshold_still_reads_won() {
        // Genuinely won but last traded at 0.93 — must not be mislabelled "lost".
        let (label, color) = compute_status(&pos(true, Some(true), 0.93), None);
        assert_eq!(label, "won");
        assert_eq!(color, theme::GREEN);
    }

    #[test]
    fn lost_position_reads_lost() {
        let (label, color) = compute_status(&pos(true, Some(false), 0.07), None);
        assert_eq!(label, "lost");
        assert_eq!(color, theme::RED);
    }

    #[test]
    fn closed_without_resolution_reads_pending() {
        // High last-trade price must not be taken as a win when unresolved.
        let (label, color) = compute_status(&pos(true, None, 0.99), None);
        assert_eq!(label, "pending");
        assert_eq!(color, theme::YELLOW);
    }

    fn screen_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render(f, f.area(), app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn held(outcome: &str, question: &str, end_date: &str, pnl: f64) -> Position {
        Position {
            outcome: outcome.to_string(),
            market_question: question.to_string(),
            end_date: Some(end_date.to_string()),
            size: 12.76,
            avg_price: 0.8623,
            unrealized_pnl: pnl,
            ..pos(false, None, 0.54)
        }
    }

    fn app_with_positions() -> App {
        let mut app = crate::tui::test_app();
        // Always "20000d 5h left": a fixed date would change the label's
        // width, and with it the room for the market name, by time of day.
        let end =
            (Utc::now() + chrono::Duration::minutes(20_000 * 24 * 60 + 5 * 60 + 30)).to_rfc3339();
        app.positions = vec![
            held(
                "Tristan Schoolkate",
                "Brisbane 3: Tristan Schoolkate vs Cruz Hewitt",
                &end,
                -10.9999,
            ),
            held(
                "Yes",
                "Will ground beef hit $7 per pound in 2026?",
                &end,
                1.8965,
            ),
        ];
        app
    }

    #[test]
    fn won_protocol_v2_holding_is_marked_auto_redeemed() {
        let mut app = app_with_positions();
        app.positions[0] = Position {
            market_closed: true,
            won: Some(true),
            protocol_v2: true,
            ..app.positions[0].clone()
        };
        app.positions[1].protocol_v2 = true;
        let rows = screen_rows(&mut app, 140, 42);
        let marked: Vec<&String> = rows.iter().filter(|r| r.contains("[auto]")).collect();
        assert_eq!(marked.len(), 1, "{}", rows.join("\n"));
        assert!(marked[0].contains("Tristan Schoolkate"), "{}", marked[0]);
    }

    #[test]
    fn pnl_stays_on_screen_at_80_columns() {
        let rows = screen_rows(&mut app_with_positions(), 80, 24);
        let text = rows.join("\n");
        assert!(rows.iter().any(|r| r.contains("Cur") && r.contains("P&L")));
        assert!(text.contains("-$11.00"), "{text}");
        assert!(text.contains("+$1.90"), "{text}");
        // Avg is the first column to go; Shares and Status still fit.
        assert!(!text.contains("Avg"), "{text}");
        assert!(text.contains("Shares") && text.contains("Status"), "{text}");
    }

    #[test]
    fn wide_window_keeps_every_column() {
        let text = screen_rows(&mut app_with_positions(), 140, 42).join("\n");
        for col in ["Status", "Shares", "Avg", "Cur", "P&L", " left"] {
            assert!(text.contains(col), "missing {col:?}:\n{text}");
        }
        assert!(text.contains("Tristan Schoolkate  · "), "{text}");
    }

    #[test]
    fn summary_headings_never_touch_at_80_columns() {
        let rows = screen_rows(&mut app_with_positions(), 80, 24);
        let headings = rows.iter().find(|r| r.contains("Unrealized P&L")).unwrap();
        assert!(headings.contains("Unrealized P&L  "), "{headings}");
        assert!(headings.contains("Value  "), "{headings}");
        assert!(!headings.contains("Cost"), "{headings}");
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

    const SIZES: [(u16, u16); 3] = [(80, 24), (100, 30), (140, 42)];

    /// The Positions tab as a `w`×`h` terminal shows it: inside the app's
    /// margin, tab bar and status bar, with the right margin trimmed off.
    fn window_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        app.active_tab = crate::tui::Tab::Positions;
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| crate::tui::ui::render(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .map(|row| row.trim_end().to_string())
            .collect()
    }

    #[test]
    fn history_panel_shows_every_column_at_every_size() {
        for (w, h) in SIZES {
            let rows = window_rows(&mut app_with_history(), w, h);
            let text = rows.join("\n");
            assert!(text.contains(" History · 2 fills "), "{w}x{h}:\n{text}");
            assert!(!text.contains("Open Orders"), "{w}x{h}:\n{text}");
            let header = rows
                .iter()
                .find(|r| r.contains("Time") && r.contains("Side"))
                .unwrap_or_else(|| panic!("no header at {w}x{h}:\n{text}"));
            for col in ["Outcome", "Market", "Price", "Size", "Value"] {
                assert!(header.contains(col), "{w}x{h} missing {col}: {header}");
            }
            // 517.24 shares × 0.42 = $217.24, flush against the right border.
            let buy = rows.iter().find(|r| r.contains("BUY")).unwrap();
            for cell in ["Gen.G", "Game Handicap", "0.4200", "517.24"] {
                assert!(buy.contains(cell), "{w}x{h} missing {cell}: {buy}");
            }
            assert!(buy.ends_with("$217.24│"), "{w}x{h}: {buy}");
            assert!(text.contains("SELL"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn history_panel_states_are_explicit() {
        let mut app = app_with_history();
        app.fills.clear();
        app.fills_loaded = false;
        assert!(window_rows(&mut app, 80, 24)
            .join("\n")
            .contains("Loading…"));

        app.fills_loaded = true;
        assert!(window_rows(&mut app, 80, 24)
            .join("\n")
            .contains("No fills yet."));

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
            text.contains("refresh failed") && text.contains("BUY"),
            "{text}"
        );
    }

    #[test]
    fn summary_shows_realized_next_to_unrealized_at_every_size() {
        for (w, h) in SIZES {
            let mut app = app_with_history();
            let rows = window_rows(&mut app, w, h);
            let headings = rows.iter().find(|r| r.contains("Unrealized P&L")).unwrap();
            assert!(
                headings.contains("Unrealized P&L  ") && headings.contains("Realized P&L  "),
                "{w}x{h}: {headings}"
            );
            // Closed positions -3.50 plus 0 booked on the two still held.
            assert!(rows.join("\n").contains("-$3.50"), "{w}x{h}");

            // Not loaded yet: a dash, never a zero that reads as a result.
            app.closed_realized_pnl = None;
            let rows = window_rows(&mut app, w, h);
            let i = rows
                .iter()
                .position(|r| r.contains("Realized P&L"))
                .unwrap();
            assert!(rows[i + 1].contains("—"), "{w}x{h}: {}", rows[i + 1]);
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
            let i = rows
                .iter()
                .position(|r| r.contains("Realized P&L"))
                .unwrap();
            let values = &rows[i + 1];
            assert!(values.contains("-$7.04"), "{w}x{h}: {values}");
            assert!(values.contains("+$1.25"), "{w}x{h}: {values}");
        }
    }

    #[test]
    fn summary_value_cost_and_return_cover_open_positions_only() {
        let mut app = crate::tui::test_app();
        // Open: 10 shares bought at 0.50, now 0.60. The settled loss and the
        // unredeemed winner are realized and stay out of all three.
        app.positions = vec![
            Position {
                unrealized_pnl: 1.0,
                ..pos(false, None, 0.6)
            },
            settled_loss("q"),
            pos(true, Some(true), 1.0),
        ];
        let rows = window_rows(&mut app, 140, 42);
        let i = rows
            .iter()
            .position(|r| r.contains("Unrealized P&L"))
            .unwrap();
        let values = &rows[i + 1];
        for cell in ["$6.00", "$5.00", "+$1.00", "+20.0%"] {
            assert!(values.contains(cell), "missing {cell}: {values}");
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

    #[test]
    fn value_and_return_columns_show_on_wide_windows_only() {
        let mut app = app_with_positions();
        app.positions_list_state.select(Some(0));

        // 12.76 shares × 0.54 = $6.89; 0.54 against an 0.8623 entry = -37.4%.
        let rows = window_rows(&mut app, 170, 42);
        let header = rows.iter().find(|r| r.contains("Outcome")).unwrap();
        for col in ["Shares", "Avg", "Cur", "Value", "Return", "P&L"] {
            assert!(header.contains(col), "170x42 missing {col}: {header}");
        }
        let row = rows.iter().find(|r| r.contains("Brisbane")).unwrap();
        for cell in ["0.5400", "$6.89", "-37.4%", "-$11.00"] {
            assert!(row.contains(cell), "170x42 missing {cell}: {row}");
        }

        // 140 columns: Value (Shares × Cur) gives way so the market name is
        // not cut short; Return stays.
        let rows = window_rows(&mut app, 140, 42);
        let header = rows.iter().find(|r| r.contains("Outcome")).unwrap();
        assert!(
            header.contains("Return") && !header.contains("Value"),
            "{header}"
        );
        let row = rows.iter().find(|r| r.contains("Brisbane")).unwrap();
        for cell in ["Tristan Schoolkate vs Cruz", "0.8623", "-37.4%", "-$11.00"] {
            assert!(row.contains(cell), "140x42 missing {cell}: {row}");
        }

        // Narrower windows give the room to the market; Cur and P&L stay.
        for (w, h) in [(80, 24), (100, 30)] {
            let rows = window_rows(&mut app, w, h);
            let header = rows.iter().find(|r| r.contains("Outcome")).unwrap();
            assert!(
                header.contains("Cur") && header.ends_with("P&L│"),
                "{header}"
            );
            assert!(
                !header.contains("Value") && !header.contains("Return"),
                "{w}x{h}: {header}"
            );
            let row = rows.iter().find(|r| r.contains("Brisbane")).unwrap();
            assert!(
                row.contains("0.5400") && row.contains("-$11.00"),
                "{w}x{h}: {row}"
            );
        }
    }

    #[test]
    fn settled_losses_are_hidden_and_counted_in_the_title() {
        for (w, h) in SIZES {
            let mut app = app_with_positions();
            app.positions.push(settled_loss("Will it rain in Graz?"));
            app.positions.push(settled_loss("Will it snow in Linz?"));
            app.positions_list_state.select(Some(0));

            let text = window_rows(&mut app, w, h).join("\n");
            assert!(text.contains("· 2 settled hidden"), "{w}x{h}:\n{text}");
            assert!(
                !text.contains("Graz") && !text.contains("lost"),
                "{w}x{h}:\n{text}"
            );
            // The summary still counts all four: hiding a row is not selling it.
            assert!(text.contains("Brisbane"), "{w}x{h}:\n{text}");

            app.show_settled_losses = true;
            let text = window_rows(&mut app, w, h).join("\n");
            assert!(!text.contains("settled hidden"), "{w}x{h}:\n{text}");
            assert!(
                text.contains("Graz") && text.contains("lost"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn only_settled_losses_left_says_how_to_show_them() {
        let mut app = crate::tui::test_app();
        app.positions = vec![settled_loss("Will it rain in Graz?")];
        let text = window_rows(&mut app, 80, 24).join("\n");
        assert!(text.contains("· 1 settled hidden"), "{text}");
        assert!(
            text.contains("No open positions — press l to show the settled losses."),
            "{text}"
        );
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
                text.contains("Expiry  <24h $10 · <7d $5 · later $10 · ended $15"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    // protects: the documented split for each rule; fails_when: either panel
    // gets a different height; no_claim: render wiring (the tests below).
    #[test]
    fn split_panels_follows_the_documented_cases() {
        let cases = [
            ((15, 3, 3), (8, 7)),   // both loading: 50/50
            ((15, 5, 8), (5, 10)),  // Positions fitted, Orders the rest
            ((15, 15, 3), (12, 3)), // empty Orders shrinks to its message
            ((15, 15, 8), (8, 7)),  // both overflow: odd row to the fuller
            ((15, 8, 15), (7, 8)),
            ((15, 6, 6), (8, 7)),
            ((15, 4, 203), (4, 11)),
            ((15, 9, 9), (8, 7)), // tie that overflows: odd row to Positions
            ((7, 10, 3), (4, 3)),
            ((1, 5, 5), (1, 0)),
            ((0, 5, 5), (0, 0)),
        ];
        for ((h, a, b), want) in cases {
            assert_eq!(split_panels(h, a, b), want, "h={h} a={a} b={b}");
        }
    }

    // protects: no row is lost or invented, the 6-row floor from 12 rows up,
    // and the fuller panel's share; fails_when: any (h, needs) breaks one;
    // no_claim: needs outside 3..=60 (all needs are at least 3).
    #[test]
    fn split_panels_invariants_hold_for_every_size() {
        for h in 0..=60u16 {
            for a in 3..=60u16 {
                for b in 3..=60u16 {
                    let (top, bottom) = split_panels(h, a, b);
                    assert_eq!(top + bottom, h, "h={h} a={a} b={b}");
                    if h >= 12 {
                        assert!(top >= a.min(6) && bottom >= b.min(6), "h={h} a={a} b={b}");
                    }
                    let fuller = if a >= b { top } else { bottom };
                    assert!(fuller >= h / 2, "h={h} a={a} b={b}");
                    if a.max(b) > h / 2 {
                        assert!(fuller >= h - h / 2, "h={h} a={a} b={b}");
                    }
                }
            }
        }
    }

    // protects: each need matches what its render branch draws; fails_when:
    // a state's need drifts from its drawn height; no_claim: wrapped text.
    #[test]
    fn panel_needs_match_what_each_state_draws() {
        let mut app = crate::tui::test_app();
        assert_eq!((positions_need(&app), bottom_need(&app)), (3, 3));
        app.loading = true;
        assert_eq!((positions_need(&app), bottom_need(&app)), (3, 3));

        // "missing key" + the hint line, under a blank line: 3 inner rows.
        app.loading = false;
        app.last_error = Some(crate::error::AppError::Auth("missing key".into()));
        assert_eq!((positions_need(&app), bottom_need(&app)), (5, 5));
        app.last_error = Some(crate::error::AppError::Network("down".into()));
        assert_eq!((positions_need(&app), bottom_need(&app)), (3, 3));

        let mut app = app_with_positions();
        app.orders = (0..3)
            .map(|i| order(&format!("Order market {i}")))
            .collect();
        assert_eq!((positions_need(&app), bottom_need(&app)), (5, 8));

        app.positions = vec![settled_loss("a"), settled_loss("b")];
        assert_eq!(positions_need(&app), 3);

        let mut app = app_with_history();
        assert_eq!(bottom_need(&app), 5);
        app.fills.clear();
        assert_eq!(bottom_need(&app), 3);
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

    // At 80×24 the tab spans rows 3-22: summary 3-7, panels from row 8 on.

    // protects: every open order is visible when Positions has few rows;
    // fails_when: Orders keeps a fixed slot that hides the 2nd and 3rd order;
    // no_claim: other terminal sizes.
    #[test]
    fn few_positions_leave_room_for_every_order() {
        let mut app = app_with_positions();
        app.orders = (1..=3)
            .map(|i| order(&format!("Order market {i}")))
            .collect();
        let rows = window_rows(&mut app, 80, 24);
        let text = rows.join("\n");
        assert!(rows[13].contains("Open Orders"), "{text}");
        for cell in [
            "Order market 1",
            "Order market 2",
            "Order market 3",
            "Brisbane 3",
            "ground beef",
        ] {
            assert!(text.contains(cell), "missing {cell}:\n{text}");
        }
    }

    // protects: an empty Orders panel shrinks to its message and Positions
    // gets the rest; fails_when: the empty panel keeps blank rows or vanishes;
    // no_claim: the loading and error messages (same height, tested above).
    #[test]
    fn empty_orders_panel_shrinks_to_its_message() {
        let mut app = app_with_positions();
        let first = app.positions[0].clone();
        app.positions = (1..=12)
            .map(|i| Position {
                market_question: format!("Position market {i:02}"),
                ..first.clone()
            })
            .collect();
        let rows = window_rows(&mut app, 80, 24);
        let text = rows.join("\n");
        assert!(rows[20].contains("Open Orders"), "{text}");
        assert!(rows[21].contains("No open orders."), "{text}");
        let listed = rows
            .iter()
            .filter(|r| r.contains("Position market"))
            .count();
        assert_eq!(listed, 9, "{text}");
    }

    // protects: History is sized by the same rule; fails_when: one position
    // keeps more than its 4 rows while 200 fills wait; no_claim: Orders.
    #[test]
    fn long_history_takes_what_positions_does_not_need() {
        let mut app = app_with_history();
        app.positions.truncate(1);
        let one = app.fills[0].clone();
        app.fills = vec![one; 200];
        let rows = window_rows(&mut app, 80, 24);
        let text = rows.join("\n");
        assert!(rows[8].contains("Positions"), "{text}");
        assert!(rows[10].contains("Brisbane 3"), "{text}");
        assert!(rows[12].contains("History"), "{text}");
    }

    // protects: while loading both panels show it, split 50/50; fails_when:
    // either message is hidden or the split is uneven; no_claim: real fetches.
    #[test]
    fn loading_splits_the_panels_evenly() {
        let mut app = crate::tui::test_app();
        app.loading = true;
        let rows = window_rows(&mut app, 80, 24);
        let text = rows.join("\n");
        assert!(rows[8].contains("Positions"), "{text}");
        assert!(rows[9].contains("Loading…"), "{text}");
        assert!(rows[16].contains("Open Orders"), "{text}");
        assert!(rows[17].contains("Loading…"), "{text}");
    }
}
