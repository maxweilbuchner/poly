//! Extract the location a Polymarket weather market resolves against.
//!
//! Weather markets follow a fixed template: question text names a city, and the
//! description embeds a Wunderground URL like
//! `https://www.wunderground.com/history/daily/it/milan/LIMC` (or
//! `.../us/wa/seatac/KSEA` for US markets, which insert a state segment) whose
//! first segment is the ISO country code and last segment is the ICAO station
//! code the market resolves against.
//!
//! The helper combines both sources: question gives a clean display name
//! ("Seattle"), URL gives the canonical `(country, icao)` pair.

use chrono::NaiveDate;

use crate::types::Market;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeatherLocation {
    /// Human-readable city for display, sourced from the question.
    pub display: String,
    /// ISO-3166-1 alpha-2 country code, lowercased. Empty if URL unavailable.
    pub country: String,
    /// ICAO station code, uppercased (e.g. "KSEA"). Empty if URL unavailable.
    pub icao: String,
}

pub fn weather_location(market: &Market) -> Option<WeatherLocation> {
    let display = display_from_question(&market.question)?;
    let (country, icao) = market
        .description
        .as_deref()
        .and_then(country_icao_from_desc)
        .unwrap_or_default();
    Some(WeatherLocation {
        display,
        country,
        icao,
    })
}

fn country_icao_from_desc(desc: &str) -> Option<(String, String)> {
    country_icao_from_url(desc)
        .or_else(|| country_icao_from_noaa_url(desc))
        .or_else(|| country_icao_from_prose(desc))
}

fn country_icao_from_url(desc: &str) -> Option<(String, String)> {
    const NEEDLE: &str = "wunderground.com/history/daily/";
    let start = desc.find(NEEDLE)? + NEEDLE.len();
    let tail = &desc[start..];
    // Accept `-`, `/`, alphanumerics, and `%` (URL-encoded city slugs like
    // `tr/%C3%A7ubuk/LTAC` for Ankara).
    let end = tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '/' || c == '%'))
        .unwrap_or(tail.len());
    let segments: Vec<&str> = tail[..end].split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 3 {
        return None;
    }
    let country = segments[0];
    let icao = *segments.last().unwrap();

    if country.len() != 2 || !country.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    if !(3..=4).contains(&icao.len())
        || !icao
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return None;
    }
    Some((country.to_string(), icao.to_string()))
}

/// Since ~Aug 2026 descriptions cite the NOAA timeseries page instead of
/// Wunderground: `https://www.weather.gov/wrh/timeseries?site=kbkf`. The site
/// parameter is the ICAO station code, usually lowercased. NOAA URLs carry no
/// country segment, so it's derived from the ICAO prefix.
fn country_icao_from_noaa_url(desc: &str) -> Option<(String, String)> {
    const NEEDLE: &str = "weather.gov/wrh/timeseries?site=";
    let start = desc.find(NEEDLE)? + NEEDLE.len();
    let tail = &desc[start..];
    let end = tail
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(tail.len());
    let icao = tail[..end].to_ascii_uppercase();
    if !(3..=4).contains(&icao.len()) {
        return None;
    }
    Some((country_from_icao(&icao).to_string(), icao))
}

/// ISO country code from the standardized ICAO prefix. Covers the prefixes of
/// every station in `airports.rs`; unknown prefixes render as an empty country,
/// which the display sites tolerate.
fn country_from_icao(icao: &str) -> &'static str {
    let two = icao.get(..2).unwrap_or("");
    match two {
        "DN" => "ng",
        "ED" => "de",
        "EF" => "fi",
        "EG" => "gb",
        "EH" => "nl",
        "EP" => "pl",
        "FA" => "za",
        "LE" => "es",
        "LF" => "fr",
        "LI" => "it",
        "LL" => "il",
        "LT" => "tr",
        "MM" => "mx",
        "MP" => "pa",
        "NZ" => "nz",
        "OE" => "sa",
        "OP" => "pk",
        "RC" => "tw",
        "RJ" => "jp",
        "RK" => "kr",
        "RP" => "ph",
        "SA" => "ar",
        "SB" => "br",
        "VH" => "hk",
        "VI" | "VA" | "VE" | "VO" => "in",
        "WI" => "id",
        "WM" => "my",
        "WS" => "sg",
        _ => match icao.get(..1).unwrap_or("") {
            "K" => "us",
            "C" => "ca",
            "U" => "ru",
            "Z" => "cn",
            _ => "",
        },
    }
}

/// Some weather markets resolve via NOAA / Hong Kong Observatory rather than
/// Wunderground, so the description names the airport in prose without a URL.
/// Match the small known set explicitly.
fn country_icao_from_prose(desc: &str) -> Option<(String, String)> {
    const PROSE: &[(&str, &str, &str)] = &[
        ("Ben Gurion", "il", "LLBG"),
        ("Vnukovo", "ru", "UUWW"),
        ("Istanbul Airport", "tr", "LTFM"),
        // HKO sits in Tsim Sha Tsui; VHHH (HK Intl) is in the same Open-Meteo
        // grid cell and gives a usable forecast for the temperature reading.
        ("Hong Kong Observatory", "hk", "VHHH"),
    ];
    PROSE.iter().find_map(|(needle, country, icao)| {
        desc.contains(needle)
            .then(|| ((*country).to_string(), (*icao).to_string()))
    })
}

/// Resolution date for a weather market.
///
/// Slugs encode the date deterministically:
/// `highest-temperature-in-milan-on-may-1-2026-16c` → `2026-05-01`.
/// Falls back to the date portion of `end_date` (UTC) when the slug doesn't
/// match — accurate to within a day, which is fine for the D+0..D+2 window
/// check and avoids parsing failures on novel slug formats.
pub fn resolution_date(market: &Market) -> Option<NaiveDate> {
    if let Some(d) = date_from_slug(&market.slug) {
        return Some(d);
    }
    market
        .end_date
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.date_naive())
}

/// Compute the *true* expiry of a weather market — the end of the local
/// calendar day at the resolving airport, expressed as an RFC3339 UTC string.
///
/// Polymarket sets `end_date` to a static noon-UTC placeholder of the question's
/// calendar date, regardless of city. The actual resolution rule (per the
/// market description) is "highest/lowest temperature recorded for all times on
/// this day at the [airport]" — i.e. the entire local calendar day. That can
/// be 19h later than the placeholder for US-West markets, or 3h later for East
/// Asia. We override `end_date` to the truthful value so countdowns, sort, and
/// DB snapshots all use the right time.
///
/// Returns `None` for non-weather markets, or weather markets whose airport /
/// date can't be parsed — callers should fall back to the original `end_date`.
pub fn weather_end_date_override(
    question: &str,
    slug: &str,
    description: Option<&str>,
) -> Option<String> {
    let lower = question.to_lowercase();
    if !(lower.contains("highest temperature in ") || lower.contains("lowest temperature in ")) {
        return None;
    }
    let date = date_from_slug(slug)?;
    let (_country, icao) = description.and_then(country_icao_from_desc)?;
    let ap = crate::weather::lookup_airport(&icao)?;
    let tz: chrono_tz::Tz = ap.tz.parse().ok()?;
    // Local end-of-day = next-day 00:00 in airport tz.
    let next_day = date.succ_opt()?;
    let local_midnight = next_day.and_hms_opt(0, 0, 0)?;
    use chrono::TimeZone;
    let local_dt = match tz.from_local_datetime(&local_midnight) {
        chrono::offset::LocalResult::Single(dt) => dt,
        chrono::offset::LocalResult::Ambiguous(a, _) => a,
        chrono::offset::LocalResult::None => return None,
    };
    let utc_dt = local_dt.with_timezone(&chrono::Utc);
    Some(utc_dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

fn date_from_slug(slug: &str) -> Option<NaiveDate> {
    let key = "-on-";
    let idx = slug.find(key)?;
    let tail = &slug[idx + key.len()..];
    // tail = "may-1-2026-16c"
    let mut parts = tail.split('-');
    let month = parts.next()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let year: i32 = parts.next()?.parse().ok()?;
    let month_n = month_from_name(month)?;
    NaiveDate::from_ymd_opt(year, month_n, day)
}

fn month_from_name(name: &str) -> Option<u32> {
    match name {
        "january" | "jan" => Some(1),
        "february" | "feb" => Some(2),
        "march" | "mar" => Some(3),
        "april" | "apr" => Some(4),
        "may" => Some(5),
        "june" | "jun" => Some(6),
        "july" | "jul" => Some(7),
        "august" | "aug" => Some(8),
        "september" | "sep" | "sept" => Some(9),
        "october" | "oct" => Some(10),
        "november" | "nov" => Some(11),
        "december" | "dec" => Some(12),
        _ => None,
    }
}

fn display_from_question(question: &str) -> Option<String> {
    let lower = question.to_lowercase();
    let (idx, klen) = ["highest temperature in ", "lowest temperature in "]
        .iter()
        .find_map(|k| lower.find(k).map(|i| (i, k.len())))?;
    let after = &question[idx + klen..];
    // Template: "... in <City> be <range> on <date>?". Stop at " be ".
    let end = after.to_lowercase().find(" be ").unwrap_or(after.len());
    let display = after[..end].trim().to_string();
    if display.is_empty() {
        None
    } else {
        Some(display)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Market, MarketStatus};

    fn mk(question: &str, description: Option<&str>) -> Market {
        Market {
            condition_id: String::new(),
            question: question.to_string(),
            description: description.map(str::to_string),
            slug: String::new(),
            group_slug: String::new(),
            status: MarketStatus::Active,
            end_date: None,
            volume: 0.0,
            liquidity: 0.0,
            outcomes: vec![],
            category: None,
            tags: vec![],
            neg_risk: false,
        }
    }

    #[test]
    fn weather_end_date_override_milan_celsius() {
        // Milan tz Europe/Rome — UTC+2 in May (DST). Local end-of-day for May 1
        // = May 2 00:00 local = May 1 22:00 UTC.
        let got = weather_end_date_override(
            "Will the highest temperature in Milan be 16°C on May 1?",
            "highest-temperature-in-milan-on-may-1-2026-16c",
            Some("Resolution source: https://www.wunderground.com/history/daily/it/milan/LIMC."),
        );
        assert_eq!(got.as_deref(), Some("2026-05-01T22:00:00Z"));
    }

    #[test]
    fn weather_end_date_override_seattle_fahrenheit() {
        // Seattle tz America/Los_Angeles — UTC-7 in April (PDT). Local end-of-day
        // for April 29 = April 30 00:00 local = April 30 07:00 UTC.
        let got = weather_end_date_override(
            "Will the highest temperature in Seattle be between 70-71°F on April 29?",
            "highest-temperature-in-seattle-on-april-29-2026-70-71f",
            Some(
                "Resolution source: https://www.wunderground.com/history/daily/us/wa/seatac/KSEA.",
            ),
        );
        assert_eq!(got.as_deref(), Some("2026-04-30T07:00:00Z"));
    }

    #[test]
    fn weather_end_date_override_returns_none_for_non_weather() {
        assert!(weather_end_date_override("Will Bitcoin hit $100k?", "btc-100k", None).is_none());
    }

    #[test]
    fn extracts_milan() {
        let m = mk(
            "Will the highest temperature in Milan be 16°C on May 1?",
            Some("...available here: https://www.wunderground.com/history/daily/it/milan/LIMC.\n\nMore."),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Milan".into(),
                country: "it".into(),
                icao: "LIMC".into(),
            })
        );
    }

    #[test]
    fn extracts_seattle_with_state_segment() {
        let m = mk(
            "Will the highest temperature in Seattle be between 70-71°F on April 29?",
            Some("https://www.wunderground.com/history/daily/us/wa/seatac/KSEA."),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Seattle".into(),
                country: "us".into(),
                icao: "KSEA".into(),
            })
        );
    }

    #[test]
    fn extracts_helsinki() {
        let m = mk(
            "Will the highest temperature in Helsinki be 17°C on April 30?",
            Some("https://www.wunderground.com/history/daily/fi/vantaa/EFHK"),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Helsinki".into(),
                country: "fi".into(),
                icao: "EFHK".into(),
            })
        );
    }

    #[test]
    fn extracts_toronto() {
        let m = mk(
            "Will the highest temperature in Toronto be 15°C on April 30?",
            Some("https://www.wunderground.com/history/daily/ca/mississauga/CYYZ"),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Toronto".into(),
                country: "ca".into(),
                icao: "CYYZ".into(),
            })
        );
    }

    #[test]
    fn extracts_miami_lowest_temperature() {
        let m = mk(
            "Will the lowest temperature in Miami be between 72-73°F on April 28?",
            Some("https://www.wunderground.com/history/daily/us/fl/miami/KMIA"),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Miami".into(),
                country: "us".into(),
                icao: "KMIA".into(),
            })
        );
    }

    #[test]
    fn extracts_sao_paulo_via_noaa_timeseries_url() {
        // Post-Aug-2026 description format: NOAA timeseries URL, no Wunderground.
        let m = mk(
            "Will the lowest temperature in Sao Paulo be 14°C on September 2?",
            Some(
                "...the lowest reading under the \"Temp\" column for all times on this day, \
                 available here: https://www.weather.gov/wrh/timeseries?site=sbgr\n\nIf NOAA \
                 data for the observation date is unavailable, the Weather Underground Daily \
                 Observations table will be used as the resolution source.",
            ),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Sao Paulo".into(),
                country: "br".into(),
                icao: "SBGR".into(),
            })
        );
    }

    #[test]
    fn extracts_denver_buckley_via_noaa_timeseries_url() {
        let m = mk(
            "Will the lowest temperature in Denver be between 68-69°F on September 3?",
            Some("...available here: https://www.weather.gov/wrh/timeseries?site=kbkf\n\nMore."),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Denver".into(),
                country: "us".into(),
                icao: "KBKF".into(),
            })
        );
    }

    #[test]
    fn weather_end_date_override_works_with_noaa_url() {
        // São Paulo is UTC-3: local end-of-day Sep 2 = Sep 3 00:00 -03 = 03:00Z.
        let got = weather_end_date_override(
            "Will the lowest temperature in Sao Paulo be 14°C on September 2?",
            "lowest-temperature-in-sao-paulo-on-september-2-2026-14c",
            Some("available here: https://www.weather.gov/wrh/timeseries?site=sbgr"),
        );
        assert_eq!(got.as_deref(), Some("2026-09-03T03:00:00Z"));
    }

    #[test]
    fn falls_back_when_url_missing() {
        let m = mk(
            "Will the highest temperature in Tokyo be 22°C on May 2?",
            Some("Description without a wunderground link."),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Tokyo".into(),
                country: String::new(),
                icao: String::new(),
            })
        );
    }

    #[test]
    fn falls_back_when_description_none() {
        let m = mk(
            "Will the highest temperature in Berlin be 18°C on May 3?",
            None,
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Berlin".into(),
                country: String::new(),
                icao: String::new(),
            })
        );
    }

    #[test]
    fn returns_none_for_non_weather_market() {
        let m = mk("Will Trump win the 2028 election?", None);
        assert_eq!(weather_location(&m), None);
    }

    #[test]
    fn extracts_ankara_with_url_encoded_city() {
        let m = mk(
            "Will the highest temperature in Ankara be 12°C on May 1?",
            Some("https://www.wunderground.com/history/daily/tr/%C3%A7ubuk/LTAC."),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Ankara".into(),
                country: "tr".into(),
                icao: "LTAC".into(),
            })
        );
    }

    #[test]
    fn extracts_tel_aviv_via_noaa_prose() {
        let m = mk(
            "Will the highest temperature in Tel Aviv be 18°C or below on May 1?",
            Some("...recorded by NOAA at the Ben Gurion International Airport in degrees..."),
        );
        assert_eq!(
            weather_location(&m),
            Some(WeatherLocation {
                display: "Tel Aviv".into(),
                country: "il".into(),
                icao: "LLBG".into(),
            })
        );
    }

    #[test]
    fn extracts_moscow_via_noaa_prose() {
        let m = mk(
            "Will the highest temperature in Moscow be 4°C or below on May 1?",
            Some("...recorded by NOAA at the Vnukovo International Airport..."),
        );
        let loc = weather_location(&m).unwrap();
        assert_eq!(loc.country, "ru");
        assert_eq!(loc.icao, "UUWW");
    }

    #[test]
    fn extracts_istanbul_via_noaa_prose() {
        let m = mk(
            "Will the highest temperature in Istanbul be 7°C or below on May 1?",
            Some("...recorded by NOAA at the Istanbul Airport in degrees..."),
        );
        let loc = weather_location(&m).unwrap();
        assert_eq!(loc.icao, "LTFM");
    }

    #[test]
    fn resolution_date_from_slug() {
        let m = Market {
            slug: "highest-temperature-in-milan-on-may-1-2026-16c".into(),
            ..mk(
                "Will the highest temperature in Milan be 16°C on May 1?",
                None,
            )
        };
        assert_eq!(
            resolution_date(&m),
            Some(NaiveDate::from_ymd_opt(2026, 5, 1).unwrap())
        );
    }

    #[test]
    fn resolution_date_falls_back_to_end_date() {
        let m = Market {
            slug: "totally-unparseable".into(),
            end_date: Some("2026-04-30T23:59:00Z".into()),
            ..mk(
                "Will the highest temperature in X be 1°C on April 30?",
                None,
            )
        };
        assert_eq!(
            resolution_date(&m),
            Some(NaiveDate::from_ymd_opt(2026, 4, 30).unwrap())
        );
    }

    #[test]
    fn extracts_hong_kong_via_observatory_prose() {
        let m = mk(
            "Will the lowest temperature in Hong Kong be 13°C or below on April 30?",
            Some("...recorded by the Hong Kong Observatory in degrees Celsius..."),
        );
        let loc = weather_location(&m).unwrap();
        assert_eq!(loc.country, "hk");
        assert_eq!(loc.icao, "VHHH");
    }
}
