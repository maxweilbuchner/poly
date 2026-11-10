use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

use crate::config::data_dir;
use crate::tui::alerts::Alert;
use crate::tui::{DateFilter, ProbFilter, SortMode, VolumeFilter};
use crate::types::Market;

// ── Schema versions ───────────────────────────────────────────────────────────

const UI_STATE_VERSION: u32 = 1;
const SNAPSHOT_META_VERSION: u32 = 1;
const WATCHLIST_VERSION: u32 = 1;
const ALERTS_VERSION: u32 = 1;

// ── UiState ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UiState {
    pub sort_mode: SortMode,
    pub date_filter: DateFilter,
    pub prob_filter: ProbFilter,
    pub volume_filter: VolumeFilter,
    pub category_filter: Option<String>,
    // Typed filter values. Optional additions to the v1 schema: files without
    // them load as `None`, and older binaries ignore them, so no version bump.
    #[serde(default)]
    pub date_custom: Option<u32>,
    #[serde(default)]
    pub prob_custom: Option<(f64, f64)>,
    #[serde(default)]
    pub volume_custom: Option<f64>,
    /// Positions tab: list settled losses too. Absent in files written before
    /// the toggle existed, which load as `false` (hidden).
    #[serde(default)]
    pub show_settled_losses: bool,
    /// Markets list grouped by event. Optional like the typed values above.
    #[serde(default)]
    pub group_events: bool,
}

/// `$XDG_DATA_HOME/poly/ui_state.json`, falling back to `~/.local/share/poly/ui_state.json`.
fn state_path() -> Option<PathBuf> {
    Some(data_dir().join("ui_state.json"))
}

pub fn load_ui_state() -> UiState {
    let path = match state_path() {
        Some(p) => p,
        None => return UiState::default(),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return UiState::default(),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return UiState::default(),
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > UI_STATE_VERSION {
        // Written by a newer binary — fall back to defaults rather than corrupt app state.
        return UiState::default();
    }
    // v0 and v1 have identical field schemas; just deserialize. Fields added
    // since carry `#[serde(default)]`, so the version stays 1 and binaries
    // without them keep reading the file.
    serde_json::from_value(value).unwrap_or_default()
}

pub fn save_ui_state(state: &UiState) {
    let path = match state_path() {
        Some(p) => p,
        None => return,
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    save_versioned(state, UI_STATE_VERSION, &path);
}

// ── Snapshot metadata (persisted across sessions) ─────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SnapshotMeta {
    /// ISO 8601 timestamp of the last completed snapshot.
    pub last_snapshot_at: Option<String>,
    /// Number of markets written in the last snapshot.
    pub last_snapshot_count: usize,
    /// ISO 8601 start time of a pass that is running right now, in the TUI or
    /// `poly collect`. Cleared when it ends; one left behind by an interrupted
    /// pass stops counting after `SNAPSHOT_CLAIM_TTL_SECS`.
    #[serde(default)]
    pub started_at: Option<String>,
}

/// How long a `started_at` claim keeps other processes from starting a pass.
const SNAPSHOT_CLAIM_TTL_SECS: i64 = 900;

impl SnapshotMeta {
    /// Whether a new pass should start: none is running, and the last one
    /// finished at least `interval_secs` ago.
    pub fn due(&self, interval_secs: i64) -> bool {
        let now = chrono::Utc::now();
        let age = |at: &Option<String>| {
            let at = chrono::DateTime::parse_from_rfc3339(at.as_deref()?).ok()?;
            Some((now - at.with_timezone(&chrono::Utc)).num_seconds())
        };
        if age(&self.started_at).is_some_and(|a| a < SNAPSHOT_CLAIM_TTL_SECS) {
            return false;
        }
        age(&self.last_snapshot_at).is_none_or(|a| a >= interval_secs)
    }
}

fn snapshot_meta_path() -> PathBuf {
    data_dir().join("snapshot_meta.json")
}

pub fn load_snapshot_meta() -> SnapshotMeta {
    let path = snapshot_meta_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return SnapshotMeta::default(),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return SnapshotMeta::default(),
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > SNAPSHOT_META_VERSION {
        return SnapshotMeta::default();
    }
    serde_json::from_value(value).unwrap_or_default()
}

pub fn save_snapshot_meta(meta: &SnapshotMeta) {
    let path = snapshot_meta_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    save_versioned(meta, SNAPSHOT_META_VERSION, &path);
}

/// Marks a snapshot pass as started so the TUI and `poly collect` don't both
/// write the same hour. Re-reads the file each time, so whichever asks second
/// is refused and gets the meta it read. `interval_secs: None` (a manual pull)
/// claims whether or not a pass is due.
pub fn claim_snapshot(interval_secs: Option<i64>) -> Result<(), SnapshotMeta> {
    let mut meta = load_snapshot_meta();
    if interval_secs.is_some_and(|i| !meta.due(i)) {
        return Err(meta);
    }
    meta.started_at = Some(chrono::Utc::now().to_rfc3339());
    save_snapshot_meta(&meta);
    Ok(())
}

/// Drops the claim after a failed pass so the retry isn't held back by it.
pub fn release_snapshot_claim() {
    let mut meta = load_snapshot_meta();
    meta.started_at = None;
    save_snapshot_meta(&meta);
}

// ── Watchlist ─────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
struct WatchlistFile {
    version: u32,
    items: Vec<String>,
}

fn watchlist_path() -> Option<PathBuf> {
    Some(data_dir().join("watchlist.json"))
}

pub fn load_watchlist() -> HashSet<String> {
    let path = match watchlist_path() {
        Some(p) => p,
        None => return HashSet::new(),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return HashSet::new(),
    };
    // Try versioned object format (v1+).
    if let Ok(wf) = serde_json::from_str::<WatchlistFile>(&text) {
        return wf.items.into_iter().collect();
    }
    // Fall back to v0: raw JSON array written by older binaries.
    if let Ok(v) = serde_json::from_str::<Vec<String>>(&text) {
        return v.into_iter().collect();
    }
    HashSet::new()
}

pub fn save_watchlist(watchlist: &HashSet<String>) {
    let path = match watchlist_path() {
        Some(p) => p,
        None => return,
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut sorted: Vec<String> = watchlist.iter().cloned().collect();
    sorted.sort();
    let wf = WatchlistFile {
        version: WATCHLIST_VERSION,
        items: sorted,
    };
    if let Ok(json) = serde_json::to_string(&wf) {
        let _ = std::fs::write(&path, json);
    }
}

// ── Price alerts ──────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
struct AlertsFile {
    items: Vec<Alert>,
}

/// `$XDG_DATA_HOME/poly/alerts.json`.
pub fn alerts_path() -> PathBuf {
    data_dir().join("alerts.json")
}

pub fn load_alerts(path: &std::path::Path) -> Vec<Alert> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > ALERTS_VERSION {
        return Vec::new();
    }
    serde_json::from_value::<AlertsFile>(value)
        .map(|f| f.items)
        .unwrap_or_default()
}

pub fn save_alerts(path: &std::path::Path, alerts: &[Alert]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = AlertsFile {
        items: alerts.to_vec(),
    };
    save_versioned(&file, ALERTS_VERSION, path);
}

// ── Viewer recent addresses (MRU) ─────────────────────────────────────────────

const VIEWER_RECENT_VERSION: u32 = 1;
pub const VIEWER_RECENT_MAX: usize = 10;

#[derive(Serialize, Deserialize)]
struct ViewerRecentFile {
    version: u32,
    items: Vec<String>,
}

fn viewer_recent_path() -> PathBuf {
    data_dir().join("viewer_recent.json")
}

pub fn load_viewer_recent() -> Vec<String> {
    let path = viewer_recent_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > VIEWER_RECENT_VERSION {
        return Vec::new();
    }
    serde_json::from_value::<ViewerRecentFile>(value)
        .map(|f| f.items)
        .unwrap_or_default()
}

pub fn save_viewer_recent(items: &[String]) {
    let path = viewer_recent_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let f = ViewerRecentFile {
        version: VIEWER_RECENT_VERSION,
        items: items.to_vec(),
    };
    if let Ok(text) = serde_json::to_string(&f) {
        let _ = std::fs::write(&path, text);
    }
}

// ── Data paths ────────────────────────────────────────────────────────────────

/// Path to the SQLite database: `$XDG_DATA_HOME/poly/poly.db`.
pub fn db_path() -> PathBuf {
    data_dir().join("poly.db")
}

// ── Watchlist export ──────────────────────────────────────────────────────────

/// Write all starred markets to a timestamped JSON file in the poly data directory.
/// Returns the path written on success.
pub fn export_watchlist(
    watchlist: &HashSet<String>,
    markets: &[Market],
) -> Result<PathBuf, std::io::Error> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;

    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%S");
    let path = dir.join(format!("watchlist_export_{}.json", ts));

    let starred: Vec<&Market> = markets
        .iter()
        .filter(|m| watchlist.contains(&m.condition_id))
        .collect();

    let json = serde_json::to_string_pretty(&starred).map_err(std::io::Error::other)?;
    std::fs::write(&path, json)?;
    Ok(path)
}

// ── Internal helpers ──────────────────────────────────────────────────────────

/// Serialize `value` as JSON, inject `"version"` at the top level, then write to `path`.
fn save_versioned<T: Serialize>(value: &T, version: u32, path: &std::path::Path) {
    let mut json_val = match serde_json::to_value(value) {
        Ok(v) => v,
        Err(_) => return,
    };
    if let serde_json::Value::Object(ref mut map) = json_val {
        map.insert("version".to_string(), serde_json::json!(version));
    }
    if let Ok(text) = serde_json::to_string(&json_val) {
        let _ = std::fs::write(path, text);
    }
}
