//! The line under the tab bar, on every screen: what the account is worth,
//! where its cash is, and whether today's liquidity rewards get paid.

use chrono::{DateTime, Utc};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::super::screens::live_rewards::{earned_usd, outlook, PAYOUT_FLOOR_USD};
use crate::tui::{theme, App};

/// Between two figures.
const GAP: &str = "   ";

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let line = strip(app, Utc::now(), area.width as usize);
    f.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme::BG)),
        area,
    );
}

fn width(spans: &[Span]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

/// `width` columns of `share` filled in `color`.
pub fn bar(share: f64, width: usize, color: ratatui::style::Color) -> [Span<'static>; 2] {
    let filled = ((share.clamp(0.0, 1.0) * width as f64).round() as usize).min(width);
    [
        Span::styled("━".repeat(filled), Style::default().fg(color)),
        Span::styled(
            "━".repeat(width - filled),
            Style::default().fg(theme::TRACK),
        ),
    ]
}

/// The figures, the least telling dropped first where they do not fit.
fn strip(app: &App, now: DateTime<Utc>, room: usize) -> Line<'static> {
    // A balance of nothing is one that could not be read.
    let cash = app.balance.filter(|usd| *usd > 0.0);
    if cash.is_none() && !app.has_credentials {
        return Line::from(Span::styled(
            "  Not connected · run setup from the q menu to trade",
            Style::default().fg(theme::DIM),
        ));
    }
    let held = app.positions_refreshed_at.map(|_| app.positions_value());
    let live = app
        .strategies
        .reports
        .iter()
        .filter(|r| r.mode == crate::engine::Mode::Live);
    let quoted: f64 = live.map(|r| r.committed).sum();
    let usd = |v: Option<f64>| v.map_or("—".to_string(), |v| format!("${v:.2}"));

    let figure = |label: &str, value: String, bold: bool| {
        let mut style = Style::default().fg(theme::TEXT);
        if bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        vec![
            Span::styled(format!("{label} "), Style::default().fg(theme::DIM)),
            Span::styled(value, style),
        ]
    };
    let net = figure("Net worth", usd(cash.zip(held).map(|(c, h)| c + h)), true);
    let cash = figure("Cash", usd(cash), false);
    let quotes = (quoted > 0.0).then(|| figure("In quotes", usd(Some(quoted)), false));
    let held = figure("Held", usd(held), false);
    let today = |bar_w: usize| {
        let (r, live) = app.strategies.earning()?;
        let earned = app.strategies.earned_on(now.date_naive(), r.live_today);
        let mut spans = figure("Today", earned_usd(earned), true);
        let reached = earned.0 >= PAYOUT_FLOOR_USD;
        if bar_w > 0 && !reached {
            spans.push(Span::raw(" "));
            spans.extend(bar(earned.0 / PAYOUT_FLOOR_USD, bar_w, theme::CYAN));
            spans.push(Span::styled(
                format!(" ${PAYOUT_FLOOR_USD:.0}"),
                Style::default().fg(theme::DIM),
            ));
        }
        let (text, color) = outlook(earned, live, app.strategies.running, now);
        spans.push(Span::styled(
            format!("  {text}"),
            Style::default().fg(color),
        ));
        Some(spans)
    };

    let all = |bar_w| {
        vec![
            Some(net.clone()),
            Some(cash.clone()),
            quotes.clone(),
            Some(held.clone()),
            today(bar_w),
        ]
    };
    let layouts = [
        all(20),
        all(10),
        vec![Some(net.clone()), Some(cash.clone()), today(10)],
        vec![Some(cash.clone()), today(10)],
        vec![Some(cash.clone()), today(0)],
    ];
    let mut line = Vec::new();
    for layout in layouts {
        line = vec![Span::raw("  ")];
        for (n, figure) in layout.into_iter().flatten().enumerate() {
            if n > 0 {
                line.push(Span::raw(GAP));
            }
            line.extend(figure);
        }
        if width(&line) <= room {
            break;
        }
    }
    Line::from(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::live_rewards::{LiveRewards, QuotedNow};
    use crate::engine::Mode;
    use crate::tui::screens::strategies::test_report;
    use crate::tui::test_app;

    fn earning_app(today: f64, rate: f64) -> App {
        let mut app = test_app();
        app.balance = Some(31.73);
        app.positions_refreshed_at = Some(std::time::Instant::now());
        let mut r = test_report("pilot", Mode::Live);
        r.live_today = today;
        r.committed = 37.8;
        r.live_rewards = Some(LiveRewards {
            quoting: vec![QuotedNow {
                condition_id: "c".into(),
                question: "Q?".into(),
                per_day: Some(rate),
                note: None,
                expires: Utc::now(),
            }],
            ..Default::default()
        });
        app.strategies.reports = vec![r];
        app.strategies.running = true;
        app
    }

    fn text(app: &App, room: usize) -> String {
        let noon = "2026-12-17T12:00:00Z".parse().unwrap();
        let line = strip(app, noon, room);
        assert!(width(&line.spans) <= room, "{line:?} in {room}");
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn cash_and_today_stay_at_every_width() {
        let app = earning_app(0.64, 2.7);
        let wide = text(&app, 145);
        assert!(
            wide.contains("Net worth $31.73   Cash $31.73   In quotes $37.80   Held $0.00"),
            "{wide}"
        );
        for room in [60, 80, 100, 145] {
            let line = text(&app, room);
            assert!(line.contains("Cash $31.73"), "{line}");
            assert!(line.contains("Today ~$0.64"), "{line}");
            assert!(line.contains("passes "), "{line}");
        }
    }

    #[test]
    fn a_day_under_the_floor_is_never_green() {
        let color_of = |today, rate, counted| {
            let app = earning_app(today, rate);
            let (_, live) = app.strategies.earning().unwrap();
            let noon = "2026-12-17T12:00:00Z".parse().unwrap();
            outlook((today, counted), live, true, noon).1
        };
        let color = |today, rate| color_of(today, rate, true);
        assert_ne!(color(0.99, 5.0), theme::GREEN);
        assert_eq!(color(0.1, 0.1), theme::YELLOW);
        assert_eq!(color(1.0, 0.0), theme::GREEN);
        // Nor is one only estimated to have passed it.
        assert_ne!(color_of(1.04, 5.0, false), theme::GREEN);
    }

    #[test]
    fn today_is_the_exchanges_count_and_an_estimate_is_marked() {
        let mut app = earning_app(0.83, 2.7);
        for room in [60, 80, 100, 145] {
            assert!(text(&app, room).contains("Today ~$0.83 "));
        }
        app.strategies.rewards_counted = [("2026-12-17".parse().unwrap(), 1.09)].into();
        for room in [60, 80, 100, 145] {
            let line = text(&app, room);
            assert!(line.contains("Today $1.09  paid after "), "{line}");
        }
    }

    #[test]
    fn a_balance_that_was_not_read_is_not_zero() {
        let mut app = test_app();
        app.balance = Some(0.0);
        let line = text(&app, 145);
        assert!(line.contains("Net worth —   Cash —"), "{line}");
        app.has_credentials = false;
        assert!(text(&app, 145).contains("Not connected"));
    }
}
