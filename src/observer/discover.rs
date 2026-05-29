//! Auto-discover observed weather markets from the live position list.
//!
//! Polymarket exposes each integer-temperature bucket as its own binary
//! market (one condition_id per bucket). Holding a position on "Shanghai
//! ≤23°C" gives you one `Position` whose `market_question` reads "Will
//! the highest temperature in Shanghai be 23°C or below on May 29?".
//! To classify against a daily max we need every sibling bucket — the
//! ladder for that (city, date) event — not just the one(s) the user
//! holds.
//!
//! Strategy: re-use the Weather tab's existing `(city, date, metric,
//! unit)` grouping over `app.markets`, then keep only groups where the
//! user actually holds ≥1 bucket. Each surviving group becomes one
//! `MarketConfig` whose `buckets` are the sorted integer ladder for that
//! city+date.
//!
//! This is the user-facing path. Manual observer.toml stays as an
//! advanced/override option.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;

use crate::observer::config::MarketConfig;
use crate::observer::state::Bucket;
use crate::types::{Market, Position};
use crate::weather::{lookup_airport, weather_location};

/// One integer-bucket child market within a weather event group.
struct DiscoveredBucket {
    temp_c: i32,
    yes_token: String,
    no_token: Option<String>,
}

struct DiscoveredGroup {
    city: String,
    icao: String,
    date: NaiveDate,
    buckets: Vec<DiscoveredBucket>,
}

/// Walk all markets, build (city, date) groups of high-temp Celsius
/// markets, then filter to those where the user holds ≥1 bucket.
///
/// We're deliberately conservative: only Celsius / high-temperature
/// markets are wired today. Lowest-temperature and °F markets follow
/// the same pattern and can be added trivially — left out to keep this
/// PR focused on the user's reported case (held No positions on
/// `Will the highest temperature in <city> be ... °C`).
pub fn auto_discover_markets(positions: &[Position], markets: &[Market]) -> Vec<MarketConfig> {
    let held_tokens: HashSet<&str> = positions.iter().map(|p| p.token_id.as_str()).collect();

    let groups = build_high_c_groups(markets);
    let mut configs = Vec::new();
    for g in groups {
        let any_held = g.buckets.iter().any(|b| {
            held_tokens.contains(b.yes_token.as_str())
                || b.no_token
                    .as_deref()
                    .is_some_and(|t| held_tokens.contains(t))
        });
        if !any_held {
            continue;
        }
        let Some(airport) = lookup_airport(&g.icao) else {
            tracing::warn!(icao = %g.icao, "auto-discover: unknown ICAO, skipping {}", g.city);
            continue;
        };

        // Build the bucket ladder. The lowest bucket is open-low, the
        // highest is open-high; everything in between is single-degree.
        let mut sorted = g.buckets;
        sorted.sort_by_key(|b| b.temp_c);
        sorted.dedup_by_key(|b| b.temp_c);
        let n = sorted.len();
        let buckets: Vec<Bucket> = sorted
            .into_iter()
            .enumerate()
            .map(|(i, db)| Bucket {
                yes_token_id: db.yes_token,
                no_token_id: db.no_token,
                lower: if i == 0 { None } else { Some(db.temp_c) },
                upper: if i + 1 == n { None } else { Some(db.temp_c) },
            })
            .collect();

        if buckets.is_empty() {
            continue;
        }

        configs.push(MarketConfig {
            condition_id: format!("{}-{}", g.icao, g.date),
            label: format!("{} high · {}", g.city, g.date),
            icao: g.icao,
            latitude: airport.lat,
            longitude: airport.lon,
            timezone: airport.tz.to_string(),
            buckets,
        });
    }
    configs
}

fn build_high_c_groups(markets: &[Market]) -> Vec<DiscoveredGroup> {
    let mut map: HashMap<(String, NaiveDate), DiscoveredGroup> = HashMap::new();
    for m in markets {
        let q = m.question.to_lowercase();
        if !q.contains("highest temperature") || !m.question.contains("°C") {
            continue;
        }
        let Some(loc) = weather_location(m) else {
            continue;
        };
        let Some(date) = crate::weather::resolution_date(m) else {
            continue;
        };
        let Some(temp_c) = parse_temp_c(&m.question) else {
            continue;
        };

        let yes = m
            .outcomes
            .iter()
            .find(|o| o.name.eq_ignore_ascii_case("Yes"))
            .map(|o| o.token_id.clone());
        let no = m
            .outcomes
            .iter()
            .find(|o| o.name.eq_ignore_ascii_case("No"))
            .map(|o| o.token_id.clone());
        let Some(yes_token) = yes else { continue };

        let key = (loc.icao.clone(), date);
        let entry = map.entry(key).or_insert_with(|| DiscoveredGroup {
            city: loc.display.clone(),
            icao: loc.icao.clone(),
            date,
            buckets: Vec::new(),
        });
        entry.buckets.push(DiscoveredBucket {
            temp_c,
            yes_token,
            no_token: no,
        });
    }
    map.into_values().collect()
}

/// Pull the integer °C value out of the question (e.g. "be 24°C on May 29",
/// "be 23°C or below", "be 29°C or higher"). Mirrors the Weather tab's
/// `parse_temp` logic so a future refactor can dedupe.
fn parse_temp_c(question: &str) -> Option<i32> {
    let cut = question.find("°C")?;
    let head = &question[..cut];
    let token: String = head
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '.')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let token = token.trim_matches('-');
    let lo = token.split_once('-').map(|(a, _)| a).unwrap_or(token);
    lo.parse::<f64>().ok().map(|v| v.round() as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MarketStatus, Outcome};

    fn _mkt(question: &str, yes: &str, no: &str) -> Market {
        let outcome = |name: &str, tid: &str| Outcome {
            name: name.into(),
            token_id: tid.into(),
            price: 0.0,
            bid: 0.0,
            ask: 0.0,
            bid_depth: 0.0,
            ask_depth: 0.0,
        };
        Market {
            condition_id: format!("0x{}", yes),
            question: question.to_string(),
            description: None,
            slug: "shanghai-may-29".to_string(),
            group_slug: String::new(),
            status: MarketStatus::Active,
            end_date: None,
            volume: 0.0,
            liquidity: 0.0,
            outcomes: vec![outcome("Yes", yes), outcome("No", no)],
            category: None,
            tags: Vec::new(),
            neg_risk: false,
        }
    }

    #[test]
    fn parse_temp_c_extracts_integer() {
        assert_eq!(parse_temp_c("be 24°C on May 29"), Some(24));
        assert_eq!(parse_temp_c("be 23°C or below"), Some(23));
        assert_eq!(parse_temp_c("be 29°C or higher"), Some(29));
        assert_eq!(parse_temp_c("no temp here"), None);
    }
}
