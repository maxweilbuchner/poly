//! Round-trip serialization tests for persist.rs.
//!
//! Each test writes to a temp directory (overriding XDG_DATA_HOME) and verifies
//! that load returns exactly what was saved. Also tests backward-compatible
//! parsing and version-guard behavior.
//!
//! Tests are serialized via a Mutex because XDG_DATA_HOME is process-global.

use std::collections::HashSet;
use std::sync::Mutex;

use poly::persist::{
    alerts_path, load_alerts, load_snapshot_meta, load_ui_state, load_watchlist, save_alerts,
    save_snapshot_meta, save_ui_state, save_watchlist, SnapshotMeta, UiState,
};
use poly::tui::alerts::{Alert, AlertState, Direction};
use poly::tui::{DateFilter, ProbFilter, SortMode, VolumeFilter};

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Run `f` with `XDG_DATA_HOME` pointed at a fresh temp directory.
/// Serialized via ENV_LOCK to prevent parallel env-var interference.
fn with_temp_data_dir<F: FnOnce()>(f: F) {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("XDG_DATA_HOME").ok();
    unsafe { std::env::set_var("XDG_DATA_HOME", dir.path()) };
    f();
    match prev {
        Some(v) => unsafe { std::env::set_var("XDG_DATA_HOME", v) },
        None => unsafe { std::env::remove_var("XDG_DATA_HOME") },
    }
}

// ── UiState ──────────────────────────────────────────────────────────────────

#[test]
fn ui_state_round_trip() {
    with_temp_data_dir(|| {
        let state = UiState {
            sort_mode: SortMode::EndDate,
            date_filter: DateFilter::Month,
            prob_filter: ProbFilter::Prob80_98,
            volume_filter: VolumeFilter::K100,
            category_filter: Some("crypto".to_string()),
            show_settled_losses: true,
            ..Default::default()
        };
        save_ui_state(&state);
        let loaded = load_ui_state();

        assert_eq!(
            format!("{:?}", state.sort_mode),
            format!("{:?}", loaded.sort_mode)
        );
        assert_eq!(
            format!("{:?}", state.date_filter),
            format!("{:?}", loaded.date_filter)
        );
        assert_eq!(
            format!("{:?}", state.prob_filter),
            format!("{:?}", loaded.prob_filter)
        );
        assert_eq!(
            format!("{:?}", state.volume_filter),
            format!("{:?}", loaded.volume_filter)
        );
        assert_eq!(loaded.category_filter, Some("crypto".to_string()));
        assert!(loaded.show_settled_losses);
    });
}

// A file written before the settled-loss toggle existed keeps every saved
// filter and loads the toggle as off (settled losses hidden).
#[test]
fn ui_state_without_settled_loss_toggle_still_loads() {
    with_temp_data_dir(|| {
        let dir = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("poly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ui_state.json"),
            r#"{"version":1,"sort_mode":"EndDate","date_filter":"Week","prob_filter":"All","volume_filter":"K10","category_filter":"Sports"}"#,
        )
        .unwrap();
        let loaded = load_ui_state();
        assert_eq!(format!("{:?}", loaded.sort_mode), "EndDate");
        assert_eq!(format!("{:?}", loaded.volume_filter), "K10");
        assert_eq!(loaded.category_filter, Some("Sports".to_string()));
        assert!(!loaded.show_settled_losses);
    });
}

#[test]
fn ui_state_round_trips_typed_filter_values() {
    with_temp_data_dir(|| {
        save_ui_state(&UiState {
            date_custom: Some(36),
            prob_custom: Some((20.0, 62.5)),
            volume_custom: Some(50_000.0),
            group_events: true,
            ..Default::default()
        });
        let loaded = load_ui_state();
        assert!(loaded.group_events);
        assert_eq!(loaded.date_custom, Some(36));
        assert_eq!(loaded.prob_custom, Some((20.0, 62.5)));
        assert_eq!(loaded.volume_custom, Some(50_000.0));
    });
}

/// A file from before typed values existed, holding a preset that has since
/// been removed: everything else in it must survive.
#[test]
fn ui_state_loads_a_file_written_before_typed_values() {
    with_temp_data_dir(|| {
        let dir = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("poly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ui_state.json"),
            r#"{"version":1,"sort_mode":"EndDate","date_filter":"Week","prob_filter":"Prob90_98","volume_filter":"K10","category_filter":"Crypto"}"#,
        )
        .unwrap();
        let loaded = load_ui_state();
        assert_eq!(loaded.sort_mode, SortMode::EndDate);
        assert_eq!(loaded.date_filter, DateFilter::Week);
        assert_eq!(loaded.prob_filter, ProbFilter::Prob80_98);
        assert_eq!(loaded.volume_filter, VolumeFilter::K10);
        assert_eq!(loaded.category_filter.as_deref(), Some("Crypto"));
        assert_eq!(loaded.date_custom, None);
        assert_eq!(loaded.prob_custom, None);
        assert_eq!(loaded.volume_custom, None);
        assert!(
            !loaded.group_events,
            "grouping is off unless the file says so"
        );
    });
}

/// What an older binary sees: the version it accepts (it resets everything on
/// a newer one), its own fields intact, and the typed values as extra keys it
/// ignores.
#[test]
fn ui_state_with_typed_values_stays_readable_by_older_binaries() {
    with_temp_data_dir(|| {
        save_ui_state(&UiState {
            sort_mode: SortMode::EndDate,
            prob_custom: Some((20.0, 60.0)),
            ..Default::default()
        });
        let path = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap())
            .join("poly")
            .join("ui_state.json");
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["sort_mode"], "EndDate");
        assert_eq!(json["date_filter"], "All");
        assert_eq!(json["prob_filter"], "All");
        assert_eq!(json["volume_filter"], "All");
        assert_eq!(json["prob_custom"], serde_json::json!([20.0, 60.0]));
    });
}

#[test]
fn ui_state_defaults_on_missing_file() {
    with_temp_data_dir(|| {
        let loaded = load_ui_state();
        assert_eq!(
            format!("{:?}", loaded.sort_mode),
            format!("{:?}", SortMode::default())
        );
        assert!(loaded.category_filter.is_none());
    });
}

#[test]
fn ui_state_defaults_on_corrupt_json() {
    with_temp_data_dir(|| {
        let dir = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("poly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ui_state.json"), "not valid json {{{").unwrap();
        let loaded = load_ui_state();
        assert_eq!(
            format!("{:?}", loaded.sort_mode),
            format!("{:?}", SortMode::default())
        );
    });
}

#[test]
fn ui_state_defaults_on_future_version() {
    with_temp_data_dir(|| {
        let dir = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("poly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ui_state.json"),
            r#"{"version":999,"sort_mode":"EndDate"}"#,
        )
        .unwrap();
        let loaded = load_ui_state();
        // Should fall back to defaults rather than use the future-version data.
        assert_eq!(
            format!("{:?}", loaded.sort_mode),
            format!("{:?}", SortMode::default())
        );
    });
}

// ── SnapshotMeta ─────────────────────────────────────────────────────────────

#[test]
fn snapshot_meta_round_trip() {
    with_temp_data_dir(|| {
        let meta = SnapshotMeta {
            last_snapshot_at: Some("2026-04-18T12:00:00+00:00".to_string()),
            last_snapshot_count: 7133,
            started_at: None,
        };
        save_snapshot_meta(&meta);
        let loaded = load_snapshot_meta();

        assert_eq!(loaded.last_snapshot_at, meta.last_snapshot_at);
        assert_eq!(loaded.last_snapshot_count, 7133);
    });
}

#[test]
fn snapshot_meta_defaults_on_missing_file() {
    with_temp_data_dir(|| {
        let loaded = load_snapshot_meta();
        assert!(loaded.last_snapshot_at.is_none());
        assert_eq!(loaded.last_snapshot_count, 0);
    });
}

// ── Watchlist ────────────────────────────────────────────────────────────────

#[test]
fn watchlist_round_trip() {
    with_temp_data_dir(|| {
        let mut wl = HashSet::new();
        wl.insert("cond-id-alpha".to_string());
        wl.insert("cond-id-beta".to_string());
        wl.insert("cond-id-gamma".to_string());
        save_watchlist(&wl);
        let loaded = load_watchlist();

        assert_eq!(loaded.len(), 3);
        assert!(loaded.contains("cond-id-alpha"));
        assert!(loaded.contains("cond-id-beta"));
        assert!(loaded.contains("cond-id-gamma"));
    });
}

#[test]
fn watchlist_empty_round_trip() {
    with_temp_data_dir(|| {
        let wl = HashSet::new();
        save_watchlist(&wl);
        let loaded = load_watchlist();
        assert!(loaded.is_empty());
    });
}

#[test]
fn watchlist_v0_compat_reads_raw_array() {
    with_temp_data_dir(|| {
        // Older binaries wrote a bare JSON array without version wrapper.
        let dir = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("poly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("watchlist.json"), r#"["old-id-1","old-id-2"]"#).unwrap();
        let loaded = load_watchlist();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains("old-id-1"));
        assert!(loaded.contains("old-id-2"));
    });
}

#[test]
fn watchlist_defaults_on_corrupt_json() {
    with_temp_data_dir(|| {
        let dir = std::path::PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("poly");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("watchlist.json"), "garbage").unwrap();
        let loaded = load_watchlist();
        assert!(loaded.is_empty());
    });
}

// ── Price alerts ─────────────────────────────────────────────────────────────

fn sample_alerts() -> Vec<Alert> {
    vec![
        Alert {
            condition_id: "0xabc".into(),
            token_id: "111".into(),
            outcome: "Yes".into(),
            question: "Will it happen?".into(),
            direction: Direction::Above,
            threshold: 0.65,
            created_at: 1_794_000_000,
            triggered_at: None,
        },
        Alert {
            condition_id: "0xdef".into(),
            token_id: "222".into(),
            outcome: "No".into(),
            question: "Will it not?".into(),
            direction: Direction::Below,
            threshold: 0.4,
            created_at: 1_794_000_100,
            triggered_at: Some(1_794_000_200),
        },
    ]
}

#[test]
fn alerts_round_trip() {
    with_temp_data_dir(|| {
        let path = alerts_path();
        assert!(path.ends_with("poly/alerts.json"));
        assert!(load_alerts(&path).is_empty(), "no file yet");

        let alerts = sample_alerts();
        save_alerts(&path, &alerts);
        assert_eq!(load_alerts(&path), alerts);

        // What the TUI starts with after a restart.
        let state = AlertState::load();
        assert_eq!(state.items, alerts);
        assert_eq!(state.path, Some(path.clone()));

        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["items"][1]["triggered_at"], 1_794_000_200);
    });
}

#[test]
fn alerts_saving_none_empties_the_file() {
    with_temp_data_dir(|| {
        let path = alerts_path();
        save_alerts(&path, &sample_alerts());
        save_alerts(&path, &[]);
        assert!(load_alerts(&path).is_empty());
    });
}

#[test]
fn alerts_default_on_corrupt_json_and_future_version() {
    with_temp_data_dir(|| {
        let path = alerts_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "garbage").unwrap();
        assert!(load_alerts(&path).is_empty());

        save_alerts(&path, &sample_alerts());
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace(r#""version":1"#, r#""version":999"#)).unwrap();
        assert!(load_alerts(&path).is_empty());
    });
}
