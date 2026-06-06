//! Auto-discover *all* open temperature markets — both highest- and
//! lowest-temperature °C ladders — for the entry bot.
//!
//! This is the key behavioural difference from the observer's
//! `auto_discover_markets`: the observer only watches markets the user already
//! holds (it's an exit/stop-loss tool), whereas the entry bot wants every open
//! ladder so it can buy into a locked favorite it doesn't hold yet. We also
//! carry each bracket's *real* binary-market `condition_id` (and `neg_risk`)
//! because placing a YES buy and keying idempotency both need the actual
//! market id, not the synthetic group key.

use std::collections::HashMap;

use chrono::NaiveDate;
use chrono_tz::Tz;

use crate::observer::state::Bucket;
use crate::types::{Market, MarketStatus};
use crate::weather::{lookup_airport, resolution_date, weather_location};
use crate::weatherbot::state::{TempMetric, TempUnit};

/// One bracket within a discovered ladder, carrying the real market id.
#[derive(Clone, Debug, PartialEq)]
pub struct WeatherBracket {
    pub bucket: Bucket,
    pub condition_id: String,
    pub neg_risk: bool,
}

/// A discovered (city, date, metric) ladder of open temperature brackets.
#[derive(Clone, Debug)]
pub struct WeatherBotMarket {
    /// `"{icao}-{date}-{H|L}"`.
    pub group_key: String,
    pub city: String,
    pub icao: String,
    pub date: NaiveDate,
    pub metric: TempMetric,
    /// Unit the brackets are expressed in (°C for most cities, °F for US ones).
    pub unit: TempUnit,
    pub tz: Tz,
    /// Ordered ascending; first is open-low, last is open-high.
    pub brackets: Vec<WeatherBracket>,
}

struct RawBracket {
    /// Bracket temperature in the market's native unit.
    temp: i32,
    yes_token: String,
    no_token: Option<String>,
    condition_id: String,
    neg_risk: bool,
}

struct RawGroup {
    city: String,
    icao: String,
    date: NaiveDate,
    metric: TempMetric,
    unit: TempUnit,
    brackets: Vec<RawBracket>,
}

/// Walk every market and build open high/low °C temperature ladders grouped by
/// (icao, date, metric). Unlike the observer, no held-position filter.
pub fn discover_open_temp_markets(markets: &[Market]) -> Vec<WeatherBotMarket> {
    let mut map: HashMap<(String, NaiveDate, TempMetric), RawGroup> = HashMap::new();

    for m in markets {
        if m.status != MarketStatus::Active {
            continue;
        }
        let unit = if m.question.contains("°C") {
            TempUnit::Celsius
        } else if m.question.contains("°F") {
            TempUnit::Fahrenheit
        } else {
            continue;
        };
        let q = m.question.to_lowercase();
        let metric = if q.contains("highest temperature") {
            TempMetric::Highest
        } else if q.contains("lowest temperature") {
            TempMetric::Lowest
        } else {
            continue;
        };
        let Some(loc) = weather_location(m) else {
            continue;
        };
        if loc.icao.is_empty() {
            continue;
        }
        let Some(date) = resolution_date(m) else {
            continue;
        };
        let Some(temp) = parse_temp(&m.question, unit) else {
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

        let key = (loc.icao.clone(), date, metric);
        let entry = map.entry(key).or_insert_with(|| RawGroup {
            city: loc.display.clone(),
            icao: loc.icao.clone(),
            date,
            metric,
            unit,
            brackets: Vec::new(),
        });
        // A city reports one unit; ignore a stray mismatched bracket rather
        // than mixing °C and °F temps in the same ladder.
        if entry.unit != unit {
            continue;
        }
        entry.brackets.push(RawBracket {
            temp,
            yes_token,
            no_token: no,
            condition_id: m.condition_id.clone(),
            neg_risk: m.neg_risk,
        });
    }

    let mut out = Vec::new();
    for g in map.into_values() {
        let Some(airport) = lookup_airport(&g.icao) else {
            tracing::warn!(icao = %g.icao, "weatherbot discover: unknown ICAO, skipping {}", g.city);
            continue;
        };
        let Ok(tz) = airport.tz.parse::<Tz>() else {
            tracing::warn!(icao = %g.icao, tz = airport.tz, "weatherbot discover: bad tz");
            continue;
        };

        let mut sorted = g.brackets;
        sorted.sort_by_key(|b| b.temp);
        sorted.dedup_by_key(|b| b.temp);
        let n = sorted.len();
        if n == 0 {
            continue;
        }
        let brackets: Vec<WeatherBracket> = sorted
            .into_iter()
            .enumerate()
            .map(|(i, rb)| WeatherBracket {
                bucket: Bucket {
                    yes_token_id: rb.yes_token,
                    no_token_id: rb.no_token,
                    lower: if i == 0 { None } else { Some(rb.temp) },
                    upper: if i + 1 == n { None } else { Some(rb.temp) },
                },
                condition_id: rb.condition_id,
                neg_risk: rb.neg_risk,
            })
            .collect();

        let metric_tag = g.metric.short();
        out.push(WeatherBotMarket {
            group_key: format!("{}-{}-{}", g.icao, g.date, metric_tag),
            city: g.city,
            icao: g.icao,
            date: g.date,
            metric: g.metric,
            unit: g.unit,
            tz,
            brackets,
        });
    }
    out
}

/// Pull the integer temperature out of the question in the market's native unit
/// (e.g. "be 24°C on May 29", "be 76°F or higher", "be 23°C or below"). The
/// returned value is in `unit` — no conversion is applied here.
fn parse_temp(question: &str, unit: TempUnit) -> Option<i32> {
    let cut = question.find(unit.symbol())?;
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
    use crate::types::Outcome;

    fn mkt(question: &str, slug: &str, desc: &str, cond: &str, yes: &str, no: &str) -> Market {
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
            condition_id: cond.into(),
            question: question.to_string(),
            description: Some(desc.to_string()),
            slug: slug.to_string(),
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
    fn parse_temp_extracts_integer() {
        let c = TempUnit::Celsius;
        assert_eq!(parse_temp("be 24°C on May 29", c), Some(24));
        assert_eq!(parse_temp("be 23°C or below", c), Some(23));
        assert_eq!(parse_temp("be 29°C or higher", c), Some(29));
        assert_eq!(parse_temp("no temp here", c), None);
        let f = TempUnit::Fahrenheit;
        assert_eq!(parse_temp("be 76°F on June 6", f), Some(76));
        assert_eq!(parse_temp("be 90°F or higher", f), Some(90));
        // Wrong unit symbol → no match.
        assert_eq!(parse_temp("be 24°C on May 29", f), None);
    }

    #[test]
    fn discovers_high_and_low_ladders_unheld() {
        let sh = "https://www.wunderground.com/history/daily/cn/shanghai/ZSPD";
        let tk = "https://www.wunderground.com/history/daily/jp/tokyo/RJTT";
        // Two Shanghai highs and two Tokyo lows — none held by anyone.
        let markets = vec![
            mkt(
                "Will the highest temperature in Shanghai be 24°C on May 29?",
                "highest-temperature-in-shanghai-on-may-29-2026-24c",
                sh,
                "0xh24",
                "yh24",
                "nh24",
            ),
            mkt(
                "Will the highest temperature in Shanghai be 25°C or higher on May 29?",
                "highest-temperature-in-shanghai-on-may-29-2026-25c",
                sh,
                "0xh25",
                "yh25",
                "nh25",
            ),
            mkt(
                "Will the lowest temperature in Tokyo be 12°C or below on May 29?",
                "lowest-temperature-in-tokyo-on-may-29-2026-12c",
                tk,
                "0xl12",
                "yl12",
                "nl12",
            ),
            mkt(
                "Will the lowest temperature in Tokyo be 13°C on May 29?",
                "lowest-temperature-in-tokyo-on-may-29-2026-13c",
                tk,
                "0xl13",
                "yl13",
                "nl13",
            ),
        ];
        let mut got = discover_open_temp_markets(&markets);
        got.sort_by(|a, b| a.group_key.cmp(&b.group_key));
        assert_eq!(got.len(), 2, "one high ladder + one low ladder");

        let high = got
            .iter()
            .find(|g| g.metric == TempMetric::Highest)
            .unwrap();
        assert_eq!(high.city, "Shanghai");
        assert_eq!(high.brackets.len(), 2);
        // First open-low, last open-high.
        assert_eq!(high.brackets[0].bucket.lower, None);
        assert_eq!(high.brackets[0].bucket.upper, Some(24));
        assert_eq!(high.brackets[1].bucket.lower, Some(25));
        assert_eq!(high.brackets[1].bucket.upper, None);
        // Real per-bracket condition ids carried.
        assert_eq!(high.brackets[0].condition_id, "0xh24");
        assert_eq!(high.brackets[1].condition_id, "0xh25");

        let low = got.iter().find(|g| g.metric == TempMetric::Lowest).unwrap();
        assert_eq!(low.city, "Tokyo");
        assert_eq!(low.brackets.len(), 2);
        assert!(low.group_key.ends_with("-L"));
    }

    #[test]
    fn discovers_fahrenheit_ladder() {
        let ny = "https://www.wunderground.com/history/daily/us/ny/new-york-city/KLGA";
        let markets = vec![
            mkt(
                "Will the lowest temperature in New York City be 75°F or below on May 29?",
                "lowest-temperature-in-nyc-on-may-29-2026-75f",
                ny,
                "0xf75",
                "yf75",
                "nf75",
            ),
            mkt(
                "Will the lowest temperature in New York City be 76°F on May 29?",
                "lowest-temperature-in-nyc-on-may-29-2026-76f",
                ny,
                "0xf76",
                "yf76",
                "nf76",
            ),
        ];
        let got = discover_open_temp_markets(&markets);
        assert_eq!(got.len(), 1);
        let g = &got[0];
        assert_eq!(g.unit, TempUnit::Fahrenheit);
        assert_eq!(g.metric, TempMetric::Lowest);
        assert_eq!(g.brackets.len(), 2);
        assert_eq!(g.brackets[0].bucket.upper, Some(75));
        assert_eq!(g.brackets[1].bucket.lower, Some(76));
        // Native-unit label renders °F, not °C.
        assert_eq!(
            crate::weatherbot::state::bracket_label(&g.brackets[1].bucket, g.unit),
            "≥76°F"
        );
    }

    #[test]
    fn skips_closed_and_non_temp_markets() {
        let sh = "https://www.wunderground.com/history/daily/cn/shanghai/ZSPD";
        let mut closed = mkt(
            "Will the highest temperature in Shanghai be 24°C on May 29?",
            "highest-temperature-in-shanghai-on-may-29-2026-24c",
            sh,
            "0xc",
            "y",
            "n",
        );
        closed.status = MarketStatus::Closed;
        let unrelated = mkt(
            "Will it rain in Shanghai on May 29?",
            "rain-in-shanghai-on-may-29-2026",
            sh,
            "0xr",
            "y2",
            "n2",
        );
        let got = discover_open_temp_markets(&[closed, unrelated]);
        assert!(got.is_empty());
    }
}
