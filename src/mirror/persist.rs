//! Persistence for the Mirror copy-trade bot.
//!
//! Three JSON files in `$XDG_DATA_HOME/poly/`, each atomically written
//! (temp → fsync → rename) so a torn write never forgets an in-flight order:
//!
//! - `mirror_entries.json` — per-market [`MirrorPositionState`] keyed by the
//!   bracket's real binary-market condition id, so a restart never double-acts.
//! - `mirror_paper.json` — the always-on shadow ledger. Reuses the weather bot's
//!   [`PaperTrade`]/[`PaperTally`] machinery wholesale.
//! - `mirror_seen.json` — the set of leader transaction hashes we've already
//!   ingested (with the timestamp we saw them), age-pruned. Without it a restart
//!   would re-read the leader's recent feed and re-mirror fills we already acted
//!   on.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::mirror::state::MirrorPositionState;

// Reuse the weather bot's paper-ledger types wholesale — the Mirror bot's
// shadow trades resolve identically (YES bracket settles to 0/1).
pub use crate::weatherbot::persist::{paper_tally, PaperOutcome, PaperTally, PaperTrade};

const ENTRY_STATES_VERSION: u32 = 1;
const PAPER_LEDGER_VERSION: u32 = 1;
const SEEN_VERSION: u32 = 1;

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

/// Atomic JSON write: temp file → fsync → rename. A torn write would forget an
/// in-flight `Submitting` and risk a double-act, so we never write in place.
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
// Per-market position states (keyed by condition id)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct EntryStatesFile {
    version: u32,
    /// Keyed by the bracket's real binary-market condition id.
    entries: HashMap<String, MirrorPositionState>,
}

fn entry_states_path() -> PathBuf {
    data_dir().join("mirror_entries.json")
}

pub fn load_entry_states() -> HashMap<String, MirrorPositionState> {
    load_entry_states_from(&entry_states_path())
}

fn load_entry_states_from(path: &std::path::Path) -> HashMap<String, MirrorPositionState> {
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

pub fn save_entry_states(entries: &HashMap<String, MirrorPositionState>) {
    save_entry_states_to(&entry_states_path(), entries);
}

fn save_entry_states_to(path: &std::path::Path, entries: &HashMap<String, MirrorPositionState>) {
    let file = EntryStatesFile {
        version: ENTRY_STATES_VERSION,
        entries: entries.clone(),
    };
    atomic_write_json(path, &file);
}

// ---------------------------------------------------------------------------
// Paper-trading shadow ledger (mirror_paper.json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PaperLedgerFile {
    version: u32,
    trades: Vec<PaperTrade>,
}

fn paper_ledger_path() -> PathBuf {
    data_dir().join("mirror_paper.json")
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

// ---------------------------------------------------------------------------
// Seen leader transaction hashes (mirror_seen.json)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SeenFile {
    version: u32,
    /// Leader tx hash → the instant we first ingested it (for age-pruning).
    seen: HashMap<String, DateTime<Utc>>,
}

fn seen_path() -> PathBuf {
    data_dir().join("mirror_seen.json")
}

pub fn load_seen() -> HashMap<String, DateTime<Utc>> {
    load_seen_from(&seen_path())
}

fn load_seen_from(path: &std::path::Path) -> HashMap<String, DateTime<Utc>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > SEEN_VERSION {
        return HashMap::new();
    }
    serde_json::from_value::<SeenFile>(value)
        .map(|f| f.seen)
        .unwrap_or_default()
}

pub fn save_seen(seen: &HashMap<String, DateTime<Utc>>) {
    save_seen_to(&seen_path(), seen);
}

fn save_seen_to(path: &std::path::Path, seen: &HashMap<String, DateTime<Utc>>) {
    let file = SeenFile {
        version: SEEN_VERSION,
        seen: seen.clone(),
    };
    atomic_write_json(path, &file);
}

/// Drop seen tx-hashes older than `max_age`, in place. Bounds the file's growth
/// — the leader's resolved daily markets never reappear in the feed, so we only
/// need to remember hashes long enough to outlast the activity-feed window.
pub fn prune_seen(
    seen: &mut HashMap<String, DateTime<Utc>>,
    now: DateTime<Utc>,
    max_age: chrono::Duration,
) {
    seen.retain(|_, &mut first_seen| now - first_seen < max_age);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_states_roundtrip_and_newer_version_empty() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let mut entries = HashMap::new();
        entries.insert(
            "0xa".to_string(),
            MirrorPositionState::Submitting { filled_size: 5.0 },
        );
        entries.insert(
            "0xb".to_string(),
            MirrorPositionState::Bought { filled_size: 10.0 },
        );
        save_entry_states_to(path, &entries);
        let loaded = load_entry_states_from(path);
        assert_eq!(
            loaded.get("0xa"),
            Some(&MirrorPositionState::Submitting { filled_size: 5.0 })
        );

        std::fs::write(
            path,
            r#"{"version": 999, "entries": {"0xa": {"kind": "idle"}}}"#,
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
            city: "Wuhan".into(),
            metric: crate::mirror::TempMetric::Highest,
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

    #[test]
    fn seen_roundtrip_and_prune() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let now = Utc::now();
        let mut seen = HashMap::new();
        seen.insert("0xfresh".to_string(), now - chrono::Duration::hours(1));
        seen.insert("0xstale".to_string(), now - chrono::Duration::hours(48));
        save_seen_to(path, &seen);
        let mut loaded = load_seen_from(path);
        assert_eq!(loaded.len(), 2);

        prune_seen(&mut loaded, now, chrono::Duration::hours(24));
        assert!(loaded.contains_key("0xfresh"));
        assert!(!loaded.contains_key("0xstale"));
    }

    #[test]
    fn missing_files_are_empty() {
        let p = std::path::Path::new("/nonexistent/mirror_x.json");
        assert!(load_entry_states_from(p).is_empty());
        assert!(load_paper_ledger_from(p).is_empty());
        assert!(load_seen_from(p).is_empty());
    }
}
