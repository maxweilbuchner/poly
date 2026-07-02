//! Entry signal engine — pure detection of a "locked favorite" temperature
//! bracket and the price gate that turns a lock into a buy suggestion.
//!
//! The whole edge: once a city's daily extreme is realized and the winning
//! bracket is near-certain, the market is sometimes slow to converge to $1.00.
//! Buying the favorite at ~0.90–0.96 collects 1.00. The risk is a *false*
//! lock buying a losing bracket near 1.00, so detection is deliberately
//! conservative — three independent gates must all pass.

use crate::observer::state::{bucket_index_of, Bucket};
use crate::weatherbot::state::{EntrySignal, TempMetric};

/// Whether a market's winning bracket is considered locked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockState {
    NotLocked {
        reason: &'static str,
    },
    Locked {
        winning_index: usize,
        observed_extreme_c: i32,
        /// Degrees (market-native unit) between the observed extreme and the
        /// flip point into the adjacent bracket; `None` when the winning
        /// bracket is open-ended (cannot flip). Recorded in the audit trail so
        /// losses can be analyzed against the margin that was actually seen.
        headroom_deg: Option<i32>,
    },
}

/// Detect whether the winning bracket is locked, given the observed daily
/// extreme so far. Three gates, all conservative:
///
/// 1. **Time-window:** the local hour must be at or past `window_end_hour`
///    (peak-heat end for highs, dawn end for lows) — before that the extreme
///    can still move into another bracket.
/// 2. **Bracket-margin:** the observed extreme must sit at least `margin_c`
///    degrees below the point where it would flip into the next-higher bracket
///    (`upper + 1` for highs) — or above the next-lower flip point (`lower - 1`)
///    for lows. Because the winning bracket *contains* the observed extreme, an
///    integer single-degree bracket still clears the default `margin_c = 1` (one
///    degree of headroom to the next bracket), while a reading deep inside a
///    wider °F range clears by more. Measuring against `upper`/`lower` directly
///    (rather than the flip point) would make every single-degree winner fail,
///    since `upper == observed` there.
/// 3. **Forecast (advisory):** if the forecast still points beyond the
///    bracket, refuse — the extreme may not be in yet.
pub fn detect_lock(
    metric: TempMetric,
    observed_extreme: Option<i32>,
    brackets: &[Bucket],
    local_hour: u32,
    window_end_hour: u32,
    margin_c: i32,
    forecast: Option<f64>,
) -> LockState {
    // Gate 1 — time window.
    if local_hour < window_end_hour {
        return LockState::NotLocked {
            reason: "before extreme window",
        };
    }

    let Some(observed) = observed_extreme else {
        return LockState::NotLocked {
            reason: "no observation yet",
        };
    };
    let Some(idx) = bucket_index_of(observed, brackets) else {
        return LockState::NotLocked {
            reason: "observation outside ladder",
        };
    };
    let bucket = &brackets[idx];

    // Gates 2 & 3 — direction-specific margin + forecast.
    let headroom_deg = match metric {
        TempMetric::Highest => {
            if let Some(upper) = bucket.upper {
                // Headroom before the extreme would flip into the next-higher
                // bracket, whose first integer is `upper + 1`.
                if (upper + 1) - observed < margin_c {
                    return LockState::NotLocked {
                        reason: "within margin of upper edge",
                    };
                }
            }
            if let (Some(upper), Some(fc)) = (bucket.upper, forecast) {
                if fc > upper as f64 {
                    return LockState::NotLocked {
                        reason: "forecast above bracket",
                    };
                }
            }
            bucket.upper.map(|u| (u + 1) - observed)
        }
        TempMetric::Lowest => {
            if let Some(lower) = bucket.lower {
                // Headroom before the extreme would flip into the next-lower
                // bracket, whose top integer is `lower - 1`.
                if observed - (lower - 1) < margin_c {
                    return LockState::NotLocked {
                        reason: "within margin of lower edge",
                    };
                }
            }
            if let (Some(lower), Some(fc)) = (bucket.lower, forecast) {
                if fc < lower as f64 {
                    return LockState::NotLocked {
                        reason: "forecast below bracket",
                    };
                }
            }
            bucket.lower.map(|l| observed - (l - 1))
        }
    };

    LockState::Locked {
        winning_index: idx,
        observed_extreme_c: observed,
        headroom_deg,
    }
}

/// Static context needed to build an `EntrySignal` once a lock + price pass.
pub struct EntryContext<'a> {
    pub group_key: &'a str,
    pub bracket_condition_id: &'a str,
    pub token_id: &'a str,
    pub neg_risk: bool,
    pub city: &'a str,
    pub icao: &'a str,
    pub metric: TempMetric,
    pub bracket_label: &'a str,
    /// Hours until the market resolves, measured at signal time. `None` when
    /// the market carries no parseable end date — the executor then refuses a
    /// real order (the entry window can't be verified) but still paper-trades.
    pub hours_to_resolution: Option<f64>,
}

/// Turn a lock + a live YES ask into a buy suggestion, applying the price
/// band. Returns `None` when there's no lock, the market disagrees with our
/// lock (ask below floor — distrust), or there's no edge left (ask above
/// ceiling).
pub fn entry_signal(
    lock: &LockState,
    price: f64,
    band: (f64, f64),
    ctx: &EntryContext,
) -> Option<EntrySignal> {
    let LockState::Locked {
        observed_extreme_c,
        headroom_deg,
        ..
    } = lock
    else {
        return None;
    };
    let (floor, ceiling) = band;
    if price < floor || price > ceiling {
        return None;
    }
    Some(EntrySignal {
        group_key: ctx.group_key.to_string(),
        bracket_condition_id: ctx.bracket_condition_id.to_string(),
        token_id: ctx.token_id.to_string(),
        neg_risk: ctx.neg_risk,
        city: ctx.city.to_string(),
        icao: ctx.icao.to_string(),
        metric: ctx.metric,
        bracket_label: ctx.bracket_label.to_string(),
        observed_extreme_c: *observed_extreme_c,
        headroom_deg: *headroom_deg,
        hours_to_resolution: ctx.hours_to_resolution,
        price,
        edge_to_one: 1.0 - price,
    })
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
    /// Ladder ≤23 / 24 / 25 / 26 / 27 / 28 / ≥29.
    fn ladder() -> Vec<Bucket> {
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

    fn ctx<'a>() -> EntryContext<'a> {
        EntryContext {
            group_key: "ZSPD-2026-05-29-H",
            bracket_condition_id: "0xbracket",
            token_id: "tok",
            neg_risk: false,
            city: "Shanghai",
            icao: "ZSPD",
            metric: TempMetric::Highest,
            bracket_label: "26°C",
            hours_to_resolution: Some(6.0),
        }
    }

    #[test]
    fn highest_locks_mid_bracket_past_window() {
        // Observed 31 lands in the open-top ≥29 bucket (no upper edge) → locks.
        let lock = detect_lock(TempMetric::Highest, Some(31), &ladder(), 18, 17, 1, None);
        assert_eq!(
            lock,
            LockState::Locked {
                winning_index: 6,
                observed_extreme_c: 31,
                headroom_deg: None
            }
        );
    }

    #[test]
    fn highest_not_locked_before_window() {
        let lock = detect_lock(TempMetric::Highest, Some(31), &ladder(), 15, 17, 1, None);
        assert!(matches!(lock, LockState::NotLocked { .. }));
    }

    #[test]
    fn highest_locks_at_bracket_top_with_default_margin() {
        // Observed 26 fills single-degree bucket {26}: 1° of headroom to the
        // next bracket (27) clears the default margin_c=1.
        let lock = detect_lock(TempMetric::Highest, Some(26), &ladder(), 18, 17, 1, None);
        assert_eq!(
            lock,
            LockState::Locked {
                winning_index: 3,
                observed_extreme_c: 26,
                headroom_deg: Some(1)
            }
        );
    }

    #[test]
    fn highest_not_locked_within_two_degree_margin() {
        // margin_c=2: a single-degree winner has only 1° of headroom → blocked.
        let lock = detect_lock(TempMetric::Highest, Some(26), &ladder(), 18, 17, 2, None);
        assert_eq!(
            lock,
            LockState::NotLocked {
                reason: "within margin of upper edge"
            }
        );
    }

    #[test]
    fn highest_not_locked_when_forecast_above() {
        // Bucket 24 (upper edge 24), observed 24 — but margin already fails;
        // pick observed 24 with a wider bucket so the forecast gate is reached.
        // Use a single-degree bucket where margin passes only if we lower it.
        let lock = detect_lock(
            TempMetric::Highest,
            Some(24),
            &ladder(),
            18,
            17,
            0,
            Some(28.0),
        );
        assert_eq!(
            lock,
            LockState::NotLocked {
                reason: "forecast above bracket"
            }
        );
    }

    #[test]
    fn lowest_locks_past_dawn() {
        // Lowest metric, observed in open-low bucket (no lower edge) → locks.
        let lock = detect_lock(TempMetric::Lowest, Some(10), &ladder(), 10, 9, 1, None);
        assert_eq!(
            lock,
            LockState::Locked {
                winning_index: 0,
                observed_extreme_c: 10,
                headroom_deg: None
            }
        );
    }

    #[test]
    fn lowest_locks_at_bracket_bottom_with_default_margin() {
        // Observed 24 fills single-degree bucket {24}: 1° of headroom to the
        // next bracket (23) clears the default margin_c=1.
        let lock = detect_lock(TempMetric::Lowest, Some(24), &ladder(), 10, 9, 1, None);
        assert_eq!(
            lock,
            LockState::Locked {
                winning_index: 1,
                observed_extreme_c: 24,
                headroom_deg: Some(1)
            }
        );
    }

    #[test]
    fn lowest_not_locked_within_two_degree_margin() {
        // margin_c=2: a single-degree winner has only 1° of headroom → blocked.
        let lock = detect_lock(TempMetric::Lowest, Some(24), &ladder(), 10, 9, 2, None);
        assert_eq!(
            lock,
            LockState::NotLocked {
                reason: "within margin of lower edge"
            }
        );
    }

    #[test]
    fn entry_signal_in_band_emits() {
        let lock = LockState::Locked {
            winning_index: 6,
            observed_extreme_c: 31,
            headroom_deg: None,
        };
        let sig = entry_signal(&lock, 0.90, (0.85, 0.96), &ctx()).unwrap();
        assert!((sig.edge_to_one - 0.10).abs() < 1e-9);
        assert_eq!(sig.observed_extreme_c, 31);
        assert_eq!(sig.bracket_condition_id, "0xbracket");
    }

    #[test]
    fn entry_signal_above_ceiling_none() {
        let lock = LockState::Locked {
            winning_index: 6,
            observed_extreme_c: 31,
            headroom_deg: None,
        };
        assert!(entry_signal(&lock, 0.97, (0.85, 0.96), &ctx()).is_none());
    }

    #[test]
    fn entry_signal_below_floor_none() {
        let lock = LockState::Locked {
            winning_index: 6,
            observed_extreme_c: 31,
            headroom_deg: None,
        };
        assert!(entry_signal(&lock, 0.80, (0.85, 0.96), &ctx()).is_none());
    }

    #[test]
    fn entry_signal_not_locked_none() {
        let lock = LockState::NotLocked { reason: "x" };
        assert!(entry_signal(&lock, 0.90, (0.85, 0.96), &ctx()).is_none());
    }
}
