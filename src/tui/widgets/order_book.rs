use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};

use crate::tui::theme;
use crate::types::{Order, OrderBook, OrderStatus, PriceLevel, Side};

/// Columns every ladder row keeps: a leading space, the price and the size.
const BASE_W: usize = 1 + PRICE_W + SIZE_W;
const PRICE_W: usize = 6;
const SIZE_W: usize = 8;
/// The user's resting size at a level: a space, the marker and the size.
const MINE_W: usize = 9;
const CUM_W: usize = 8;
/// A depth bar narrower than this says nothing; it is dropped instead.
const MIN_BAR_W: usize = 4;

/// A share count in at most seven characters.
pub fn fmt_size(v: f64) -> String {
    if v < 9_999.995 {
        format!("{:.2}", v)
    } else if v < 999_950.0 {
        format!("{:.1}K", v / 1_000.0)
    } else {
        format!("{:.2}M", v / 1_000_000.0)
    }
}

/// A horizontal bar filling `frac` of `width` cells, to an eighth of a cell.
fn depth_bar(frac: f64, width: usize) -> String {
    const PARTIAL: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let eighths = (frac.clamp(0.0, 1.0) * (width * 8) as f64).round() as usize;
    let mut bar = "█".repeat(eighths / 8);
    if !eighths.is_multiple_of(8) {
        bar.push(PARTIAL[eighths % 8 - 1]);
    }
    bar
}

/// The spread row's text: the longest form that fits `width`.
fn spread_label(book: &OrderBook, width: usize) -> String {
    let (Some(bid), Some(ask)) = (book.bids.first(), book.asks.first()) else {
        return "spread —".to_string();
    };
    let spread = ask.price - bid.price;
    let mid = (ask.price + bid.price) / 2.0;
    [
        format!("spread {:.4} · mid {:.4}", spread, mid),
        format!("spr {:.4} mid {:.4}", spread, mid),
    ]
    .into_iter()
    .find(|s| s.chars().count() <= width)
    .unwrap_or_else(|| format!("spr {:.4}", spread))
}

/// Render an order book as a price ladder into `area`: asks stacked above
/// (best ask nearest the middle), a spread/mid row, bids below. Each level
/// shows price, size, cumulative size from the touch and a depth bar scaled
/// to the largest cumulative size in view. Levels where one of `orders` rests
/// carry a marker and the resting size.
///
/// The ladder fills the panel height, split between the two sides. Narrow
/// panels drop the cumulative column, then the depth bar; prices stay whole.
pub fn render_with_selection(
    f: &mut Frame,
    area: Rect,
    book: Option<&OrderBook>,
    label: &str,
    orders: &[Order],
    selected: bool,
) {
    render_ladder(f, area, book, label, orders, selected, None);
}

/// `render_with_selection`, with the level at price `mark` (the order form's
/// limit price) pointed out.
pub fn render_ladder(
    f: &mut Frame,
    area: Rect,
    book: Option<&OrderBook>,
    label: &str,
    orders: &[Order],
    selected: bool,
    mark: Option<f64>,
) {
    let title = if selected {
        format!(" ▸ {} ", label)
    } else {
        format!(" {} ", label)
    };
    let border_color = if selected { theme::CYAN } else { theme::BORDER };
    let block = Block::bordered()
        .title(Span::styled(
            title,
            Style::default().fg(border_color).add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
        ))
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let Some(book) = book else {
        f.render_widget(
            Paragraph::new(Span::styled(" —", Style::default().fg(theme::DIM))),
            inner,
        );
        return;
    };

    // The user's resting size per (side, price) on this token.
    let mine: Vec<(Side, f64, f64)> = orders
        .iter()
        .filter(|o| o.asset_id == book.token_id && o.status == OrderStatus::Live)
        .map(|o| (o.side, o.price, o.original_size - o.size_matched))
        .collect();
    let resting_at = |side: Side, price: f64| -> f64 {
        mine.iter()
            .filter(|(s, p, _)| *s == side && (p - price).abs() < 5e-5)
            .map(|(_, _, size)| size)
            .sum()
    };

    let width = inner.width as usize;
    let base = BASE_W + if mine.is_empty() { 0 } else { MINE_W };
    let (show_cum, bar_w) = if width >= base + CUM_W + 1 + MIN_BAR_W {
        (true, width - base - CUM_W - 1)
    } else if width > base + MIN_BAR_W {
        (false, width - base - 1)
    } else {
        (false, 0)
    };

    // Levels shown = what fits under the header and around the spread row; a
    // thin side leaves its unused rows to the other.
    let avail = (inner.height as usize).saturating_sub(2);
    let n_asks = book
        .asks
        .len()
        .min(avail - book.bids.len().min(avail - avail / 2));
    let n_bids = book.bids.len().min(avail - n_asks);

    let with_cum = |levels: &[PriceLevel]| -> Vec<(f64, f64, f64)> {
        let mut cum = 0.0;
        levels
            .iter()
            .map(|l| {
                cum += l.size;
                (l.price, l.size, cum)
            })
            .collect()
    };
    let asks = with_cum(&book.asks[..n_asks]);
    let bids = with_cum(&book.bids[..n_bids]);
    let max_cum = asks
        .last()
        .map(|l| l.2)
        .unwrap_or(0.0)
        .max(bids.last().map(|l| l.2).unwrap_or(0.0));

    let head = Style::default().fg(theme::DIM).add_modifier(Modifier::BOLD);
    let mut header = vec![Span::styled(
        format!(" {:<PRICE_W$}{:>SIZE_W$}", "Price", "Size"),
        head,
    )];
    if !mine.is_empty() {
        header.push(Span::styled(format!("{:>MINE_W$}", "Mine"), head));
    }
    if show_cum {
        header.push(Span::styled(format!("{:>CUM_W$}", "Cum"), head));
    }
    if bar_w >= " Depth".len() - 1 {
        header.push(Span::styled(" Depth", head));
    }

    let level_row = |&(price, size, cum): &(f64, f64, f64), side: Side, color: Color| {
        let marked = mark.is_some_and(|m| (m - price).abs() < 5e-5);
        let mut spans = vec![
            Span::styled(
                if marked { "▸" } else { " " },
                Style::default().fg(theme::CYAN),
            ),
            Span::styled(
                format!("{:.4}", price),
                Style::default().fg(color).add_modifier(if marked {
                    Modifier::BOLD | Modifier::REVERSED
                } else {
                    Modifier::empty()
                }),
            ),
            Span::styled(
                format!("{:>SIZE_W$}", fmt_size(size)),
                Style::default().fg(theme::TEXT),
            ),
        ];
        if !mine.is_empty() {
            let resting = resting_at(side, price);
            let cell = if resting > 0.0 {
                format!(" ●{:>7}", fmt_size(resting))
            } else {
                " ".repeat(MINE_W)
            };
            spans.push(Span::styled(
                cell,
                Style::default()
                    .fg(theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if show_cum {
            spans.push(Span::styled(
                format!("{:>CUM_W$}", fmt_size(cum)),
                Style::default().fg(theme::DIM),
            ));
        }
        if bar_w > 0 && max_cum > 0.0 {
            spans.push(Span::styled(
                format!(" {}", depth_bar(cum / max_cum, bar_w)),
                Style::default().fg(color),
            ));
        }
        Line::from(spans)
    };

    let mut lines = vec![Line::from(header)];
    lines.extend(
        asks.iter()
            .rev()
            .map(|l| level_row(l, Side::Sell, theme::RED)),
    );
    lines.push(
        Line::from(Span::styled(
            spread_label(book, width),
            Style::default().fg(theme::YELLOW),
        ))
        .centered(),
    );
    lines.extend(bids.iter().map(|l| level_row(l, Side::Buy, theme::GREEN)));

    f.render_widget(Paragraph::new(lines), inner);
}
