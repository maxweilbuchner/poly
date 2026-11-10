use ratatui::{
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};

use super::{
    root_menu_items,
    screens::{alerts, analytics, balance, detail, markets, order, positions, setup, viewer},
    theme,
    widgets::{status_bar, tab_bar},
    App, DateFilter, ProbFilter, Screen, SortMode, Tab, VolumeFilter,
};

pub fn render(f: &mut Frame, app: &mut App) {
    // Fill the full terminal with the theme background so margins aren't black.
    f.render_widget(
        Block::default().style(Style::default().bg(theme::BG)),
        f.area(),
    );

    let area = f.area().inner(Margin {
        horizontal: 2,
        vertical: 1,
    });

    // Three-row layout: tab bar / content / status bar
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);

    tab_bar::render(f, chunks[0], app);
    status_bar::render(f, chunks[2], app);

    // Render content based on active tab.
    // MarketDetail can be pushed from any tab, so check the screen stack first.
    let content = alerts::render_prompt(f, chunks[1], app);
    match app.current_screen().cloned() {
        Some(Screen::MarketDetail)
        | Some(Screen::MarketRules)
        | Some(Screen::OrderEntry)
        | Some(Screen::OrderConfirm) => {
            detail::render(f, content, app);
        }
        _ => match &app.active_tab {
            Tab::Markets => render_markets_content(f, content, app),
            Tab::Positions => positions::render(f, content, app),
            Tab::Balance => balance::render(f, content, app),
            Tab::Analytics => analytics::render(f, content, app),
            Tab::Viewer => viewer::render(f, content, app),
        },
    }

    // Render global modal overlays on top of everything.
    // OrderEntry and CloseConfirm are drawn here so they work from any tab.
    let full = f.area();
    // Apart from the match below: clamping its scroll needs `app` mutably.
    if matches!(app.current_screen(), Some(Screen::MarketRules)) {
        detail::render_rules(f, content, app);
    }
    match app.current_screen() {
        Some(Screen::Setup) => setup::render(f, full, &app.setup_form),
        Some(Screen::QuitConfirm) => render_root_menu(f, full, app),
        Some(Screen::Help) => render_help(f, full, app),
        Some(Screen::Alerts) => alerts::render(f, full, app),
        // Inside the content area: the tab bar's feed indicators and the
        // status bar's key hints stay visible while an order is being entered.
        Some(Screen::OrderEntry) => order::render(f, content, app),
        Some(Screen::OrderConfirm) => {
            order::render(f, content, app);
            order::render_confirm(f, full, app);
        }
        Some(Screen::CloseConfirm) => render_close_confirm(f, full, app),
        Some(Screen::CancelAllConfirm) => render_cancel_all_confirm(f, full, app),
        Some(Screen::RedeemConfirm) => render_redeem_confirm(f, full, app),
        Some(Screen::RedeemAllConfirm) => render_redeem_all_confirm(f, full, app),
        _ => {}
    }
}

fn render_markets_content(f: &mut Frame, area: Rect, app: &mut App) {
    match app.current_screen().cloned() {
        // Detail is always shown as the background; overlays are drawn globally above.
        Some(Screen::MarketDetail) | Some(Screen::MarketRules) | Some(Screen::OrderEntry) => {
            detail::render(f, area, app);
        }
        _ => {
            markets::render(f, area, app);
        }
    }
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
    let modal = centered_rect(38, 14, area);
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

    let items = root_menu_items(app);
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

fn render_close_confirm(f: &mut Frame, area: Rect, app: &App) {
    let modal = centered_rect(46, 40, area);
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

    let price_str = match app.order_form.market_price {
        Some(p) => format!("{:.4}", p),
        None if app.order_form.market_price_failed => "fetch failed  [r retry]".to_string(),
        None => "loading…".to_string(),
    };

    let proceeds = app.order_form.market_price.map(|p| size * p);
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
    if let Some(avg) = pos.map(|p| p.avg_price) {
        lines.push(Line::from(vec![
            Span::styled("  Avg price  ", Style::default().fg(theme::VERY_DIM)),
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

fn render_help(f: &mut Frame, area: Rect, app: &App) {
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

    // Two content columns separated by a 1-char vertical divider.
    let cols = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .split(layout[0]);

    // Vertical divider.
    let div_h = layout[0].height as usize;
    let div_lines: Vec<Line<'static>> = (0..div_h)
        .map(|_| Line::from(Span::styled("│", Style::default().fg(theme::BORDER))))
        .collect();
    f.render_widget(Paragraph::new(div_lines), cols[1]);

    let k = Style::default().fg(theme::TEXT);
    let d = Style::default().fg(theme::DIM);
    let h = Style::default()
        .fg(theme::CYAN)
        .add_modifier(Modifier::BOLD);

    // ── Left column: Navigation · Market Detail · Order Entry ─────────────

    let mut left: Vec<Line<'static>> = vec![Line::from("")];

    left.push(Line::from(Span::styled("  Navigation", h)));
    for (key, desc) in [
        ("1 … 5", "Switch tabs"),
        ("Tab", "Cycle tabs / switch panels"),
        ("↑ ↓  /  j k", "Navigate lists"),
        ("Esc", "Go back / close"),
        ("q", "Quit menu"),
        ("?", "Help screen"),
        ("Ctrl+C", "Force quit"),
    ] {
        left.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    left.push(Line::from(""));
    left.push(Line::from(Span::styled("  Market Detail", h)));
    for (key, desc) in [
        ("← →  /  Tab", "Cycle outcomes"),
        ("t", "Chart range (1h … all)"),
        ("b / s", "Buy / sell"),
        ("c / o", "Copy link / open in browser"),
        ("e", "Rules (scrollable)"),
        ("a / A", "Set price alert / list alerts"),
        ("v", "Select mode (native text selection)"),
        ("r", "Refresh"),
    ] {
        left.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    left.push(Line::from(""));
    left.push(Line::from(Span::styled("  Order Entry", h)));
    for (key, desc) in [
        ("Tab", "Next field"),
        ("Space", "Order type: limit / market / FOK / IOC"),
        ("↑ ↓  /  ] [", "Price ± 1 tick / to next book level"),
        ("m", "Fill max size (balance/held)"),
        ("d", "Toggle dry-run"),
        ("r", "Refresh book and market price"),
        ("Enter", "Submit (confirms immediate fills)"),
        ("Esc", "Cancel"),
    ] {
        left.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    // ── Right column: Markets · Positions ─────────────────────────────────

    let mut right: Vec<Line<'static>> = vec![Line::from("")];

    right.push(Line::from(Span::styled("  Markets", h)));
    // Built from the enums the keys cycle, so the text can't drift from them.
    let sort_help = format!(
        "Sort {}",
        cycle_labels(SortMode::next, SortMode::label, true)
    );
    let date_help = format!(
        "Ends in {}",
        cycle_labels(DateFilter::next, DateFilter::label, false)
    );
    let prob_help = format!(
        "Prob {}",
        cycle_labels(ProbFilter::next, ProbFilter::label, false)
    );
    let vol_help = format!(
        "Vol {}",
        cycle_labels(VolumeFilter::next, VolumeFilter::label, false)
    );
    // `D` / `P` / `V` take a typed value; show the ones in effect.
    let typed: Vec<String> = [
        app.date_custom.map(|_| app.date_label()),
        app.prob_custom.map(|_| app.prob_label()),
        app.volume_custom.map(|_| app.volume_label()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let typed_help = if typed.is_empty() {
        "Type one: 36h · 20-60 · 50k".to_string()
    } else {
        format!("Typed, now {}", typed.join(" · "))
    };
    for (key, desc) in [
        ("/", "Search (Enter: all of Polymarket)"),
        ("s", sort_help.as_str()),
        ("d", date_help.as_str()),
        ("p", prob_help.as_str()),
        ("v", vol_help.as_str()),
        ("D / P / V", typed_help.as_str()),
        ("c", "Category filter"),
        ("* / w", "Star market / watchlist-only"),
        ("g / A", "Group by event / price alerts"),
        ("e", "Export starred to JSON"),
        ("Enter", "Open market detail or event (←→)"),
        ("r", "Refresh"),
    ] {
        right.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc.to_string(), d),
        ]));
    }

    right.push(Line::from(""));
    right.push(Line::from(Span::styled("  Positions", h)));
    for (key, desc) in [
        ("b / s", "Buy more / sell"),
        ("x", "Close at market price"),
        ("c", "Cancel highlighted order"),
        ("C", "Cancel all orders"),
        ("R", "Redeem won position on-chain"),
        ("A", "Redeem all redeemable"),
        ("l", "Show / hide settled losses"),
        ("h", "Open orders ↔ trade history"),
        ("r", "Refresh"),
    ] {
        right.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    right.push(Line::from(""));
    right.push(Line::from(Span::styled("  Balance", h)));
    for (key, desc) in [("t", "Chart range 1d/1w/1m/all"), ("r", "Refresh balance")] {
        right.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    right.push(Line::from(""));
    right.push(Line::from(Span::styled("  Viewer", h)));
    for (key, desc) in [
        ("/", "Enter address"),
        ("Enter", "Open market detail"),
        ("r", "Refresh positions"),
    ] {
        right.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    // Analytics goes under the left column, the shorter one, so both columns
    // fit a 42-row window.
    left.push(Line::from(""));
    left.push(Line::from(Span::styled("  Analytics", h)));
    for (key, desc) in [
        ("p", "Pull market snapshot"),
        ("r", "Recompute analytics"),
        ("c", "Copy DB path"),
        ("o", "Open data folder"),
    ] {
        left.push(Line::from(vec![
            Span::styled(format!("  {:>12}  ", key), k),
            Span::styled(desc, d),
        ]));
    }

    f.render_widget(Paragraph::new(left), cols[0]);
    f.render_widget(Paragraph::new(right), cols[2]);

    // Footer close hint.
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("  Esc", Style::default().fg(theme::CYAN)),
            Span::styled("  close", Style::default().fg(theme::VERY_DIM)),
        ])),
        layout[1],
    );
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
    // the Balance net-worth panel's right-aligned `Line` title), and the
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
            !text.contains("● list"),
            "no indicator before the feed starts:\n{text}"
        );

        app.list_ws_connected = Some(true);
        app.user_ws_connected = true;
        let text = screen_text(&mut app, 120, 40);
        assert!(text.contains("● list live  ● user live"), "{text}");
        assert!(!text.contains("prices from last reload"), "{text}");
        // Too narrow for both: "live" gives way so the tab labels stay whole.
        let text = screen_text(&mut app, 80, 24);
        assert!(!text.contains("● list"), "{text}");
        assert!(
            text.contains("5 Viewer") && text.contains("● user live"),
            "{text}"
        );

        app.list_ws_connected = Some(false);
        for (w, h) in [(120, 40), (80, 24)] {
            let text = screen_text(&mut app, w, h);
            assert!(text.contains("● list stale"), "{text}");
            assert!(text.contains("prices from last reload"), "{text}");
        }

        // Tabs whose rows the feed doesn't price don't show it.
        app.active_tab = Tab::Balance;
        let text = screen_text(&mut app, 120, 40);
        assert!(!text.contains("● list"), "{text}");
    }

    fn help_text(app: &mut App) -> String {
        app.screen_stack.push(Screen::Help);
        let mut terminal = Terminal::new(TestBackend::new(140, 42)).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..42)
            .map(|y| {
                (0..140)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    + "\n"
            })
            .collect()
    }

    #[test]
    fn help_lists_the_cycles_the_filter_keys_step_through() {
        let text = help_text(&mut test_app());
        for line in [
            "Sort vol/24h vol/24h chg/end date/prob",
            "Ends in 3h/6h/9h/12h/24h/7d/30d",
            "Prob 5-95%/80-98%/2-20%",
            "Vol >1K/>10K/>100K",
            "D / P / V  Type one: 36h · 20-60 · 50k",
            "g / A  Group by event / price alerts",
            "Enter  Open market detail or event (←→)",
            "r  Refresh",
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
        let line = "D / P / V  Typed, now 36h · 20-60% · >50K";
        assert!(text.contains(line), "help is missing {line:?}:\n{text}");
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
                text.contains("2 Positions"),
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
            (true, false, ["C cancel all", "h history", "Tab positions"]),
            (true, true, ["↑↓ scroll", "h orders", "r refresh"]),
        ] {
            let mut app = test_app();
            app.active_tab = Tab::Positions;
            app.positions_focus_orders = focus;
            app.positions_show_history = history;
            let rows = screen_rows(&mut app, 80, 24);
            let bar = &rows[22];
            for hint in hints.into_iter().chain(["? help"]) {
                assert!(bar.contains(hint), "missing {hint:?}: {bar}");
            }
        }
    }

    #[test]
    fn help_shows_the_last_row_of_both_columns_at_140x42() {
        let mut app = test_app();
        app.screen_stack.push(Screen::Help);
        let text = screen_rows(&mut app, 140, 42).join("\n");
        for line in [
            "Open orders ↔ trade history",
            "Show / hide settled losses",
            "Chart range 1d/1w/1m/all",
            "Open data folder",
            "Refresh positions",
        ] {
            assert!(text.contains(line), "help is missing {line:?}:\n{text}");
        }
    }

    #[test]
    fn every_tab_renders_without_panic() {
        for tab in [
            Tab::Markets,
            Tab::Positions,
            Tab::Balance,
            Tab::Analytics,
            Tab::Viewer,
        ] {
            let mut app = test_app();
            app.active_tab = tab;
            app.screen_stack = vec![Screen::MarketList];
            render_ok(&mut app);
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
        app.active_tab = Tab::Analytics;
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
}
