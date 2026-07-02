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

use chrono::{DateTime, NaiveDate, Utc};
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
    /// When the market resolves, parsed from Gamma's `endDate`. `None` when
    /// absent/unparseable — the executor then refuses real orders for this
    /// group (its entry window can't be verified) but still paper-trades.
    pub end_date: Option<DateTime<Utc>>,
    /// Ordered ascending; first is open-low, last is open-high.
    pub brackets: Vec<WeatherBracket>,
}

struct RawBracket {
    /// Inclusive lower bound in the market's native unit; `None` = open below.
    lower: Option<i32>,
    /// Inclusive upper bound in the market's native unit; `None` = open above.
    upper: Option<i32>,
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
    end_date: Option<DateTime<Utc>>,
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
        let Some((lower, upper)) = parse_bracket(&m.question, unit) else {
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
            end_date: None,
            brackets: Vec::new(),
        });
        // A city reports one unit; ignore a stray mismatched bracket rather
        // than mixing °C and °F temps in the same ladder.
        if entry.unit != unit {
            continue;
        }
        // All brackets of a ladder resolve together; take the first parseable
        // end date seen for the group.
        if entry.end_date.is_none() {
            entry.end_date = m
                .end_date
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.with_timezone(&Utc));
        }
        entry.brackets.push(RawBracket {
            lower,
            upper,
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
        // Open-below (`lower = None`) sorts first; open-above sorts last by its
        // real lower edge. Each bracket already carries its true bounds parsed
        // from the question, so no positional open-end heuristic is needed.
        sorted.sort_by_key(|b| b.lower.unwrap_or(i32::MIN));
        sorted.dedup_by(|a, b| a.lower == b.lower && a.upper == b.upper);
        if sorted.is_empty() {
            continue;
        }
        let brackets: Vec<WeatherBracket> = sorted
            .into_iter()
            .map(|rb| WeatherBracket {
                bucket: Bucket {
                    yes_token_id: rb.yes_token,
                    no_token_id: rb.no_token,
                    lower: rb.lower,
                    upper: rb.upper,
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
            end_date: g.end_date,
            brackets,
        });
    }
    out
}

/// Parse a bracket's inclusive bounds (in the market's native unit) from its
/// question. Handles the four Polymarket phrasings:
///
/// - `"be 24°C"`            → `(Some(24), Some(24))`  exact single degree
/// - `"be between 84-85°F"` → `(Some(84), Some(85))`  inclusive range
/// - `"be 23°C or below"`   → `(None, Some(23))`      open below
/// - `"be 29°C or higher"`  → `(Some(29), None)`      open above
///
/// Values are in `unit` — no conversion is applied here.
fn parse_bracket(question: &str, unit: TempUnit) -> Option<(Option<i32>, Option<i32>)> {
    let cut = question.find(unit.symbol())?;
    let head = &question[..cut];
    // Numeric token immediately preceding the symbol: "88-89", "24", or "-3".
    let token: String = head
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '.')
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let (lo_str, hi_str) = split_range(&token);
    let lo = lo_str.parse::<f64>().ok().map(|v| v.round() as i32)?;
    let hi = hi_str
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| v.round() as i32);

    let tail = question[cut..].to_lowercase();
    if tail.contains("below") || tail.contains("lower") {
        // "X or below" — X is the upper bound, open below.
        Some((None, Some(lo)))
    } else if tail.contains("higher") || tail.contains("above") {
        // "X or higher" — X is the lower bound, open above.
        Some((Some(lo), None))
    } else if let Some(hi) = hi {
        // "between A-B" — inclusive range.
        Some((Some(lo), Some(hi)))
    } else {
        // Bare "be X" — exact single degree.
        Some((Some(lo), Some(lo)))
    }
}

/// Split a numeric token into its low part and an optional high part. A range
/// like `"84-85"` splits on the inner `-` (the one *following* a digit); a
/// leading `-` is a negative sign, so `"-3"` stays a single value and
/// `"-5--3"` splits into `("-5", "-3")`.
fn split_range(token: &str) -> (&str, Option<&str>) {
    let bytes = token.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'-' && bytes[i - 1].is_ascii_digit() {
            return (&token[..i], Some(&token[i + 1..]));
        }
    }
    (token, None)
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
    fn parse_bracket_handles_all_phrasings() {
        let c = TempUnit::Celsius;
        assert_eq!(
            parse_bracket("be 24°C on May 29", c),
            Some((Some(24), Some(24)))
        );
        assert_eq!(parse_bracket("be 23°C or below", c), Some((None, Some(23))));
        assert_eq!(
            parse_bracket("be 29°C or higher", c),
            Some((Some(29), None))
        );
        assert_eq!(parse_bracket("no temp here", c), None);
        // Negative temperatures keep their sign (no range split on a leading -).
        assert_eq!(
            parse_bracket("be -3°C on Jan 2", c),
            Some((Some(-3), Some(-3)))
        );
        let f = TempUnit::Fahrenheit;
        assert_eq!(
            parse_bracket("be between 84-85°F on June 6", f),
            Some((Some(84), Some(85)))
        );
        assert_eq!(
            parse_bracket("be 90°F or higher", f),
            Some((Some(90), None))
        );
        assert_eq!(parse_bracket("be 75°F or below", f), Some((None, Some(75))));
        // Wrong unit symbol → no match.
        assert_eq!(parse_bracket("be 24°C on May 29", f), None);
    }

    #[test]
    fn split_range_splits_ranges_and_keeps_negatives() {
        assert_eq!(split_range("84-85"), ("84", Some("85")));
        assert_eq!(split_range("24"), ("24", None));
        assert_eq!(split_range("-3"), ("-3", None));
        assert_eq!(split_range("-5--3"), ("-5", Some("-3")));
    }

    #[test]
    fn discovers_high_and_low_ladders_unheld() {
        let sh = "https://www.wunderground.com/history/daily/cn/shanghai/ZSPD";
        let tk = "https://www.wunderground.com/history/daily/jp/tokyo/RJTT";
        // Two Shanghai highs and two Tokyo lows — none held by anyone.
        let markets = vec![
            mkt(
                "Will the highest temperature in Shanghai be 24°C or below on May 29?",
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
                "Will the lowest temperature in Tokyo be 13°C or higher on May 29?",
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
        // US ladders use inclusive *ranges* for interior brackets ("between
        // A-B°F"); both ends must survive parsing or odd-degree observations
        // would fall outside the ladder.
        let markets = vec![
            mkt(
                "Will the highest temperature in New York City be 84°F or below on May 29?",
                "highest-temperature-in-nyc-on-may-29-2026-84f",
                ny,
                "0xf84",
                "yf84",
                "nf84",
            ),
            mkt(
                "Will the highest temperature in New York City be between 85-86°F on May 29?",
                "highest-temperature-in-nyc-on-may-29-2026-85f",
                ny,
                "0xf85",
                "yf85",
                "nf85",
            ),
            mkt(
                "Will the highest temperature in New York City be 87°F or higher on May 29?",
                "highest-temperature-in-nyc-on-may-29-2026-87f",
                ny,
                "0xf87",
                "yf87",
                "nf87",
            ),
        ];
        let got = discover_open_temp_markets(&markets);
        assert_eq!(got.len(), 1);
        let g = &got[0];
        assert_eq!(g.unit, TempUnit::Fahrenheit);
        assert_eq!(g.metric, TempMetric::Highest);
        assert_eq!(g.brackets.len(), 3);
        // Open-below end.
        assert_eq!(g.brackets[0].bucket.lower, None);
        assert_eq!(g.brackets[0].bucket.upper, Some(84));
        // Interior range carries *both* bounds — an 86°F reading still maps here.
        assert_eq!(g.brackets[1].bucket.lower, Some(85));
        assert_eq!(g.brackets[1].bucket.upper, Some(86));
        assert_eq!(
            crate::observer::state::bucket_index_of(
                86,
                &[
                    g.brackets[0].bucket.clone(),
                    g.brackets[1].bucket.clone(),
                    g.brackets[2].bucket.clone(),
                ]
            ),
            Some(1)
        );
        // Open-above end.
        assert_eq!(g.brackets[2].bucket.lower, Some(87));
        assert_eq!(g.brackets[2].bucket.upper, None);
        // Native-unit labels render °F, not °C.
        assert_eq!(
            crate::weatherbot::state::bracket_label(&g.brackets[1].bucket, g.unit),
            "85–86°F"
        );
        assert_eq!(
            crate::weatherbot::state::bracket_label(&g.brackets[2].bucket, g.unit),
            "≥87°F"
        );
    }

    #[test]
    fn carries_group_end_date() {
        let sh = "https://www.wunderground.com/history/daily/cn/shanghai/ZSPD";
        let mut with_date = mkt(
            "Will the highest temperature in Shanghai be 24°C on May 29?",
            "highest-temperature-in-shanghai-on-may-29-2026-24c",
            sh,
            "0xh24",
            "y",
            "n",
        );
        with_date.end_date = Some("2026-05-29T22:00:00Z".into());
        let got = discover_open_temp_markets(&[with_date]);
        assert_eq!(got.len(), 1);
        let end = got[0].end_date.expect("end date parsed");
        assert_eq!(end.to_rfc3339(), "2026-05-29T22:00:00+00:00");

        // Unparseable → None (real orders refused, paper still runs).
        let mut bad = mkt(
            "Will the highest temperature in Shanghai be 25°C on May 29?",
            "highest-temperature-in-shanghai-on-may-29-2026-25c",
            sh,
            "0xh25",
            "y2",
            "n2",
        );
        bad.end_date = Some("not-a-date".into());
        let got = discover_open_temp_markets(&[bad]);
        assert_eq!(got.len(), 1);
        assert!(got[0].end_date.is_none());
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
