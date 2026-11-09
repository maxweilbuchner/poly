//! Extract the location a Polymarket weather market resolves against.
//!
//! Weather markets follow a fixed template: question text names a city, and the
//! description embeds a Wunderground URL like
//! `https://www.wunderground.com/history/daily/it/milan/LIMC` (or
//! `.../us/wa/seatac/KSEA` for US markets, which insert a state segment) whose
//! first segment is the ISO country code and last segment is the ICAO station
//! code the market resolves against.

use chrono::NaiveDate;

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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn extracts_station_from_every_description_format() {
        let cases = [
            // Wunderground history URLs, with and without a US state segment.
            (
                "https://www.wunderground.com/history/daily/it/milan/LIMC.",
                "it",
                "LIMC",
            ),
            (
                "https://www.wunderground.com/history/daily/us/wa/seatac/KSEA.",
                "us",
                "KSEA",
            ),
            (
                "https://www.wunderground.com/history/daily/fi/vantaa/EFHK",
                "fi",
                "EFHK",
            ),
            (
                "https://www.wunderground.com/history/daily/ca/mississauga/CYYZ",
                "ca",
                "CYYZ",
            ),
            (
                "https://www.wunderground.com/history/daily/tr/%C3%A7ubuk/LTAC.",
                "tr",
                "LTAC",
            ),
            // Post-Aug-2026 NOAA timeseries URLs.
            (
                "available here: https://www.weather.gov/wrh/timeseries?site=sbgr\n\nIf NOAA",
                "br",
                "SBGR",
            ),
            (
                "available here: https://www.weather.gov/wrh/timeseries?site=kbkf\n\nMore.",
                "us",
                "KBKF",
            ),
            // Prose-only station names.
            (
                "recorded by NOAA at the Ben Gurion International Airport",
                "il",
                "LLBG",
            ),
            (
                "recorded by NOAA at the Vnukovo International Airport",
                "ru",
                "UUWW",
            ),
            (
                "recorded by NOAA at the Istanbul Airport in degrees",
                "tr",
                "LTFM",
            ),
            (
                "recorded by the Hong Kong Observatory in degrees Celsius",
                "hk",
                "VHHH",
            ),
        ];
        for (desc, country, icao) in cases {
            assert_eq!(
                country_icao_from_desc(desc),
                Some((country.to_string(), icao.to_string())),
                "{desc}"
            );
        }
        assert_eq!(country_icao_from_desc("no station link here"), None);
    }
}
