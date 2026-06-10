//! Order-execution plumbing shared by the autonomous bot executors —
//! Observer (sell-side exits) and WeatherBot (buy-side entries).
//!
//! Only side-agnostic mechanics live here. Side-specific policy stays in each
//! executor — most notably price rounding, where the two bots deliberately
//! round in *opposite* directions (`observer::executor::round_price` floors so
//! a sell never exceeds its slippage cap; `weatherbot::executor::round_price`
//! ceils so a buy still crosses the ask).

use chrono::{DateTime, Utc};

use crate::client::PolyClient;
use crate::error::AppError;
use crate::types::OrderStatus;

/// Outcome of confirming a placed order actually filled.
pub enum FillOutcome {
    /// Confirmed matched, carrying the real filled size.
    Filled(f64),
    /// Confirmed the order did not fill (cancelled / zero matched) — retryable.
    NotFilled(String),
    /// Could not determine the fate of the order — do NOT retry (double-trade
    /// risk); leave for manual reconciliation.
    Indeterminate(String),
}

/// Poll the CLOB for the fate of a just-placed immediate order (IOC sell /
/// FOK buy). Both settle immediately — matching what the book offers now and
/// cancelling the rest — but the status may take a beat to be queryable, so we
/// poll a handful of times. We treat *any* matched size as a fill so the
/// executor records the shares that actually moved; only a genuine zero-match
/// is `NotFilled`. A fully-matched order can drop out of the live store
/// (404 → `Ok(None)`); in that case we reconcile against matched history.
///
/// `order_kind` labels the order in failure messages (e.g. "IOC", "FOK").
pub async fn confirm_fill(
    client: &PolyClient,
    order_id: &str,
    requested_size: f64,
    order_kind: &str,
) -> FillOutcome {
    const MAX_ATTEMPTS: u32 = 6;
    // Largest matched size seen across polls. If we exhaust attempts without a
    // terminal status but have observed a partial match, that match is real and
    // must be recorded rather than left Indeterminate.
    let mut best_matched = 0.0_f64;
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        match client.get_order_status(order_id).await {
            Ok(Some(st)) => {
                best_matched = best_matched.max(st.size_matched);
                match st.status {
                    OrderStatus::Filled => {
                        let filled = if st.size_matched > 0.0 {
                            st.size_matched
                        } else {
                            requested_size
                        };
                        return FillOutcome::Filled(filled);
                    }
                    // Terminal for an immediate order: the unmatched remainder
                    // is cancelled. A non-zero match is a real partial fill,
                    // not a failure.
                    OrderStatus::Cancelled => {
                        if st.size_matched > 0.0 {
                            return FillOutcome::Filled(st.size_matched);
                        }
                        return FillOutcome::NotFilled(format!(
                            "{order_kind} cancelled with 0 matched"
                        ));
                    }
                    // Still settling — keep polling.
                    OrderStatus::Live | OrderStatus::PartiallyFilled | OrderStatus::Unknown => {}
                }
            }
            Ok(None) => {
                // Not in the live store — likely a matched order that has
                // already rolled into history. Reconcile by ID there.
                if let Ok(history) = client.get_order_history(50).await {
                    if let Some(o) = history.iter().find(|o| o.id == order_id) {
                        if o.size_matched > 0.0 {
                            return FillOutcome::Filled(o.size_matched);
                        }
                        return FillOutcome::NotFilled("order found in history, 0 matched".into());
                    }
                }
            }
            Err(e) => {
                tracing::warn!(oid = %order_id, "order-status poll failed: {}", e);
            }
        }
    }
    if best_matched > 0.0 {
        // We saw a partial match but never a terminal status. The shares moved,
        // so record the fill rather than risk re-trading them on a retry.
        return FillOutcome::Filled(best_matched);
    }
    FillOutcome::Indeterminate("fill status unconfirmed after polling".into())
}

/// Classify a `place_order` failure for retry safety. A retry re-submits with a
/// fresh salt, so it must only be allowed when the order *definitely* never
/// landed server-side — otherwise a timeout on an order that actually rested or
/// matched would re-trade the position (double-sell / double-buy).
///
/// - `Api` — the exchange responded with a non-2xx or `success:false`, so the
///   order never rested or matched. Safe to retry.
/// - `Auth` — fails in `require_auth` before any network call. Safe to retry.
/// - `Network` — timeout / connection drop: the request may have reached the
///   exchange and landed. Fate unknown → do NOT retry.
/// - `Other` — e.g. a response body we couldn't parse *after* a 2xx, where the
///   order most likely landed. Fate unknown → do NOT retry.
pub fn placement_definitely_failed(e: &AppError) -> bool {
    matches!(e, AppError::Api { .. } | AppError::Auth(_))
}

/// Sizes carry 2 decimal places per the CLOB contract; floor so a sell never
/// exceeds the held size and a buy never overspends its cap.
pub fn round_size(s: f64) -> f64 {
    (s * 100.0).floor() / 100.0
}

/// CLOB minimums (CLAUDE.md "Key Constraints"): an order must be at least
/// 5 shares and $1.00 notional or it is rejected outright.
pub const MIN_ORDER_SHARES: f64 = 5.0;
pub const MIN_ORDER_USD: f64 = 1.0;

/// Capacity of the classifier → executor event channels. Bounded so a stalled
/// executor surfaces as a try_send warning instead of unbounded queue growth.
/// Generous relative to real traffic: classifiers emit at most one event per
/// watched market per tick, and suppress markets the executor already handled.
pub const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Returns a rejection reason if the rounded order violates a CLOB minimum
/// (5 shares / $1.00 notional). Flooring a size can drop an order under the
/// threshold, so a doomed order would otherwise be submitted.
pub fn clob_minimum_violation(sized: f64, priced: f64) -> Option<String> {
    if sized < MIN_ORDER_SHARES {
        return Some(format!(
            "size {:.2} below {:.0}-share CLOB minimum",
            sized, MIN_ORDER_SHARES
        ));
    }
    if sized * priced < MIN_ORDER_USD {
        return Some(format!(
            "order notional ${:.2} below ${:.2} CLOB minimum",
            sized * priced,
            MIN_ORDER_USD
        ));
    }
    None
}

/// Midnight UTC at the start of the current day — the boundary of the
/// per-day circuit-breaker budget.
pub fn start_of_utc_day() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_else(Utc::now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_size_floors_to_2dp() {
        assert!((round_size(5.279) - 5.27).abs() < 1e-9);
    }

    #[test]
    fn clob_minimum_blocks_sub_five_shares() {
        let r = clob_minimum_violation(4.99, 0.50);
        assert!(r.is_some());
        assert!(r.unwrap().contains("5-share"));
    }

    #[test]
    fn clob_minimum_blocks_sub_dollar_notional() {
        // 5 shares * $0.10 = $0.50 < $1.00.
        let r = clob_minimum_violation(5.0, 0.10);
        assert!(r.is_some());
        assert!(r.unwrap().contains("notional"));
    }

    #[test]
    fn clob_minimum_allows_valid_order() {
        // 5 shares * $0.50 = $2.50, both minimums satisfied.
        assert!(clob_minimum_violation(5.0, 0.50).is_none());
    }

    #[test]
    fn server_rejection_is_safe_to_retry() {
        // The exchange responded with a rejection — the order never landed.
        assert!(placement_definitely_failed(&AppError::Api {
            status: 400,
            message: "invalid order".into(),
        }));
        assert!(placement_definitely_failed(&AppError::Api {
            status: 200,
            message: "order rejected by exchange".into(),
        }));
        // Auth fails before any network call goes out.
        assert!(placement_definitely_failed(&AppError::Auth(
            "no creds".into()
        )));
    }

    #[test]
    fn transport_failure_is_not_safe_to_retry() {
        // Timeout / connection drop: the order may have landed — must not retry.
        assert!(!placement_definitely_failed(&AppError::Network(
            "request timed out".into()
        )));
        // Unparseable response after a 2xx: the order most likely landed.
        assert!(!placement_definitely_failed(&AppError::other(
            std::io::Error::other("decode error")
        )));
    }
}
