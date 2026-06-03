//! METAR parser + NOAA fetch.
//!
//! Pulls the report timestamp and the whole-°C main temp group out of a raw
//! METAR/SPECI string. Resolution uses the whole-degree main group (not the
//! precise T-group in remarks) because Wunderground's daily high — the
//! practical source of truth for Polymarket resolution — is the integer
//! round-trip of the main group.
//!
//! Also exposes the data-quality guard from spec §9: a single observation
//! that is physically implausible (outside an absolute sanity band, a jump
//! > 4 °C from prior, or > 4 °C above forecast) must never trigger a sell.

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};

/// A single parsed observation.
#[derive(Clone, Debug, PartialEq)]
pub struct MetarObservation {
    pub station: String,
    pub observed_at: DateTime<Utc>,
    /// Whole °C from the main `TT/DD` group. `None` if the group is missing
    /// or unparseable (e.g. `/////`). Resolution always rounds to integer.
    pub temp_c: Option<i32>,
    /// Optional 0.1 °C precision from the remarks `T-group`, when present.
    /// Logged for cross-checking; never used as the resolution value.
    pub temp_c_precise: Option<f64>,
    pub raw: String,
}

/// Parse one raw METAR/SPECI line. `reference_now` is needed because METAR
/// timestamps are `DDHHMMZ` (no month or year) — we pick the most recent
/// matching DDHHMM not in the future.
pub fn parse_metar(raw: &str, reference_now: DateTime<Utc>) -> Option<MetarObservation> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Strip leading "METAR " or "SPECI " marker if present — both are just
    // observations and we treat them identically.
    let body = trimmed
        .strip_prefix("METAR ")
        .or_else(|| trimmed.strip_prefix("SPECI "))
        .unwrap_or(trimmed);

    let mut tokens = body.split_ascii_whitespace();

    // First token: ICAO station identifier (4 uppercase letters).
    let station = tokens.next()?;
    if station.len() != 4 || !station.chars().all(|c| c.is_ascii_uppercase()) {
        return None;
    }

    // Walk remaining tokens. We need:
    //  - DDHHMMZ timestamp
    //  - TT/DD or M..../.... temp group
    //  - optional T<sign><3-digit>.<3-digit> remarks precision group
    let mut observed_at: Option<DateTime<Utc>> = None;
    let mut temp_c: Option<i32> = None;
    let mut temp_c_precise: Option<f64> = None;
    let mut in_remarks = false;

    for tok in tokens {
        if tok == "RMK" {
            in_remarks = true;
            continue;
        }
        if observed_at.is_none()
            && tok.len() == 7
            && tok.ends_with('Z')
            && tok[..6].chars().all(|c| c.is_ascii_digit())
        {
            observed_at = parse_ddhhmmz(tok, reference_now);
            continue;
        }
        if !in_remarks && temp_c.is_none() && is_temp_group(tok) {
            temp_c = parse_temp_group(tok);
            continue;
        }
        if in_remarks && temp_c_precise.is_none() && is_t_group(tok) {
            temp_c_precise = parse_t_group(tok);
        }
    }

    Some(MetarObservation {
        station: station.to_string(),
        observed_at: observed_at?,
        temp_c,
        temp_c_precise,
        raw: raw.to_string(),
    })
}

fn parse_ddhhmmz(tok: &str, reference_now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let day: u32 = tok[0..2].parse().ok()?;
    let hour: u32 = tok[2..4].parse().ok()?;
    let minute: u32 = tok[4..6].parse().ok()?;
    if hour > 23 || minute > 59 || day == 0 || day > 31 {
        return None;
    }
    // METAR timestamps are DDHHMM — try the current month first, fall back
    // to the previous month if that puts the reading in the future (e.g.
    // a `31` early on the 1st of a new month).
    let (y, m) = (reference_now.year(), reference_now.month());
    let candidate = try_date(y, m, day, hour, minute);
    if let Some(dt) = candidate {
        if dt <= reference_now {
            return Some(dt);
        }
    }
    // Fall back to previous month.
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    try_date(py, pm, day, hour, minute)
}

fn try_date(y: i32, m: u32, day: u32, hour: u32, minute: u32) -> Option<DateTime<Utc>> {
    let nd = NaiveDate::from_ymd_opt(y, m, day)?;
    let ndt = nd.and_hms_opt(hour, minute, 0)?;
    Some(Utc.from_utc_datetime(&ndt))
}

/// `TT/DD` or `MTT/MDD` etc. Reject `/////` and other garbled groups by
/// requiring the temp half to be digit-only (after stripping an optional `M`).
fn is_temp_group(tok: &str) -> bool {
    let Some((t, d)) = tok.split_once('/') else {
        return false;
    };
    let t = t.strip_prefix('M').unwrap_or(t);
    let d = d.strip_prefix('M').unwrap_or(d);
    !t.is_empty()
        && !d.is_empty()
        && t.chars().all(|c| c.is_ascii_digit())
        && d.chars().all(|c| c.is_ascii_digit())
}

fn parse_temp_group(tok: &str) -> Option<i32> {
    let (t, _d) = tok.split_once('/')?;
    if let Some(rest) = t.strip_prefix('M') {
        rest.parse::<i32>().ok().map(|v| -v)
    } else {
        t.parse::<i32>().ok()
    }
}

/// Remarks precise temp group: `T<sign><3-digit-air>.<3-digit-dew>` style —
/// in practice `Tabcdefgh` where `a` is sign (0=+, 1=−), `bcd` is air temp
/// in tenths of °C, `e` is sign, `fgh` is dew point. E.g. `T02670144` =
/// +26.7 °C / +14.4 °C.
fn is_t_group(tok: &str) -> bool {
    tok.len() == 9 && tok.starts_with('T') && tok[1..].chars().all(|c| c.is_ascii_digit())
}

fn parse_t_group(tok: &str) -> Option<f64> {
    if !is_t_group(tok) {
        return None;
    }
    let sign = if &tok[1..2] == "0" { 1.0 } else { -1.0 };
    let tenths: f64 = tok[2..5].parse().ok()?;
    Some(sign * tenths / 10.0)
}

/// Data-quality guard (spec §9): is a single reading physically implausible
/// enough that the executor must refuse to act on it?
///
/// Returns `Some(reason)` to reject, `None` to accept. Rejected readings are
/// surfaced as manual-review alerts, not silently dropped.
pub fn is_implausible(
    prev_max: Option<i32>,
    this_temp_c: i32,
    forecast_high: Option<f64>,
) -> Option<&'static str> {
    // Absolute physical sanity band, enforced unconditionally. The relative
    // guards below only fire once there's a prior banked max or a forecast to
    // compare against — but the *first* reading of the day has neither (the
    // forecast task populates on a 15 min cadence and may still be empty at a
    // fresh start), so a garbled spike as that first reading would otherwise
    // set the daily max unguarded and persist (every later reading is "below"
    // it), driving a spurious HardKill. No inhabited weather station resolving
    // a Polymarket market reports outside this range.
    if !(-90..=60).contains(&this_temp_c) {
        return Some("reading outside physical range (-90..60 °C)");
    }
    if let Some(fh) = forecast_high {
        if (this_temp_c as f64) > fh + 4.0 {
            return Some("reading > forecast high + 4°C");
        }
    }
    if let Some(p) = prev_max {
        // The daily max can only rise or stay flat — so a single reading
        // *below* the prior banked max is fine (it just doesn't update the
        // max). What's implausible is a *jump up* of more than 4 °C.
        if this_temp_c > p && (this_temp_c - p) > 4 {
            return Some("jump > 4°C above prior banked max");
        }
    }
    None
}

/// NOAA Aviation Weather METAR endpoint. Exposed so tests can override.
pub const DEFAULT_METAR_BASE_URL: &str = "https://aviationweather.gov/api/data/metar";

/// Pull the latest ~24 h of raw METAR/SPECI lines for one ICAO from NOAA's
/// public Aviation Weather endpoint. The caller is responsible for parsing
/// each line into a `MetarObservation` and deduping by `observed_at`.
///
/// We take a `reqwest::Client` rather than borrowing the app's `PolyClient`
/// HTTP plumbing — METAR fetches share neither host, auth, nor throttling
/// budget with the CLOB, and a wedged Polymarket request must never delay a
/// weather poll (and vice versa).
pub async fn fetch_metars_raw(client: &reqwest::Client, icao: &str) -> Result<Vec<String>, String> {
    fetch_metars_raw_from(client, DEFAULT_METAR_BASE_URL, icao).await
}

pub async fn fetch_metars_raw_from(
    client: &reqwest::Client,
    base_url: &str,
    icao: &str,
) -> Result<Vec<String>, String> {
    let url = format!("{}?ids={}&format=raw&hours=24", base_url, icao);
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("METAR fetch network error: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("METAR fetch HTTP {}", resp.status()));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("METAR fetch body error: {}", e))?;
    Ok(body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// Convenience: fetch + parse, returning fully parsed observations newest-
/// first by `observed_at`. Unparseable lines are dropped (and logged via
/// `tracing` so the operator can spot a feed reshape).
pub async fn fetch_observations(
    client: &reqwest::Client,
    icao: &str,
    reference_now: DateTime<Utc>,
) -> Result<Vec<MetarObservation>, String> {
    let raw = fetch_metars_raw(client, icao).await?;
    let mut out: Vec<MetarObservation> = raw
        .iter()
        .filter_map(|line| {
            let parsed = parse_metar(line, reference_now);
            if parsed.is_none() {
                tracing::debug!(icao = icao, line = %line, "unparseable METAR line");
            }
            parsed
        })
        .collect();
    out.sort_by_key(|o| std::cmp::Reverse(o.observed_at));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Timelike;

    fn ref_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 5, 29, 18, 0, 0).unwrap()
    }

    #[test]
    fn parses_simple_metar() {
        let raw = "KSFO 291520Z 28015KT 10SM FEW040 27/14 A2992 RMK AO2 SLP132 T02670144";
        let o = parse_metar(raw, ref_now()).unwrap();
        assert_eq!(o.station, "KSFO");
        assert_eq!(o.temp_c, Some(27));
        assert!((o.temp_c_precise.unwrap() - 26.7).abs() < 0.001);
        assert_eq!(o.observed_at.day(), 29);
        assert_eq!(o.observed_at.hour(), 15);
    }

    #[test]
    fn parses_negative_temps() {
        let raw = "BIRK 291520Z 12010KT 10SM SCT025 M03/M05 Q1002";
        let o = parse_metar(raw, ref_now()).unwrap();
        assert_eq!(o.temp_c, Some(-3));
    }

    #[test]
    fn missing_temp_group_returns_none_temp() {
        // No TT/DD group, just other tokens.
        let raw = "KSFO 291520Z 28015KT 10SM FEW040 A2992";
        let o = parse_metar(raw, ref_now()).unwrap();
        assert_eq!(o.temp_c, None);
    }

    #[test]
    fn garbled_temp_group_rejected() {
        let raw = "KSFO 291520Z 28015KT 10SM ///// A2992";
        let o = parse_metar(raw, ref_now()).unwrap();
        assert_eq!(o.temp_c, None);
    }

    #[test]
    fn speci_treated_like_metar() {
        let raw = "SPECI KSFO 291545Z 28020KT 10SM FEW040 28/14 A2991";
        let o = parse_metar(raw, ref_now()).unwrap();
        assert_eq!(o.temp_c, Some(28));
        assert_eq!(o.observed_at.minute(), 45);
    }

    #[test]
    fn t_group_does_not_override_main() {
        // T group says 27.5 — the main group `27` is still authoritative.
        let raw = "KSFO 291520Z 28015KT 10SM FEW040 27/14 RMK T02750144";
        let o = parse_metar(raw, ref_now()).unwrap();
        assert_eq!(o.temp_c, Some(27)); // not 28
        assert!((o.temp_c_precise.unwrap() - 27.5).abs() < 0.001);
    }

    #[test]
    fn ddhhmmz_wraps_to_previous_month_when_in_future() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 2, 0, 0).unwrap();
        // Day 31 at 22:00 on June 1st means May 31 22:00 UTC, not the future.
        let raw = "KSFO 312200Z 28015KT 10SM FEW040 27/14 A2992";
        let o = parse_metar(raw, now).unwrap();
        assert_eq!(o.observed_at.month(), 5);
        assert_eq!(o.observed_at.day(), 31);
    }

    #[tokio::test]
    async fn fetch_and_parse_against_mock_server() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        // Two METARs newest-first, separated by a SPECI in the middle.
        let body = "KSFO 291520Z 28015KT 10SM FEW040 27/14 A2992 RMK AO2 T02670144\n\
                    SPECI KSFO 291545Z 28020KT 10SM FEW040 28/14 A2991\n\
                    KSFO 291420Z 28010KT 10SM FEW040 26/14 A2993\n";
        Mock::given(method("GET"))
            .and(path("/metar"))
            .and(query_param("ids", "KSFO"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let base = format!("{}/metar", server.uri());
        let raw = fetch_metars_raw_from(&http, &base, "KSFO").await.unwrap();
        assert_eq!(raw.len(), 3);

        // Confirm full parse round-trip + sort-newest-first.
        let now = Utc.with_ymd_and_hms(2026, 5, 29, 18, 0, 0).unwrap();
        let mut obs: Vec<_> = raw
            .iter()
            .filter_map(|line| parse_metar(line, now))
            .collect();
        obs.sort_by_key(|o| std::cmp::Reverse(o.observed_at));
        assert_eq!(obs.len(), 3);
        assert_eq!(obs[0].temp_c, Some(28)); // SPECI 15:45
        assert_eq!(obs[1].temp_c, Some(27)); // 15:20
        assert_eq!(obs[2].temp_c, Some(26)); // 14:20
    }

    #[test]
    fn implausible_jump_rejected() {
        // 27 → 37 is a 10°C jump up; reject.
        assert!(is_implausible(Some(27), 37, None).is_some());
        // 27 → 30 is fine.
        assert!(is_implausible(Some(27), 30, None).is_none());
        // 27 → 20 is fine — daily max won't update, no danger.
        assert!(is_implausible(Some(27), 20, None).is_none());
    }

    #[test]
    fn implausible_above_forecast_rejected() {
        assert!(is_implausible(None, 35, Some(28.0)).is_some()); // 35 vs 28 forecast
        assert!(is_implausible(None, 30, Some(28.0)).is_none()); // 30 vs 28 fine (within +4)
    }

    #[test]
    fn absolute_sanity_band_rejects_first_reading_with_no_context() {
        // The dangerous case: first reading of the day — no prior max, no
        // forecast — so only the absolute band can catch a garbled spike.
        assert!(is_implausible(None, 120, None).is_some());
        assert!(is_implausible(None, -100, None).is_some());
        // Plausible extremes inside the band still pass with no context.
        assert!(is_implausible(None, 55, None).is_none());
        assert!(is_implausible(None, -40, None).is_none());
    }
}
