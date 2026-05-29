//! Persistence for the observer.
//!
//! - Per-position `ExitState` is saved to JSON so a restart never double-fires
//!   and never forgets an in-flight exit (spec §9 idempotency).
//! - `replay_observed_max` walks a window of METAR observations (typically
//!   the 24 h slice returned by NOAA on a cold start) and rebuilds the
//!   running daily max for a given station + local day.

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::observer::metar::MetarObservation;
use crate::observer::state::ExitState;

const EXIT_STATES_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ExitStatesFile {
    version: u32,
    /// Keyed by `condition_id` so a position can be looked up across restarts.
    entries: HashMap<String, ExitState>,
}

/// Same `$XDG_DATA_HOME/poly` directory the rest of the app uses
/// (`src/persist.rs::data_dir`). Duplicated here rather than exposing the
/// private helper, to keep this module standalone.
fn data_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::home_dir()
                .map(|h| h.join(".local").join("share"))
                .unwrap_or_else(|| PathBuf::from("."))
        });
    base.join("poly")
}

fn exit_states_path() -> PathBuf {
    data_dir().join("observer_exits.json")
}

/// Load persisted per-position exit states. Returns an empty map if no file
/// exists yet, or if the file was written by a *newer* binary (forward-
/// compatible: don't act on state we don't understand).
pub fn load_exit_states() -> HashMap<String, ExitState> {
    load_exit_states_from(&exit_states_path())
}

fn load_exit_states_from(path: &std::path::Path) -> HashMap<String, ExitState> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > EXIT_STATES_VERSION {
        // Newer schema we don't know how to interpret — fall back to empty
        // rather than risk treating a `Submitting` as `Watching`.
        return HashMap::new();
    }
    serde_json::from_value::<ExitStatesFile>(value)
        .map(|f| f.entries)
        .unwrap_or_default()
}

pub fn save_exit_states(entries: &HashMap<String, ExitState>) {
    save_exit_states_to(&exit_states_path(), entries);
}

fn save_exit_states_to(path: &std::path::Path, entries: &HashMap<String, ExitState>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = ExitStatesFile {
        version: EXIT_STATES_VERSION,
        entries: entries.clone(),
    };
    if let Ok(text) = serde_json::to_string(&file) {
        let _ = std::fs::write(path, text);
    }
}

/// Walk a window of METAR observations and return the running daily max
/// (integer °C) for `local_day` at `tz`. Used on cold start to reconstruct
/// `observed_max` from the 24 h history NOAA returns on the first poll.
///
/// An observation is counted iff its UTC instant falls inside the local
/// calendar day `[00:00 local, 24:00 local)` at `tz`. This is the timezone
/// correctness step the spec §9 calls out.
pub fn replay_observed_max(
    observations: &[MetarObservation],
    tz: Tz,
    local_day: NaiveDate,
) -> Option<i32> {
    let day_start_local = tz
        .from_local_datetime(&local_day.and_hms_opt(0, 0, 0)?)
        .single()?;
    let next_day = local_day.succ_opt()?;
    let day_end_local = tz
        .from_local_datetime(&next_day.and_hms_opt(0, 0, 0)?)
        .single()?;
    let day_start_utc: DateTime<Utc> = day_start_local.with_timezone(&Utc);
    let day_end_utc: DateTime<Utc> = day_end_local.with_timezone(&Utc);

    observations
        .iter()
        .filter(|o| o.observed_at >= day_start_utc && o.observed_at < day_end_utc)
        .filter_map(|o| o.temp_c)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn obs(raw_temp: i32, at: DateTime<Utc>) -> MetarObservation {
        MetarObservation {
            station: "ZSPD".into(),
            observed_at: at,
            temp_c: Some(raw_temp),
            temp_c_precise: None,
            raw: String::new(),
        }
    }

    #[test]
    fn replay_takes_max_over_local_day() {
        let tz: Tz = "Asia/Shanghai".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();
        let observations = vec![
            // 2026-05-28 23:30 Shanghai (= 2026-05-28 15:30 UTC) — previous day
            obs(20, Utc.with_ymd_and_hms(2026, 5, 28, 15, 30, 0).unwrap()),
            // 2026-05-29 00:30 Shanghai (= 2026-05-28 16:30 UTC) — counts
            obs(22, Utc.with_ymd_and_hms(2026, 5, 28, 16, 30, 0).unwrap()),
            // 2026-05-29 14:00 Shanghai (= 2026-05-29 06:00 UTC) — counts
            obs(27, Utc.with_ymd_and_hms(2026, 5, 29, 6, 0, 0).unwrap()),
            // 2026-05-30 00:00 Shanghai (= 2026-05-29 16:00 UTC) — next day, excluded
            obs(30, Utc.with_ymd_and_hms(2026, 5, 29, 16, 0, 0).unwrap()),
        ];
        assert_eq!(replay_observed_max(&observations, tz, day), Some(27));
    }

    #[test]
    fn replay_returns_none_with_no_observations_in_day() {
        let tz: Tz = "Asia/Shanghai".parse().unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 5, 29).unwrap();
        let observations = vec![obs(
            20,
            // Way before the local day starts.
            Utc.with_ymd_and_hms(2026, 5, 27, 0, 0, 0).unwrap(),
        )];
        assert_eq!(replay_observed_max(&observations, tz, day), None);
    }

    #[test]
    fn exit_states_save_load_roundtrip() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let mut entries = HashMap::new();
        entries.insert("0xabc".into(), ExitState::Submitting { filled_size: 5.0 });
        entries.insert("0xdef".into(), ExitState::Exited { filled_size: 10.0 });
        save_exit_states_to(path, &entries);
        let loaded = load_exit_states_from(path);
        assert_eq!(
            loaded.get("0xabc"),
            Some(&ExitState::Submitting { filled_size: 5.0 })
        );
        assert_eq!(
            loaded.get("0xdef"),
            Some(&ExitState::Exited { filled_size: 10.0 })
        );
    }

    #[test]
    fn newer_version_falls_back_to_empty() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(
            tmp.path(),
            r#"{"version": 999, "entries": {"0xabc": {"kind": "watching"}}}"#,
        )
        .unwrap();
        assert!(load_exit_states_from(tmp.path()).is_empty());
    }
}
