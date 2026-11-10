use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph},
    Frame,
};

use super::util::{pad_left, pad_right, truncate};
use crate::tui::alerts::{fmt_price, Alert, ALERT_EXAMPLE};
use crate::tui::{theme, App, Screen};

// Column widths of the overlay's rows.
const OUTCOME_W: usize = 8;
const ALERT_W: usize = 8; // "> 0.6525"
const NOW_W: usize = 6;
const WHEN_W: usize = 12; // "Nov 10 14:32"

/// The Alerts overlay: active alerts, then triggered ones.
pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let rows = app.alert_rows();
    let active = app
        .alerts
        .items
        .iter()
        .filter(|a| a.triggered_at.is_none())
        .count();

    // Borders, column header, a blank row and the key hints around the rows.
    let width = area.width.saturating_sub(6).min(100);
    let height = (rows.len().max(1) as u16 + 5).min(area.height.saturating_sub(4));
    let modal = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            format!(
                " Alerts — {} active · {} triggered ",
                active,
                rows.len() - active
            ),
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::CYAN))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(inner);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled("↑↓", Style::default().fg(theme::CYAN)),
        Span::styled(" select   ", Style::default().fg(theme::HINT)),
        Span::styled("d", Style::default().fg(theme::CYAN)),
        Span::styled(" delete   ", Style::default().fg(theme::HINT)),
        Span::styled("↵", Style::default().fg(theme::CYAN)),
        Span::styled(" open   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc", Style::default().fg(theme::CYAN)),
        Span::styled(" close", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);

    if rows.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled(
                "  No alerts. Press a on a market's detail screen to set one.",
                Style::default().fg(theme::DIM),
            )),
            sections[1],
        );
        return;
    }

    // Row: highlight(2) + market + four columns, each led by a 2-char gap.
    let fixed = 2 + (2 + OUTCOME_W) + (2 + ALERT_W) + (2 + NOW_W) + (2 + WHEN_W);
    let q_width = (inner.width as usize).saturating_sub(fixed);
    let cells = |market: String, outcome: &str, alert: String, now: String, when: String| {
        format!(
            "{}  {}  {}  {}  {}",
            pad_right(market, q_width),
            pad_right(truncate(outcome, OUTCOME_W), OUTCOME_W),
            pad_right(alert, ALERT_W),
            pad_left(now, NOW_W),
            pad_right(when, WHEN_W),
        )
    };

    let header = cells(
        "Market".to_string(),
        "Outcome",
        "Alert".to_string(),
        "Now".to_string(),
        "Triggered".to_string(),
    );
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw("  "),
            Span::styled(header, Style::default().fg(theme::DIM)),
        ])),
        sections[0],
    );

    let items: Vec<ListItem> = rows
        .iter()
        .map(|&i| {
            let a = &app.alerts.items[i];
            let now = app
                .alert_price(&a.token_id, &Default::default())
                .map(|p| format!("{:.3}", p))
                .unwrap_or_else(|| "—".to_string());
            let when = a.triggered_at.map(format_time);
            // A triggered alert is history: dimmed, with the time it fired.
            let color = if when.is_some() {
                theme::DIM
            } else {
                theme::TEXT
            };
            ListItem::new(Span::styled(
                cells(
                    truncate(&a.question, q_width),
                    &a.outcome,
                    alert_label(a),
                    now,
                    when.unwrap_or_else(|| "—".to_string()),
                ),
                Style::default().fg(color),
            ))
        })
        .collect();

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let selected = app.alerts.selected.min(rows.len() - 1);
    let mut state = ListState::default().with_selected(Some(selected));
    f.render_stateful_widget(list, sections[1], &mut state);
}

/// `> 0.65` / `< 0.40`, in the signs the prompt takes.
fn alert_label(a: &Alert) -> String {
    format!("{} {}", a.direction.symbol(), fmt_price(a.threshold))
}

fn format_time(unix_secs: i64) -> String {
    chrono::DateTime::from_timestamp(unix_secs, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%b %d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "—".to_string())
}

/// The alert prompt on market detail: the same bar as the Markets search and
/// filter prompts, taken off the top of `area`. Returns what is left of it.
pub fn render_prompt(f: &mut Frame, area: Rect, app: &App) -> Rect {
    let Some(prompt) = &app.alerts.prompt else {
        return area;
    };
    if !matches!(app.current_screen(), Some(Screen::MarketDetail)) {
        return area;
    }
    let chunks = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).split(area);

    let outcome = app
        .selected_market
        .as_ref()
        .and_then(|m| {
            m.outcomes.get(
                app.detail_outcome_index
                    .min(m.outcomes.len().saturating_sub(1)),
            )
        })
        .map(|o| truncate(&o.name, 16))
        .unwrap_or_default();
    let now = app
        .alert_prompt_price()
        .map(|p| format!("now {} · ", fmt_price(p)))
        .unwrap_or_default();
    let block = Block::bordered()
        .title(Line::from(vec![
            Span::styled(
                format!(" Alert on {} ", outcome),
                Style::default().fg(theme::CYAN),
            ),
            Span::styled(
                format!("{}e.g. {} ", now, ALERT_EXAMPLE),
                Style::default().fg(theme::DIM),
            ),
        ]))
        .border_style(Style::default().fg(theme::BORDER_ACTIVE))
        .style(Style::default().bg(theme::PANEL_BG));

    let mut line = vec![Span::styled(
        format!("{}▏", prompt.input),
        Style::default().fg(theme::TEXT),
    )];
    if let Some(error) = &prompt.error {
        line.push(Span::styled(
            format!("  {}", error),
            Style::default().fg(theme::RED),
        ));
    }
    let para = Paragraph::new(Line::from(line))
        .style(Style::default().bg(theme::PANEL_BG))
        .block(block);
    f.render_widget(para, chunks[0]);
    chunks[1]
}

/// Markets-list gutter cell for a market with an alert waiting to fire.
pub fn gutter_span(active: bool) -> Span<'static> {
    if active {
        Span::styled("◆", Style::default().fg(theme::PURPLE))
    } else {
        Span::raw(" ")
    }
}

/// The selected outcome's alerts, as a row of the detail header: waiting
/// ones first, triggered ones dimmed. `None` when it has none.
pub fn detail_strip(app: &App) -> Option<Line<'static>> {
    let market = app.selected_market.as_ref()?;
    let idx = app
        .detail_outcome_index
        .min(market.outcomes.len().saturating_sub(1));
    let token_id = &market.outcomes.get(idx)?.token_id;
    let rows = app.alert_rows();
    let mut spans = vec![
        Span::raw("  "),
        Span::styled("Alerts ", Style::default().fg(theme::DIM)),
    ];
    for a in rows
        .iter()
        .map(|&i| &app.alerts.items[i])
        .filter(|a| &a.token_id == token_id)
    {
        if spans.len() > 2 {
            spans.push(Span::styled("  ·  ", Style::default().fg(theme::VERY_DIM)));
        }
        spans.push(match a.triggered_at {
            None => Span::styled(alert_label(a), Style::default().fg(theme::PURPLE)),
            Some(_) => Span::styled(
                format!("{} triggered", alert_label(a)),
                Style::default().fg(theme::VERY_DIM),
            ),
        });
    }
    (spans.len() > 2).then(|| Line::from(spans))
}

#[cfg(test)]
mod tests {
    use crate::tui::alerts::{Alert, AlertPrompt, Direction};
    use crate::tui::{test_app, test_market, ui, App, Screen};
    use ratatui::{backend::TestBackend, Terminal};

    fn screen_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| ui::render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn alert(cid: &str, question: &str, direction: Direction, threshold: f64) -> Alert {
        Alert {
            condition_id: cid.into(),
            token_id: format!("{cid}-yes"),
            outcome: "Yes".into(),
            question: question.into(),
            direction,
            threshold,
            created_at: 1,
            triggered_at: None,
        }
    }

    fn app_with_alerts() -> App {
        let mut app = test_app();
        app.markets = vec![test_market(
            "0xa",
            "Will the listed market resolve Yes?",
            1.0,
        )];
        app.rebuild_filter();
        app.alerts.items = vec![
            alert(
                "0xb",
                "Will a market that is not loaded move?",
                Direction::Below,
                0.4,
            ),
            alert(
                "0xa",
                "Will the listed market resolve Yes?",
                Direction::Above,
                0.7,
            ),
        ];
        // 2026-11-10 13:32 UTC; the row shows it in local time.
        app.alerts.items[0].triggered_at = Some(1_794_317_520);
        app
    }

    #[test]
    fn overlay_lists_active_then_triggered_alerts_at_every_size() {
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let mut app = app_with_alerts();
            app.screen_stack.push(Screen::Alerts);
            let rows = screen_rows(&mut app, w, h);
            let text = rows.join("\n");
            assert!(
                text.contains(" Alerts — 1 active · 1 triggered "),
                "{w}x{h}:\n{text}"
            );
            let find = |needle: &str| {
                rows.iter()
                    .position(|r| r.contains(needle))
                    .unwrap_or_else(|| panic!("missing {needle:?} at {w}x{h}:\n{text}"))
            };
            let header = find("Triggered");
            for column in ["Market", "Outcome", "Alert", "Now"] {
                assert!(rows[header].contains(column), "{w}x{h}:\n{text}");
            }
            // The active alert comes first, under the cursor, with its
            // market's current price; the triggered one has a time and no
            // price, its market not being loaded.
            let active = find("> 0.70");
            let triggered = find("< 0.40");
            assert_eq!((active, triggered), (header + 1, header + 2));
            assert!(rows[active].contains("▸ Will the listed"), "{text}");
            assert!(rows[active].contains("Yes"), "{text}");
            assert!(rows[active].contains("0.650"), "{text}");
            assert!(rows[triggered].contains("Nov 1"), "{text}");
            assert!(rows[triggered].contains("—"), "{text}");
            // Every row keeps its last column inside the border.
            for r in [header, active, triggered] {
                assert!(rows[r].trim_end().ends_with('│'), "{w}x{h}:\n{text}");
            }
            let hints = find("d delete");
            for hint in ["↑↓ select", "↵ open", "Esc close"] {
                assert!(rows[hints].contains(hint), "{w}x{h}:\n{text}");
            }
            // The status bar names the overlay's keys too.
            assert!(rows[h as usize - 2].contains("Enter open"), "{text}");
        }
    }

    #[test]
    fn overlay_says_how_to_set_an_alert_when_there_are_none() {
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let mut app = test_app();
            app.screen_stack.push(Screen::Alerts);
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(text.contains(" Alerts — 0 active · 0 triggered "), "{text}");
            assert!(
                text.contains("No alerts. Press a on a market's detail screen to set one."),
                "{w}x{h}:\n{text}"
            );
            assert!(text.contains("Esc close"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn overlay_keeps_the_cursor_in_view_past_one_screenful() {
        let mut app = test_app();
        app.alerts.items = (0..40)
            .map(|i| alert("0xa", &format!("Market number {i}?"), Direction::Above, 0.7))
            .collect();
        app.alerts.selected = 39;
        app.screen_stack.push(Screen::Alerts);
        let text = screen_rows(&mut app, 80, 24).join("\n");
        assert!(text.contains("▸ Market number 39?"), "{text}");
        assert!(text.contains("Esc close"), "{text}");
    }

    #[test]
    fn prompt_shows_the_outcome_price_accepted_forms_and_a_refusal() {
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let mut app = app_with_alerts();
            app.screen_stack.push(Screen::MarketDetail);
            app.selected_market = Some(app.markets[0].clone());
            let before = screen_rows(&mut app, w, h).join("\n");
            assert!(!before.contains("Alert on"), "{before}");

            app.alerts.prompt = Some(AlertPrompt {
                input: ">0.5".into(),
                error: None,
            });
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains(" Alert on Yes now 0.65 · e.g. >0.65 · <0.40 · 0.65 "),
                "{w}x{h}:\n{text}"
            );
            assert!(text.contains(">0.5▏"), "{text}");
            // The detail screen stays below the bar, question included.
            assert!(
                text.contains("Will the listed market resolve Yes?"),
                "{text}"
            );
            assert!(
                text.contains("Esc cancel") && text.contains("Enter save"),
                "{text}"
            );

            app.submit_alert_prompt();
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains(">0.5▏  price is already above 0.50"),
                "{w}x{h}:\n{text}"
            );
        }
    }

    #[test]
    fn list_gutter_marks_markets_with_an_alert_waiting() {
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let mut app = app_with_alerts();
            app.watchlist.insert("0xa".into());
            let rows = screen_rows(&mut app, w, h);
            let row = rows
                .iter()
                .find(|r| r.contains("Will the listed"))
                .unwrap_or_else(|| panic!("{}", rows.join("\n")));
            assert!(row.contains("★ ◆Will the listed"), "{w}x{h}: {row}");

            // Same row without the alert: nothing else moves.
            app.alerts.items[1].triggered_at = Some(5);
            let rows = screen_rows(&mut app, w, h);
            let plain = rows.iter().find(|r| r.contains("Will the listed")).unwrap();
            assert_eq!(plain, &row.replace('◆', " "), "{w}x{h}");
        }
    }

    #[test]
    fn detail_header_lists_the_selected_outcomes_alerts() {
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let mut app = app_with_alerts();
            app.screen_stack.push(Screen::MarketDetail);
            app.selected_market = Some(app.markets[0].clone());
            let mut fired = alert("0xa", "Q?", Direction::Below, 0.3);
            fired.triggered_at = Some(5);
            app.alerts.items.push(fired);
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(
                text.contains("Alerts > 0.70  ·  < 0.30 triggered"),
                "{w}x{h}:\n{text}"
            );
            // The other outcome has none: no row.
            app.detail_outcome_index = 1;
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(!text.contains("Alerts "), "{w}x{h}:\n{text}");
        }
    }
}
