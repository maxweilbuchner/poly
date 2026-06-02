//! Append-only JSONL audit log for the observer.
//!
//! Every classification result, would-be order, real order, fill, and skip
//! decision is written as one JSON line to
//! `$XDG_DATA_HOME/poly/observer_audit.jsonl`. The schema is forward-
//! compatible: every record has a `kind` discriminant, and consumers should
//! ignore records with kinds they don't understand. This is the file the
//! spec §13.2 shadow-run gate reads.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::observer::metar::MetarObservation;
use crate::observer::signal::PositionStatus;
use crate::observer::state::PositionSide;

/// One audit record. Anything specific to executor PRs (would-be order,
/// fill, skip) lands in `details` so the shape is stable.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditRecord {
    /// Schema version — bump when the record shape changes incompatibly.
    pub version: u32,
    pub ts: DateTime<Utc>,
    pub kind: AuditKind,
    pub condition_id: String,
    pub label: String,
    pub icao: String,
    pub details: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    /// Output of `signal::classify` for one position at one Tick.
    Classification,
    /// Order the executor *would* place under non-dry-run mode.
    WouldOrder,
    /// Real order submitted (only in `arm_and_confirm` or `auto`).
    OrderSubmitted,
    /// Fill report back from CLOB.
    Fill,
    /// Decision to skip (stale feed, idempotent re-fire, circuit breaker).
    Skip,
    /// Data-quality guard rejected an incoming reading.
    GuardRejected,
}

/// Append-only writer. Wraps a single file with a Mutex so multiple per-
/// market tasks can hand records to one writer without interleaving lines.
pub struct AuditLog {
    path: PathBuf,
    inner: Mutex<()>,
}

impl AuditLog {
    /// `$XDG_DATA_HOME/poly/observer_audit.jsonl` by default.
    pub fn default_path() -> PathBuf {
        let base = std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::home_dir()
                    .map(|h| h.join(".local").join("share"))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
        base.join("poly").join("observer_audit.jsonl")
    }

    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Touch the file so subsequent `OpenOptions::append` won't fail on
        // a missing-parent race.
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        Ok(Self {
            path,
            inner: Mutex::new(()),
        })
    }

    /// Count records of `kind` whose timestamp is at or after `since`. Used on
    /// startup to seed the circuit breaker from durable history so a crash-loop
    /// can't reset the per-session auto-sell budget by relaunching (H2).
    /// Unparseable lines are skipped — the audit log is forward-compatible.
    pub fn count_kind_since(&self, kind: AuditKind, since: DateTime<Utc>) -> u32 {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return 0;
        };
        text.lines()
            .filter_map(|l| serde_json::from_str::<AuditRecord>(l).ok())
            .filter(|r| r.kind == kind && r.ts >= since)
            .count() as u32
    }

    /// Append one record. Errors are swallowed and logged via `tracing` —
    /// audit-log failures must never block trading decisions, but they're
    /// loud enough that operators notice.
    pub fn append(&self, record: &AuditRecord) {
        let _guard = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let line = match serde_json::to_string(record) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("audit serialize failed: {}", e);
                return;
            }
        };
        let mut file = match std::fs::OpenOptions::new().append(true).open(&self.path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("audit open failed: {}", e);
                return;
            }
        };
        if let Err(e) = writeln!(file, "{}", line) {
            tracing::warn!("audit write failed: {}", e);
        }
    }
}

/// Helper: build a Classification audit record from a status + context.
#[allow(clippy::too_many_arguments)]
pub fn classification_record(
    condition_id: &str,
    label: &str,
    icao: &str,
    side: PositionSide,
    bucket_index: usize,
    observed_max: Option<i32>,
    forecast_high: Option<f64>,
    status: &PositionStatus,
    latest: Option<&MetarObservation>,
) -> AuditRecord {
    AuditRecord {
        version: 1,
        ts: Utc::now(),
        kind: AuditKind::Classification,
        condition_id: condition_id.to_string(),
        label: label.to_string(),
        icao: icao.to_string(),
        details: serde_json::json!({
            "side": side,
            "bucket_index": bucket_index,
            "observed_max_c": observed_max,
            "forecast_high_c": forecast_high,
            "status": status_serial(status),
            "latest_metar_at": latest.map(|o| o.observed_at),
            "latest_metar_temp_c": latest.and_then(|o| o.temp_c),
            "latest_metar_raw": latest.map(|o| o.raw.as_str()),
        }),
    }
}

/// Helper: build a `GuardRejected` record for a reading the data-quality
/// guard refused to bank into the daily max (spec §9).
pub fn guard_rejected_record(
    condition_id: &str,
    label: &str,
    icao: &str,
    temp_c: i32,
    observed_at: DateTime<Utc>,
    raw: &str,
    reason: &str,
) -> AuditRecord {
    AuditRecord {
        version: 1,
        ts: Utc::now(),
        kind: AuditKind::GuardRejected,
        condition_id: condition_id.to_string(),
        label: label.to_string(),
        icao: icao.to_string(),
        details: serde_json::json!({
            "temp_c": temp_c,
            "observed_at": observed_at,
            "raw": raw,
            "reason": reason,
        }),
    }
}

fn status_serial(s: &PositionStatus) -> serde_json::Value {
    match s {
        PositionStatus::Safe => serde_json::json!({"kind": "safe"}),
        PositionStatus::Winning => serde_json::json!({"kind": "winning"}),
        PositionStatus::SoftAdverse { reason } => {
            serde_json::json!({"kind": "soft_adverse", "reason": reason})
        }
        PositionStatus::HardKill => serde_json::json!({"kind": "hard_kill"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_reads_back() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path().to_path_buf()).unwrap();
        let rec = AuditRecord {
            version: 1,
            ts: Utc::now(),
            kind: AuditKind::Classification,
            condition_id: "0xabc".into(),
            label: "Shanghai".into(),
            icao: "ZSPD".into(),
            details: serde_json::json!({"status": {"kind": "safe"}}),
        };
        log.append(&rec);
        log.append(&rec);
        let text = std::fs::read_to_string(tmp.path()).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed: AuditRecord = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed.kind, AuditKind::Classification);
        assert_eq!(parsed.icao, "ZSPD");
    }

    #[test]
    fn count_kind_since_filters_by_kind_and_time() {
        use chrono::Duration;
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path().to_path_buf()).unwrap();
        let now = Utc::now();
        let rec = |kind: AuditKind, ts: DateTime<Utc>| AuditRecord {
            version: 1,
            ts,
            kind,
            condition_id: "0xabc".into(),
            label: "x".into(),
            icao: "ZSPD".into(),
            details: serde_json::json!({}),
        };
        log.append(&rec(AuditKind::OrderSubmitted, now - Duration::hours(2)));
        log.append(&rec(AuditKind::OrderSubmitted, now - Duration::minutes(1)));
        // Older than the cutoff — excluded.
        log.append(&rec(AuditKind::OrderSubmitted, now - Duration::hours(48)));
        // Right kind window but wrong kind — excluded.
        log.append(&rec(AuditKind::WouldOrder, now));

        let since = now - Duration::hours(24);
        assert_eq!(log.count_kind_since(AuditKind::OrderSubmitted, since), 2);
        assert_eq!(log.count_kind_since(AuditKind::WouldOrder, since), 1);
    }

    #[test]
    fn classification_helper_records_hardkill() {
        let rec = classification_record(
            "0xabc",
            "Shanghai",
            "ZSPD",
            PositionSide::Yes,
            4,
            Some(28),
            None,
            &PositionStatus::HardKill,
            None,
        );
        assert_eq!(rec.kind, AuditKind::Classification);
        assert_eq!(rec.details["status"]["kind"], "hard_kill");
        assert_eq!(rec.details["observed_max_c"], 28);
    }
}
