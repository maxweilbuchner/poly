//! Persistence for the weather entry bot:
//!
//! - Per-bracket [`EntryState`] is saved to JSON so a restart never
//!   double-buys and never forgets an in-flight buy.
//! - [`replay_observed_min`] mirrors the observer's daily-max replay for the
//!   *lowest*-temperature path, with a downward-aware plausibility guard (the
//!   observer's guard is upward/max-specific and would wrongly reject normal
//!   cooling).
//! - An always-on **paper ledger** records would-be fills and resolves them to
//!   a running paper-PnL/win-rate tally, so dry-run builds a measurable track
//!   record before any real capital is at risk.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::config::data_dir;
use crate::observer::metar::MetarObservation;
use crate::weatherbot::state::{EntryState, TempMetric};

const ENTRY_STATES_VERSION: u32 = 1;
const PAPER_LEDGER_VERSION: u32 = 1;

/// Atomic JSON write: temp file → fsync → rename. A torn write would forget an
/// in-flight `Submitting` and risk a double-buy, so we never write in place.
fn atomic_write_json<T: Serialize>(path: &std::path::Path, value: &T) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(text) = serde_json::to_string(value) else {
        return;
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let wrote = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    match wrote {
        Ok(()) => {
            let _ = std::fs::rename(&tmp, path);
        }
        Err(e) => {
            tracing::warn!("failed to persist {}: {}", path.display(), e);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

// ---------------------------------------------------------------------------
// Per-bracket entry states
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct EntryStatesFile {
    version: u32,
    /// Keyed by the bracket's YES token id.
    entries: HashMap<String, EntryState>,
}

fn entry_states_path() -> PathBuf {
    data_dir().join("weatherbot_entries.json")
}

pub fn load_entry_states() -> HashMap<String, EntryState> {
    load_entry_states_from(&entry_states_path())
}

fn load_entry_states_from(path: &std::path::Path) -> HashMap<String, EntryState> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > ENTRY_STATES_VERSION {
        return HashMap::new();
    }
    serde_json::from_value::<EntryStatesFile>(value)
        .map(|f| f.entries)
        .unwrap_or_default()
}

pub fn save_entry_states(entries: &HashMap<String, EntryState>) {
    save_entry_states_to(&entry_states_path(), entries);
}

fn save_entry_states_to(path: &std::path::Path, entries: &HashMap<String, EntryState>) {
    let file = EntryStatesFile {
        version: ENTRY_STATES_VERSION,
        entries: entries.clone(),
    };
    atomic_write_json(path, &file);
}

// ---------------------------------------------------------------------------
// Lowest-temperature replay + downward-aware guard
// ---------------------------------------------------------------------------

/// The UTC `[start, end)` instants bounding `local_day` at `tz`.
fn local_day_window_utc(tz: Tz, local_day: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let day_start_local = tz
        .from_local_datetime(&local_day.and_hms_opt(0, 0, 0)?)
        .single()?;
    let next_day = local_day.succ_opt()?;
    let day_end_local = tz
        .from_local_datetime(&next_day.and_hms_opt(0, 0, 0)?)
        .single()?;
    Some((
        day_start_local.with_timezone(&Utc),
        day_end_local.with_timezone(&Utc),
    ))
}

/// Running daily *min* (integer °C) for `local_day` at `tz`. Mirror of the
/// observer's `replay_observed_max`.
pub fn replay_observed_min(
    observations: &[MetarObservation],
    tz: Tz,
    local_day: NaiveDate,
) -> Option<i32> {
    let (start, end) = local_day_window_utc(tz, local_day)?;
    observations
        .iter()
        .filter(|o| o.observed_at >= start && o.observed_at < end)
        .filter_map(|o| o.temp_c)
        .min()
}

/// Is a single reading implausible for the *lowest*-temperature track?
///
/// The observer's `is_implausible` is max/upward-specific (it rejects jumps
/// *up*). For lows the daily min only ever falls or stays flat, so the
/// dangerous spike is a jump *down*. Returns `Some(reason)` to reject.
pub fn is_implausible_low(
    prev_min: Option<i32>,
    this_temp_c: i32,
    forecast_low: Option<f64>,
) -> Option<&'static str> {
    // Absolute physical sanity band, enforced unconditionally — guards the
    // first reading of the day, which has neither a prior min nor a forecast.
    if !(-90..=60).contains(&this_temp_c) {
        return Some("reading outside physical range (-90..60 °C)");
    }
    if let Some(fl) = forecast_low {
        if (this_temp_c as f64) < fl - 4.0 {
            return Some("reading > 4°C below forecast low");
        }
    }
    if let Some(p) = prev_min {
        // A reading *above* the banked min is fine (min won't update). A
        // *drop* of more than 4 °C in one step is implausible.
        if this_temp_c < p && (p - this_temp_c) > 4 {
            return Some("drop > 4°C below prior banked min");
        }
    }
    None
}

/// Like [`replay_observed_min`], but runs each in-window reading through
/// [`is_implausible_low`] chronologically before banking it. A spurious dip
/// never deflates the banked min (and so can never trigger a false lock).
pub fn replay_observed_min_guarded(
    observations: &[MetarObservation],
    tz: Tz,
    local_day: NaiveDate,
    forecast_low: Option<f64>,
) -> (Option<i32>, Vec<RejectedReading>) {
    let Some((start, end)) = local_day_window_utc(tz, local_day) else {
        return (None, Vec::new());
    };
    let mut in_window: Vec<&MetarObservation> = observations
        .iter()
        .filter(|o| o.observed_at >= start && o.observed_at < end)
        .filter(|o| o.temp_c.is_some())
        .collect();
    in_window.sort_by_key(|o| o.observed_at);

    let mut running_min: Option<i32> = None;
    let mut rejected = Vec::new();
    for o in in_window {
        let temp = o.temp_c.expect("filtered to Some above");
        if let Some(reason) = is_implausible_low(running_min, temp, forecast_low) {
            rejected.push(RejectedReading {
                temp_c: temp,
                observed_at: o.observed_at,
                raw: o.raw.clone(),
                reason,
            });
            continue;
        }
        running_min = Some(running_min.map_or(temp, |m| m.min(temp)));
    }
    (running_min, rejected)
}

/// A reading the downward guard refused to bank into the daily min.
#[derive(Debug, Clone, PartialEq)]
pub struct RejectedReading {
    pub temp_c: i32,
    pub observed_at: DateTime<Utc>,
    pub raw: String,
    pub reason: &'static str,
}

// ---------------------------------------------------------------------------
// Paper-trading shadow ledger
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaperOutcome {
    Open,
    Won,
    Lost,
}

/// One shadow trade: the would-be fill captured at signal time, later resolved
/// to a realized PnL once the market settles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaperTrade {
    pub bracket_condition_id: String,
    pub token_id: String,
    pub city: String,
    pub metric: TempMetric,
    pub bracket_label: String,
    /// Live best ask at signal time — what we'd have paid.
    pub paper_price: f64,
    /// Shares, derived from the USD cap at signal time.
    pub paper_size: f64,
    pub entered_at: DateTime<Utc>,
    #[serde(default = "default_outcome")]
    pub outcome: PaperOutcome,
    /// Realized PnL once resolved; 0.0 while open.
    #[serde(default)]
    pub pnl: f64,
}

fn default_outcome() -> PaperOutcome {
    PaperOutcome::Open
}

impl PaperTrade {
    /// Resolve this trade. `won` true → bracket settled YES (payoff
    /// `size * (1 - price)`); false → settled NO (loss `-size * price`).
    pub fn resolve(&mut self, won: bool) {
        if self.outcome != PaperOutcome::Open {
            return;
        }
        if won {
            self.outcome = PaperOutcome::Won;
            self.pnl = self.paper_size * (1.0 - self.paper_price);
        } else {
            self.outcome = PaperOutcome::Lost;
            self.pnl = -self.paper_size * self.paper_price;
        }
    }
}

/// Aggregate tally over a paper ledger, surfaced on the snapshot header.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PaperTally {
    pub realized: f64,
    pub open_count: usize,
    /// Won / (Won + Lost), or `None` if nothing has resolved.
    pub win_rate: Option<f64>,
}

pub fn paper_tally(trades: &[PaperTrade]) -> PaperTally {
    let mut realized = 0.0;
    let mut open = 0usize;
    let mut won = 0usize;
    let mut resolved = 0usize;
    for t in trades {
        match t.outcome {
            PaperOutcome::Open => open += 1,
            PaperOutcome::Won => {
                realized += t.pnl;
                won += 1;
                resolved += 1;
            }
            PaperOutcome::Lost => {
                realized += t.pnl;
                resolved += 1;
            }
        }
    }
    PaperTally {
        realized,
        open_count: open,
        win_rate: if resolved == 0 {
            None
        } else {
            Some(won as f64 / resolved as f64)
        },
    }
}

/// Trailing fee-adjusted expectancy of the live strategy, measured on its
/// shadow: the mean net PnL (paper PnL minus the estimated taker fee) over the
/// most recent `n` *resolved* paper trades whose entry price was live-eligible
/// (`>= floor_price`). Returns `None` until `n` such trades have resolved —
/// no verdict on a sample too small to mean anything.
///
/// This is the kill-switch input: paper trades mirror every live-eligible
/// signal 1:1 (they are recorded before the arm gate), so their trailing
/// expectancy tracks the live edge without needing live fills.
pub fn trailing_net_ev(
    trades: &[PaperTrade],
    floor_price: f64,
    n: usize,
    fee_rate_bps: u64,
) -> Option<f64> {
    let mut resolved: Vec<&PaperTrade> = trades
        .iter()
        .filter(|t| t.outcome != PaperOutcome::Open && t.paper_price >= floor_price)
        .collect();
    if resolved.len() < n || n == 0 {
        return None;
    }
    resolved.sort_by_key(|t| t.entered_at);
    let window = &resolved[resolved.len() - n..];
    let net: f64 = window
        .iter()
        .map(|t| {
            t.pnl
                - crate::client::PolyClient::calculate_fee(
                    t.paper_size,
                    t.paper_price,
                    fee_rate_bps,
                )
        })
        .sum();
    Some(net / n as f64)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PaperLedgerFile {
    version: u32,
    trades: Vec<PaperTrade>,
}

fn paper_ledger_path() -> PathBuf {
    data_dir().join("weatherbot_paper.json")
}

pub fn load_paper_ledger() -> Vec<PaperTrade> {
    load_paper_ledger_from(&paper_ledger_path())
}

fn load_paper_ledger_from(path: &std::path::Path) -> Vec<PaperTrade> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > PAPER_LEDGER_VERSION {
        return Vec::new();
    }
    serde_json::from_value::<PaperLedgerFile>(value)
        .map(|f| f.trades)
        .unwrap_or_default()
}

pub fn save_paper_ledger(trades: &[PaperTrade]) {
    save_paper_ledger_to(&paper_ledger_path(), trades);
}

fn save_paper_ledger_to(path: &std::path::Path, trades: &[PaperTrade]) {
    let file = PaperLedgerFile {
        version: PAPER_LEDGER_VERSION,
        trades: trades.to_vec(),
    };
    atomic_write_json(path, &file);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn obs(raw_temp: i32, at: DateTime<Utc>) -> MetarObservation {
        MetarObservation {
            station: "RJTT".into(),
            observed_at: at,
            temp_c: Some(raw_temp),
            temp_c_precise: None,
            raw: String::new(),
        }
    }

    #[test]
    fn replay_takes_min_over_local_day() {
        let tz: Tz = "Asia/Tokyo".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();
        let observations = vec![
            // Previous local day — excluded.
            obs(5, Utc.with_ymd_and_hms(2026, 5, 28, 13, 0, 0).unwrap()),
            // 2026-05-29 06:00 Tokyo (= 2026-05-28 21:00 UTC) — counts.
            obs(11, Utc.with_ymd_and_hms(2026, 5, 28, 21, 0, 0).unwrap()),
            // 2026-05-29 14:00 Tokyo (= 2026-05-29 05:00 UTC) — counts.
            obs(18, Utc.with_ymd_and_hms(2026, 5, 29, 5, 0, 0).unwrap()),
        ];
        assert_eq!(replay_observed_min(&observations, tz, day), Some(11));
    }

    #[test]
    fn guarded_min_rejects_implausible_dip() {
        let tz: Tz = "Asia/Tokyo".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();
        // 12 → 11 then a garbled -10.
        let observations = vec![
            obs(12, Utc.with_ymd_and_hms(2026, 5, 28, 21, 0, 0).unwrap()),
            obs(11, Utc.with_ymd_and_hms(2026, 5, 28, 22, 0, 0).unwrap()),
            obs(-10, Utc.with_ymd_and_hms(2026, 5, 28, 23, 0, 0).unwrap()),
        ];
        let (min, rejected) = replay_observed_min_guarded(&observations, tz, day, None);
        assert_eq!(min, Some(11), "dip must not deflate the banked min");
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].temp_c, -10);
    }

    #[test]
    fn implausible_low_guards() {
        // Normal cooling 12 → 9 is fine (not a >4 drop).
        assert!(is_implausible_low(Some(12), 9, None).is_none());
        // 12 → 5 is a 7°C drop — reject.
        assert!(is_implausible_low(Some(12), 5, None).is_some());
        // Warming 12 → 15 is fine (min won't update).
        assert!(is_implausible_low(Some(12), 15, None).is_none());
        // Absolute band catches a garbled first reading with no context.
        assert!(is_implausible_low(None, -120, None).is_some());
        // Far below forecast low — reject.
        assert!(is_implausible_low(None, 2, Some(10.0)).is_some());
    }

    #[test]
    fn paper_trade_resolution_and_tally() {
        let base = PaperTrade {
            bracket_condition_id: "0xa".into(),
            token_id: "t".into(),
            city: "Tokyo".into(),
            metric: TempMetric::Lowest,
            bracket_label: "≤12°C".into(),
            paper_price: 0.90,
            paper_size: 5.0,
            entered_at: Utc::now(),
            outcome: PaperOutcome::Open,
            pnl: 0.0,
        };
        let mut won = base.clone();
        won.resolve(true);
        assert_eq!(won.outcome, PaperOutcome::Won);
        assert!((won.pnl - 0.5).abs() < 1e-9); // 5 * (1 - 0.9)

        let mut lost = base.clone();
        lost.resolve(false);
        assert_eq!(lost.outcome, PaperOutcome::Lost);
        assert!((lost.pnl + 4.5).abs() < 1e-9); // -5 * 0.9

        let open = base.clone();
        let tally = paper_tally(&[won, lost, open]);
        assert!((tally.realized - (0.5 - 4.5)).abs() < 1e-9);
        assert_eq!(tally.open_count, 1);
        assert!((tally.win_rate.unwrap() - 0.5).abs() < 1e-9);
    }

    fn paper(price: f64, won: bool, entered_secs: i64) -> PaperTrade {
        let mut t = PaperTrade {
            bracket_condition_id: "0xa".into(),
            token_id: format!("t{}", entered_secs),
            city: "Tokyo".into(),
            metric: TempMetric::Highest,
            bracket_label: "≥29°C".into(),
            paper_price: price,
            paper_size: 5.0,
            entered_at: Utc.timestamp_opt(1_780_000_000 + entered_secs, 0).unwrap(),
            outcome: PaperOutcome::Open,
            pnl: 0.0,
        };
        t.resolve(won);
        t
    }

    #[test]
    fn trailing_net_ev_windows_live_eligible_resolved() {
        // 3 live-eligible wins at 0.98 + 1 sub-floor loss (excluded) + 1 open.
        let mut trades = vec![
            paper(0.98, true, 1),
            paper(0.98, true, 2),
            paper(0.90, false, 3), // below 0.97 floor — not live-eligible
            paper(0.98, true, 4),
        ];
        trades.push(PaperTrade {
            outcome: PaperOutcome::Open,
            ..paper(0.98, true, 5)
        });

        // Not enough resolved live-eligible trades → no verdict.
        assert_eq!(trailing_net_ev(&trades, 0.97, 4, 1000), None);

        // Window of 3: each win pays 5*(1-0.98)=0.10 gross, minus the taker
        // fee 5 * 0.10 * 0.98 * 0.02 = 0.0098 → 0.0902 net.
        let ev = trailing_net_ev(&trades, 0.97, 3, 1000).unwrap();
        assert!((ev - 0.0902).abs() < 1e-6, "ev = {}", ev);

        // A loss inside the window drags the mean negative.
        let trades = vec![
            paper(0.98, true, 1),
            paper(0.98, false, 2), // -4.9 gross
            paper(0.98, true, 3),
        ];
        let ev = trailing_net_ev(&trades, 0.97, 3, 1000).unwrap();
        assert!(ev < 0.0, "ev = {}", ev);
    }

    #[test]
    fn tally_none_winrate_when_unresolved() {
        let t = PaperTrade {
            bracket_condition_id: "0xa".into(),
            token_id: "t".into(),
            city: "Tokyo".into(),
            metric: TempMetric::Lowest,
            bracket_label: "≤12°C".into(),
            paper_price: 0.9,
            paper_size: 5.0,
            entered_at: Utc::now(),
            outcome: PaperOutcome::Open,
            pnl: 0.0,
        };
        let tally = paper_tally(&[t]);
        assert_eq!(tally.win_rate, None);
        assert_eq!(tally.open_count, 1);
    }

    #[test]
    fn entry_states_roundtrip_and_newer_version_empty() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let mut entries = HashMap::new();
        entries.insert("tok1".into(), EntryState::Submitting { filled_size: 5.0 });
        entries.insert("tok2".into(), EntryState::Bought { filled_size: 10.0 });
        save_entry_states_to(path, &entries);
        let loaded = load_entry_states_from(path);
        assert_eq!(
            loaded.get("tok1"),
            Some(&EntryState::Submitting { filled_size: 5.0 })
        );

        std::fs::write(
            path,
            r#"{"version": 999, "entries": {"tok": {"kind": "idle"}}}"#,
        )
        .unwrap();
        assert!(load_entry_states_from(path).is_empty());
    }

    #[test]
    fn paper_ledger_roundtrip() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let t = PaperTrade {
            bracket_condition_id: "0xa".into(),
            token_id: "t".into(),
            city: "Tokyo".into(),
            metric: TempMetric::Highest,
            bracket_label: "≥29°C".into(),
            paper_price: 0.92,
            paper_size: 5.0,
            entered_at: Utc::now(),
            outcome: PaperOutcome::Open,
            pnl: 0.0,
        };
        save_paper_ledger_to(path, std::slice::from_ref(&t));
        let loaded = load_paper_ledger_from(path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].bracket_condition_id, "0xa");
    }
}
