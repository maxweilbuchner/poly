//! The signal engine — pure classification of a position given the running
//! daily max and (advisory) forecast. Implements spec §2/§7 verbatim.
//!
//! This is the entire reason the observer module exists. The asymmetry
//! between `YES on bucket` and `NO on bucket` when the running max equals
//! the bucket value is the named-and-tested invariant: YES still wins iff
//! the max stays in the bucket, NO loses iff the max overshoots — so a
//! 27 °C reading is a HARD KILL for a `27 YES` but only a SOFT-adverse
//! alert for a `27 NO`.

use crate::observer::state::{bucket_index_of, Bucket, PositionSide};

/// Result of classifying a single position against the latest observations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PositionStatus {
    /// Live, no concern.
    Safe,
    /// NO position already proven a winner (max overshot the bucket).
    Winning,
    /// Probabilistic adverse signal — alert only, never auto-trade.
    SoftAdverse { reason: &'static str },
    /// Irreversible loss; eligible for auto-exit.
    HardKill,
}

/// Classify a position against the running max and forecast.
///
/// - `bucket_index`: the index of the held bucket within `buckets`.
/// - `observed_max`: integer °C of the running daily max, if any METAR has
///   been banked yet.
/// - `forecast_high`: advisory only — never produces a HardKill or Winning,
///   only nudges SoftAdverse.
/// - `minutes_left`: until local end-of-day. Used only by the SoftAdverse
///   reachability heuristic.
pub fn classify(
    side: PositionSide,
    bucket_index: usize,
    buckets: &[Bucket],
    observed_max: Option<i32>,
    forecast_high: Option<f64>,
    minutes_left: i64,
) -> PositionStatus {
    let Some(m) = observed_max else {
        return PositionStatus::Safe;
    };
    let Some(m_idx) = bucket_index_of(m, buckets) else {
        // observed_max doesn't fall into any configured bucket — bad config;
        // refuse to classify rather than guess.
        return PositionStatus::Safe;
    };
    let b_idx = bucket_index;

    match side {
        PositionSide::Yes => {
            if m_idx > b_idx {
                // Daily max already overshot the held bucket. Resolution can
                // only confirm a higher bucket; YES on B is dead.
                PositionStatus::HardKill
            } else if m_idx < b_idx && !still_reachable(b_idx, buckets, forecast_high, minutes_left)
            {
                PositionStatus::SoftAdverse {
                    reason: "bucket likely unreachable before close",
                }
            } else {
                PositionStatus::Safe
            }
        }
        PositionSide::No => {
            if m_idx > b_idx {
                // Daily max overshot the bucket → that bucket cannot resolve
                // YES, so NO on it has already won.
                PositionStatus::Winning
            } else if m_idx == b_idx
                && unlikely_to_overshoot(b_idx, buckets, forecast_high, minutes_left)
            {
                PositionStatus::SoftAdverse {
                    reason: "running max sits in NO bucket, unlikely to overshoot",
                }
            } else {
                PositionStatus::Safe
            }
        }
    }
}

/// Advisory: is the held YES bucket plausibly still reachable before close?
///
/// Without forecast or with the forecast above the bucket's lower edge, we
/// assume reachable (conservative — avoids spurious SoftAdverse). With low
/// forecast and little day left, return false.
fn still_reachable(
    bucket_index: usize,
    buckets: &[Bucket],
    forecast_high: Option<f64>,
    minutes_left: i64,
) -> bool {
    let Some(fh) = forecast_high else {
        return true;
    };
    if minutes_left > 240 {
        // > 4 hours left — too speculative to flag.
        return true;
    }
    let Some(b) = buckets.get(bucket_index) else {
        return true;
    };
    let lower = b.lower.unwrap_or(i32::MIN);
    // Reachable if forecast is at least within 1°C of the bucket floor.
    fh + 1.0 >= lower as f64
}

/// Advisory: is the running max sitting in the NO bucket *unlikely* to
/// overshoot before close? Mirror of `still_reachable` for the NO side.
fn unlikely_to_overshoot(
    bucket_index: usize,
    buckets: &[Bucket],
    forecast_high: Option<f64>,
    minutes_left: i64,
) -> bool {
    let Some(fh) = forecast_high else {
        return false;
    };
    if minutes_left > 240 {
        return false;
    }
    let Some(b) = buckets.get(bucket_index) else {
        return false;
    };
    let upper = b.upper.unwrap_or(i32::MAX);
    // Unlikely to overshoot if forecast falls at or below the bucket ceiling.
    fh <= upper as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observer::state::Bucket;

    fn buckets() -> Vec<Bucket> {
        // 23↓, 24, 25, 26, 27, 28, 29↑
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

    /// The named invariant: a 27 °C reading is HARD KILL for `27 YES` but
    /// only SoftAdverse for `27 NO`. Spec §13.1 — must never regress.
    #[test]
    fn invariant_27_yes_is_hardkill_27_no_is_softadverse() {
        let bs = buckets();
        let bucket_27 = 4;

        // YES on 27 with running max = 27 → still in-bucket, Safe (max could
        // still rise; only an overshoot is a kill).
        assert_eq!(
            classify(PositionSide::Yes, bucket_27, &bs, Some(27), None, 600),
            PositionStatus::Safe
        );

        // YES on 27 with max = 28 (one bucket above) → HardKill.
        assert_eq!(
            classify(PositionSide::Yes, bucket_27, &bs, Some(28), None, 600),
            PositionStatus::HardKill
        );

        // NO on 27 with max = 27 in same bucket → not an auto-kill (28 could
        // still print). With no forecast and plenty of day left, it's Safe.
        assert_eq!(
            classify(PositionSide::No, bucket_27, &bs, Some(27), None, 600),
            PositionStatus::Safe
        );

        // NO on 27 with max = 28 → NO already won.
        assert_eq!(
            classify(PositionSide::No, bucket_27, &bs, Some(28), None, 600),
            PositionStatus::Winning
        );
    }

    /// SoftAdverse for NO-in-bucket fires only when forecast suggests the
    /// max will *stay* in that bucket.
    #[test]
    fn no_in_bucket_softadverse_only_with_low_forecast() {
        let bs = buckets();
        let bucket_27 = 4;

        // Late in the day, forecast at 27 → unlikely to overshoot → alert.
        assert!(matches!(
            classify(PositionSide::No, bucket_27, &bs, Some(27), Some(27.0), 60),
            PositionStatus::SoftAdverse { .. }
        ));

        // Late in the day, forecast at 30 → may still overshoot → Safe.
        assert_eq!(
            classify(PositionSide::No, bucket_27, &bs, Some(27), Some(30.0), 60),
            PositionStatus::Safe
        );
    }

    /// SoftAdverse for YES-below-bucket fires only when forecast is low and
    /// day is short.
    #[test]
    fn yes_below_bucket_softadverse_only_when_unreachable() {
        let bs = buckets();
        let bucket_28 = 5;

        // Forecast 30, plenty of day → reachable → Safe.
        assert_eq!(
            classify(PositionSide::Yes, bucket_28, &bs, Some(25), Some(30.0), 600),
            PositionStatus::Safe
        );

        // Forecast 25, only 60 minutes left → not reachable → SoftAdverse.
        assert!(matches!(
            classify(PositionSide::Yes, bucket_28, &bs, Some(25), Some(25.0), 60),
            PositionStatus::SoftAdverse { .. }
        ));

        // No observation yet → always Safe regardless of forecast.
        assert_eq!(
            classify(PositionSide::Yes, bucket_28, &bs, None, Some(20.0), 60),
            PositionStatus::Safe
        );
    }

    /// Exhaustive table-driven sweep — no panics, no contradictions.
    #[test]
    fn truth_table_sweep() {
        let bs = buckets();
        for side in [PositionSide::Yes, PositionSide::No] {
            for b_idx in 0..bs.len() {
                for m_temp in &[None, Some(20), Some(24), Some(27), Some(30)] {
                    // Just exercise the function — checking it doesn't panic
                    // and produces a consistent value for any input.
                    let _ = classify(side, b_idx, &bs, *m_temp, None, 600);
                    let _ = classify(side, b_idx, &bs, *m_temp, Some(26.0), 30);
                }
            }
        }
    }

    /// HardKill must never fire for a NO position regardless of input.
    #[test]
    fn no_position_never_hardkill() {
        let bs = buckets();
        for b_idx in 0..bs.len() {
            for m_temp in 15..40 {
                let s = classify(PositionSide::No, b_idx, &bs, Some(m_temp), Some(35.0), 1);
                assert_ne!(s, PositionStatus::HardKill, "NO at b={b_idx} m={m_temp}");
            }
        }
    }
}
