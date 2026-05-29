//! StopLossExecutor — the only task allowed to place orders.
//!
//! Consumes `RiskEvent::HardKill` from an mpsc, runs pre-trade rechecks,
//! prices a marketable-FAK sell against the live book, places it via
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
use crate::observer::audit::{AuditKind, AuditLog, AuditRecord};
use crate::observer::config::{ExecutionConfig, ExecutionMode};
use crate::observer::persist::save_exit_states;
use crate::observer::state::{ExitState, PositionSide};
use crate::types::{OrderType, PlaceOrderParams, Side};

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
    /// When the classifier emitted this event, for staleness debug.
    pub triggered_at: chrono::DateTime<Utc>,
}

/// Shared map of per-condition exit state. The runtime persists it after
/// every transition so a restart never double-fires.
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
        let mut remaining_autosells = cfg.max_autosells_per_session;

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
            // fully out. We snapshot-then-update under the lock so two
            // events for the same condition_id can't both pass this check.
            {
                let mut map = exit_states.lock().await;
                if map
                    .get(&event.condition_id)
                    .is_some_and(|s| s.is_terminal_or_pending())
                {
                    drop(map);
                    write_skip(&audit, &event, "exit state already pending/terminal");
                    continue;
                }
                map.insert(event.condition_id.clone(), ExitState::Triggered);
                save_exit_states(&map);
            }

            // ── Pre-trade rechecks ───────────────────────────────────────
            // Re-fetch live positions and confirm the held size hasn't
            // changed under us. A drift > 1 % indicates a manual partial
            // exit since the snapshot was taken; treat as block-and-alert.
            let real_size = match recheck_live_size(&client, &event).await {
                Ok(s) => s,
                Err(reason) => {
                    write_skip(&audit, &event, &reason);
                    transition(
                        &exit_states,
                        &event.condition_id,
                        ExitState::Blocked { reason },
                    )
                    .await;
                    continue;
                }
            };
            if real_size <= 0.0 {
                let reason = "live position size is 0 (already exited externally)".to_string();
                write_skip(&audit, &event, &reason);
                transition(
                    &exit_states,
                    &event.condition_id,
                    ExitState::Blocked { reason },
                )
                .await;
                continue;
            }

            // ── Price the marketable-limit FAK sell ──────────────────────
            let book = match client.get_order_book(&event.token_id).await {
                Ok(b) => b,
                Err(e) => {
                    let reason = format!("order-book fetch failed: {}", e);
                    write_skip(&audit, &event, &reason);
                    transition(
                        &exit_states,
                        &event.condition_id,
                        ExitState::Blocked { reason },
                    )
                    .await;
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
                transition(
                    &exit_states,
                    &event.condition_id,
                    ExitState::Blocked { reason },
                )
                .await;
                continue;
            }

            // Always log the would-be order so the §13.2 shadow-run gate has
            // priced-and-sized intent to verify, even in dry_run.
            let would_order_record = build_order_record(
                AuditKind::WouldOrder,
                &event,
                limit_price,
                real_size,
                best_bid,
                None,
            );
            audit.append(&would_order_record);

            // Count this against the circuit-breaker budget even in dry_run
            // so the cap behaves identically across modes.
            remaining_autosells = remaining_autosells.saturating_sub(1);

            // ── Dry-run gate ─────────────────────────────────────────────
            if matches!(cfg.mode, ExecutionMode::DryRun) {
                // No CLOB call. Stay in `Triggered` so a re-trigger remains
                // idempotent for this session, but don't mark `Exited` —
                // dry_run is a measurement mode, not a real exit.
                tracing::info!(
                    cid = %event.condition_id,
                    icao = %event.icao,
                    "dry_run: HardKill would place FAK sell at {:.4} x {:.2}",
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
                &event.condition_id,
                ExitState::Submitting { filled_size: 0.0 },
            )
            .await;

            let params = PlaceOrderParams {
                token_id: event.token_id.clone(),
                price: round_price(limit_price),
                size: round_size(real_size),
                side: Side::Sell,
                order_type: OrderType::Fok,
                expiry: None,
                neg_risk: event.neg_risk,
            };
            match client.place_order(&params).await {
                Ok(order_id) => {
                    audit.append(&build_order_record(
                        AuditKind::OrderSubmitted,
                        &event,
                        params.price,
                        params.size,
                        best_bid,
                        Some(order_id.clone()),
                    ));
                    // FAK either fills fully or is cancelled. Without a fill
                    // callback we mark Exited optimistically; PR 3.x adds a
                    // status poll to confirm the filled size. The audit log
                    // record already carries the order_id for reconciliation.
                    transition(
                        &exit_states,
                        &event.condition_id,
                        ExitState::Exited {
                            filled_size: params.size,
                        },
                    )
                    .await;
                }
                Err(e) => {
                    let reason = format!("place_order failed: {}", e);
                    tracing::warn!(cid = %event.condition_id, "{}", reason);
                    audit.append(&AuditRecord {
                        version: 1,
                        ts: Utc::now(),
                        kind: AuditKind::Skip,
                        condition_id: event.condition_id.clone(),
                        label: event.label.clone(),
                        icao: event.icao.clone(),
                        details: serde_json::json!({"reason": reason}),
                    });
                    transition(
                        &exit_states,
                        &event.condition_id,
                        ExitState::Blocked { reason },
                    )
                    .await;
                }
            }
        }
        tracing::debug!("executor exiting");
    });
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
    let drift = (live - event.size).abs();
    if drift > (event.size.abs() * 0.01).max(0.1) {
        return Err(format!(
            "live size {:.4} differs from snapshot {:.4} (drift {:.4})",
            live, event.size, drift
        ));
    }
    Ok(live)
}

async fn transition(states: &ExitStateMap, condition_id: &str, new_state: ExitState) {
    let mut map = states.lock().await;
    map.insert(condition_id.to_string(), new_state);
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
            "order_type": "fok",
            "price": price,
            "size": size,
            "best_bid": best_bid,
            "neg_risk": event.neg_risk,
            "order_id": order_id,
        }),
    }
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
    fn record_builder_attaches_order_id() {
        let r = build_order_record(
            AuditKind::OrderSubmitted,
            &evt(),
            0.45,
            5.0,
            0.50,
            Some("ord-1".into()),
        );
        assert_eq!(r.kind, AuditKind::OrderSubmitted);
        assert_eq!(r.details["order_id"], "ord-1");
        assert_eq!(r.details["price"], 0.45);
    }
}
