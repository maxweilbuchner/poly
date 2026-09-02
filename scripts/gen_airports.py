#!/usr/bin/env python3
"""
Regenerate src/weather/airports.rs from live Polymarket weather markets +
the OurAirports public-domain CSV.

Usage:
    python3 scripts/gen_airports.py

Run this whenever a new weather market appears with an unknown ICAO (the TUI
flashes a warning when it hits one). The output is committed alongside the
script — there is no runtime dependency on the CSV.
"""

from __future__ import annotations

import csv
import io
import re
import sys
import urllib.request
from pathlib import Path

GAMMA_URL = (
    "https://gamma-api.polymarket.com/events"
    "?tag_slug=weather&closed=false&limit=500"
)
OURAIRPORTS_URL = "https://davidmegginson.github.io/ourairports-data/airports.csv"
OUTPUT = Path(__file__).resolve().parent.parent / "src" / "weather" / "airports.rs"

# Cities Polymarket resolves via NOAA / HKO rather than Wunderground. Keep in
# sync with country_icao_from_prose() in src/weather/location.rs.
PROSE_OVERRIDES = {
    "LLBG": "Tel Aviv",
    "UUWW": "Moscow",
    "LTFM": "Istanbul",
    "VHHH": "Hong Kong",
}

# IANA timezone per ICAO. Hand-maintained — OurAirports doesn't ship tz data.
# When adding a new airport here, also add it to the gamma list so it appears
# in PROSE_OVERRIDES or via Wunderground extraction.
TIMEZONES = {
    "CYYZ": "America/Toronto",
    "DNMM": "Africa/Lagos",
    "EDDM": "Europe/Berlin",
    "EFHK": "Europe/Helsinki",
    "EGLC": "Europe/London",
    "EHAM": "Europe/Amsterdam",
    "EPWA": "Europe/Warsaw",
    "FACT": "Africa/Johannesburg",
    "KATL": "America/New_York",
    "KAUS": "America/Chicago",
    "KBKF": "America/Denver",
    "KDAL": "America/Chicago",
    "KHOU": "America/Chicago",
    "KLAX": "America/Los_Angeles",
    "KLGA": "America/New_York",
    "KMIA": "America/New_York",
    "KORD": "America/Chicago",
    "KSEA": "America/Los_Angeles",
    "KSFO": "America/Los_Angeles",
    "LEMD": "Europe/Madrid",
    "LFPB": "Europe/Paris",
    "LIMC": "Europe/Rome",
    "LLBG": "Asia/Jerusalem",
    "LTAC": "Europe/Istanbul",
    "LTFM": "Europe/Istanbul",
    "MMMX": "America/Mexico_City",
    "MPMG": "America/Panama",
    "NZWN": "Pacific/Auckland",
    "OEJN": "Asia/Riyadh",
    "OPKC": "Asia/Karachi",
    "RCSS": "Asia/Taipei",
    "RJTT": "Asia/Tokyo",
    "RKPK": "Asia/Seoul",
    "RKSI": "Asia/Seoul",
    "RPLL": "Asia/Manila",
    "SAEZ": "America/Argentina/Buenos_Aires",
    "SBGR": "America/Sao_Paulo",
    "UUWW": "Europe/Moscow",
    "VHHH": "Asia/Hong_Kong",
    "VILK": "Asia/Kolkata",
    "WIHH": "Asia/Jakarta",
    "WMKK": "Asia/Kuala_Lumpur",
    "WSSS": "Asia/Singapore",
    "ZBAA": "Asia/Shanghai",
    "ZGGG": "Asia/Shanghai",
    "ZGSZ": "Asia/Shanghai",
    "ZHCC": "Asia/Shanghai",
    "ZHHH": "Asia/Shanghai",
    "ZSJN": "Asia/Shanghai",
    "ZSPD": "Asia/Shanghai",
    "ZSQD": "Asia/Shanghai",
    "ZUCK": "Asia/Shanghai",
    "ZUUU": "Asia/Shanghai",
}

URL_RE = re.compile(
    r"wunderground\.com/history/daily/([a-z]{2})/[A-Za-z0-9%-]+(?:/[A-Za-z0-9%-]+)?/([A-Z0-9]{3,4})"
)
# Post-Aug-2026 description format: NOAA timeseries page, site code = ICAO
# (usually lowercased). Keep in sync with country_icao_from_noaa_url() in
# src/weather/location.rs.
NOAA_URL_RE = re.compile(r"weather\.gov/wrh/timeseries\?site=([A-Za-z0-9]{3,4})\b")
QUESTION_RE = re.compile(r"(?i)temperature in ([^?]+?) be")

UA = {"user-agent": "poly-cli gen_airports/1.0"}


def fetch(url: str) -> bytes:
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=30) as r:
        return r.read()


def collect_icaos() -> dict[str, str]:
    """Return {icao: display_city}."""
    print(f"[1/3] fetching {GAMMA_URL}", file=sys.stderr)
    data = fetch(GAMMA_URL)
    import json

    events = json.loads(data)
    icaos: dict[str, str] = {}
    market_count = 0
    for ev in events:
        for m in ev.get("markets", []):
            q = m.get("question") or ""
            desc = m.get("description") or ""
            if "temperature" not in q.lower():
                continue
            market_count += 1
            q_match = QUESTION_RE.search(q)
            if not q_match:
                continue
            url_match = URL_RE.search(desc)
            noaa_match = NOAA_URL_RE.search(desc)
            if url_match:
                icao = url_match.group(2)
            elif noaa_match:
                icao = noaa_match.group(1).upper()
            else:
                continue
            city = q_match.group(1).strip()
            icaos.setdefault(icao, city)
    print(
        f"      {len(events)} events, {market_count} temperature markets, "
        f"{len(icaos)} ICAOs from URLs",
        file=sys.stderr,
    )
    for icao, city in PROSE_OVERRIDES.items():
        icaos.setdefault(icao, city)
    print(f"      + {len(PROSE_OVERRIDES)} NOAA/HKO overrides", file=sys.stderr)
    return icaos


def lookup_coords(icaos: dict[str, str]) -> list[tuple[str, str, float, float, int]]:
    """Return [(icao, display, lat, lon, elev_m), ...] sorted by ICAO."""
    print(f"[2/3] downloading OurAirports CSV", file=sys.stderr)
    csv_bytes = fetch(OURAIRPORTS_URL)
    reader = csv.DictReader(io.StringIO(csv_bytes.decode()))
    found: dict[str, tuple[float, float, int]] = {}
    for row in reader:
        ident = row.get("ident") or ""
        if ident in icaos:
            try:
                lat = float(row["latitude_deg"])
                lon = float(row["longitude_deg"])
                elev_ft = float(row["elevation_ft"]) if row.get("elevation_ft") else 0.0
                elev_m = round(elev_ft * 0.3048)
            except ValueError:
                continue
            found[ident] = (lat, lon, elev_m)

    missing = sorted(set(icaos) - set(found))
    if missing:
        print(f"      WARNING: not in OurAirports: {missing}", file=sys.stderr)
    print(f"      matched {len(found)}/{len(icaos)} ICAOs", file=sys.stderr)

    missing_tz = sorted(set(found) - set(TIMEZONES))
    if missing_tz:
        print(f"      WARNING: missing TIMEZONES entries: {missing_tz}", file=sys.stderr)

    return sorted(
        [
            (icao, icaos[icao], lat, lon, elev_m, TIMEZONES.get(icao, "UTC"))
            for icao, (lat, lon, elev_m) in found.items()
        ]
    )


def emit(rows: list[tuple[str, str, float, float, int, str]]) -> str:
    lines = [
        "// @generated by scripts/gen_airports.py — do not edit by hand.",
        "// Re-run the script to refresh from live Polymarket weather markets.",
        "",
        "#[derive(Debug, Clone, Copy, PartialEq)]",
        "pub struct Airport {",
        "    pub lat: f64,",
        "    pub lon: f64,",
        "    pub elev_m: i32,",
        "    pub display: &'static str,",
        "    /// IANA timezone name (e.g. \"Europe/Rome\").",
        "    pub tz: &'static str,",
        "}",
        "",
        "/// Coordinates for every ICAO weather station referenced by an active",
        "/// Polymarket temperature market (snapshot time of last script run).",
        "pub fn lookup(icao: &str) -> Option<&'static Airport> {",
        "    match icao {",
    ]
    for icao, display, lat, lon, elev_m, tz in rows:
        lines.append(
            f'        "{icao}" => Some(&Airport {{ lat: {lat:.4}, lon: {lon:.4}, '
            f'elev_m: {elev_m}, display: "{display}", tz: "{tz}" }}),'
        )
    lines += [
        "        _ => None,",
        "    }",
        "}",
        "",
        "#[cfg(test)]",
        "mod tests {",
        "    use super::*;",
        "",
        "    #[test]",
        "    fn lookup_hits_known_icao() {",
        '        let a = lookup("KSEA").expect("KSEA must be present");',
        "        assert!((a.lat - 47.45).abs() < 0.5);",
        "        assert!((a.lon + 122.31).abs() < 0.5);",
        '        assert_eq!(a.display, "Seattle");',
        "    }",
        "",
        "    #[test]",
        "    fn lookup_misses_unknown() {",
        '        assert!(lookup("XXXX").is_none());',
        "    }",
        "",
        "    #[test]",
        "    fn lookup_includes_noaa_prose_stations() {",
        '        for icao in ["LLBG", "UUWW", "LTFM", "VHHH"] {',
        "            assert!(lookup(icao).is_some(), \"missing {}\", icao);",
        "        }",
        "    }",
        "}",
        "",
    ]
    return "\n".join(lines)


# Matches an entry whether rustfmt left it on one line or reflowed it.
EXISTING_RE = re.compile(
    r'"([A-Z0-9]{3,4})" => Some\(&Airport \{.*?display: "([^"]+)"', re.S
)


def seed_existing(icaos: dict[str, str]) -> None:
    """Union the ICAOs already in airports.rs into the discovered set.

    Live discovery only sees markets open *right now*, so cities out of season
    (or whose description format the regexes no longer match) would silently
    drop from the table on a re-run. Coordinates still come fresh from
    OurAirports; only the ICAO → display pairing is carried over.
    """
    if not OUTPUT.exists():
        return
    kept = 0
    for icao, display in EXISTING_RE.findall(OUTPUT.read_text()):
        if icao not in icaos:
            kept += 1
        icaos.setdefault(icao, display)
    print(f"      + {kept} carried over from existing table", file=sys.stderr)


def main() -> int:
    icaos = collect_icaos()
    seed_existing(icaos)
    rows = lookup_coords(icaos)
    if not rows:
        print("error: no rows to emit", file=sys.stderr)
        return 1
    src = emit(rows)
    OUTPUT.write_text(src)
    print(f"[3/3] wrote {OUTPUT} ({len(rows)} entries)", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
