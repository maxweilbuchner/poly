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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bucket {
    pub token_id: String,
    pub lower: Option<i32>,
    pub upper: Option<i32>,
}

impl Bucket {
    /// True iff `temp_c` falls inside this bucket.
    pub fn contains(&self, temp_c: i32) -> bool {
        let lo_ok = self.lower.is_none_or(|lo| temp_c >= lo);
        let hi_ok = self.upper.is_none_or(|hi| temp_c <= hi);
        lo_ok && hi_ok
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

    fn buckets() -> Vec<Bucket> {
        vec![
            Bucket {
                token_id: "t0".into(),
                lower: None,
                upper: Some(23),
            },
            Bucket {
                token_id: "t1".into(),
                lower: Some(24),
                upper: Some(24),
            },
            Bucket {
                token_id: "t2".into(),
                lower: Some(25),
                upper: Some(25),
            },
            Bucket {
                token_id: "t3".into(),
                lower: Some(26),
                upper: Some(26),
            },
            Bucket {
                token_id: "t4".into(),
                lower: Some(27),
                upper: Some(27),
            },
            Bucket {
                token_id: "t5".into(),
                lower: Some(28),
                upper: Some(28),
            },
            Bucket {
                token_id: "t6".into(),
                lower: Some(29),
                upper: None,
            },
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
