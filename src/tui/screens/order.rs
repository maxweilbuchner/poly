use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

use crate::tui::widgets::order_book;
use crate::tui::{theme, App};
use crate::types::{OrderBook, OrderType, Side};

/// Tick the price keys step by until the market's own tick is known: every
/// market's grid (0.01, 0.001, 0.0025) contains it.
pub(crate) const FALLBACK_TICK: f64 = 0.01;

#[derive(Debug)]
pub(crate) struct FillPreview {
    pub avg_price: f64,
    pub filled_size: f64,
    requested_size: f64,
    pub levels_used: usize,
    pub total_cost: f64,
    /// Best price on the side we're crossing (for slippage display).
    best_price: f64,
    /// The last, least favourable level the fill reaches.
    pub worst_price: f64,
}

/// The book on screen for the form's token, if any.
pub(crate) fn form_book(app: &App) -> Option<&OrderBook> {
    app.order_books
        .iter()
        .find(|(_, b)| b.token_id == app.order_form.token_id)
        .map(|(_, b)| b)
}

/// An order id cut to what identifies it on screen.
pub(crate) fn short_id(id: &str) -> String {
    id.chars().take(12).collect()
}

/// Decimals a price on `tick` is written with: 2, 3, or 4 for 0.0025.
pub(crate) fn tick_decimals(tick: f64) -> usize {
    crate::types::price_decimals(tick).unwrap_or(4) as usize
}

/// `price` moved one `tick` up or down: snapped to the tick grid first (an
/// off-grid price lands on the neighbouring tick), then kept inside (0, 1).
pub(crate) fn nudge_price(price: f64, tick: f64, up: bool) -> f64 {
    let units = price / tick;
    let n = if up {
        (units + 1e-6).floor() + 1.0
    } else {
        (units - 1e-6).ceil() - 1.0
    };
    let last = (1.0 / tick - 1e-6).ceil() - 1.0;
    n.clamp(1.0, last) * tick
}

/// Whether `price` is a whole number of `tick`s (0.3 on 0.01, 0.9975 on
/// 0.0025), float noise aside.
pub(crate) fn on_tick(price: f64, tick: f64) -> bool {
    let units = price / tick;
    units.round() >= 1.0 && (units - units.round()).abs() < 1e-6
}

/// Why an off-tick limit `price` is refused, naming the valid prices on
/// either side of it.
pub(crate) fn off_tick_message(price: f64, tick: f64) -> String {
    let d = tick_decimals(tick);
    let below = format!("{:.*}", d, nudge_price(price, tick, false));
    let above = format!("{:.*}", d, nudge_price(price, tick, true));
    let nearest = if below == above {
        below
    } else {
        format!("{} or {}", below, above)
    };
    format!(
        "Price {} is off the {} tick — nearest: {}",
        price, tick, nearest
    )
}

/// The nearest price level of `book`, bids and asks alike, above (`up`) or
/// below `price`.
pub(crate) fn next_level(book: &OrderBook, price: f64, up: bool) -> Option<f64> {
    let prices = book.bids.iter().chain(&book.asks).map(|l| l.price);
    if up {
        prices.filter(|p| *p > price + 5e-5).min_by(f64::total_cmp)
    } else {
        prices.filter(|p| *p < price - 5e-5).max_by(f64::total_cmp)
    }
}

/// Whether a limit at `price` executes at once: a buy at or above the best
/// ask, a sell at or below the best bid.
pub(crate) fn crosses(side: Side, book: &OrderBook, price: f64) -> bool {
    match side {
        Side::Buy => book.asks.first().is_some_and(|a| price >= a.price - 5e-5),
        Side::Sell => book.bids.first().is_some_and(|b| price <= b.price + 5e-5),
    }
}

/// Where a limit order at `price` would sit against `book`: "joins bid",
/// "improves bid by 2 ticks", "3 ticks behind bid", or — when it crosses —
/// how much of `size` fills at once.
pub(crate) fn placement(
    side: Side,
    book: &OrderBook,
    price: f64,
    size: Option<f64>,
    tick: f64,
) -> String {
    if crosses(side, book, price) {
        return match size.and_then(|s| walk_book(side, book, s, Some(price))) {
            Some(fp) => format!(
                "crosses: fills ~{} now",
                order_book::fmt_size(fp.filled_size)
            ),
            None => "crosses: fills now".to_string(),
        };
    }
    let (own, name) = match side {
        Side::Buy => (book.bids.first(), "bid"),
        Side::Sell => (book.asks.first(), "ask"),
    };
    let Some(own) = own else {
        return format!("only {} on the book", name);
    };
    // Positive when the order beats the touch: a higher bid, a lower ask.
    let ahead = match side {
        Side::Buy => price - own.price,
        Side::Sell => own.price - price,
    };
    let ticks = (ahead.abs() / tick).round() as u64;
    let unit = if ticks == 1 { "tick" } else { "ticks" };
    if ticks == 0 {
        format!("joins {}", name)
    } else if ahead > 0.0 {
        format!("improves {} by {} {}", name, ticks, unit)
    } else {
        format!("{} {} behind {}", ticks, unit, name)
    }
}

/// What a buy of `size` shares at `price` costs and pays.
pub(crate) struct BuyPreview {
    pub cost: f64,
    pub fee: f64,
    /// Each share pays $1 if the outcome wins.
    pub payout: f64,
    pub profit: f64,
    pub return_pct: f64,
    /// Probability at which the trade breaks even: the price including the fee.
    pub break_even: f64,
}

pub(crate) fn buy_preview(size: f64, price: f64, fee_rate_bps: u64) -> BuyPreview {
    let cost = size * price;
    let fee = crate::client::PolyClient::calculate_fee(size, price, fee_rate_bps);
    let spent = cost + fee;
    BuyPreview {
        cost,
        fee,
        payout: size,
        profit: size - spent,
        return_pct: (size - spent) / spent * 100.0,
        break_even: spent / size,
    }
}

/// Proceeds of selling `size` shares at `price` after the fee, and the
/// realized P&L against an average entry price when one is known.
pub(crate) fn sell_preview(
    size: f64,
    price: f64,
    fee_rate_bps: u64,
    avg_price: Option<f64>,
) -> (f64, Option<f64>) {
    let fee = crate::client::PolyClient::calculate_fee(size, price, fee_rate_bps);
    let proceeds = size * price - fee;
    (proceeds, avg_price.map(|avg| proceeds - avg * size))
}

fn signed_usd(v: f64) -> String {
    if v < 0.0 {
        format!("-${:.2}", -v)
    } else {
        format!("+${:.2}", v)
    }
}

/// Walk the order book to estimate the fill for `size` shares.
/// BUY consumes asks (cheapest first); SELL consumes bids (highest first).
/// With a `limit` the walk stops at the last level that price reaches.
pub(crate) fn walk_book(
    side: Side,
    book: &OrderBook,
    size: f64,
    limit: Option<f64>,
) -> Option<FillPreview> {
    if size <= 0.0 {
        return None;
    }
    let levels = match side {
        Side::Buy => &book.asks,
        Side::Sell => &book.bids,
    };
    let best_price = levels.first().map(|l| l.price)?;

    let mut remaining = size;
    let mut cost = 0.0;
    let mut filled = 0.0;
    let mut used = 0;
    let mut worst_price = best_price;
    for lvl in levels {
        if remaining <= 0.0 {
            break;
        }
        let beyond = limit.is_some_and(|p| match side {
            Side::Buy => lvl.price > p + 5e-5,
            Side::Sell => lvl.price < p - 5e-5,
        });
        if beyond {
            break;
        }
        worst_price = lvl.price;
        let take = remaining.min(lvl.size);
        cost += take * lvl.price;
        filled += take;
        remaining -= take;
        used += 1;
    }
    if filled <= 0.0 {
        return None;
    }
    Some(FillPreview {
        avg_price: cost / filled,
        filled_size: filled,
        requested_size: size,
        levels_used: used,
        total_cost: cost,
        best_price,
        worst_price,
    })
}

/// How a market order for `size` is priced: fill-or-kill, limited at the
/// deepest level of `book` needed to fill all of it (the fill's
/// `worst_price`). `Err` says why it is not sent instead: the book cannot
/// fill `size`, or that level is more than `max_slippage` from the best price.
pub(crate) fn market_sweep(
    side: Side,
    book: &OrderBook,
    size: f64,
    max_slippage: f64,
) -> Result<FillPreview, String> {
    let Some(fp) = walk_book(side, book, size, None) else {
        let levels = match side {
            Side::Buy => "asks",
            Side::Sell => "bids",
        };
        return Err(format!("No {} on the book — market order refused", levels));
    };
    if fp.filled_size + 1e-6 < size {
        return Err(format!(
            "Book fills only {} of {} — market order refused",
            order_book::fmt_size(fp.filled_size),
            order_book::fmt_size(size)
        ));
    }
    let slip = (fp.worst_price - fp.best_price).abs();
    if slip > max_slippage + 1e-9 {
        return Err(format!(
            "Worst price {:.4} is {:.4} past best {:.4} (cap {:.4})",
            fp.worst_price, slip, fp.best_price, max_slippage
        ));
    }
    Ok(fp)
}

/// The form's market order priced against the book on screen as it is now.
/// The order form, its confirmation and the close-position dialog all send
/// and show this one quote.
pub(crate) fn market_quote(app: &App) -> Result<FillPreview, String> {
    let side = app.order_form.side.ok_or("No side selected")?;
    let size = app
        .order_form
        .size_input
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s > 0.0)
        .ok_or("Invalid size")?;
    let book = form_book(app).ok_or("Order book not loaded — r reloads it")?;
    market_sweep(side, book, size, app.market_max_slippage)
}

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    f.render_widget(Clear, area);

    // The form's lines are longer than a ladder row needs to be.
    let halves =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).split(area);

    render_book(f, halves[0], app);
    render_form(f, halves[1], app);
}

fn render_book(f: &mut Frame, area: Rect, app: &App) {
    let book_entry = app
        .order_books
        .iter()
        .find(|(_, b)| b.token_id == app.order_form.token_id);

    let (label, book_ref) = match book_entry {
        Some((l, b)) => (l.as_str(), Some(b as &crate::types::OrderBook)),
        None => (app.order_form.outcome_name.as_str(), None),
    };

    // Name the side a market order takes: BUY hits the ask, SELL hits the bid.
    let side_note = match app.order_form.side {
        Some(Side::Buy) if app.order_form.market_order => " [ask]",
        Some(Side::Sell) if app.order_form.market_order => " [bid]",
        _ => "",
    };
    let full_label = format!("{}{}", label, side_note);

    // Point out the level a limit order would rest at or take from.
    let mark = if app.order_form.market_order {
        None
    } else {
        app.order_form.price_input.parse().ok()
    };
    order_book::render_ladder(f, area, book_ref, &full_label, &app.orders, false, mark);
}

fn render_form(f: &mut Frame, area: Rect, app: &App) {
    let side_label = app
        .order_form
        .side
        .as_ref()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "—".to_string());

    let title = if let Some(old) = &app.order_form.amend {
        format!(
            " AMEND {} order {} — {} ",
            side_label,
            short_id(&old.id),
            app.order_form.outcome_name
        )
    } else if app.order_form.close_position {
        format!(" CLOSE POSITION — {} ", app.order_form.outcome_name)
    } else {
        format!(" {} Order — {} ", side_label, app.order_form.outcome_name)
    };
    let block = Block::bordered()
        .title(Span::styled(
            title,
            Style::default()
                .fg(theme::CYAN)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(theme::CYAN))
        .style(Style::default().bg(theme::PANEL_BG));

    let inner = block.inner(area);
    f.render_widget(block, area);

    // Label column: narrower in a narrow form so the values keep their room.
    let lw = if inner.width >= 48 { 16 } else { 12 };

    let rows = Layout::vertical([
        Constraint::Length(1), // spacer                     0
        Constraint::Length(1), // side (read-only)           1
        Constraint::Length(1), // cash / held shares         2
        Constraint::Length(1), // spacer                     3
        Constraint::Length(1), // size field                 4
        Constraint::Length(1), // price field                5
        Constraint::Length(1), // placement / est. fill      6
        Constraint::Length(1), // order type                 7
        Constraint::Length(1), // dry run                    8
        Constraint::Length(1), // spacer                     9
        Constraint::Length(1), // est. cost / proceeds       10
        Constraint::Length(1), // fee display                11
        Constraint::Length(1), // payout / P&L vs avg        12
        Constraint::Length(1), // profit                     13
        Constraint::Length(1), // break-even                 14
        Constraint::Min(0),    // unused                     15
    ])
    .split(inner);

    // Side (read-only)
    let side_color = app
        .order_form
        .side
        .as_ref()
        .map(|s| match s {
            Side::Buy => theme::GREEN,
            Side::Sell => theme::RED,
        })
        .unwrap_or(theme::DIM);
    render_field(f, rows[1], lw, "Side", &side_label, false, side_color);

    // Inline validation — only flag parseable-but-invalid values, not mid-input (trailing dot).
    let size_parsed: Option<f64> = app.order_form.size_input.parse().ok();
    let size_below_min = !app.order_form.size_input.is_empty()
        && !app.order_form.size_input.ends_with('.')
        && size_parsed.is_some_and(|v| v > 0.0 && v < 5.0);
    let size_exceeds_held = !app.order_form.size_input.is_empty()
        && !app.order_form.size_input.ends_with('.')
        && app.order_form.max_size.is_some()
        && size_parsed.is_some_and(|v| v > app.order_form.max_size.unwrap_or(f64::MAX));
    let size_error = size_below_min || size_exceeds_held;

    let price_parsed: Option<f64> = app.order_form.price_input.parse().ok();
    let price_error = !app.order_form.market_order
        && !app.order_form.price_input.is_empty()
        && !app.order_form.price_input.ends_with('.')
        && price_parsed.is_some_and(|v| v > 0.0 && !crate::types::is_valid_order_price(v));

    // What the order draws on: cash for a buy, the held shares for a sell.
    let is_sell = matches!(app.order_form.side, Some(Side::Sell));
    let position = app
        .positions
        .iter()
        .find(|p| p.token_id == app.order_form.token_id);
    if is_sell {
        let held = app.order_form.max_size.or(position.map(|p| p.size));
        let (label, color) = match (held, position) {
            (Some(h), Some(p)) => (
                format!(
                    "{} shares · avg {:.4}",
                    order_book::fmt_size(h),
                    p.avg_price
                ),
                theme::TEXT,
            ),
            (Some(h), None) => (format!("{} shares", order_book::fmt_size(h)), theme::TEXT),
            (None, _) => ("no position found".to_string(), theme::DIM),
        };
        let over = held.is_some_and(|h| size_parsed.is_some_and(|v| v > h + 1e-9));
        let color = if over { theme::RED } else { color };
        render_field(f, rows[2], lw, "Held", &label, false, color);
    } else {
        // No credentials, no balance: never show a cash figure.
        let (label, color) = match app.balance {
            _ if !app.has_credentials => ("—  (not connected)".to_string(), theme::DIM),
            Some(b) => (format!("${:.2}", b), theme::TEXT),
            None => ("loading…".to_string(), theme::DIM),
        };
        render_field(f, rows[2], lw, "Cash", &label, false, color);
    }

    // Size
    let size_focused = app.order_form.focused_field == 0;
    let size_label = if size_exceeds_held {
        format!("Size (max {:.2})", app.order_form.max_size.unwrap_or(0.0))
    } else if size_below_min {
        "Size (min 5 shares)".to_string()
    } else if app.order_form.size_input.is_empty() {
        "Size (min 5 / $1)".to_string()
    } else {
        "Size (shares)".to_string()
    };
    render_text_field(
        f,
        rows[4],
        lw,
        &size_label,
        &app.order_form.size_input,
        "",
        size_focused,
        size_error,
    );

    // Price
    let price_focused = app.order_form.focused_field == 1;
    if app.order_form.market_order {
        // With a size and a book: the limit the order would be sent at.
        let quote = size_parsed
            .filter(|v| *v > 0.0 && form_book(app).is_some())
            .map(|_| market_quote(app));
        let bound = if is_sell { "≥" } else { "≤" };
        let (price_display, price_color) = match (quote, app.order_form.market_price) {
            (Some(Ok(fp)), _) => (
                format!("{} {:.4}  [r refresh]", bound, fp.worst_price),
                theme::YELLOW,
            ),
            (Some(Err(_)), _) => ("won't send  [r refresh]".to_string(), theme::RED),
            (None, Some(p)) => (format!("{:.4}  [r refresh]", p), theme::YELLOW),
            (None, None) if app.order_form.market_price_failed => {
                ("fetch failed  [r retry]".to_string(), theme::RED)
            }
            (None, None) => ("fetching…".to_string(), theme::DIM),
        };
        render_field(
            f,
            rows[5],
            lw,
            "Price (market)",
            &price_display,
            false,
            price_color,
        );
    } else {
        let tick_hint = app
            .order_form
            .tick_size
            .map(|t| format!("tick {}", t))
            .unwrap_or_default();
        render_text_field(
            f,
            rows[5],
            lw,
            "Price (0–1)",
            &app.order_form.price_input,
            &tick_hint,
            price_focused,
            price_error,
        );
    }

    // Order type
    let ot_focused = app.order_form.focused_field == 2;
    let ot_label = if app.order_form.market_order {
        let dir = if matches!(app.order_form.side, Some(Side::Buy)) {
            "ask"
        } else {
            "bid"
        };
        format!("Market (FOK @ {})", dir)
    } else {
        format!("Limit ({})", app.order_form.order_type)
    };
    let ot_color = if app.order_form.market_order {
        theme::YELLOW
    } else if ot_focused {
        theme::CYAN
    } else {
        theme::TEXT
    };
    render_field(
        f,
        rows[7],
        lw,
        "Order Type",
        &format!("{}  [Space]", ot_label),
        ot_focused,
        ot_color,
    );

    // Dry run toggle
    let dr_label = if app.order_form.dry_run {
        "ON  [d to toggle]"
    } else {
        "off [d to toggle]"
    };
    let dr_color = if app.order_form.dry_run {
        theme::YELLOW
    } else {
        theme::DIM
    };
    render_field(f, rows[8], lw, "Dry Run", dr_label, false, dr_color);

    // Estimated fill — walk the book given current size input.
    let size_parsed_pos: Option<f64> = size_parsed.filter(|&v| v > 0.0);
    let book = form_book(app);

    let fill = match (app.order_form.side.as_ref().copied(), size_parsed_pos, book) {
        (Some(side), Some(s), Some(b)) if app.order_form.market_order => {
            walk_book(side, b, s, None)
        }
        _ => None,
    };

    // The price used for cost/fee math: walked-book avg if we have one, otherwise
    // the form's price field (limit order) or fetched best price (market).
    let effective_price: Option<f64> = fill.as_ref().map(|f| f.avg_price).or_else(|| {
        if app.order_form.market_order {
            app.order_form.market_price
        } else {
            app.order_form.price_input.parse().ok()
        }
    });

    if let Some(fp) = &fill {
        let slip_bps = ((fp.avg_price - fp.best_price) / fp.best_price * 10_000.0).abs();
        let partial = fp.filled_size + 1e-6 < fp.requested_size;
        let label = if partial {
            format!(
                "avg {:.4}  fills {:.2}/{:.2}  {} lvls  slip {:.0} bps",
                fp.avg_price, fp.filled_size, fp.requested_size, fp.levels_used, slip_bps,
            )
        } else {
            format!(
                "avg {:.4}  {} lvl{}  slip {:.0} bps",
                fp.avg_price,
                fp.levels_used,
                if fp.levels_used == 1 { "" } else { "s" },
                slip_bps,
            )
        };
        // Red when Enter would refuse it: book too thin, or past the cap.
        let color = if market_quote(app).is_err() {
            theme::RED
        } else {
            theme::CYAN
        };
        render_field(f, rows[6], lw, "Est. Fill", &label, false, color);
    }

    // Where a limit order would sit against the book.
    if let (false, Some(side), Some(b), Some(p)) = (
        app.order_form.market_order,
        app.order_form.side,
        book,
        price_parsed.filter(|p| crate::types::is_valid_order_price(*p)),
    ) {
        let tick = app.order_form.tick_size.unwrap_or(FALLBACK_TICK);
        let label = placement(side, b, p, size_parsed_pos, tick);
        let color = if crosses(side, b, p) {
            theme::YELLOW
        } else {
            theme::CYAN
        };
        render_field(f, rows[6], lw, "Placement", &label, false, color);
    }

    // The trade the money lines describe: what the book fills of a market
    // order at its average price, else the size and price typed.
    let trade: Option<(f64, f64)> = match &fill {
        Some(fp) => Some((fp.filled_size, fp.avg_price)),
        None => size_parsed_pos.zip(effective_price),
    }
    .filter(|(_, p)| *p > 0.0 && *p < 1.0);
    let bps = app.order_form.fee_rate_bps.unwrap_or(0);

    // Cost preview
    let cost_value: Option<f64> = match (&fill, app.order_form.cost()) {
        (Some(fp), _) => Some(fp.total_cost),
        (None, Some(c)) => Some(c),
        _ => None,
    };
    if let Some(cost) = cost_value {
        if is_sell {
            let proceeds = trade.map_or(cost, |(s, p)| sell_preview(s, p, bps, None).0);
            let (label, color) = if cost < 1.0 {
                (format!("${:.4}  (min $1.00)", proceeds), theme::RED)
            } else {
                (format!("${:.4}", proceeds), theme::BLUE)
            };
            render_field(f, rows[10], lw, "Proceeds", &label, false, color);
        } else {
            let spent = trade.map_or(cost, |(s, p)| {
                let pv = buy_preview(s, p, bps);
                pv.cost + pv.fee
            });
            // More than the cash on hand: the exchange would reject the order.
            let (cost_str, cost_color) = if cost < 1.0 {
                (format!("${:.4}  (min $1.00)", cost), theme::RED)
            } else if app.has_credentials && app.balance.is_some_and(|b| spent > b + 1e-9) {
                (format!("${:.4}  exceeds cash", cost), theme::RED)
            } else {
                (format!("${:.4}", cost), theme::BLUE)
            };
            render_field(f, rows[10], lw, "Est. Cost", &cost_str, false, cost_color);
        }
    }

    // Fee display.
    // The `base_fee` returned by the CLOB is the bell-curve maximum (peaks at p=0.5);
    // the realized fee is `size × rate × p × (1-p)`. We lead with the dollar amount and
    // the *effective* bps at the trading price, since the headline "1000 bps" was being
    // misread as a flat 10% rate.
    let (fee_label, fee_color) = match app.order_form.fee_rate_bps {
        None => ("fetching…".to_string(), theme::DIM),
        Some(0) => ("0 bps".to_string(), theme::DIM),
        Some(bps) => {
            let size: Option<f64> = app.order_form.size_input.parse().ok();
            match (size, effective_price) {
                (Some(s), Some(p)) if (0.0..1.0).contains(&p) => {
                    let fee = crate::client::PolyClient::calculate_fee(s, p, bps);
                    let eff_bps = (bps as f64) * p * (1.0 - p);
                    (
                        format!("≈ ${:.4}  ({:.0} bps eff · base {} bps)", fee, eff_bps, bps),
                        theme::YELLOW,
                    )
                }
                (_, Some(p)) if (0.0..1.0).contains(&p) => {
                    let eff_bps = (bps as f64) * p * (1.0 - p);
                    (
                        format!("{:.0} bps eff @ {:.4}  (base {} bps)", eff_bps, p, bps),
                        theme::YELLOW,
                    )
                }
                _ => (
                    format!("base {} bps  (≤ size×p×(1-p) × rate)", bps),
                    theme::DIM,
                ),
            }
        }
    };
    render_field(f, rows[11], lw, "Fee", &fee_label, false, fee_color);

    // What the trade pays: a buy if the outcome wins, a sell against the
    // position's average entry.
    let Some((size, price)) = trade else {
        return;
    };
    if is_sell {
        if let (_, Some(pnl)) = sell_preview(size, price, bps, position.map(|p| p.avg_price)) {
            let color = if pnl >= 0.0 { theme::GREEN } else { theme::RED };
            render_field(
                f,
                rows[12],
                lw,
                "P&L vs avg",
                &signed_usd(pnl),
                false,
                color,
            );
        }
    } else {
        let pv = buy_preview(size, price, bps);
        let color = if pv.profit >= 0.0 {
            theme::GREEN
        } else {
            theme::RED
        };
        render_field(
            f,
            rows[12],
            lw,
            "Payout",
            &format!("${:.2} if it wins", pv.payout),
            false,
            theme::TEXT,
        );
        render_field(
            f,
            rows[13],
            lw,
            "Profit",
            &format!("{} ({:+.1}%)", signed_usd(pv.profit), pv.return_pct),
            false,
            color,
        );
        render_field(
            f,
            rows[14],
            lw,
            "Break-even",
            &format!("{:.1}% chance", pv.break_even * 100.0),
            false,
            theme::DIM,
        );
    }
}

/// Confirmation for an order that executes the moment it is sent — a market
/// order, or a limit that crosses the spread: what it is, what the book
/// would fill it at, and what that costs.
pub fn render_confirm(f: &mut Frame, area: Rect, app: &App) {
    let w = 56.min(area.width.saturating_sub(4));
    let h = 17.min(area.height.saturating_sub(2));
    let modal = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    f.render_widget(Clear, modal);

    let form = &app.order_form;
    let accent = if form.dry_run {
        theme::YELLOW
    } else {
        theme::RED
    };
    let title = if form.dry_run {
        " DRY RUN — Confirm Order "
    } else {
        " Confirm Order "
    };
    let block = Block::bordered()
        .title(Span::styled(
            title,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let sections = Layout::vertical([
        Constraint::Length(1), // top spacer
        Constraint::Min(1),    // body
        Constraint::Length(1), // footer
    ])
    .split(inner);

    let side = form.side.unwrap_or(Side::Buy);
    let size: f64 = form.size_input.parse().unwrap_or(0.0);
    // A market order is priced by the book: the same quote Enter sends.
    let quote = form.market_order.then(|| market_quote(app));
    // The price the order is sent at; a fill can't go beyond it.
    let limit: Option<f64> = match &quote {
        Some(q) => q.as_ref().ok().map(|fp| fp.worst_price),
        None => form.price_input.parse().ok(),
    };
    let book = form_book(app);
    let fill = book.and_then(|b| walk_book(side, b, size, limit));
    let filled = fill.as_ref().map_or(0.0, |fp| fp.filled_size);
    let kind = if form.market_order {
        "Market (FOK)".to_string()
    } else {
        format!("Limit ({})", form.order_type)
    };

    let label = Style::default().fg(theme::VERY_DIM);
    let value = Style::default().fg(theme::TEXT);
    let row = |name: &str, text: String| {
        Line::from(vec![
            Span::styled(format!("  {:<13}", name), label),
            Span::styled(text, value),
        ])
    };
    let price_or_dash = |p: Option<f64>| p.map_or("—".to_string(), |p| format!("{:.4}", p));

    let outcome: String = if form.outcome_name.chars().count() > 30 {
        form.outcome_name.chars().take(29).collect::<String>() + "…"
    } else {
        form.outcome_name.clone()
    };
    let mut lines = vec![
        Line::from(Span::styled(
            format!("  {} {:.2} {}", side, size, outcome),
            Style::default()
                .fg(match side {
                    Side::Buy => theme::GREEN,
                    Side::Sell => theme::RED,
                })
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    if let Some(old) = &form.amend {
        lines.push(row(
            "Replaces",
            format!(
                "order {} ({} @ {})",
                short_id(&old.id),
                order_book::fmt_size(old.original_size - old.size_matched),
                crate::types::fmt_order_price(old.price)
            ),
        ));
    }
    lines.extend([
        row("Order", format!("{} @ {}", kind, price_or_dash(limit))),
        row(
            "Avg fill",
            price_or_dash(fill.as_ref().map(|fp| fp.avg_price)),
        ),
        row(
            "Worst price",
            price_or_dash(fill.as_ref().map(|fp| fp.worst_price)),
        ),
        row(
            "Levels",
            fill.as_ref()
                .map_or("—".to_string(), |fp| fp.levels_used.to_string()),
        ),
    ]);
    // What fills now at the book's prices, the rest at the order's own price.
    let total = fill.as_ref().map_or(0.0, |fp| fp.total_cost)
        + (size - filled).max(0.0) * limit.unwrap_or(0.0);
    lines.push(row(
        match side {
            Side::Buy => "Total cost",
            Side::Sell => "Proceeds",
        },
        format!("${:.4}", total),
    ));
    if let (Some(bps), Some(fp)) = (form.fee_rate_bps.filter(|b| *b > 0), &fill) {
        let fee = crate::client::PolyClient::calculate_fee(fp.filled_size, fp.avg_price, bps);
        lines.push(row("Fee", format!("≈ ${:.4}", fee)));
    }
    lines.push(Line::from(""));

    let short = format!(
        "The book fills only {} of {} at this price",
        order_book::fmt_size(filled),
        order_book::fmt_size(size)
    );
    let (note, note_color) = if let Some(Err(why)) = &quote {
        (format!("{}. Nothing will be sent.", why), theme::RED)
    } else if book.is_none() {
        (
            "Order book not loaded — the fill can't be estimated.".to_string(),
            theme::RED,
        )
    } else if filled + 1e-6 >= size {
        (
            "Executes immediately at the prices on the book.".to_string(),
            theme::DIM,
        )
    } else if matches!(form.order_type, OrderType::Fok) {
        (
            format!("{} — a fill-or-kill order is rejected.", short),
            theme::RED,
        )
    } else if matches!(form.order_type, OrderType::Ioc) {
        (format!("{} — the rest is cancelled.", short), theme::RED)
    } else {
        (
            format!("{} — the rest stays on the book.", short),
            theme::YELLOW,
        )
    };
    lines.push(Line::from(Span::styled(
        format!("  {}", note),
        Style::default().fg(note_color),
    )));

    f.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        sections[1],
    );

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(
            "y/Enter",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if form.dry_run {
                " simulate   "
            } else if form.amend.is_some() {
                " cancel and replace   "
            } else {
                " send order   "
            },
            Style::default().fg(theme::HINT),
        ),
        Span::styled("Esc/n", Style::default().fg(theme::DIM)),
        Span::styled(" back", Style::default().fg(theme::HINT)),
    ]))
    .alignment(ratatui::layout::Alignment::Center);
    f.render_widget(footer, sections[2]);
}

/// A text input row. `hint` trails the value in dim text; the terminal
/// cursor goes on the caret when `focused`.
#[allow(clippy::too_many_arguments)]
fn render_text_field(
    f: &mut Frame,
    area: Rect,
    lw: usize,
    label: &str,
    value: &str,
    hint: &str,
    focused: bool,
    is_error: bool,
) {
    let border_color = if focused {
        theme::BORDER_ACTIVE
    } else {
        theme::BORDER
    };
    let value_color = if is_error {
        theme::RED
    } else if focused {
        theme::TEXT
    } else {
        theme::DIM
    };

    let line = Line::from(vec![
        Span::styled(
            format!("  {:>lw$}: ", label),
            Style::default().fg(theme::DIM),
        ),
        Span::styled(
            value.to_string(),
            Style::default().fg(value_color).add_modifier(if focused {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ),
        if focused {
            Span::styled("▏", Style::default().fg(border_color))
        } else {
            Span::raw("")
        },
        Span::styled(format!("  {}", hint), Style::default().fg(theme::VERY_DIM)),
    ]);
    f.render_widget(Paragraph::new(line), area);
    if focused {
        let cx = area.x + (4 + label.chars().count().max(lw) + value.len()) as u16;
        if cx < area.x + area.width {
            f.set_cursor_position((cx, area.y));
        }
    }
}

fn render_field(
    f: &mut Frame,
    area: Rect,
    lw: usize,
    label: &str,
    value: &str,
    focused: bool,
    color: ratatui::style::Color,
) {
    let line = Line::from(vec![
        Span::styled(
            format!("  {:>lw$}: ", label),
            Style::default().fg(theme::DIM),
        ),
        Span::styled(
            value.to_string(),
            Style::default().fg(color).add_modifier(if focused {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{test_app, OrderForm, Screen};
    use crate::types::PriceLevel;
    use ratatui::{backend::TestBackend, Terminal};

    /// Bids 0.40 (300) and 0.39 (500); asks 0.42 (60) and 0.43 (100).
    fn book() -> OrderBook {
        let lvl = |price, size| PriceLevel { price, size };
        OrderBook {
            token_id: "tok".into(),
            bids: vec![lvl(0.40, 300.0), lvl(0.39, 500.0)],
            asks: vec![lvl(0.42, 60.0), lvl(0.43, 100.0)],
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn nudging_steps_one_tick_on_every_tick_size() {
        for (price, tick, up, want) in [
            (0.64, 0.01, true, 0.65),
            (0.64, 0.01, false, 0.63),
            (0.043, 0.001, true, 0.044),
            (0.043, 0.001, false, 0.042),
            (0.9950, 0.0025, true, 0.9975),
            (0.9950, 0.0025, false, 0.9925),
            // Off the grid: to the neighbouring tick, not a full tick past it.
            (0.645, 0.01, true, 0.65),
            (0.645, 0.01, false, 0.64),
            (0.9960, 0.0025, true, 0.9975),
        ] {
            let got = nudge_price(price, tick, up);
            assert!(close(got, want), "{price} tick {tick} up={up}: {got}");
        }
    }

    #[test]
    fn nudging_stays_inside_zero_and_one() {
        for (tick, lowest, highest) in [
            (0.01, 0.01, 0.99),
            (0.001, 0.001, 0.999),
            (0.0025, 0.0025, 0.9975),
        ] {
            assert!(close(nudge_price(highest, tick, true), highest), "{tick}");
            assert!(close(nudge_price(lowest, tick, false), lowest), "{tick}");
            assert!(close(nudge_price(7.0, tick, true), highest), "{tick}");
            assert!(close(nudge_price(0.0, tick, false), lowest), "{tick}");
        }
        assert_eq!(tick_decimals(0.01), 2);
        assert_eq!(tick_decimals(0.001), 3);
        assert_eq!(tick_decimals(0.0025), 4);
    }

    #[test]
    fn every_price_of_a_tick_grid_is_on_it_and_nothing_else() {
        // Typed prices: the float nearest the decimal, as the form parses it.
        for (tick, d, last) in [(0.01, 2, 99), (0.001, 3, 999)] {
            for k in 1..=last {
                let typed: f64 = format!("{:.*}", d, k as f64 * tick).parse().unwrap();
                assert!(on_tick(typed, tick), "{typed} on {tick}");
            }
        }
        for k in 1..400 {
            let typed: f64 = format!("{:.4}", k as f64 * 0.0025).parse().unwrap();
            assert!(on_tick(typed, 0.0025), "{typed} on 0.0025");
            // Computed rather than typed: 0.0025 × k carries float noise.
            assert!(on_tick(0.0025 * k as f64, 0.0025), "0.0025 × {k}");
        }
        // 0.3 / 0.01 is 29.999999999999996.
        for (price, tick) in [(0.3, 0.01), (0.3, 0.001), (0.3, 0.0025), (0.07, 0.01)] {
            assert!(on_tick(price, tick), "{price} on {tick}");
        }
        for (price, tick) in [
            (0.645, 0.01),
            (0.9975, 0.01),
            (0.3005, 0.001),
            (0.9975, 0.001),
            (0.501, 0.0025),
            (0.001, 0.0025),
            (0.0005, 0.001),
        ] {
            assert!(!on_tick(price, tick), "{price} on {tick}");
        }
    }

    #[test]
    fn an_off_tick_price_names_the_valid_prices_around_it() {
        for (price, tick, want) in [
            (
                0.645,
                0.01,
                "Price 0.645 is off the 0.01 tick — nearest: 0.64 or 0.65",
            ),
            (
                0.3005,
                0.001,
                "Price 0.3005 is off the 0.001 tick — nearest: 0.300 or 0.301",
            ),
            (
                0.501,
                0.0025,
                "Price 0.501 is off the 0.0025 tick — nearest: 0.5000 or 0.5025",
            ),
            // Below the first tick and above the last there is one neighbour.
            (
                0.0005,
                0.001,
                "Price 0.0005 is off the 0.001 tick — nearest: 0.001",
            ),
            (
                0.995,
                0.01,
                "Price 0.995 is off the 0.01 tick — nearest: 0.99",
            ),
        ] {
            assert_eq!(off_tick_message(price, tick), want);
        }
    }

    #[test]
    fn a_market_order_is_priced_at_the_deepest_level_it_needs() {
        let b = book();
        // Buy 100: 60 at 0.42, 40 at 0.43 — sent as FOK at 0.43.
        let fp = market_sweep(Side::Buy, &b, 100.0, 0.02).unwrap();
        assert!(close(fp.worst_price, 0.43) && close(fp.avg_price, 0.424));
        assert!(close(fp.total_cost, 42.4) && fp.levels_used == 2);
        // Within the best level the limit is the best price.
        let fp = market_sweep(Side::Buy, &b, 60.0, 0.02).unwrap();
        assert!(close(fp.worst_price, 0.42) && fp.levels_used == 1);
        // Sell 400: 300 at 0.40, 100 at 0.39.
        let fp = market_sweep(Side::Sell, &b, 400.0, 0.02).unwrap();
        assert!(close(fp.worst_price, 0.39) && close(fp.total_cost, 159.0));

        // The cap is on worst price against best price; at the cap is allowed.
        assert!(market_sweep(Side::Buy, &b, 100.0, 0.01).is_ok());
        assert_eq!(
            market_sweep(Side::Buy, &b, 100.0, 0.005).unwrap_err(),
            "Worst price 0.4300 is 0.0100 past best 0.4200 (cap 0.0050)"
        );
        assert_eq!(
            market_sweep(Side::Sell, &b, 400.0, 0.0).unwrap_err(),
            "Worst price 0.3900 is 0.0100 past best 0.4000 (cap 0.0000)"
        );
        assert!(market_sweep(Side::Sell, &b, 300.0, 0.0).is_ok());

        // A book that cannot fill the size, however wide the cap.
        assert_eq!(
            market_sweep(Side::Buy, &b, 200.0, 1.0).unwrap_err(),
            "Book fills only 160.00 of 200.00 — market order refused"
        );
        let empty = OrderBook {
            token_id: "tok".into(),
            bids: vec![],
            asks: vec![],
        };
        assert_eq!(
            market_sweep(Side::Sell, &empty, 10.0, 1.0).unwrap_err(),
            "No bids on the book — market order refused"
        );
    }

    #[test]
    fn level_jumps_walk_the_whole_ladder() {
        let b = book();
        assert_eq!(next_level(&b, 0.40, true), Some(0.42));
        assert_eq!(next_level(&b, 0.42, true), Some(0.43));
        assert_eq!(next_level(&b, 0.43, true), None);
        assert_eq!(next_level(&b, 0.42, false), Some(0.40));
        assert_eq!(next_level(&b, 0.40, false), Some(0.39));
        assert_eq!(next_level(&b, 0.39, false), None);
        // From inside the spread, to the touch on either side.
        assert_eq!(next_level(&b, 0.41, true), Some(0.42));
        assert_eq!(next_level(&b, 0.41, false), Some(0.40));
    }

    #[test]
    fn placement_says_where_a_limit_order_sits() {
        let b = book();
        let at = |side, price, size| placement(side, &b, price, size, 0.01);
        assert_eq!(at(Side::Buy, 0.40, None), "joins bid");
        assert_eq!(at(Side::Buy, 0.41, None), "improves bid by 1 tick");
        assert_eq!(at(Side::Buy, 0.38, None), "2 ticks behind bid");
        assert_eq!(at(Side::Buy, 0.42, Some(50.0)), "crosses: fills ~50.00 now");
        // Only what rests at or inside the limit fills.
        assert_eq!(at(Side::Buy, 0.42, Some(90.0)), "crosses: fills ~60.00 now");
        assert_eq!(at(Side::Buy, 0.43, Some(90.0)), "crosses: fills ~90.00 now");
        assert_eq!(at(Side::Sell, 0.42, None), "joins ask");
        assert_eq!(at(Side::Sell, 0.41, None), "improves ask by 1 tick");
        assert_eq!(at(Side::Sell, 0.45, None), "3 ticks behind ask");
        assert_eq!(at(Side::Sell, 0.40, None), "crosses: fills now");
        assert_eq!(
            placement(Side::Buy, &b, 0.405, None, 0.001),
            "improves bid by 5 ticks"
        );

        assert!(crosses(Side::Buy, &b, 0.42) && !crosses(Side::Buy, &b, 0.41));
        assert!(crosses(Side::Sell, &b, 0.40) && !crosses(Side::Sell, &b, 0.41));
        let empty = OrderBook {
            token_id: "tok".into(),
            bids: vec![],
            asks: vec![],
        };
        assert!(!crosses(Side::Buy, &empty, 0.99));
        assert_eq!(
            placement(Side::Buy, &empty, 0.5, None, 0.01),
            "only bid on the book"
        );
    }

    #[test]
    fn a_limited_walk_stops_at_the_limit_price() {
        let b = book();
        let fp = walk_book(Side::Buy, &b, 100.0, None).unwrap();
        assert!(close(fp.filled_size, 100.0) && close(fp.worst_price, 0.43));
        assert!(close(fp.total_cost, 60.0 * 0.42 + 40.0 * 0.43));
        let fp = walk_book(Side::Buy, &b, 100.0, Some(0.42)).unwrap();
        assert!(close(fp.filled_size, 60.0) && close(fp.worst_price, 0.42));
        assert!(walk_book(Side::Buy, &b, 100.0, Some(0.41)).is_none());
        let fp = walk_book(Side::Sell, &b, 400.0, Some(0.40)).unwrap();
        assert!(close(fp.filled_size, 300.0) && close(fp.worst_price, 0.40));
    }

    #[test]
    fn buy_and_sell_previews_for_a_worked_example() {
        // 50 shares at 0.64, no fee: $32 buys a $50 payout.
        let pv = buy_preview(50.0, 0.64, 0);
        assert!(close(pv.cost, 32.0) && close(pv.fee, 0.0));
        assert!(close(pv.payout, 50.0) && close(pv.profit, 18.0));
        assert!(close(pv.return_pct, 56.25) && close(pv.break_even, 0.64));

        // 100 bps base fee: 50 × 0.01 × 0.64 × 0.36 = $0.1152 on top.
        let pv = buy_preview(50.0, 0.64, 100);
        assert!(close(pv.fee, 0.1152) && close(pv.profit, 17.8848));
        assert!(close(pv.return_pct, 17.8848 / 32.1152 * 100.0));
        assert!(close(pv.break_even, 0.642304));

        // Selling the 50 at 0.64 against an average entry of 0.42.
        let (proceeds, pnl) = sell_preview(50.0, 0.64, 0, Some(0.42));
        assert!(close(proceeds, 32.0) && close(pnl.unwrap(), 11.0));
        let (proceeds, pnl) = sell_preview(50.0, 0.64, 100, None);
        assert!(close(proceeds, 31.8848) && pnl.is_none());
    }

    fn rows(app: &mut crate::tui::App, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| crate::tui::ui::render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn form_app(side: Side, size: &str, price: &str) -> crate::tui::App {
        let mut app = test_app();
        app.order_books = vec![("Yes".into(), book())];
        app.balance = Some(250.0);
        app.order_form = OrderForm {
            side: Some(side),
            token_id: "tok".into(),
            outcome_name: "Yes".into(),
            size_input: size.into(),
            price_input: price.into(),
            fee_rate_bps: Some(0),
            tick_size: Some(0.01),
            ..Default::default()
        };
        app.screen_stack.push(Screen::MarketDetail);
        app.screen_stack.push(Screen::OrderEntry);
        app
    }

    const SIZES: [(u16, u16); 3] = [(80, 24), (100, 30), (140, 42)];

    #[test]
    fn buy_form_shows_cash_placement_and_payout_at_every_size() {
        for (w, h) in SIZES {
            let mut app = form_app(Side::Buy, "100", "0.40");
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                "2 Positions",
                "Enter submit",
                "Esc cancel",
                "Cash: $250.00",
                "Price (0–1): 0.40  tick 0.01",
                "Placement: joins bid",
                "Order Type: Limit (GTC)  [Space]",
                "Est. Cost: $40.0000 ",
                "Payout: $100.00 if it wins",
                "Profit: +$60.00 (+150.0%)",
                "Break-even: 40.0% chance",
                // The ladder points at the level the order joins.
                "▸0.4000",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }

            // More than the cash on hand is called out, in full.
            app.balance = Some(10.0);
            let text = rows(&mut app, w, h).join("\n");
            let want = "Est. Cost: $40.0000  exceeds cash";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");

            app.order_form.price_input = "0.42".into();
            let text = rows(&mut app, w, h).join("\n");
            let want = "Placement: crosses: fills ~60.00 now";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
        }
    }

    #[test]
    fn without_credentials_the_form_shows_no_cash_figure() {
        for (w, h) in SIZES {
            // What an unauthenticated balance load leaves behind.
            for balance in [Some(0.0), None] {
                let mut app = form_app(Side::Buy, "100", "0.40");
                app.has_credentials = false;
                app.balance = balance;
                let text = rows(&mut app, w, h).join("\n");
                for want in ["Cash: —  (not connected)", "Est. Cost: $40.0000 "] {
                    assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
                }
                for not in ["$0.00", "exceeds cash"] {
                    assert!(!text.contains(not), "{w}x{h} shows {not:?}:\n{text}");
                }
            }
        }
    }

    #[test]
    fn market_form_shows_the_limit_it_would_send_or_that_it_would_not() {
        for (w, h) in SIZES {
            let mut app = form_app(Side::Buy, "100", "");
            app.order_form.market_order = true;
            app.order_form.market_price = Some(0.42);
            let text = rows(&mut app, w, h).join("\n");
            let want = "Price (market): ≤ 0.4300  [r refresh]";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");

            app.order_form.size_input = "200".into();
            let text = rows(&mut app, w, h).join("\n");
            let want = "Price (market): won't send  [r refresh]";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");

            // No size yet: the best price, as before.
            app.order_form.size_input.clear();
            let text = rows(&mut app, w, h).join("\n");
            let want = "Price (market): 0.4200  [r refresh]";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");

            let mut app = form_app(Side::Sell, "400", "");
            app.order_form.market_order = true;
            let text = rows(&mut app, w, h).join("\n");
            let want = "Price (market): ≥ 0.3900  [r refresh]";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
        }
    }

    #[test]
    fn close_dialog_shows_the_sweep_or_why_nothing_is_sent() {
        for (w, h) in SIZES {
            let mut app = form_app(Side::Sell, "400.00", "");
            app.active_tab = crate::tui::Tab::Positions;
            app.screen_stack = vec![Screen::MarketList, Screen::CloseConfirm];
            app.order_form.market_order = true;
            app.order_form.close_position = true;
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                " Close Position ",
                "Sell      400.00 shares",
                "At market  0.3975 avg",
                "Worst      0.3900 · 2 levels",
                "Proceeds   $159.0000",
                "y/Enter confirm",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }

            // Past the cap, and a book too thin: no proceeds, the reason.
            app.market_max_slippage = 0.005;
            let text = rows(&mut app, w, h).join("\n");
            for want in ["Worst price 0.3900 is 0.0100 past best", "Nothing will be"] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
            assert!(!text.contains("Proceeds"), "{w}x{h}:\n{text}");
            app.order_form.size_input = "900.00".into();
            let text = rows(&mut app, w, h).join("\n");
            let want = "Book fills only 800.00 of 900.00";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");

            // Until the book arrives.
            app.order_books.clear();
            let text = rows(&mut app, w, h).join("\n");
            let want = "At market  loading…";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
        }
    }

    #[test]
    fn an_amendment_names_the_order_it_replaces_at_every_size() {
        for (w, h) in SIZES {
            // 100 at 0.40 with 40 filled, raised to the ask.
            let mut app = form_app(Side::Buy, "60.00", "0.42");
            app.order_form.amend = Some(crate::types::Order {
                id: "0xfeedbeef00112233".into(),
                asset_id: "tok".into(),
                side: Side::Buy,
                price: 0.40,
                original_size: 100.0,
                size_matched: 40.0,
                status: crate::types::OrderStatus::Live,
                outcome: "Yes".into(),
                market: "0xabc".into(),
                created_at: String::new(),
            });
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                " AMEND BUY order 0xfeedbeef00 — Yes ",
                "Size (shares): 60.00",
                "Price (0–1): 0.42",
                "Placement: crosses: fills ~60.00 now",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }

            app.screen_stack.push(Screen::OrderConfirm);
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                " Confirm Order ",
                "BUY 60.00 Yes",
                "Replaces     order 0xfeedbeef00 (60.00 @ 0.40)",
                "Limit (GTC) @ 0.4200",
                "Total cost   $25.2000",
                "Executes immediately",
                "y/Enter cancel and replace",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
            app.order_form.dry_run = true;
            let text = rows(&mut app, w, h).join("\n");
            let want = "y/Enter simulate";
            assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
        }
    }

    #[test]
    fn sell_form_shows_held_shares_proceeds_and_pnl_at_every_size() {
        for (w, h) in SIZES {
            let mut app = form_app(Side::Sell, "100", "0.42");
            app.positions = vec![crate::types::Position {
                market_id: "0xabc".into(),
                market_question: "q".into(),
                outcome: "Yes".into(),
                token_id: "tok".into(),
                size: 100.0,
                avg_price: 0.25,
                current_price: 0.41,
                realized_pnl: 0.0,
                unrealized_pnl: 0.0,
                end_date: None,
                neg_risk: false,
                market_closed: false,
                won: None,
                redeemable: false,
                protocol_v2: false,
            }];
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                "Held: 100.00 shares · avg 0.2500",
                "Placement: joins ask",
                "Proceeds: $42.0000",
                "P&L vs avg: +$17.00",
                "▸0.4200",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
        }
    }

    #[test]
    fn confirm_shows_the_fill_and_warns_when_the_book_is_short() {
        for (w, h) in SIZES {
            // A market buy of 100 against 60 at the best ask: it sweeps into
            // the next level and is limited there.
            let mut app = form_app(Side::Buy, "100", "");
            app.order_form.market_order = true;
            app.order_form.market_price = Some(0.42);
            app.screen_stack.push(Screen::OrderConfirm);
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                "2 Positions",
                " Confirm Order ",
                "BUY 100.00 Yes",
                "Market (FOK) @ 0.4300",
                "Avg fill     0.4240",
                "Worst price  0.4300",
                "Levels       2",
                "Total cost   $42.4000",
                "Executes immediately",
                "y/Enter send order",
                "Esc back to form",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
            assert!(!text.contains("DRY RUN"), "{w}x{h}:\n{text}");

            // The book moved while the dialog was open and can no longer
            // fill the size, or only past the cap: it says nothing is sent.
            app.order_form.size_input = "200".into();
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                "Market (FOK) @ —",
                "Book fills only 160.00 of 200.00",
                "Nothing will be sent.",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
            app.order_form.size_input = "100".into();
            app.market_max_slippage = 0.005;
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                "Worst price 0.4300 is 0.0100 past best",
                "Nothing will be sent.",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
            app.market_max_slippage = 0.02;

            app.order_form.dry_run = true;
            let text = rows(&mut app, w, h).join("\n");
            for want in [" DRY RUN — Confirm Order ", "y/Enter simulate"] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }

            // A limit through two ask levels: average and worst price differ.
            let mut app = form_app(Side::Buy, "100", "0.43");
            app.screen_stack.push(Screen::OrderConfirm);
            let text = rows(&mut app, w, h).join("\n");
            for want in [
                "Limit (GTC) @ 0.4300",
                "Avg fill     0.4240",
                "Worst price  0.4300",
                "Total cost   $42.4000",
                "Executes immediately",
            ] {
                assert!(text.contains(want), "{w}x{h} is missing {want:?}:\n{text}");
            }
        }
    }
}
