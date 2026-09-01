//! Bucket-ladder histogram — the ordered temperature brackets of one weather
//! event as a horizontal bar chart, one bar per bracket scaled by its price.
//!
//! The lock thesis is a two-part claim: the day's extreme has landed in bracket
//! *X*, and the market agrees (X is the priciest bracket). Reading that off a
//! table of numbers takes a moment; reading it off a bar chart with the observed
//! bracket marked takes a glance — and a disagreement between "where the
//! temperature is" and "where the money is" becomes the obvious thing on screen.
//!
//! Pure: plain data in, no `App`, so any screen can render a ladder.

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use crate::tui::theme;

/// One bracket of a ladder.
pub struct LadderRow<'a> {
    /// Bracket label in the market's own unit, e.g. `"24–25°C"`.
    pub label: &'a str,
    /// Current price/probability in `0.0..=1.0`; `None` when unpriced.
    pub price: Option<f64>,
}

/// Widest a label column is allowed to get before labels are truncated.
const LABEL_MAX: usize = 12;
/// Narrowest usable label column.
const LABEL_MIN: usize = 5;
/// `" 0.94 "`.
const PRICE_W: usize = 6;
/// Smallest bar worth drawing; below this the bars are dropped entirely.
const BAR_MIN: usize = 6;
/// Total width under which the numeric price column is dropped once there is
/// not even room for a stub bar.
const PRICE_DROP_WIDTH: usize = 34;

/// Render `rows` as a horizontal bar chart into `area`.
///
/// `observed` is the index of the bracket containing the observed extreme (the
/// METAR reading so far), `headroom_deg` the degrees to the adjacent bracket's
/// flip point — annotated on the observed row when known. The favored bracket
/// (highest price) is derived from `rows`.
pub fn render(
    f: &mut Frame,
    area: Rect,
    rows: &[LadderRow<'_>],
    observed: Option<usize>,
    headroom_deg: Option<i32>,
) {
    if area.width == 0 || area.height == 0 || rows.is_empty() {
        return;
    }

    let favored = favored_index(rows);
    let label_w = label_width(rows, area.width);
    let cols = columns(
        area.width,
        label_w,
        widest_marker(rows.len(), observed, favored, headroom_deg),
        widest_marker(rows.len(), observed, favored, None),
    );
    let show_price = cols.show_price;
    let bar_w = cols.bar_w;
    let headroom_deg = if cols.show_headroom {
        headroom_deg
    } else {
        None
    };

    let lines: Vec<Line> = rows
        .iter()
        .take(area.height as usize)
        .enumerate()
        .map(|(i, row)| {
            let is_obs = observed == Some(i);
            let is_fav = favored == Some(i);
            let color = if is_obs {
                theme::GREEN
            } else if is_fav {
                theme::YELLOW
            } else {
                theme::BORDER
            };
            let label_style = if is_obs || is_fav {
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::DIM)
            };

            let mut spans = vec![
                Span::raw("  "),
                Span::styled(
                    format!("{:>w$}", truncate(row.label, label_w), w = label_w),
                    label_style,
                ),
                Span::raw(" "),
            ];
            if bar_w >= BAR_MIN {
                spans.push(Span::styled(
                    bar(row.price.unwrap_or(0.0), bar_w),
                    Style::default().fg(color),
                ));
            }
            if show_price {
                spans.push(Span::styled(
                    match row.price {
                        Some(p) => format!(" {:>4.2} ", p),
                        None => "    — ".to_string(),
                    },
                    Style::default().fg(if is_obs || is_fav {
                        theme::TEXT
                    } else {
                        theme::VERY_DIM
                    }),
                ));
            }
            if let Some(marker) = marker(is_obs, is_fav, headroom_deg) {
                spans.push(Span::styled(marker, Style::default().fg(color)));
            }
            Line::from(spans)
        })
        .collect();

    f.render_widget(Paragraph::new(lines), area);
}

// ── Pure helpers ──────────────────────────────────────────────────────────────

/// Column budget for one render.
struct Cols {
    bar_w: usize,
    show_price: bool,
    show_headroom: bool,
}

/// Split `total` columns between label, bar, price and marker.
///
/// The bars *are* the widget, so they are the last thing to go: the headroom
/// annotation is dropped first, then the numeric price column, and only a
/// terminal too narrow for even a stub bar falls back to labels and numbers.
/// Markers are always reserved — a near-1.00 bar would otherwise push "◄ obs"
/// off the edge, hiding the one thing the panel exists to show.
fn columns(total: u16, label_w: usize, long_marker: usize, short_marker: usize) -> Cols {
    let total = total as usize;
    let fixed = 2 + label_w + 1;
    for (show_price, show_headroom, marker) in [
        (true, true, long_marker),
        (true, false, short_marker),
        (false, false, short_marker),
    ] {
        let bar_w = total.saturating_sub(fixed + marker + if show_price { PRICE_W } else { 0 });
        if bar_w >= BAR_MIN {
            return Cols {
                bar_w,
                show_price,
                show_headroom,
            };
        }
    }
    Cols {
        bar_w: 0,
        show_price: total >= PRICE_DROP_WIDTH,
        show_headroom: false,
    }
}

/// Width of the longest annotation any row will render, so the bar column can
/// reserve room for it.
fn widest_marker(
    len: usize,
    observed: Option<usize>,
    favored: Option<usize>,
    headroom_deg: Option<i32>,
) -> usize {
    (0..len)
        .filter_map(|i| marker(observed == Some(i), favored == Some(i), headroom_deg))
        .map(|m| m.chars().count())
        .max()
        .unwrap_or(0)
}

/// Index of the priciest bracket — where the market's money is. `None` when no
/// bracket is priced.
fn favored_index(rows: &[LadderRow<'_>]) -> Option<usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(i, r)| r.price.map(|p| (i, p)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// The label column flexes to the longest label, capped so a wide `°F` range
/// can't crowd out the bars, and clamped down again on a narrow terminal.
fn label_width(rows: &[LadderRow<'_>], total: u16) -> usize {
    let longest = rows
        .iter()
        .map(|r| r.label.chars().count())
        .max()
        .unwrap_or(LABEL_MIN);
    let room = (total as usize).saturating_sub(4) / 2;
    longest.clamp(LABEL_MIN, LABEL_MAX).min(room.max(LABEL_MIN))
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    if width <= 1 {
        return "…".to_string();
    }
    s.chars()
        .take(width - 1)
        .chain(std::iter::once('…'))
        .collect()
}

/// Eighth-block bar for `price` (clamped to `0.0..=1.0`) across `width` cells.
/// Eighths rather than whole blocks because the interesting range is 0.90–0.99,
/// where whole blocks would render every bracket the same length.
fn bar(price: f64, width: usize) -> String {
    const EIGHTHS: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    if width == 0 {
        return String::new();
    }
    let p = if price.is_finite() {
        price.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let eighths = (p * width as f64 * 8.0).round() as usize;
    let full = (eighths / 8).min(width);
    let rem = eighths % 8;
    let mut s: String = std::iter::repeat_n('█', full).collect();
    if rem > 0 && full < width {
        s.push(EIGHTHS[rem - 1]);
    }
    s
}

/// Row annotation: where the temperature is, where the money is, and how much
/// room the observed reading has before it flips into the next bracket.
fn marker(is_obs: bool, is_fav: bool, headroom_deg: Option<i32>) -> Option<String> {
    let base = match (is_obs, is_fav) {
        (true, true) => " ◄ obs+fav",
        (true, false) => " ◄ obs",
        (false, true) => " ◄ fav",
        (false, false) => return None,
    };
    match (is_obs, headroom_deg) {
        (true, Some(d)) => Some(format!("{} · headroom {}°", base, d)),
        _ => Some(base.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn rows<'a>(prices: &'a [Option<f64>], labels: &'a [&'a str]) -> Vec<LadderRow<'a>> {
        labels
            .iter()
            .zip(prices)
            .map(|(l, p)| LadderRow {
                label: l,
                price: *p,
            })
            .collect()
    }

    #[test]
    fn bar_scales_in_eighths_and_clamps() {
        assert_eq!(bar(1.0, 4), "████");
        assert_eq!(bar(0.0, 4), "");
        assert_eq!(bar(0.5, 4), "██");
        // 0.94 * 8 cells * 8 = 60.16 eighths → 7 full + 4/8.
        assert_eq!(bar(0.94, 8), "███████▌");
        // Out-of-range and non-finite inputs never overflow the width.
        assert_eq!(bar(2.0, 3), "███");
        assert_eq!(bar(-1.0, 3), "");
        assert_eq!(bar(f64::NAN, 3), "");
        assert_eq!(bar(0.9, 0), "");
        assert!(bar(0.99, 10).chars().count() <= 10);
    }

    #[test]
    fn label_column_flexes_then_truncates() {
        let r = rows(&[Some(0.9), Some(0.1)], &["24–25°C", "≥26°C"]);
        assert_eq!(
            label_width(&r, 80),
            7,
            "longest label wins when there's room"
        );
        // A narrow terminal claws the column back to at most half the width.
        assert_eq!(label_width(&r, 12), 5);

        assert_eq!(truncate("24–25°C", 7), "24–25°C");
        assert_eq!(truncate("100–110°F", 6), "100–1…");
        assert_eq!(truncate("abc", 1), "…");
    }

    #[test]
    fn columns_drop_headroom_then_price_then_bars() {
        // " ◄ obs+fav · headroom 2°" = 24, " ◄ obs+fav" = 10.
        let (long, short) = (24, 10);
        let wide = columns(116, 8, long, short);
        assert!(wide.show_price && wide.show_headroom && wide.bar_w >= BAR_MIN);

        // Narrower: the headroom annotation goes first, bars stay.
        let mid = columns(46, 8, long, short);
        assert!(mid.show_price && !mid.show_headroom && mid.bar_w >= BAR_MIN);

        // Narrower still: the numeric column goes, bars stay.
        let tight = columns(28, 8, long, short);
        assert!(!tight.show_price && tight.bar_w >= BAR_MIN);

        // Too narrow for even a stub bar: labels + numbers only.
        let tiny = columns(14, 8, long, short);
        assert_eq!(tiny.bar_w, 0);
        assert!(!tiny.show_headroom);
        assert_eq!(columns(0, 8, long, short).bar_w, 0);
    }

    #[test]
    fn favored_is_the_priciest_priced_bracket() {
        let r = rows(&[Some(0.10), None, Some(0.94)], &["a", "b", "c"]);
        assert_eq!(favored_index(&r), Some(2));
        let r = rows(&[None, None], &["a", "b"]);
        assert_eq!(favored_index(&r), None);
        assert_eq!(favored_index(&[]), None);
    }

    #[test]
    fn markers_name_both_roles_and_carry_headroom() {
        assert_eq!(marker(false, false, None), None);
        assert_eq!(marker(false, true, Some(2)).unwrap(), " ◄ fav");
        assert_eq!(marker(true, false, None).unwrap(), " ◄ obs");
        assert_eq!(
            marker(true, true, Some(2)).unwrap(),
            " ◄ obs+fav · headroom 2°"
        );
    }

    #[test]
    fn renders_at_every_size_without_panic() {
        let prices = [Some(0.02), Some(0.04), Some(0.94), None, Some(0.01)];
        let labels = ["≤22°C", "23°C", "24–25°C", "26°C", "≥27°C"];
        let r = rows(&prices, &labels);
        for (w, h) in [(90, 10), (40, 6), (30, 5), (12, 3), (4, 2), (1, 1)] {
            let mut t = Terminal::new(TestBackend::new(w.max(1), h.max(1))).unwrap();
            t.draw(|f| render(f, f.area(), &r, Some(2), Some(1)))
                .unwrap_or_else(|e| panic!("render failed at {w}x{h}: {e}"));
            // Zero-sized areas and empty ladders are no-ops, not panics.
            t.draw(|f| {
                render(f, Rect::new(0, 0, 0, 0), &r, Some(2), None);
                render(f, Rect::new(0, 0, f.area().width, 0), &r, None, None);
                render(f, f.area(), &[], Some(0), None);
                // An out-of-range observed index simply highlights nothing.
                render(f, f.area(), &r, Some(99), None);
            })
            .unwrap();
        }
    }
}
