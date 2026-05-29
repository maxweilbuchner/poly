//! Observer state types: buckets, positions, and the per-position exit state
//! machine. Kept deliberately small and free of TUI/HTTP concerns so a future
//! entry bot can reuse the same domain model.

use serde::{Deserialize, Serialize};

/// Which side of a binary market is held: YES wins if the bucket contains the
/// daily max; NO wins if it does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PositionSide {
    Yes,
    No,
}

/// A single resolution bucket in integer °C. `lower = None` means open-ended
/// below (e.g. "23 or below"); `upper = None` means open-ended above
/// (e.g. "29 or above"). For a single-degree bucket, `lower == upper`.
///
/// Each bucket-market on Polymarket is binary: holds a YES and a NO outcome
/// with separate CLOB token IDs. We carry both so the runtime can match the
/// user's position regardless of side, and the executor can sell the
/// correct side on a HardKill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bucket {
    /// CLOB token ID for the YES outcome of this bucket's market. This is
    /// the token sold on a YES-side HardKill.
    #[serde(alias = "token_id", rename = "token_id")]
    pub yes_token_id: String,
    /// CLOB token ID for the NO outcome. Optional for back-compat with old
    /// manual observer.toml files that only specified the YES token.
    #[serde(default)]
    pub no_token_id: Option<String>,
    pub lower: Option<i32>,
    pub upper: Option<i32>,
}

impl Bucket {
    /// Render the bucket as a short label suitable for table display:
    /// open-ended ends become `"≤23°C"` / `"≥29°C"`, single-degree shows
    /// as `"24°C"`, ranges as `"24–26°C"`.
    pub fn label(&self) -> String {
        match (self.lower, self.upper) {
            (None, Some(u)) => format!("≤{}°C", u),
            (Some(l), None) => format!("≥{}°C", l),
            (Some(l), Some(u)) if l == u => format!("{}°C", l),
            (Some(l), Some(u)) => format!("{}–{}°C", l, u),
            (None, None) => "any".to_string(),
        }
    }

    /// True iff `temp_c` falls inside this bucket.
    pub fn contains(&self, temp_c: i32) -> bool {
        let lo_ok = self.lower.is_none_or(|lo| temp_c >= lo);
        let hi_ok = self.upper.is_none_or(|hi| temp_c <= hi);
        lo_ok && hi_ok
    }

    /// True iff `token_id` matches either side of this bucket's binary
    /// market. Used by the runtime to join the user's held position.
    pub fn matches_token(&self, token_id: &str) -> bool {
        self.yes_token_id == token_id || self.no_token_id.as_deref() == Some(token_id)
    }

    /// Which side of this bucket the given token represents, if either.
    pub fn side_of(&self, token_id: &str) -> Option<PositionSide> {
        if self.yes_token_id == token_id {
            Some(PositionSide::Yes)
        } else if self.no_token_id.as_deref() == Some(token_id) {
            Some(PositionSide::No)
        } else {
            None
        }
    }
}

/// Find the index of the bucket containing `temp_c`. Returns `None` if no
/// bucket matches — a misconfiguration the runtime should surface.
pub fn bucket_index_of(temp_c: i32, buckets: &[Bucket]) -> Option<usize> {
    buckets.iter().position(|b| b.contains(temp_c))
}

/// A specific position the user holds in one watched market.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchedPosition {
    pub side: PositionSide,
    /// Index into the market's `buckets` array.
    pub bucket_index: usize,
    pub size: f64,
    pub avg_entry: f64,
}

/// Snapshot of one watched market for the TUI render loop. Built by the
/// runtime each time a per-market task produces new state; rendered as one
/// row in the Observer tab. Kept Clone + Debug for cheap snapshot publishing.
#[derive(Clone, Debug)]
pub struct WatchedMarketSnapshot {
    pub condition_id: String,
    pub label: String,
    pub icao: String,
    pub position: Option<WatchedPosition>,
    /// Human-readable label for the held bucket, e.g. `"26°C"`, `"≤23°C"`,
    /// `"≥29°C"`. None when no position is mapped or the bucket is unknown.
    pub held_bucket_label: Option<String>,
    pub observed_max_c: Option<i32>,
    pub latest_metar_at: Option<chrono::DateTime<chrono::Utc>>,
    pub latest_metar_raw: Option<String>,
    pub forecast_high_c: Option<f64>,
    pub status: crate::observer::signal::PositionStatus,
    /// True iff the most recent METAR is fresh enough for the executor to
    /// act on (within `metar_staleness_secs` of now).
    pub feed_fresh: bool,
    pub last_polled_at: chrono::DateTime<chrono::Utc>,
}

/// Snapshot of the whole observer for the TUI render loop.
#[derive(Clone, Debug, Default)]
pub struct ObserverSnapshot {
    pub markets: Vec<WatchedMarketSnapshot>,
    /// True iff the user has hit the kill switch.
    pub disarmed: bool,
}

/// Per-position exit lifecycle. Persisted to disk so a restart never
/// double-fires and never forgets an in-flight exit (spec §10).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ExitState {
    /// Nothing has triggered yet.
    #[default]
    Watching,
    /// A HardKill has been raised; pre-trade checks not yet run.
    Triggered,
    /// Order submitted; carries any partial-fill progress.
    Submitting { filled_size: f64 },
    /// Position fully exited.
    Exited { filled_size: f64 },
    /// Pre-trade or book check refused the exit (e.g. book below floor).
    Blocked { reason: String },
}

impl ExitState {
    /// True if the executor should refuse to issue a new order — either the
    /// position is fully out or an attempt is already in-flight.
    pub fn is_terminal_or_pending(&self) -> bool {
        matches!(
            self,
            ExitState::Submitting { .. } | ExitState::Exited { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(yes: &str, lo: Option<i32>, hi: Option<i32>) -> Bucket {
        Bucket {
            yes_token_id: yes.into(),
            no_token_id: None,
            lower: lo,
            upper: hi,
        }
    }
    fn buckets() -> Vec<Bucket> {
        vec![
            b("t0", None, Some(23)),
            b("t1", Some(24), Some(24)),
            b("t2", Some(25), Some(25)),
            b("t3", Some(26), Some(26)),
            b("t4", Some(27), Some(27)),
            b("t5", Some(28), Some(28)),
            b("t6", Some(29), None),
        ]
    }

    #[test]
    fn bucket_index_open_ended_low() {
        let bs = buckets();
        assert_eq!(bucket_index_of(15, &bs), Some(0));
        assert_eq!(bucket_index_of(23, &bs), Some(0));
    }

    #[test]
    fn bucket_index_single_degree() {
        let bs = buckets();
        assert_eq!(bucket_index_of(24, &bs), Some(1));
        assert_eq!(bucket_index_of(27, &bs), Some(4));
    }

    #[test]
    fn bucket_index_open_ended_high() {
        let bs = buckets();
        assert_eq!(bucket_index_of(29, &bs), Some(6));
        assert_eq!(bucket_index_of(45, &bs), Some(6));
    }

    #[test]
    fn exit_state_terminal_or_pending() {
        assert!(!ExitState::Watching.is_terminal_or_pending());
        assert!(!ExitState::Triggered.is_terminal_or_pending());
        assert!(ExitState::Submitting { filled_size: 0.0 }.is_terminal_or_pending());
        assert!(ExitState::Exited { filled_size: 10.0 }.is_terminal_or_pending());
        assert!(!ExitState::Blocked {
            reason: "book".into()
        }
        .is_terminal_or_pending());
    }
}
