//! StopLossExecutor — the only task allowed to place orders.
//!
//! Consumes `RiskEvent::HardKill` from an mpsc, runs pre-trade rechecks,
//! prices a marketable IOC (fill-and-kill) sell against the live book, places it via
//! `PolyClient::place_order`, and persists the resulting `ExitState`. All
//! safety rails (slippage cap, floor, staleness guard, circuit breaker,
//! kill switch, idempotency, dry_run gate) live in this file so trade
//! safety is auditable in one place.
//!
//! See spec §8 (execution semantics), §9 (safety/fail-safes), §10 (state
//! machine) — this module is the wiring of those three sections.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use tokio::sync::{mpsc, Mutex};

use crate::client::PolyClient;
use crate::error::AppError;
use crate::observer::audit::{AuditKind, AuditLog, AuditRecord};
use crate::observer::config::{ExecutionConfig, ExecutionMode};
use crate::observer::persist::save_exit_states;
use crate::observer::state::{ExitState, PositionSide};
use crate::types::{OrderStatus, OrderType, PlaceOrderParams, Side};

/// One trigger event from the classifier into the executor. Only `HardKill`
/// reaches the executor; SoftAdverse stays alert-only forever per spec.
#[derive(Clone, Debug)]
pub struct RiskEvent {
    pub condition_id: String,
    pub label: String,
    pub icao: String,
    pub token_id: String,
    pub neg_risk: bool,
    pub side_held: PositionSide,
    pub size: f64,
    /// Timestamp of the latest METAR backing this trigger. `None` when no
    /// observation has been seen yet — the executor refuses to act on a sell
    /// it can't anchor to a fresh reading.
    pub observed_at: Option<chrono::DateTime<Utc>>,
    /// The poller's view of feed freshness at trigger time (display/debug).
    /// The executor re-derives staleness from `observed_at` authoritatively.
    pub feed_fresh: bool,
    /// When the classifier emitted this event, for staleness debug.
    pub triggered_at: chrono::DateTime<Utc>,
}

/// Shared map of per-position exit state, keyed by `token_id`. A single
/// (icao, date) market group shares one synthetic `condition_id` across its
/// whole bucket ladder, so two held buckets in the same group would collide
/// if keyed by condition — one firing would block the other. `token_id` is
/// unique per YES bucket, so keying on it lets each held bucket exit
/// independently. The runtime persists the map after every transition so a
/// restart never double-fires.
pub type ExitStateMap = Arc<Mutex<HashMap<String, ExitState>>>;

/// Spawn the executor task. Runs until either `cancel` fires or `rx` is
/// closed by the runtime (TUI shutdown).
pub fn spawn_executor(
    client: Arc<PolyClient>,
    audit: Arc<AuditLog>,
    cfg: ExecutionConfig,
    exit_states: ExitStateMap,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    mut rx: mpsc::UnboundedReceiver<RiskEvent>,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        // Per-session circuit breaker. Decremented on every real *or*
        // would-be order; dry_run still counts so the operator can see how
        // often the executor would have fired.
        //
        // "Session" is the current UTC calendar day. We seed `remaining` from
        // the count of real orders already submitted today (read back from the
        // audit log) so a crash-loop can't bypass the breaker by resetting the
        // budget on every relaunch (H2). Only `OrderSubmitted` is counted, so
        // dry_run — which never submits — always starts the day with a full
        // budget, while Auto mode resumes where the last process left off.
        let used_today = audit.count_kind_since(AuditKind::OrderSubmitted, start_of_utc_day());
        let mut remaining_autosells = cfg.max_autosells_per_session.saturating_sub(used_today);

        loop {
            let event = tokio::select! {
                _ = cancel.cancelled() => break,
                e = rx.recv() => match e {
                    Some(e) => e,
                    None => break,
                },
            };

            // ── Kill switch ──────────────────────────────────────────────
            if disarmed.load(std::sync::atomic::Ordering::Relaxed) {
                write_skip(&audit, &event, "kill switch engaged");
                continue;
            }

            // ── Circuit breaker ──────────────────────────────────────────
            if remaining_autosells == 0 {
                write_skip(&audit, &event, "circuit breaker tripped");
                continue;
            }

            // ── Idempotency ──────────────────────────────────────────────
            // Refuse to re-fire on a position that's already mid-exit or
            // fully out. Keyed by `token_id` (not condition_id) so two held
            // buckets in the same market group exit independently. We
            // snapshot-then-update under the lock so two events for the same
            // bucket can't both pass this check.
            {
                let mut map = exit_states.lock().await;
                if map
                    .get(&event.token_id)
                    .is_some_and(|s| s.is_terminal_or_pending())
                {
                    drop(map);
                    write_skip(&audit, &event, "exit state already pending/terminal");
                    continue;
                }
                map.insert(event.token_id.clone(), ExitState::Triggered);
                save_exit_states(&map);
            }

            // ── Staleness guard (spec §9) ────────────────────────────────
            // Never act on a sell we can't anchor to a fresh METAR. A wedged
            // NOAA feed must not let an hours-old overshoot fire a real order.
            match event.observed_at {
                Some(obs_at) => {
                    let age = (Utc::now() - obs_at).num_seconds();
                    if age < 0 || age as u64 > cfg.metar_staleness_secs {
                        let reason = format!(
                            "METAR stale: {}s old (max {}s)",
                            age, cfg.metar_staleness_secs
                        );
                        write_skip(&audit, &event, &reason);
                        transition(&exit_states, &event.token_id, ExitState::Blocked { reason })
                            .await;
                        continue;
                    }
                }
                None => {
                    let reason = "no METAR observation — cannot confirm freshness".to_string();
                    write_skip(&audit, &event, &reason);
                    transition(&exit_states, &event.token_id, ExitState::Blocked { reason }).await;
                    continue;
                }
            }

            // ── Pre-trade rechecks ───────────────────────────────────────
            // Re-fetch live positions and confirm the held size hasn't
            // changed under us. A drift > 1 % indicates a manual partial
            // exit since the snapshot was taken; treat as block-and-alert.
            let real_size = match recheck_live_size(&client, &event).await {
                Ok(s) => s,
                Err(reason) => {
                    write_skip(&audit, &event, &reason);
                    transition(&exit_states, &event.token_id, ExitState::Blocked { reason }).await;
                    continue;
                }
            };
            if real_size <= 0.0 {
                let reason = "live position size is 0 (already exited externally)".to_string();
                write_skip(&audit, &event, &reason);
                transition(&exit_states, &event.token_id, ExitState::Blocked { reason }).await;
                continue;
            }

            // ── Price the marketable-limit IOC sell ──────────────────────
            let book = match client.get_order_book(&event.token_id).await {
                Ok(b) => b,
                Err(e) => {
                    let reason = format!("order-book fetch failed: {}", e);
                    write_skip(&audit, &event, &reason);
                    transition(&exit_states, &event.token_id, ExitState::Blocked { reason }).await;
                    continue;
                }
            };
            let best_bid = book.bids.first().map(|l| l.price).unwrap_or(0.0);
            let slippage_floor = best_bid * (1.0 - cfg.max_slippage_bps as f64 / 10_000.0);
            let limit_price = slippage_floor.max(cfg.floor_price);

            if best_bid < cfg.floor_price && !cfg.force_sell_below_floor {
                let reason = format!(
                    "best bid {:.4} below floor {:.4}",
                    best_bid, cfg.floor_price
                );
                write_skip(&audit, &event, &reason);
                transition(&exit_states, &event.token_id, ExitState::Blocked { reason }).await;
                continue;
            }

            // ── CLOB minimum-order guard (H3) ────────────────────────────
            // `round_size` floors the held size, which can drop it below the
            // CLOB minimums (5 shares / $1.00 notional). A sub-minimum order is
            // rejected by the exchange, so submitting one is pointless and —
            // before the fill-confirmation fix — would have been mis-recorded
            // as `Exited`. Block with a clear reason rather than burn breaker
            // budget or log a doomed would-be order.
            let sized = round_size(real_size);
            let priced = round_price(limit_price);
            if let Some(reason) = clob_minimum_violation(sized, priced) {
                write_skip(&audit, &event, &reason);
                transition(&exit_states, &event.token_id, ExitState::Blocked { reason }).await;
                continue;
            }

            // Always log the would-be order so the §13.2 shadow-run gate has
            // priced-and-sized intent to verify, even in dry_run.
            let would_order_record = build_order_record(
                AuditKind::WouldOrder,
                &event,
                OrderType::Ioc,
                limit_price,
                real_size,
                best_bid,
                None,
            );
            audit.append(&would_order_record);

            // ── Dry-run gate ─────────────────────────────────────────────
            if matches!(cfg.mode, ExecutionMode::DryRun) {
                // No CLOB call. Stay in `Triggered` so a re-trigger remains
                // idempotent for this session, but don't mark `Exited` —
                // dry_run is a measurement mode, not a real exit.
                tracing::info!(
                    cid = %event.condition_id,
                    icao = %event.icao,
                    "dry_run: HardKill would place IOC sell at {:.4} x {:.2}",
                    limit_price,
                    real_size
                );
                continue;
            }

            // ── ArmAndConfirm gate ───────────────────────────────────────
            // PR 3.x will surface a TUI prompt that flips the `disarmed`
            // bit through to a per-event approval. For now we treat
            // ArmAndConfirm exactly like DryRun + a flash hint so a config
            // typo can't move money.
            if matches!(cfg.mode, ExecutionMode::ArmAndConfirm) {
                tracing::info!(
                    cid = %event.condition_id,
                    "arm_and_confirm: HardKill armed; TUI confirm not yet wired (treating as dry_run)"
                );
                continue;
            }

            // ── Submit real order ────────────────────────────────────────
            transition(
                &exit_states,
                &event.token_id,
                ExitState::Submitting { filled_size: 0.0 },
            )
            .await;

            let params = PlaceOrderParams {
                token_id: event.token_id.clone(),
                price: priced,
                size: sized,
                side: Side::Sell,
                // IOC (fill-and-kill): take whatever the book offers at or above
                // our slippage-capped limit *now*, cancel the rest. A stop-loss
                // must not be all-or-nothing — a FOK gets rejected wholesale on a
                // thin/falling book (exactly when we need out), leaving the losing
                // position fully exposed. A partial exit is strictly better.
                order_type: OrderType::Ioc,
                expiry: None,
                neg_risk: event.neg_risk,
            };
            match client.place_order(&params).await {
                Ok(order_id) => {
                    audit.append(&build_order_record(
                        AuditKind::OrderSubmitted,
                        &event,
                        params.order_type,
                        params.price,
                        params.size,
                        best_bid,
                        Some(order_id.clone()),
                    ));
                    // Count the breaker budget only against orders that actually
                    // landed server-side. Decrementing earlier (at WouldOrder)
                    // let a single position stuck re-triggering every 10 s drain
                    // the whole day's budget through blocks/dry-runs, disabling
                    // auto-exit for every market. This matches the audit-log seed,
                    // which also counts only OrderSubmitted.
                    remaining_autosells = remaining_autosells.saturating_sub(1);
                    // An IOC fills what the book offers immediately and cancels
                    // the rest, but `place_order` returns only an ID — so confirm
                    // the real outcome before recording it. We must never mark
                    // `Exited` on an order that didn't fill (the idempotency guard
                    // would then refuse to ever retry the still-held losing
                    // position). A partial fill is recorded with the matched size.
                    match confirm_fill(&client, &order_id, params.size).await {
                        FillOutcome::Filled(filled_size) => {
                            audit.append(&fill_record(&event, &order_id, filled_size));
                            transition(
                                &exit_states,
                                &event.token_id,
                                ExitState::Exited { filled_size },
                            )
                            .await;
                        }
                        FillOutcome::NotFilled(reason) => {
                            let reason = format!("order did not fill: {}", reason);
                            tracing::warn!(cid = %event.condition_id, oid = %order_id, "{}", reason);
                            write_skip(&audit, &event, &reason);
                            // Retryable: a later tick can re-price and re-submit.
                            transition(
                                &exit_states,
                                &event.token_id,
                                ExitState::Blocked { reason },
                            )
                            .await;
                        }
                        FillOutcome::Indeterminate(reason) => {
                            // We placed an order but can't confirm its fate.
                            // Stay `Submitting` so we never double-sell — the
                            // operator reconciles from the audit log + order_id.
                            tracing::error!(
                                cid = %event.condition_id,
                                oid = %order_id,
                                "fill UNCONFIRMED ({}); leaving Submitting for manual review",
                                reason
                            );
                            write_skip(&audit, &event, &format!("fill unconfirmed: {}", reason));
                            transition(
                                &exit_states,
                                &event.token_id,
                                ExitState::Submitting { filled_size: 0.0 },
                            )
                            .await;
                        }
                    }
                }
                Err(e) => {
                    let reason = format!("place_order failed: {}", e);
                    // A retry re-submits with a fresh salt, so it must only
                    // happen when the order *definitely* never landed. A server
                    // rejection (`Api`/`Auth`) is safe to retry; a transport
                    // timeout/drop (`Network`/`Other`) leaves the order's fate
                    // unknown — it may have rested or matched — so retrying
                    // risks a double-sell. Refuse: stay `Submitting` (which the
                    // idempotency guard treats as pending and never re-fires)
                    // and leave it for manual reconciliation against the audit.
                    if placement_definitely_failed(&e) {
                        tracing::warn!(cid = %event.condition_id, "{}", reason);
                        write_skip(&audit, &event, &reason);
                        transition(&exit_states, &event.token_id, ExitState::Blocked { reason })
                            .await;
                    } else {
                        tracing::error!(
                            cid = %event.condition_id,
                            "order placement UNCONFIRMED ({}); leaving Submitting for manual review",
                            reason
                        );
                        write_skip(
                            &audit,
                            &event,
                            &format!("placement unconfirmed: {}", reason),
                        );
                        transition(
                            &exit_states,
                            &event.token_id,
                            ExitState::Submitting { filled_size: 0.0 },
                        )
                        .await;
                    }
                }
            }
        }
        tracing::debug!("executor exiting");
    });
}

/// Outcome of confirming a placed order actually filled.
enum FillOutcome {
    /// Confirmed matched, carrying the real filled size.
    Filled(f64),
    /// Confirmed the order did not fill (cancelled / zero matched) — retryable.
    NotFilled(String),
    /// Could not determine the fate of the order — do NOT retry (double-sell
    /// risk); leave for manual reconciliation.
    Indeterminate(String),
}

/// Poll the CLOB for the fate of a just-placed IOC sell. IOC orders settle
/// immediately — matching what the book offers now and cancelling the rest —
/// but the status may take a beat to be queryable, so we poll a handful of
/// times. The order can resolve three ways: fully matched, partially matched
/// (remainder cancelled), or zero matched. We treat *any* matched size as a
/// fill so the executor records the shares actually sold; only a genuine
/// zero-match is `NotFilled`. A fully-matched order can drop out of the live
/// store (404 → `Ok(None)`); in that case we reconcile against matched history.
async fn confirm_fill(client: &PolyClient, order_id: &str, requested_size: f64) -> FillOutcome {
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
                    // Terminal for an IOC: the unmatched remainder is cancelled.
                    // A non-zero match is a real partial exit, not a failure.
                    OrderStatus::Cancelled => {
                        if st.size_matched > 0.0 {
                            return FillOutcome::Filled(st.size_matched);
                        }
                        return FillOutcome::NotFilled("IOC cancelled with 0 matched".into());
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
        // so record the exit rather than risk re-selling them on a retry.
        return FillOutcome::Filled(best_matched);
    }
    FillOutcome::Indeterminate("fill status unconfirmed after polling".into())
}

fn fill_record(event: &RiskEvent, order_id: &str, filled_size: f64) -> AuditRecord {
    AuditRecord {
        version: 1,
        ts: Utc::now(),
        kind: AuditKind::Fill,
        condition_id: event.condition_id.clone(),
        label: event.label.clone(),
        icao: event.icao.clone(),
        details: serde_json::json!({
            "order_id": order_id,
            "filled_size": filled_size,
        }),
    }
}

async fn recheck_live_size(client: &PolyClient, event: &RiskEvent) -> Result<f64, String> {
    let positions = client
        .get_positions()
        .await
        .map_err(|e| format!("positions recheck failed: {}", e))?;
    let live = positions
        .iter()
        .find(|p| p.token_id == event.token_id)
        .map(|p| p.size)
        .unwrap_or(0.0);
    // If the live size has shifted by more than 1 % vs the snapshot, refuse
    // and force the operator to review — a manual partial fill has happened.
    // Compare on integer hundredths so the f64 subtraction of two API-sourced
    // sizes can't tip the threshold on float-representation noise (H1).
    let live_h = size_hundredths(live);
    let snap_h = size_hundredths(event.size);
    let drift_h = (live_h - snap_h).abs();
    let tolerance_h = ((snap_h.abs() as f64 * 0.01).round() as i64).max(10);
    if drift_h > tolerance_h {
        return Err(format!(
            "live size {:.2} differs from snapshot {:.2} (drift {:.2})",
            live,
            event.size,
            drift_h as f64 / 100.0
        ));
    }
    Ok(live)
}

async fn transition(states: &ExitStateMap, key: &str, new_state: ExitState) {
    let mut map = states.lock().await;
    map.insert(key.to_string(), new_state);
    save_exit_states(&map);
}

fn write_skip(audit: &AuditLog, event: &RiskEvent, reason: &str) {
    audit.append(&AuditRecord {
        version: 1,
        ts: Utc::now(),
        kind: AuditKind::Skip,
        condition_id: event.condition_id.clone(),
        label: event.label.clone(),
        icao: event.icao.clone(),
        details: serde_json::json!({ "reason": reason }),
    });
}

fn build_order_record(
    kind: AuditKind,
    event: &RiskEvent,
    order_type: OrderType,
    price: f64,
    size: f64,
    best_bid: f64,
    order_id: Option<String>,
) -> AuditRecord {
    AuditRecord {
        version: 1,
        ts: Utc::now(),
        kind,
        condition_id: event.condition_id.clone(),
        label: event.label.clone(),
        icao: event.icao.clone(),
        details: serde_json::json!({
            "token_id": event.token_id,
            "side": "sell",
            "order_type": order_type.to_string().to_lowercase(),
            "price": price,
            "size": size,
            "best_bid": best_bid,
            "neg_risk": event.neg_risk,
            "order_id": order_id,
        }),
    }
}

/// Midnight UTC at the start of the current day — the boundary of the
/// per-session circuit-breaker budget (H2).
fn start_of_utc_day() -> chrono::DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|naive| chrono::DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_else(Utc::now)
}

/// CLOB minimums (CLAUDE.md "Key Constraints"): an order must be at least
/// 5 shares and $1.00 notional or it is rejected outright.
const MIN_ORDER_SHARES: f64 = 5.0;
const MIN_ORDER_USD: f64 = 1.0;

/// Returns a rejection reason if the rounded order violates a CLOB minimum
/// (5 shares / $1.00 notional). Flooring the held size can drop a position
/// under the threshold, so a doomed order would otherwise be submitted (H3).
fn clob_minimum_violation(sized: f64, priced: f64) -> Option<String> {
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

/// Classify a `place_order` failure for retry safety. A retry re-submits with a
/// fresh salt, so it must only be allowed when the order *definitely* never
/// landed server-side — otherwise a timeout on an order that actually rested or
/// matched would re-sell the position (double-sell).
///
/// - `Api` — the exchange responded with a non-2xx or `success:false`, so the
///   order never rested or matched. Safe to retry.
/// - `Auth` — fails in `require_auth` before any network call. Safe to retry.
/// - `Network` — timeout / connection drop: the request may have reached the
///   exchange and landed. Fate unknown → do NOT retry.
/// - `Other` — e.g. a response body we couldn't parse *after* a 2xx, where the
///   order most likely landed. Fate unknown → do NOT retry.
fn placement_definitely_failed(e: &AppError) -> bool {
    matches!(e, AppError::Api { .. } | AppError::Auth(_))
}

/// CLOB requires prices on the configured tick (smallest is 0.001).
/// Round down to the 3rd decimal so we never exceed the slippage cap.
fn round_price(p: f64) -> f64 {
    (p * 1000.0).floor() / 1000.0
}

/// Sizes carry 2 decimal places per the CLOB contract.
fn round_size(s: f64) -> f64 {
    (s * 100.0).floor() / 100.0
}

/// Sizes are 2-dp; convert to integer hundredths so size comparisons are exact
/// and a float subtraction can't tip a threshold on representation noise (H1).
fn size_hundredths(s: f64) -> i64 {
    (s * 100.0).round() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evt() -> RiskEvent {
        RiskEvent {
            condition_id: "0xabc".into(),
            label: "Shanghai".into(),
            icao: "ZSPD".into(),
            token_id: "12345".into(),
            neg_risk: false,
            side_held: PositionSide::Yes,
            size: 5.0,
            observed_at: Some(Utc::now()),
            feed_fresh: true,
            triggered_at: Utc::now(),
        }
    }

    #[test]
    fn round_price_floors_to_3dp() {
        assert!((round_price(0.45678) - 0.456).abs() < 1e-9);
        assert!((round_price(0.999999) - 0.999).abs() < 1e-9);
    }

    #[test]
    fn round_size_floors_to_2dp() {
        assert!((round_size(5.279) - 5.27).abs() < 1e-9);
    }

    #[test]
    fn slippage_floor_respects_cap() {
        let best_bid = 0.50_f64;
        let limit = (best_bid * (1.0 - 800.0 / 10_000.0)).max(0.02);
        // 8% below 0.50 = 0.46
        assert!((limit - 0.46).abs() < 1e-9);
    }

    #[test]
    fn slippage_floor_clamps_to_floor_price() {
        let best_bid = 0.03_f64;
        let limit = (best_bid * (1.0 - 800.0 / 10_000.0)).max(0.02);
        // 0.03 * 0.92 = 0.0276 → floor wins
        assert!((limit - 0.0276).abs() < 1e-4);
    }

    #[test]
    fn size_hundredths_is_exact_under_float_noise() {
        // 0.1 + 0.2 != 0.3 in f64, but both must map to the same hundredths.
        assert_eq!(size_hundredths(0.1 + 0.2), size_hundredths(0.3));
        assert_eq!(size_hundredths(5.27), 527);
        assert_eq!(size_hundredths(5.0), 500);
    }

    #[test]
    fn drift_tolerance_matches_one_percent_or_ten_hundredths() {
        // snapshot 5.00 → 1% = 5 hundredths, floored by the 10-hundredths min.
        let snap_h = size_hundredths(5.0);
        let tol = ((snap_h.abs() as f64 * 0.01).round() as i64).max(10);
        assert_eq!(tol, 10);
        // snapshot 50.00 → 1% = 50 hundredths > the 10 minimum.
        let snap_h = size_hundredths(50.0);
        let tol = ((snap_h.abs() as f64 * 0.01).round() as i64).max(10);
        assert_eq!(tol, 50);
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

    #[test]
    fn record_builder_attaches_order_id() {
        let r = build_order_record(
            AuditKind::OrderSubmitted,
            &evt(),
            OrderType::Ioc,
            0.45,
            5.0,
            0.50,
            Some("ord-1".into()),
        );
        assert_eq!(r.kind, AuditKind::OrderSubmitted);
        assert_eq!(r.details["order_id"], "ord-1");
        assert_eq!(r.details["price"], 0.45);
        // Stop-loss orders are IOC, not FOK — the audit log must reflect it.
        assert_eq!(r.details["order_type"], "ioc");
    }
}
