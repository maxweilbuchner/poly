//! Append-only JSONL audit log for the Mirror copy-trade bot.
//!
//! Mirrors `weatherbot::audit` but writes to
//! `$XDG_DATA_HOME/poly/mirror_audit.jsonl` and carries copy-trade record kinds.
//! Every leader fill we ingest is recorded (`LeaderFillSeen`); every signal
//! produces a `WouldOrder` plus a `PaperTrade` regardless of arm state, so
//! dry-run builds a real track record. Armed actions add `MirrorBuy`/`MirrorSell`
//! and `Fill`. The schema is forward-compatible: consumers ignore record kinds
//! they don't understand.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AuditRecord {
    pub version: u32,
    pub ts: DateTime<Utc>,
    pub kind: AuditKind,
    /// Bracket's real binary-market condition id.
    pub condition_id: String,
    pub label: String,
    pub icao: String,
    pub details: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    /// A new leader fill was ingested into the rolling window.
    LeaderFillSeen,
    /// Buy the executor *would* place under non-dry-run mode.
    WouldOrder,
    /// Real mirrored buy submitted (only when armed + `auto`).
    MirrorBuy,
    /// Real mirrored sell submitted (only when armed + `auto`).
    MirrorSell,
    /// We hold a sub-5-share position the leader is exiting — held to
    /// resolution because the CLOB floor forbids the sell.
    ExitHeld,
    /// The win-rate circuit breaker auto-disarmed the bot.
    BreakerTripped,
    /// Fill report back from CLOB.
    Fill,
    /// Decision to skip (stale feed, idempotent re-fire, slippage, depth, cap…).
    Skip,
    /// A shadow paper trade was opened.
    PaperTrade,
    /// A shadow paper trade resolved Won/Lost.
    PaperResolved,
}

pub struct AuditLog {
    path: PathBuf,
    inner: Mutex<()>,
}

impl AuditLog {
    /// `$XDG_DATA_HOME/poly/mirror_audit.jsonl` by default.
    pub fn default_path() -> PathBuf {
        let base = std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::home_dir()
                    .map(|h| h.join(".local").join("share"))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
        base.join("poly").join("mirror_audit.jsonl")
    }

    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        Ok(Self {
            path,
            inner: Mutex::new(()),
        })
    }

    /// Count records of `kind` at or after `since`.
    pub fn count_kind_since(&self, kind: AuditKind, since: DateTime<Utc>) -> u32 {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return 0;
        };
        text.lines()
            .filter_map(|l| serde_json::from_str::<AuditRecord>(l).ok())
            .filter(|r| r.kind == kind && r.ts >= since)
            .count() as u32
    }

    pub fn append(&self, record: &AuditRecord) {
        let _guard = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let line = match serde_json::to_string(record) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("mirror audit serialize failed: {}", e);
                return;
            }
        };
        let mut file = match std::fs::OpenOptions::new().append(true).open(&self.path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!("mirror audit open failed: {}", e);
                return;
            }
        };
        if let Err(e) = writeln!(file, "{}", line) {
            tracing::warn!("mirror audit write failed: {}", e);
        }
    }
}

/// Build a record with arbitrary `details`.
pub fn record(
    kind: AuditKind,
    condition_id: &str,
    label: &str,
    icao: &str,
    details: serde_json::Value,
) -> AuditRecord {
    AuditRecord {
        version: 1,
        ts: Utc::now(),
        kind,
        condition_id: condition_id.to_string(),
        label: label.to_string(),
        icao: icao.to_string(),
        details,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_counts() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let log = AuditLog::open(tmp.path().to_path_buf()).unwrap();
        log.append(&record(
            AuditKind::LeaderFillSeen,
            "0xa",
            "Wuhan ≥29°C",
            "ZHHH",
            serde_json::json!({"side": "BUY", "size": 6.25}),
        ));
        log.append(&record(
            AuditKind::MirrorBuy,
            "0xa",
            "Wuhan ≥29°C",
            "ZHHH",
            serde_json::json!({}),
        ));
        let text = std::fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(text.lines().count(), 2);
        let since = Utc::now() - chrono::Duration::hours(1);
        assert_eq!(log.count_kind_since(AuditKind::MirrorBuy, since), 1);
        assert_eq!(log.count_kind_since(AuditKind::LeaderFillSeen, since), 1);
    }

    #[test]
    fn kinds_serialize_snake_case() {
        let r = record(
            AuditKind::BreakerTripped,
            "0xa",
            "x",
            "ZHHH",
            serde_json::json!({}),
        );
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains(r#""kind":"breaker_tripped""#));
        let r2 = record(
            AuditKind::ExitHeld,
            "0xa",
            "x",
            "ZHHH",
            serde_json::json!({}),
        );
        let json2 = serde_json::to_string(&r2).unwrap();
        assert!(json2.contains(r#""kind":"exit_held""#));
    }
}
