//! Edge attribution over the trade history — where the mispricing actually
//! lives.
//!
//! Joins the engine ledger and the WeatherBot's always-on paper ledger into
//! one row shape and slices realized performance by city and by entry-price
//! band. The number that matters is **edge**: realized win rate minus the win
//! rate the entry prices implied. A slice can show green PnL purely because
//! 0.98 favorites usually win; only a positive spread over the implied rate
//! says the market was mispriced there. A durable positive spread in one city
//! is the argument for pointing the `cities` allowlist (and the daily risk
//! budget) at it.

use crate::engine::ledger::{EngineTrade, TradeStatus};
use crate::weatherbot::persist::{PaperOutcome, PaperTrade};

/// One trade reduced to what attribution needs, whichever ledger it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributionTrade {
    /// `"engine"` or `"weatherbot"`.
    pub source: &'static str,
    pub city: String,
    pub price: f64,
    /// `Some(won)` once settled; `None` while open.
    pub resolved: Option<bool>,
    /// Realized net PnL (0 while open).
    pub pnl: f64,
}

/// Extract the city from an engine trade label. Labels are
/// `"{city} {H|L} {bracket}"` (or `"… {H|L} NO {bracket}"`), and city names
/// may contain spaces, so everything before the first standalone `H`/`L`
/// marker is the city.
pub fn city_from_label(label: &str) -> Option<String> {
    let tokens: Vec<&str> = label.split_whitespace().collect();
    let marker = tokens.iter().position(|t| *t == "H" || *t == "L")?;
    if marker == 0 {
        return None;
    }
    Some(tokens[..marker].join(" "))
}

pub fn from_engine(trades: &[EngineTrade]) -> Vec<AttributionTrade> {
    trades
        .iter()
        .map(|t| AttributionTrade {
            source: "engine",
            city: city_from_label(&t.label).unwrap_or_else(|| "unknown".into()),
            price: t.price,
            resolved: match t.status {
                TradeStatus::Open => None,
                TradeStatus::Won => Some(true),
                TradeStatus::Lost => Some(false),
            },
            pnl: t.pnl,
        })
        .collect()
}

pub fn from_weatherbot(trades: &[PaperTrade]) -> Vec<AttributionTrade> {
    trades
        .iter()
        .map(|t| AttributionTrade {
            source: "weatherbot",
            city: t.city.clone(),
            price: t.paper_price,
            resolved: match t.outcome {
                PaperOutcome::Open => None,
                PaperOutcome::Won => Some(true),
                PaperOutcome::Lost => Some(false),
            },
            pnl: t.pnl,
        })
        .collect()
}

/// Entry-price bands, chosen around the decision boundaries the strategies
/// actually use: 0.97 is the live floor, 0.85 the historical paper floor.
pub fn price_band(p: f64) -> &'static str {
    if p < 0.70 {
        "< 0.70"
    } else if p < 0.80 {
        "0.70–0.79"
    } else if p < 0.85 {
        "0.80–0.84"
    } else if p < 0.90 {
        "0.85–0.89"
    } else if p < 0.95 {
        "0.90–0.94"
    } else if p < 0.97 {
        "0.95–0.96"
    } else if p <= 0.99 {
        "0.97–0.99"
    } else {
        "> 0.99"
    }
}

/// Aggregated performance of one slice (a city, a price band, …).
#[derive(Debug, Clone, PartialEq)]
pub struct SliceStats {
    pub key: String,
    pub resolved: usize,
    pub wins: usize,
    pub open: usize,
    /// Won / resolved; `None` until something resolves.
    pub win_rate: Option<f64>,
    /// Mean entry price of resolved trades — the win rate the market implied.
    pub implied: Option<f64>,
    /// `win_rate − implied`: positive means the market underpriced the slice.
    pub edge: Option<f64>,
    pub realized: f64,
}

/// Group trades by `key` and aggregate, sorted by realized PnL descending
/// (ties broken by key for stable output).
pub fn slice_by<F>(trades: &[AttributionTrade], key: F) -> Vec<SliceStats>
where
    F: Fn(&AttributionTrade) -> String,
{
    use std::collections::BTreeMap;
    struct Acc {
        resolved: usize,
        wins: usize,
        open: usize,
        price_sum: f64,
        realized: f64,
    }
    let mut groups: BTreeMap<String, Acc> = BTreeMap::new();
    for t in trades {
        let acc = groups.entry(key(t)).or_insert(Acc {
            resolved: 0,
            wins: 0,
            open: 0,
            price_sum: 0.0,
            realized: 0.0,
        });
        match t.resolved {
            Some(won) => {
                acc.resolved += 1;
                if won {
                    acc.wins += 1;
                }
                acc.price_sum += t.price;
                acc.realized += t.pnl;
            }
            None => acc.open += 1,
        }
    }
    let mut out: Vec<SliceStats> = groups
        .into_iter()
        .map(|(key, a)| {
            let win_rate = (a.resolved > 0).then(|| a.wins as f64 / a.resolved as f64);
            let implied = (a.resolved > 0).then(|| a.price_sum / a.resolved as f64);
            SliceStats {
                key,
                resolved: a.resolved,
                wins: a.wins,
                open: a.open,
                win_rate,
                implied,
                edge: win_rate.zip(implied).map(|(w, i)| w - i),
                realized: a.realized,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.realized
            .partial_cmp(&a.realized)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

fn print_slice_table(title: &str, slices: &[SliceStats]) {
    println!("\n{}", title);
    println!(
        "{:<18} {:>9} {:>5} {:>8} {:>8} {:>7} {:>10}",
        "", "resolved", "open", "win%", "implied", "edge", "realized"
    );
    for s in slices {
        println!(
            "{:<18} {:>9} {:>5} {:>8} {:>8} {:>7} {:>10}",
            s.key,
            s.resolved,
            s.open,
            s.win_rate
                .map_or("—".into(), |w| format!("{:.1}%", w * 100.0)),
            s.implied
                .map_or("—".into(), |i| format!("{:.1}%", i * 100.0)),
            s.edge.map_or("—".into(), |e| format!("{:+.1}%", e * 100.0)),
            format!("${:+.2}", s.realized),
        );
    }
}

/// Print the full attribution report over both ledgers.
pub fn print_report(engine: &[EngineTrade], weatherbot: &[PaperTrade]) {
    let mut trades = from_engine(engine);
    trades.extend(from_weatherbot(weatherbot));
    if trades.is_empty() {
        println!("no trades in either ledger yet — run the engine or the WeatherBot first");
        return;
    }
    let resolved = trades.iter().filter(|t| t.resolved.is_some()).count();
    println!(
        "{} trades ({} engine, {} weatherbot paper), {} resolved",
        trades.len(),
        engine.len(),
        weatherbot.len(),
        resolved,
    );
    println!("edge = realized win rate − win rate implied by the entry prices");

    print_slice_table("── by city ──", &slice_by(&trades, |t| t.city.clone()));
    print_slice_table(
        "── by entry price ──",
        &slice_by(&trades, |t| price_band(t.price).to_string()),
    );
    print_slice_table("── by source ──", &slice_by(&trades, |t| t.source.into()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(city: &str, price: f64, resolved: Option<bool>, pnl: f64) -> AttributionTrade {
        AttributionTrade {
            source: "test",
            city: city.into(),
            price,
            resolved,
            pnl,
        }
    }

    #[test]
    fn city_from_label_handles_spaces_and_no_legs() {
        assert_eq!(
            city_from_label("New York City H ≥31°C").as_deref(),
            Some("New York City")
        );
        assert_eq!(city_from_label("Seoul L 12°C").as_deref(), Some("Seoul"));
        assert_eq!(
            city_from_label("Shanghai H NO 27°C").as_deref(),
            Some("Shanghai")
        );
        assert_eq!(city_from_label("H ≥31°C"), None);
        assert_eq!(city_from_label("no marker here"), None);
    }

    #[test]
    fn price_bands_split_at_the_decision_boundaries() {
        assert_eq!(price_band(0.969), "0.95–0.96");
        assert_eq!(price_band(0.97), "0.97–0.99");
        assert_eq!(price_band(0.99), "0.97–0.99");
        assert_eq!(price_band(0.995), "> 0.99");
        assert_eq!(price_band(0.85), "0.85–0.89");
        assert_eq!(price_band(0.849), "0.80–0.84");
        assert_eq!(price_band(0.5), "< 0.70");
    }

    #[test]
    fn slices_report_edge_against_the_implied_rate() {
        // Two cities: one wins exactly as often as priced (zero edge), one
        // beats its prices.
        let trades = vec![
            // Fairville: 1 win, 1 loss at 0.50 — implied 50%, realized 50%.
            t("Fairville", 0.50, Some(true), 2.5),
            t("Fairville", 0.50, Some(false), -2.5),
            // Edgetown: 2 wins at 0.80 — implied 80%, realized 100%.
            t("Edgetown", 0.80, Some(true), 1.0),
            t("Edgetown", 0.80, Some(true), 1.0),
            // An open trade counts nowhere but the open column.
            t("Edgetown", 0.90, None, 0.0),
        ];
        let slices = slice_by(&trades, |t| t.city.clone());
        // Sorted by realized: Edgetown ($2) then Fairville ($0).
        assert_eq!(slices[0].key, "Edgetown");
        assert_eq!(slices[0].resolved, 2);
        assert_eq!(slices[0].open, 1);
        assert!((slices[0].win_rate.unwrap() - 1.0).abs() < 1e-9);
        assert!((slices[0].implied.unwrap() - 0.80).abs() < 1e-9);
        assert!((slices[0].edge.unwrap() - 0.20).abs() < 1e-9);
        assert_eq!(slices[1].key, "Fairville");
        assert!((slices[1].edge.unwrap() - 0.0).abs() < 1e-9);
        assert!((slices[1].realized - 0.0).abs() < 1e-9);
    }

    #[test]
    fn empty_ledgers_produce_no_slices() {
        assert!(slice_by(&[], |t| t.city.clone()).is_empty());
    }
}
