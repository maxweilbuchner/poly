use ratatui::{
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Wrap},
    Frame,
};

use super::{
    commands::{Command, Group, COMMANDS},
    root_menu_items,
    screens::{alerts, analytics, detail, markets, order, portfolio, setup, strategies, viewer},
    theme,
    widgets::{account_strip, status_bar, tab_bar},
    App, DateFilter, ProbFilter, ResearchView, Screen, SortMode, Tab, VolumeFilter,
};

pub fn render(f: &mut Frame, app: &mut App) {
    // Fill the full terminal with the theme background so margins aren't black.
    f.render_widget(
        Block::default().style(Style::default().bg(theme::BG)),
        f.area(),
    );

    // Tab bar / account strip / rule / content / status bar
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(f.area());

    tab_bar::render(f, rows[0], app);
    account_strip::render(f, rows[1], app);
    f.render_widget(
        Block::new()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme::BORDER)),
        rows[2],
    );
    let chunks = [
        rows[0],
        rows[3].inner(Margin {
            horizontal: 1,
            vertical: 0,
        }),
        rows[4],
    ];
    status_bar::render(f, chunks[2], app);

    // Render content based on active tab.
    // MarketDetail can be pushed from any tab, so check the screen stack first.
    let content = alerts::render_prompt(f, chunks[1], app);
    // An overlay (alerts, help, the quit menu, a confirm dialog) draws over
    // the detail it was opened from.
    let over_detail = app.screen_stack.contains(&Screen::MarketDetail);
    if over_detail {
        detail::render(f, content, app);
    } else {
        match &app.active_tab {
            Tab::Markets => markets::render(f, content, app),
            Tab::Portfolio => portfolio::render(f, content, app),
            Tab::Strategies => strategies::render(f, content, app),
            Tab::Research => match app.research_view {
                ResearchView::Wallets => viewer::render(f, content, app),
                ResearchView::Snapshots => analytics::render(f, content, app),
            },
        }
    }

    // Render global modal overlays on top of everything.
    // OrderEntry and CloseConfirm are drawn here so they work from any tab.
    let full = f.area();
    // Apart from the match below: clamping its scroll needs `app` mutably.
    if matches!(app.current_screen(), Some(Screen::MarketRules)) {
        detail::render_rules(f, content, app);
    }
    if matches!(app.current_screen(), Some(Screen::Help)) {
        render_help(f, full, app);
    }
    match app.current_screen() {
        Some(Screen::Setup) => setup::render(f, full, &app.setup_form),
        Some(Screen::QuitConfirm) => render_root_menu(f, full, app),
        Some(Screen::AmendPicker) => render_amend_picker(f, full, app),
        Some(Screen::Alerts) => alerts::render(f, full, app),
        // Inside the content area: the tab bar's feed indicators and the
        // status bar's key hints stay visible while an order is being entered.
        Some(Screen::OrderEntry) => order::render(f, content, app),
        Some(Screen::OrderConfirm) => {
            order::render(f, content, app);
            order::render_confirm(f, full, app);
        }
        Some(Screen::CloseConfirm) => render_close_confirm(f, full, app),
        Some(Screen::CancelOrderConfirm) => render_cancel_order_confirm(f, full, app),
        Some(Screen::CancelAllConfirm) => render_cancel_all_confirm(f, full, app),
        Some(Screen::RedeemConfirm) => render_redeem_confirm(f, full, app),
        Some(Screen::RedeemAllConfirm) => render_redeem_all_confirm(f, full, app),
        Some(Screen::StrategyLiveConfirm) => strategies::render_live_confirm(f, full, app),
        _ => {}
    }

    // The command palette sits over whatever screen it was opened on.
    render_palette(f, full, app);
}

// ── Modal helpers ─────────────────────────────────────────────────────────────

/// The labels a cycling sort/filter key steps through, in order, joined by
/// `/`. Filters pass `include_default = false`: their default is "all" (off).
fn cycle_labels<T: Default + PartialEq>(
    next: fn(&T) -> T,
    label: fn(&T) -> &'static str,
    include_default: bool,
) -> String {
    let first = T::default();
    let mut labels = Vec::new();
    if include_default {
        labels.push(label(&first));
    }
    let mut cur = next(&first);
    while cur != first {
        labels.push(label(&cur));
        cur = next(&cur);
    }
    labels.join("/")
}

pub fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(r);

    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(popup_layout[1])[1]
}

fn render_root_menu(f: &mut Frame, area: Rect, app: &App) {
    // Sized for its rows, not the window: every item shows at 80x24.
    let items = root_menu_items(app);
    let w = 44.min(area.width.saturating_sub(4));
    let h = (items.len() as u16 + 6).min(area.height.saturating_sub(2));
    let modal = Rect::new(
        area.x + (area.width.saturating_sub(w)) / 2,
        area.y + (area.height.saturating_sub(h)) / 2,
        w,
        h,
    );
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Menu ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let mut lines = vec![Line::from("")];
    for (i, (label, key_hint, color)) in items.iter().enumerate() {
        if i == app.menu_index {
            lines.push(Line::from(vec![
                Span::styled(
                    " ▸ ",
                    Style::default().fg(*color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<18}", label),
                    Style::default().fg(*color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!(" {}", key_hint), Style::default().fg(theme::HINT)),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::raw("   "),
                Span::styled(format!("{:<18}", label), Style::default().fg(theme::DIM)),
                Span::styled(
                    format!(" {}", key_hint),
                    Style::default().fg(theme::VERY_DIM),
                ),
            ]));
        }
    }
    f.render_widget(Paragraph::new(lines), sections[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled("↑↓", Style::default().fg(theme::CYAN)),
        Span::styled(" navigate   ", Style::default().fg(theme::HINT)),
        Span::styled("↵", Style::default().fg(theme::CYAN)),
        Span::styled(" select   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc", Style::default().fg(theme::CYAN)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

/// The market's resting orders for `E` to amend, laid out like the root
/// menu: one row per order (side, outcome, unfilled size @ price).
fn render_amend_picker(f: &mut Frame, area: Rect, app: &App) {
    let orders = app.market_orders();
    // Sized for its rows, not the window; past the height it scrolls.
    let w = 48.min(area.width.saturating_sub(4));
    let h = (orders.len() as u16 + 6).min(area.height.saturating_sub(2));
    let modal = Rect::new(
        area.x + (area.width.saturating_sub(w)) / 2,
        area.y + (area.height.saturating_sub(h)) / 2,
        w,
        h,
    );
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Amend Order ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::BORDER))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let selected = app.menu_index.min(orders.len().saturating_sub(1));
    // A blank row on top, as in the menu; the rest for orders.
    let visible = (sections[1].height as usize).saturating_sub(1).max(1);
    let skip = (selected + 1).saturating_sub(visible);
    // Marker 3, side 5, outcome, size 9, " @ " and the price 6.
    let outcome_w = (inner.width as usize).saturating_sub(3 + 5 + 1 + 9 + 3 + 6 + 1);
    let mut lines = vec![Line::from("")];
    for (i, o) in orders.iter().enumerate().skip(skip).take(visible) {
        let on = i == selected;
        let outcome: String = if o.outcome.chars().count() > outcome_w {
            o.outcome
                .chars()
                .take(outcome_w.saturating_sub(1))
                .collect::<String>()
                + "…"
        } else {
            o.outcome.clone()
        };
        let side_color = match o.side {
            crate::types::Side::Buy => theme::GREEN,
            crate::types::Side::Sell => theme::RED,
        };
        let (side_style, text_style) = if on {
            let bold = |c| Style::default().fg(c).add_modifier(Modifier::BOLD);
            (bold(side_color), bold(theme::TEXT))
        } else {
            let dim = Style::default().fg(theme::DIM);
            (dim, dim)
        };
        lines.push(Line::from(vec![
            Span::styled(if on { " ▸ " } else { "   " }, text_style),
            Span::styled(format!("{:<5}", o.side.to_string()), side_style),
            Span::styled(format!("{:<outcome_w$}", outcome), text_style),
            Span::styled(
                format!(" {:>9.2}", o.original_size - o.size_matched),
                text_style,
            ),
            Span::styled(" @ ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(format!("{:.4}", o.price), text_style),
        ]));
    }
    f.render_widget(Paragraph::new(lines), sections[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled("↑↓", Style::default().fg(theme::CYAN)),
        Span::styled(" select   ", Style::default().fg(theme::HINT)),
        Span::styled("↵", Style::default().fg(theme::CYAN)),
        Span::styled(" amend   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc", Style::default().fg(theme::CYAN)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

fn render_close_confirm(f: &mut Frame, area: Rect, app: &App) {
    // Sized for its rows, not the window: every line shows at 80x24.
    let w = 48.min(area.width.saturating_sub(4));
    let h = 14.min(area.height.saturating_sub(2));
    let modal = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Close Position ",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Rgb(140, 60, 60)))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1), // top spacer
        Constraint::Min(1),    // body
        Constraint::Length(1), // footer
    ])
    .split(inner);

    let pos = app.close_confirm_pos_idx.and_then(|i| app.positions.get(i));
    let size: f64 = app.order_form.size_input.parse().unwrap_or(0.0);
    let outcome = &app.order_form.outcome_name;

    // The quote Enter sends: the bids the whole position needs, or why not.
    let quote = order::form_book(app).map(|_| order::market_quote(app));
    let fill = quote.as_ref().and_then(|q| q.as_ref().ok());
    let price_str = match &quote {
        Some(Ok(fp)) => format!("{:.4} avg", fp.avg_price),
        Some(Err(_)) => "—".to_string(),
        None if app.order_form.market_price_failed => "fetch failed  [r retry]".to_string(),
        None => "loading…".to_string(),
    };

    let proceeds = fill.map(|fp| fp.total_cost);
    let avg_price = pos.map(|p| p.avg_price).unwrap_or(0.0);
    let cost_basis = avg_price * size;
    let pnl = proceeds.map(|pr| pr - cost_basis);

    let outcome_display: String = if outcome.chars().count() > 38 {
        outcome.chars().take(37).collect::<String>() + "…"
    } else {
        outcome.clone()
    };

    let mut lines = vec![Line::from("")];

    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            outcome_display,
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("  Sell      ", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("{:.2} shares", size),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("  At market  ", Style::default().fg(theme::VERY_DIM)),
        Span::styled(price_str, Style::default().fg(theme::TEXT)),
    ]));
    if let Some(fp) = fill {
        lines.push(Line::from(vec![
            Span::styled("  Worst      ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(
                format!(
                    "{:.4} · {} level{}",
                    fp.worst_price,
                    fp.levels_used,
                    if fp.levels_used == 1 { "" } else { "s" }
                ),
                Style::default().fg(theme::TEXT),
            ),
        ]));
    }
    if let Some(avg) = pos.map(|p| p.avg_price) {
        lines.push(Line::from(vec![
            Span::styled("  Entry avg  ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(format!("{:.4}", avg), Style::default().fg(theme::DIM)),
        ]));
    }
    if let Some(pr) = proceeds {
        lines.push(Line::from(vec![
            Span::styled("  Proceeds   ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(format!("${:.4}", pr), Style::default().fg(theme::TEXT)),
        ]));
    }
    if let Some(p) = pnl {
        let color = if p >= 0.0 { theme::GREEN } else { theme::RED };
        lines.push(Line::from(vec![
            Span::styled("  P&L        ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(
                crate::tui::format_signed_pnl(p),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    if let Some(Err(why)) = &quote {
        lines.push(Line::from(Span::styled(
            format!("  {}. Nothing will be sent.", why),
            Style::default().fg(theme::RED),
        )));
    }

    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        sections[1],
    );

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            "y/Enter",
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" confirm   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc/n", Style::default().fg(theme::DIM)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

/// What help says a command does: its label, or for the keys that cycle or
/// take a typed value, what they step through / what is in effect.
fn help_desc(command: &Command, app: &App) -> String {
    // `D` / `P` / `V` take a typed value; show the one in effect.
    let typed = |now: Option<String>, example: &str| match now {
        Some(now) => format!("{}, now {}", command.label, now),
        None => format!("{}: {}", command.label, example),
    };
    // Built from the enums the keys cycle, so the text can't drift from them.
    match command.id {
        "markets.sort" => format!(
            "Sort {}",
            cycle_labels(SortMode::next, SortMode::label, true)
        ),
        "markets.date" => format!(
            "Ends in {}",
            cycle_labels(DateFilter::next, DateFilter::label, false)
        ),
        "markets.prob" => format!(
            "Prob {}",
            cycle_labels(ProbFilter::next, ProbFilter::label, false)
        ),
        "markets.volume" => format!(
            "Vol {}",
            cycle_labels(VolumeFilter::next, VolumeFilter::label, false)
        ),
        "markets.date_typed" => typed(app.date_custom.map(|_| app.date_label()), "36h"),
        "markets.prob_typed" => typed(app.prob_custom.map(|_| app.prob_label()), "20-60"),
        "markets.volume_typed" => typed(app.volume_custom.map(|_| app.volume_label()), "50k"),
        _ => command.label.to_string(),
    }
}

/// Columns a help row needs: the key column plus the longest description.
const HELP_COL_W: u16 = 54;

/// The help rows, one group of the command table after another, split over
/// two columns of about equal length (or all in the first when `two` is off).
fn help_columns(app: &App, two: bool) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let k = Style::default().fg(theme::TEXT);
    let d = Style::default().fg(theme::DIM);
    let h = Style::default()
        .fg(theme::CYAN)
        .add_modifier(Modifier::BOLD);

    let groups: Vec<Vec<Line<'static>>> = Group::ALL
        .iter()
        .map(|group| {
            let mut lines = vec![Line::from(Span::styled(format!("  {}", group.label()), h))];
            for command in COMMANDS.iter().filter(|c| c.group == *group) {
                lines.push(Line::from(vec![
                    Span::styled(format!("  {:>12}  ", command.keys), k),
                    Span::styled(help_desc(command, app), d),
                ]));
            }
            lines
        })
        .collect();

    let total: usize = groups.iter().map(|g| g.len() + 1).sum();
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for group in groups {
        let column = if !two || left.len() < total / 2 {
            &mut left
        } else {
            &mut right
        };
        if !column.is_empty() {
            column.push(Line::from(""));
        }
        column.extend(group);
    }
    (left, right)
}

fn render_help(f: &mut Frame, area: Rect, app: &mut App) {
    let modal = centered_rect(80, 90, area);
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Key Bindings ",
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::CYAN))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    // Reserve the last row for the close hint.
    let layout = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(inner);

    // Two columns where both fit whole; narrower windows get one, scrolled.
    let two = layout[0].width > 2 * HELP_COL_W;
    let (left, right) = help_columns(app, two);

    // Every row is reachable: what doesn't fit scrolls.
    let rows = left.len().max(right.len());
    let view = layout[0].height as usize;
    let max_scroll = rows.saturating_sub(view);
    app.help_scroll = app.help_scroll.min(max_scroll as u16);
    let scroll = (app.help_scroll, 0);

    if two {
        // Two content columns separated by a 1-char vertical divider.
        let cols = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .split(layout[0]);

        let div_lines: Vec<Line<'static>> = (0..view)
            .map(|_| Line::from(Span::styled("│", Style::default().fg(theme::BORDER))))
            .collect();
        f.render_widget(Paragraph::new(div_lines), cols[1]);

        f.render_widget(Paragraph::new(left).scroll(scroll), cols[0]);
        f.render_widget(Paragraph::new(right).scroll(scroll), cols[2]);
    } else {
        f.render_widget(Paragraph::new(left).scroll(scroll), layout[0]);
    }

    // Footer: close hint, and where the view is when there is more to see.
    let mut footer = vec![
        Span::styled("  Esc", Style::default().fg(theme::CYAN)),
        Span::styled("  close", Style::default().fg(theme::VERY_DIM)),
    ];
    if max_scroll > 0 {
        let first = app.help_scroll as usize + 1;
        footer.extend([
            Span::styled("    ↑↓ PgUp/PgDn", Style::default().fg(theme::CYAN)),
            Span::styled(
                format!("  scroll · rows {}–{} of {}", first, first + view - 1, rows),
                Style::default().fg(theme::VERY_DIM),
            ),
        ]);
    }
    f.render_widget(Paragraph::new(Line::from(footer)), layout[1]);
}

/// The command palette: a filter line over the commands of the screen under
/// it, each with its key.
fn render_palette(f: &mut Frame, area: Rect, app: &App) {
    let Some(palette) = &app.palette else {
        return;
    };
    let rows = palette.matches(app);

    // A fixed size, so the box does not jump while the list narrows.
    let width = 64.min(area.width.saturating_sub(4));
    let height = 22.min(area.height.saturating_sub(4));
    let modal = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    };
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Commands ",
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
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(inner);

    let mut input = vec![
        Span::styled(" › ", Style::default().fg(theme::CYAN)),
        Span::styled(palette.query.clone(), Style::default().fg(theme::TEXT)),
        Span::styled("▏", Style::default().fg(theme::CYAN)),
    ];
    if palette.query.is_empty() {
        input.push(Span::styled(
            "type to filter",
            Style::default().fg(theme::VERY_DIM),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(input)), sections[0]);
    f.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(inner.width as usize),
            Style::default().fg(theme::BORDER),
        )),
        sections[1],
    );

    // Keep the highlighted row in view.
    let view = sections[2].height as usize;
    let selected = palette.selected.min(rows.len().saturating_sub(1));
    let first = (selected + 1).saturating_sub(view);
    // " ▸ " + label + keys right-aligned + one column of padding.
    let label_w = (inner.width as usize).saturating_sub(3 + 12 + 1);
    let mut lines: Vec<Line<'static>> = rows
        .iter()
        .enumerate()
        .skip(first)
        .take(view)
        .map(|(i, command)| {
            let label = format!("{:<label_w$}", command.label);
            let keys = format!("{:>12} ", command.keys);
            if i == selected {
                let on = Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD);
                Line::from(vec![
                    Span::styled(" ▸ ", on),
                    Span::styled(label, on),
                    Span::styled(keys, Style::default().fg(theme::TEXT)),
                ])
            } else {
                Line::from(vec![
                    Span::raw("   "),
                    Span::styled(label, Style::default().fg(theme::DIM)),
                    Span::styled(keys, Style::default().fg(theme::HINT)),
                ])
            }
        })
        .collect();
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "   No command matches",
            Style::default().fg(theme::DIM),
        )));
    }
    f.render_widget(Paragraph::new(lines), sections[2]);

    let position = if rows.is_empty() {
        String::new()
    } else {
        format!("   {} of {}", selected + 1, rows.len())
    };
    let footer = Paragraph::new(Line::from(vec![
        Span::styled(" ↑↓", Style::default().fg(theme::CYAN)),
        Span::styled(" select   ", Style::default().fg(theme::HINT)),
        Span::styled("↵", Style::default().fg(theme::CYAN)),
        Span::styled(" run   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc", Style::default().fg(theme::CYAN)),
        Span::styled(" close", Style::default().fg(theme::HINT)),
        Span::styled(position, Style::default().fg(theme::VERY_DIM)),
    ]));
    f.render_widget(footer, sections[3]);
}

fn render_cancel_order_confirm(f: &mut Frame, area: Rect, app: &App) {
    let modal = centered_rect(50, 40, area);
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Cancel Order ",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Rgb(140, 60, 60)))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let order = app
        .cancel_confirm_order_id
        .as_ref()
        .and_then(|id| app.orders.iter().find(|o| &o.id == id));
    let mut lines = Vec::new();
    if let Some(o) = order {
        let label = if o.market.is_empty() {
            &o.id
        } else {
            &o.market
        };
        let width = (inner.width as usize).saturating_sub(4);
        let label: String = if label.chars().count() > width {
            label
                .chars()
                .take(width.saturating_sub(1))
                .collect::<String>()
                + "…"
        } else {
            label.clone()
        };
        let side_color = match o.side {
            crate::types::Side::Buy => theme::GREEN,
            crate::types::Side::Sell => theme::RED,
        };
        let bold = |color| Style::default().fg(color).add_modifier(Modifier::BOLD);
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(label, bold(theme::TEXT)),
        ]));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{}", o.side), bold(side_color)),
            Span::raw(" "),
            Span::styled(o.outcome.clone(), Style::default().fg(theme::TEXT)),
            Span::styled(" @ ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(format!("{:.4}", o.price), bold(theme::TEXT)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("  Remaining  ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(
                format!("{:.2} shares", o.original_size - o.size_matched),
                bold(theme::TEXT),
            ),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "  Order is no longer open.",
            Style::default().fg(theme::DIM),
        )));
    }
    f.render_widget(Paragraph::new(lines), sections[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            "y/Enter",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" confirm   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc/n", Style::default().fg(theme::DIM)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

fn render_cancel_all_confirm(f: &mut Frame, area: Rect, app: &App) {
    let modal = centered_rect(44, 30, area);
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Cancel All Orders ",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Rgb(140, 60, 60)))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let count = app.orders.len();
    let mut lines = vec![Line::from("")];
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            format!(
                "Cancel all {} open order{}?",
                count,
                if count == 1 { "" } else { "s" }
            ),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "This action cannot be undone.",
            Style::default().fg(theme::DIM),
        ),
    ]));
    f.render_widget(Paragraph::new(lines), sections[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            "y/Enter",
            Style::default().fg(theme::RED).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" confirm   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc/n", Style::default().fg(theme::DIM)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

fn render_redeem_confirm(f: &mut Frame, area: Rect, app: &App) {
    let modal = centered_rect(46, 40, area);
    f.render_widget(Clear, modal);

    let block = Block::bordered()
        .title(Span::styled(
            " Redeem Position ",
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Rgb(40, 120, 60)))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let pos = app
        .redeem_confirm_pos_idx
        .and_then(|i| app.positions.get(i));

    let mut lines = vec![Line::from("")];
    if let Some(p) = pos {
        let outcome_display: String = if p.outcome.chars().count() > 38 {
            p.outcome.chars().take(37).collect::<String>() + "…"
        } else {
            p.outcome.clone()
        };
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                outcome_display,
                Style::default()
                    .fg(theme::GREEN)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("  Shares     ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(
                format!("{:.2}", p.size),
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled("  Proceeds   ", Style::default().fg(theme::VERY_DIM)),
            Span::styled(
                format!("≈ ${:.4} pUSD", p.size),
                Style::default()
                    .fg(theme::GREEN)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Sends an on-chain tx — requires RPC + private key.",
                Style::default().fg(theme::VERY_DIM),
            ),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "  No position selected.",
            Style::default().fg(theme::DIM),
        )));
    }
    f.render_widget(Paragraph::new(lines), sections[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            "y/Enter",
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" confirm   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc/n", Style::default().fg(theme::DIM)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

fn render_redeem_all_confirm(f: &mut Frame, area: Rect, app: &App) {
    let modal = centered_rect(44, 32, area);
    f.render_widget(Clear, modal);

    let redeemable: Vec<&crate::types::Position> =
        app.positions.iter().filter(|p| p.redeemable).collect();
    let count = redeemable.len();
    let total_proceeds: f64 = redeemable.iter().map(|p| p.size).sum();

    let block = Block::bordered()
        .title(Span::styled(
            " Redeem All Positions ",
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Rgb(40, 120, 60)))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let mut lines = vec![Line::from("")];
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            format!(
                "Redeem {} redeemable position{}?",
                count,
                if count == 1 { "" } else { "s" }
            ),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("  Total proceeds  ", Style::default().fg(theme::VERY_DIM)),
        Span::styled(
            format!("≈ ${:.4} pUSD", total_proceeds),
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled(
            "Sends one tx per position sequentially.",
            Style::default().fg(theme::VERY_DIM),
        ),
    ]));
    f.render_widget(Paragraph::new(lines), sections[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            "y/Enter",
            Style::default()
                .fg(theme::GREEN)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" confirm   ", Style::default().fg(theme::HINT)),
        Span::styled("Esc/n", Style::default().fg(theme::DIM)),
        Span::styled(" cancel", Style::default().fg(theme::HINT)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(footer, sections[2]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::test_app;
    use ratatui::{backend::TestBackend, Terminal};

    // Smoke-test the render paths touched by the ratatui 0.30 bump: the
    // top-level layout (`Frame::area`), every tab's content dispatch (incl.
    // the net-worth line), and the
    // OrderEntry overlay (`set_cursor_position`). Asserts only that drawing a
    // frame does not panic — rendering has no other automated coverage.
    fn render_ok(app: &mut App) {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
    }

    fn screen_text(app: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[test]
    fn list_feed_state_shows_in_the_tab_bar_and_on_the_list() {
        let mut app = test_app();
        let text = screen_text(&mut app, 120, 40);
        assert!(
            !text.contains("● prices"),
            "no indicator before the feed starts:\n{text}"
        );

        app.list_ws_connected = Some(true);
        app.user_ws_connected = true;
        let text = screen_text(&mut app, 120, 40);
        assert!(text.contains("● prices  ● orders"), "{text}");
        assert!(!text.contains("prices from last reload"), "{text}");
        // The tabs stay whole in a small window.
        let text = screen_text(&mut app, 80, 24);
        assert!(text.contains("4 Research"), "{text}");

        app.list_ws_connected = Some(false);
        let text = screen_text(&mut app, 120, 40);
        assert!(text.contains("● prices stale"), "{text}");
        for (w, h) in [(120, 40), (80, 24)] {
            let text = screen_text(&mut app, w, h);
            assert!(text.contains("prices from last reload"), "{text}");
        }

        // Tabs whose rows the feed doesn't price don't show it.
        app.active_tab = Tab::Research;
        let text = screen_text(&mut app, 120, 40);
        assert!(!text.contains("● prices"), "{text}");
    }

    /// Every page of the help overlay at `w`x`h`, paging down to the end.
    fn help_pages(app: &mut App, w: u16, h: u16) -> Vec<String> {
        app.screen_stack.push(Screen::Help);
        let mut pages = Vec::new();
        loop {
            let at = app.help_scroll;
            pages.push(screen_text(app, w, h));
            // What the handler does on PgDn; rendering clamps it.
            app.help_scroll += 10;
            screen_text(app, w, h);
            if app.help_scroll == at {
                return pages;
            }
        }
    }

    fn help_text(app: &mut App) -> String {
        help_pages(app, 140, 42).concat()
    }

    #[test]
    fn help_lists_the_cycles_the_filter_keys_step_through() {
        let text = help_text(&mut test_app());
        for line in [
            "Sort vol/24h vol/24h chg/end date/prob",
            "Ends in 3h/6h/9h/12h/24h/7d/30d",
            "Prob 5-95%/80-98%/2-20%",
            "Vol >1K/>10K/>100K",
            "D  Type an end window: 36h",
            "P  Type a probability range: 20-60",
            "V  Type a minimum volume: 50k",
            "g  Group by event",
            "Enter  Open market or event",
            "r  Refresh markets",
        ] {
            assert!(text.contains(line), "help is missing {line:?}:\n{text}");
        }
    }

    #[test]
    fn help_shows_the_typed_filter_values_in_effect() {
        let mut app = test_app();
        app.date_custom = Some(36);
        app.prob_custom = Some((20.0, 60.0));
        app.volume_custom = Some(50_000.0);
        let text = help_text(&mut app);
        for line in [
            "D  Type an end window, now 36h",
            "P  Type a probability range, now 20-60%",
            "V  Type a minimum volume, now >50K",
        ] {
            assert!(text.contains(line), "help is missing {line:?}:\n{text}");
        }
    }

    #[test]
    fn order_form_leaves_the_tab_bar_and_status_bar_visible() {
        let mut app = test_app();
        app.screen_stack.push(Screen::MarketDetail);
        app.screen_stack.push(Screen::OrderEntry);
        for (w, h) in [(140u16, 42u16), (80, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| render(f, &mut app)).unwrap();
            let buf = terminal.backend().buffer();
            let text: String = (0..h)
                .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
                .collect();
            assert!(
                text.contains("2 Portfolio"),
                "tab bar hidden at {w}x{h}:\n{text}"
            );
            assert!(
                text.contains("Enter submit"),
                "hints hidden at {w}x{h}:\n{text}"
            );
            assert!(
                text.contains("Esc cancel"),
                "hints clipped at {w}x{h}:\n{text}"
            );
        }
    }

    /// Market detail on top: its hints, whichever tab it was opened from.
    #[test]
    fn detail_shows_its_own_hints_over_every_tab() {
        for tab in [Tab::Markets, Tab::Portfolio, Tab::Research] {
            let mut app = test_app();
            app.active_tab = tab.clone();
            app.selected_market = Some(crate::tui::test_market("0xabc", "Q?", 1.0));
            app.screen_stack.push(Screen::MarketDetail);
            for (w, h) in [(80u16, 24u16), (140, 42)] {
                let rows = screen_rows(&mut app, w, h);
                let status = &rows[h as usize - 1];
                assert!(
                    status.contains("←→ outcome") && status.contains("b buy"),
                    "{tab:?} {w}x{h}: {status}"
                );
                assert!(
                    !status.contains("history") && !status.contains("address"),
                    "{tab:?} {w}x{h}: {status}"
                );
            }
        }
    }

    #[test]
    fn loading_label_names_the_market_over_detail() {
        for tab in [Tab::Markets, Tab::Portfolio, Tab::Research] {
            let mut app = test_app();
            app.active_tab = tab.clone();
            app.loading = true;
            app.selected_market = Some(crate::tui::test_market("0xabc", "Q?", 1.0));
            app.screen_stack.push(Screen::MarketDetail);
            let rows = screen_rows(&mut app, 140, 42);
            let status = &rows[41];
            assert!(status.contains("loading market…"), "{tab:?}: {status}");
        }
    }

    /// An overlay opened on detail keeps detail behind it.
    #[test]
    fn overlays_draw_over_the_screen_they_were_opened_from() {
        let mut app = test_app();
        let list_marker = "No markets found";
        let mut market = crate::tui::test_market("0xabc", "Will the detail stay?", 1.0);
        market.slug = "detail".into();
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            app.screen_stack = vec![Screen::MarketList, Screen::Alerts];
            let text = screen_text(&mut app, w, h);
            assert!(text.contains(list_marker), "{w}x{h}:\n{text}");

            app.selected_market = Some(market.clone());
            app.screen_stack = vec![Screen::MarketList, Screen::MarketDetail, Screen::Alerts];
            let text = screen_text(&mut app, w, h);
            assert!(text.contains("Will the detail stay?"), "{w}x{h}:\n{text}");
            assert!(!text.contains(list_marker), "{w}x{h}:\n{text}");

            app.screen_stack = vec![
                Screen::MarketList,
                Screen::MarketDetail,
                Screen::QuitConfirm,
            ];
            let text = screen_text(&mut app, w, h);
            assert!(
                text.contains("Quit") && text.contains("Esc cancel"),
                "{w}x{h}:\n{text}"
            );
            assert!(text.contains("Will the detail stay?"), "{w}x{h}:\n{text}");
            assert!(!text.contains(list_marker), "{w}x{h}:\n{text}");
        }
    }

    /// Detail of a market with `n` resting orders of the user's, the amend
    /// picker open over it.
    fn amend_picker_app(n: usize) -> App {
        let mut app = test_app();
        let mut market = crate::tui::test_market("0xabc", "Will the detail stay?", 1.0);
        market.outcomes[1].name = "A very long outcome name that cannot fit".into();
        app.selected_market = Some(market);
        app.orders = (0..n)
            .map(|i| crate::types::Order {
                id: format!("order-{i}"),
                asset_id: if i % 2 == 0 { "0xabc-yes" } else { "0xabc-no" }.into(),
                side: if i % 2 == 0 {
                    crate::types::Side::Buy
                } else {
                    crate::types::Side::Sell
                },
                price: 0.60 + i as f64 / 100.0,
                original_size: 100.0 + i as f64,
                size_matched: 2.5,
                status: crate::types::OrderStatus::Live,
                outcome: if i % 2 == 0 {
                    "Yes".into()
                } else {
                    "A very long outcome name that cannot fit".into()
                },
                market: "Will the detail stay?".into(),
                created_at: String::new(),
            })
            .collect();
        app.screen_stack = vec![
            Screen::MarketList,
            Screen::MarketDetail,
            Screen::AmendPicker,
        ];
        app
    }

    #[test]
    fn amend_picker_lists_the_markets_orders_at_every_size() {
        for (w, h) in [(80u16, 24u16), (100, 30), (140, 42)] {
            let mut app = amend_picker_app(3);
            app.menu_index = 1;
            let rows = screen_rows(&mut app, w, h);
            let text = rows.join("\n");
            assert!(text.contains(" Amend Order "), "{w}x{h}:\n{text}");
            assert!(text.contains("Will the detail stay?"), "{w}x{h}:\n{text}");
            assert!(text.contains("↵ amend"), "{w}x{h}:\n{text}");
            // The status bar carries the picker's keys, not detail's.
            assert!(text.contains("Enter amend"), "{w}x{h}:\n{text}");
            assert!(!text.contains("b buy"), "{w}x{h}:\n{text}");
            // One row per order, whole and inside the box: side, outcome
            // (cut to fit), unfilled size @ price; the cursor on the second.
            let row = |price: &str| -> &String {
                rows.iter()
                    .find(|r| r.contains(price))
                    .unwrap_or_else(|| panic!("{price} missing at {w}x{h}:\n{text}"))
            };
            assert!(row("@ 0.6000").contains("   BUY  Yes"), "{w}x{h}:\n{text}");
            assert!(
                row("@ 0.6000").contains(" 97.50 @ 0.6000 │"),
                "{w}x{h}:\n{text}"
            );
            assert!(
                row("@ 0.6100").contains(" ▸ SELL A very long"),
                "{w}x{h}:\n{text}"
            );
            assert!(
                row("@ 0.6100").contains("…     98.50 @ 0.6100 │"),
                "{w}x{h}:\n{text}"
            );
            assert!(row("@ 0.6200").contains("   BUY  Yes"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn amend_picker_scrolls_to_the_highlighted_order() {
        for (w, h) in [(80u16, 24u16), (100, 30), (140, 42)] {
            let mut app = amend_picker_app(40);
            app.menu_index = 39;
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(text.contains("▸ SELL"), "{w}x{h}:\n{text}");
            assert!(text.contains("@ 0.9900"), "{w}x{h}:\n{text}");
            assert!(!text.contains("@ 0.6000"), "{w}x{h}:\n{text}");
            assert!(text.contains("↵ amend"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn cancel_order_confirm_names_the_order() {
        let mut app = test_app();
        app.active_tab = Tab::Portfolio;
        app.positions_focus_orders = true;
        app.orders = vec![crate::types::Order {
            id: "order-1".into(),
            asset_id: "tok".into(),
            side: crate::types::Side::Sell,
            price: 0.62,
            original_size: 10.0,
            size_matched: 2.5,
            status: crate::types::OrderStatus::Live,
            outcome: "Yes".into(),
            market: "Will it happen?".into(),
            created_at: String::new(),
        }];
        app.cancel_confirm_order_id = Some("order-1".into());
        app.screen_stack.push(Screen::CancelOrderConfirm);
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let text = screen_text(&mut app, w, h);
            for want in [
                "Cancel Order",
                "SELL Yes @ 0.6200",
                "Remaining  7.50 shares",
            ] {
                assert!(text.contains(want), "{w}x{h} missing {want:?}:\n{text}");
            }
        }
    }

    fn screen_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn positions_hints_fit_80_columns_in_every_panel_state() {
        // (bottom panel focused, history shown) → hints that must be visible.
        for (focus, history, hints) in [
            (false, false, ["b/s trade", "l settled", "h history"]),
            (false, true, ["x close", "R redeem", "h orders"]),
            (true, false, ["e amend", "c/C cancel/all", "Tab positions"]),
            (true, true, ["↑↓ scroll", "h orders", "r refresh"]),
        ] {
            let mut app = test_app();
            app.active_tab = Tab::Portfolio;
            app.positions_focus_orders = focus;
            app.positions_show_history = history;
            let rows = screen_rows(&mut app, 80, 24);
            let bar = &rows[23];
            for hint in hints.into_iter().chain(["? help"]) {
                assert!(bar.contains(hint), "missing {hint:?}: {bar}");
            }
        }
    }

    #[test]
    fn strategies_hints_fit_80_columns() {
        let mut app = test_app();
        app.active_tab = Tab::Strategies;
        let bar = &screen_rows(&mut app, 80, 24)[23];
        for hint in ["m mode", "K stop live", "o show off", "q menu"] {
            assert!(bar.contains(hint), "missing {hint:?}: {bar}");
        }
    }

    #[test]
    fn help_shows_every_group_and_command_of_the_table() {
        for (w, h) in [(140u16, 42u16), (80, 24)] {
            let pages = help_pages(&mut test_app(), w, h);
            let all = pages.join("\n");
            for group in Group::ALL {
                assert!(all.contains(group.label()), "{w}x{h}: {group:?}");
            }
            // Each row whole: key, gap, description. Scrolling drops none.
            let app = test_app();
            for command in COMMANDS {
                let row = format!("{}  {}", command.keys, help_desc(command, &app));
                assert!(all.contains(&row), "{w}x{h}: help is missing {row:?}");
            }
            // More than one page, and the footer says where the view is.
            assert!(pages.len() > 1, "{w}x{h}");
            assert!(pages[0].contains("scroll · rows 1–"), "{}", pages[0]);
        }
    }

    #[test]
    fn help_reaches_the_last_row_of_both_columns_at_140x42() {
        let (left, right) = help_columns(&test_app(), true);
        let text = |line: &Line| -> String { line.spans.iter().map(|s| &*s.content).collect() };
        let last = help_pages(&mut test_app(), 140, 42).pop().unwrap();
        for column in [&left, &right] {
            let row = text(column.last().unwrap());
            assert!(
                last.contains(row.trim()),
                "last page lacks {row:?}:\n{last}"
            );
        }
        // Two columns of about the same length.
        assert!(left.len().abs_diff(right.len()) < 25, "unbalanced");
        // The first page starts at the top of both.
        let first = &help_pages(&mut test_app(), 140, 42)[0];
        assert!(first.contains("Navigation") && first.contains(text(&right[0]).trim()));
    }

    #[test]
    fn palette_renders_over_the_screen_at_80x24_and_140x42() {
        for (w, h) in [(80u16, 24u16), (140, 42)] {
            let mut app = test_app();
            app.palette = Some(Default::default());
            let rows = screen_rows(&mut app, w, h);
            let text = rows.join("\n");
            for needle in [
                " Commands ",
                "› ▏type to filter",
                "▸ Open market or event",
                "Enter",
                "Sort markets",
                "↵ run",
                "Esc close",
                "1 of ",
                // The screen under it is still drawn, and the status bar
                // carries the palette's keys.
                "1 Markets",
                "Enter run",
            ] {
                assert!(
                    text.contains(needle),
                    "{w}x{h}: missing {needle:?}:\n{text}"
                );
            }
            // Label and key of a row sit on one line, inside the box.
            let row = rows.iter().find(|r| r.contains("Sort markets")).unwrap();
            assert!(row.contains("  s │"), "{w}x{h}: {row}");

            // The highlighted row stays in view at the end of the list.
            let n = app.palette.clone().unwrap().matches(&app).len();
            app.palette.as_mut().unwrap().selected = n - 1;
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(text.contains("▸ Quit immediately"), "{w}x{h}:\n{text}");
            assert!(text.contains(&format!("{n} of {n}")), "{w}x{h}:\n{text}");

            // Nothing matches: says so instead of an empty box.
            app.palette.as_mut().unwrap().query = "zzzz".into();
            let text = screen_rows(&mut app, w, h).join("\n");
            assert!(text.contains("› zzzz▏"), "{w}x{h}:\n{text}");
            assert!(text.contains("No command matches"), "{w}x{h}:\n{text}");
        }
    }

    #[test]
    fn palette_hint_shows_where_the_status_bar_has_room_at_80_columns() {
        for view in [ResearchView::Wallets, ResearchView::Snapshots] {
            let mut app = test_app();
            app.active_tab = Tab::Research;
            app.research_view = view;
            let rows = screen_rows(&mut app, 80, 24);
            assert!(rows[23].contains(": commands"), "{view:?}: {}", rows[23]);
            assert!(rows[23].contains("q menu"), "{view:?}: {}", rows[23]);
        }
        // At 80x24 the help overlay itself covers the status bar.
        let mut app = test_app();
        app.screen_stack.push(Screen::Help);
        let rows = screen_rows(&mut app, 140, 42);
        assert!(rows[41].contains(": commands"), "{}", rows[41]);
    }

    #[test]
    fn every_tab_renders_without_panic() {
        for (tab, _) in Tab::ALL {
            for view in [ResearchView::Wallets, ResearchView::Snapshots] {
                let mut app = test_app();
                app.active_tab = tab.clone();
                app.research_view = view;
                render_ok(&mut app);
            }
        }
    }

    #[test]
    fn order_entry_overlay_renders_without_panic() {
        let mut app = test_app();
        app.screen_stack.push(Screen::OrderEntry);
        render_ok(&mut app);
    }

    #[test]
    fn analytics_fits_every_calibration_bucket_at_80x24() {
        let mut app = test_app();
        app.active_tab = Tab::Research;
        app.research_view = ResearchView::Snapshots;
        app.screen_stack = vec![Screen::MarketList];
        app.analytics_stats = Some(crate::tui::AnalyticsStats {
            calibration: [(1, 2); 10],
            ..Default::default()
        });
        app.snapshot_error = Some("offline".into());
        app.calibration_fetch_done = 5;
        app.calibration_fetch_total = 3815;

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let screen: String = (0..24)
            .flat_map(|y| (0..80).map(move |x| (x, y)))
            .map(|pos| buf[pos].symbol().to_string())
            .collect();

        for needle in ["0–10%", "90–100%", "Last pull failed", "pricing 5/3,815"] {
            assert!(screen.contains(needle), "missing {needle:?}");
        }
    }

    #[test]
    fn snapshots_view_promises_no_next_pull_when_they_are_off() {
        let mut app = test_app();
        app.active_tab = Tab::Research;
        app.research_view = ResearchView::Snapshots;
        app.screen_stack = vec![Screen::MarketList];
        app.hourly_snapshots = false;
        app.snapshot_last_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));

        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();

        assert!(screen.contains("hourly pull off"), "{screen}");
        assert!(!screen.contains("next soon"), "{screen}");
    }
}
