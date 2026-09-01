//! Entry executor — the only task allowed to place *buy* orders for the
//! weather bot. The mirror image of `observer::executor` (which sells to exit
//! a losing position); this one buys into a locked-favorite bracket.
//!
//! Every in-band signal produces a `WouldOrder` audit record **and** a shadow
//! `PaperTrade`, regardless of arm state — so a disarmed bot still builds a
//! measurable track record of the lock heuristic. A *real* buy is placed only
//! when the tab is **armed** (`disarmed == false`); disarmed is paper-only.
//! Arm/disarm is the single live/paper switch. All safety rails
//! (idempotency, staleness, price band, USD cap, CLOB minimums, circuit
//! breaker, kill switch) live here so buy safety is auditable in one place.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::{mpsc, Mutex};

use crate::client::PolyClient;
use crate::execution::{
    clob_minimum_violation, confirm_fill, placement_definitely_failed, round_size,
    start_of_utc_day, FillOutcome,
};
use crate::types::{OrderType, PlaceOrderParams, Side};
use crate::weatherbot::alert::{Alert, AlertKind, Alerter, KILL_SWITCH_KEY};
use crate::weatherbot::audit::{record, AuditKind, AuditLog};
use crate::weatherbot::config::EntryExecutionConfig;
use crate::weatherbot::persist::{
    save_entry_states, save_paper_ledger, trailing_net_ev, PaperOutcome, PaperTrade,
};
use crate::weatherbot::state::{EntrySignal, EntryState};

/// One buy trigger from the classifier into the executor.
#[derive(Clone, Debug)]
pub struct EntryEvent {
    pub signal: EntrySignal,
    /// Timestamp of the METAR backing the lock. `None` → cannot confirm
    /// freshness, so the executor refuses to act.
    pub observed_at: Option<DateTime<Utc>>,
    pub feed_fresh: bool,
    pub triggered_at: DateTime<Utc>,
}

/// Shared per-bracket entry state, keyed by the bracket's YES `token_id`.
/// Persisted after every transition so a restart never double-buys.
pub type EntryStateMap = Arc<Mutex<HashMap<String, EntryState>>>;

/// Shared shadow ledger. The executor appends; the runtime's resolver updates
/// outcomes in place. Both persist atomically through `save_paper_ledger`.
pub type PaperLedger = Arc<Mutex<Vec<PaperTrade>>>;

/// Spawn the buy-side executor. Runs until `cancel` fires or `rx` closes.
#[allow(clippy::too_many_arguments)]
pub fn spawn_entry_executor(
    client: Arc<PolyClient>,
    audit: Arc<AuditLog>,
    cfg: EntryExecutionConfig,
    entry_states: EntryStateMap,
    paper_ledger: PaperLedger,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    alerter: Arc<Alerter>,
    mut rx: mpsc::Receiver<EntryEvent>,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        // Per-UTC-day circuit breaker, seeded from durable history so a
        // crash-loop can't reset the budget. Only real `OrderSubmitted`
        // records count — paper-only dry-runs never burn it.
        let used_today = audit.count_kind_since(AuditKind::OrderSubmitted, start_of_utc_day());
        let mut remaining_buys = cfg.max_buys_per_day.saturating_sub(used_today);

        loop {
            let event = tokio::select! {
                _ = cancel.cancelled() => break,
                e = rx.recv() => match e {
                    Some(e) => e,
                    None => break,
                },
            };
            let sig = &event.signal;

            // ── Idempotency ──────────────────────────────────────────────
            // Never buy the same bracket twice. Snapshot-then-mark under the
            // lock so two events for the same token can't both pass.
            {
                let mut map = entry_states.lock().await;
                if map
                    .get(&sig.token_id)
                    .is_some_and(|s| s.is_terminal_or_pending())
                {
                    drop(map);
                    write_skip(&audit, sig, "entry state already pending/terminal");
                    continue;
                }
                map.insert(sig.token_id.clone(), EntryState::Triggered);
                save_entry_states(&map);
            }

            // ── Staleness guard ──────────────────────────────────────────
            match event.observed_at {
                Some(obs_at) => {
                    let age = (Utc::now() - obs_at).num_seconds();
                    if age < 0 || age as u64 > cfg.metar_staleness_secs {
                        let reason = format!(
                            "METAR stale: {}s old (max {}s)",
                            age, cfg.metar_staleness_secs
                        );
                        write_skip(&audit, sig, &reason);
                        transition(&entry_states, &sig.token_id, EntryState::Blocked { reason })
                            .await;
                        continue;
                    }
                }
                None => {
                    let reason = "no METAR observation — cannot confirm freshness".to_string();
                    write_skip(&audit, sig, &reason);
                    transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                    continue;
                }
            }

            // ── Paper band (re-affirm the classifier's gate) ─────────────
            // The paper band is deliberately wider than the live floor: the
            // sub-floor range keeps building a shadow track record so a future
            // re-gating decision has data, without risking capital on it.
            if sig.price > cfg.ceiling_price {
                let reason = format!(
                    "ask {:.4} above ceiling {:.4}",
                    sig.price, cfg.ceiling_price
                );
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }
            if sig.price < cfg.paper_floor_price {
                let reason = format!(
                    "ask {:.4} below paper floor {:.4}",
                    sig.price, cfg.paper_floor_price
                );
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }

            // ── Would-be order sizing + CLOB minimums ────────────────────
            let paper_price = round_price(sig.price);
            let paper_size = round_size(cfg.usd_cap / paper_price.max(0.001));
            if let Some(reason) = clob_minimum_violation(paper_size, paper_price) {
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }

            // ── Always record the would-be order + a shadow paper trade ──
            // Deduped by token: the classifier re-fires every tick while a
            // bracket stays `Triggered`, but the track record needs exactly
            // one entry per bracket.
            record_intent_once(
                &audit,
                &paper_ledger,
                sig,
                paper_price,
                paper_size,
                event.triggered_at,
            )
            .await;

            // ── Arm gate (the single live/paper switch) ──────────────────
            // Disarmed → paper-only: the shadow trade above already records
            // what we would have bought. Stay `Triggered` so arming later
            // still lets this bracket buy.
            if disarmed.load(std::sync::atomic::Ordering::Relaxed) {
                continue;
            }

            // ── Live-order gates (evidence-calibrated; paper unaffected) ──
            // Price floor: every June 2026 paper loss entered below 0.97 —
            // the market's 4–15% flip-risk pricing beat our lock heuristic.
            if sig.price < cfg.floor_price {
                let reason = format!(
                    "ask {:.4} below live floor {:.4} (paper-only band)",
                    sig.price, cfg.floor_price
                );
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }
            // Entry window: leaders more than ~7h out still flip 13–33% of
            // the time (−EV); inside ~4h the residual edge no longer clears
            // the taker fee. `None` (no parseable end date) refuses — an
            // unverifiable window is treated as outside it.
            match sig.hours_to_resolution {
                Some(h) if h >= cfg.min_hours_to_resolution && h <= cfg.max_hours_to_resolution => {
                }
                Some(h) => {
                    let reason = format!(
                        "T-{:.1}h outside entry window [{:.0}h, {:.0}h]",
                        h, cfg.min_hours_to_resolution, cfg.max_hours_to_resolution
                    );
                    write_skip(&audit, sig, &reason);
                    transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                    continue;
                }
                None => {
                    let reason = "no market end date — entry window unverifiable".to_string();
                    write_skip(&audit, sig, &reason);
                    transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                    continue;
                }
            }
            // Kill switch: if the trailing fee-adjusted expectancy of the
            // live-eligible shadow trades has gone non-positive, the edge is
            // gone — stop placing real orders until it recovers.
            let trailing = {
                let ledger = paper_ledger.lock().await;
                trailing_net_ev(
                    &ledger,
                    cfg.floor_price,
                    cfg.kill_switch_trailing_n,
                    cfg.assumed_fee_rate_bps,
                )
            };
            if let Some(ev) = trailing {
                if ev < cfg.kill_switch_min_ev {
                    let reason = format!(
                        "kill switch: trailing {}-trade net EV ${:.4} < ${:.4}",
                        cfg.kill_switch_trailing_n, ev, cfg.kill_switch_min_ev
                    );
                    tracing::warn!("{}", reason);
                    // The switch stays tripped until the expectancy recovers,
                    // so alert on the edge into it, not on every refusal.
                    alerter.fire(
                        KILL_SWITCH_KEY,
                        Alert {
                            kind: AlertKind::KillSwitchTripped,
                            market: String::new(),
                            detail: format!(
                                "trailing {}-trade net EV ${:.4} < ${:.4} — real orders refused",
                                cfg.kill_switch_trailing_n, ev, cfg.kill_switch_min_ev
                            ),
                        },
                    );
                    write_skip(&audit, sig, &reason);
                    transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                    continue;
                }
                alerter.clear(KILL_SWITCH_KEY);
            }

            // ── Circuit breaker (real orders only) ───────────────────────
            if remaining_buys == 0 {
                write_skip(&audit, sig, "circuit breaker tripped (max buys/day)");
                continue;
            }

            // ── Re-fetch the live book at the chokepoint ─────────────────
            let book = match client.get_order_book(&sig.token_id).await {
                Ok(b) => b,
                Err(e) => {
                    let reason = format!("order-book fetch failed: {}", e);
                    write_skip(&audit, sig, &reason);
                    transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                    continue;
                }
            };
            // Lowest ask = best price to buy a YES share.
            let best_ask = book.asks.first().map(|l| l.price).unwrap_or(0.0);
            let ask_depth = book.asks.first().map(|l| l.size).unwrap_or(0.0);
            if best_ask <= 0.0 {
                let reason = "no ask liquidity on the book".to_string();
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }
            if best_ask > cfg.ceiling_price {
                let reason = format!(
                    "live ask {:.4} above ceiling {:.4}",
                    best_ask, cfg.ceiling_price
                );
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }

            let limit = round_price(best_ask.min(cfg.ceiling_price));
            // Cap spend by both the USD budget and the visible top-of-book.
            let want_shares = cfg.usd_cap / limit.max(0.001);
            let sized = round_size(want_shares.min(ask_depth));
            if let Some(reason) = clob_minimum_violation(sized, limit) {
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }

            // ── Net edge after the taker fee ─────────────────────────────
            // The fee is ~10% of the gross edge-to-one at any entry price
            // (1000 bps × p × (1−p) ≈ 0.1 × (1−p) for p near 1). Refuse when
            // what survives is below the configured minimum.
            let fee_rate_bps = client
                .get_fee_rate(&sig.token_id)
                .await
                .unwrap_or(cfg.assumed_fee_rate_bps);
            let fee_per_share = PolyClient::calculate_fee(1.0, limit, fee_rate_bps);
            let net_edge = (1.0 - limit) - fee_per_share;
            if net_edge < cfg.min_net_edge {
                let reason = format!(
                    "net edge {:.4} after fee ({} bps) below minimum {:.4}",
                    net_edge, fee_rate_bps, cfg.min_net_edge
                );
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }

            // Every live gate has passed: a real order is about to go out.
            // Deduped by token, so a bracket that re-triggers each poll while
            // in flight rings once.
            alerter.fire(
                &sig.token_id,
                Alert {
                    kind: AlertKind::LiveSignal,
                    market: format!("{} {}", sig.city, sig.bracket_label),
                    detail: format!("{:.2} @ {:.3} (net edge {:.4})", sized, limit, net_edge),
                },
            );

            // ── Submit the real FOK buy ──────────────────────────────────
            // FOK: take the whole size at the edge or nothing. A partial fill
            // at the favorite is fine to skip — we're never forced to act.
            transition(
                &entry_states,
                &sig.token_id,
                EntryState::Submitting { filled_size: 0.0 },
            )
            .await;

            let params = PlaceOrderParams {
                token_id: sig.token_id.clone(),
                price: limit,
                size: sized,
                side: Side::Buy,
                order_type: OrderType::Fok,
                expiry: None,
                neg_risk: sig.neg_risk,
            };
            match client.place_order(&params).await {
                Ok(order_id) => {
                    audit.append(&record(
                        AuditKind::OrderSubmitted,
                        &sig.bracket_condition_id,
                        &sig.bracket_label,
                        &sig.icao,
                        serde_json::json!({
                            "token_id": sig.token_id,
                            "side": "buy",
                            "order_type": "fok",
                            "price": limit,
                            "size": sized,
                            "best_ask": best_ask,
                            "neg_risk": sig.neg_risk,
                            "order_id": order_id,
                            "fee_rate_bps": fee_rate_bps,
                            "net_edge": net_edge,
                            "observed_extreme_c": sig.observed_extreme_c,
                            "headroom_deg": sig.headroom_deg,
                            "hours_to_resolution": sig.hours_to_resolution,
                        }),
                    ));
                    remaining_buys = remaining_buys.saturating_sub(1);
                    match confirm_fill(&client, &order_id, params.size, "FOK").await {
                        FillOutcome::Filled(filled_size) => {
                            audit.append(&record(
                                AuditKind::Fill,
                                &sig.bracket_condition_id,
                                &sig.bracket_label,
                                &sig.icao,
                                serde_json::json!({ "order_id": order_id, "filled_size": filled_size }),
                            ));
                            transition(
                                &entry_states,
                                &sig.token_id,
                                EntryState::Bought { filled_size },
                            )
                            .await;
                        }
                        FillOutcome::NotFilled(reason) => {
                            let reason = format!("order did not fill: {}", reason);
                            tracing::warn!(cid = %sig.bracket_condition_id, oid = %order_id, "{}", reason);
                            write_skip(&audit, sig, &reason);
                            // Retryable: a later tick can re-price and re-submit.
                            transition(
                                &entry_states,
                                &sig.token_id,
                                EntryState::Blocked { reason },
                            )
                            .await;
                        }
                        FillOutcome::Indeterminate(reason) => {
                            tracing::error!(
                                cid = %sig.bracket_condition_id,
                                oid = %order_id,
                                "fill UNCONFIRMED ({}); leaving Submitting for manual review",
                                reason
                            );
                            write_skip(&audit, sig, &format!("fill unconfirmed: {}", reason));
                            transition(
                                &entry_states,
                                &sig.token_id,
                                EntryState::Submitting { filled_size: 0.0 },
                            )
                            .await;
                        }
                    }
                }
                Err(e) => {
                    let reason = format!("place_order failed: {}", e);
                    // Only retry when the order *definitely* never landed; a
                    // transport-unknown leaves the fate ambiguous, so stay
                    // `Submitting` (which idempotency treats as pending) for
                    // manual reconciliation rather than risk a double-buy.
                    if placement_definitely_failed(&e) {
                        tracing::warn!(cid = %sig.bracket_condition_id, "{}", reason);
                        write_skip(&audit, sig, &reason);
                        transition(&entry_states, &sig.token_id, EntryState::Blocked { reason })
                            .await;
                    } else {
                        tracing::error!(
                            cid = %sig.bracket_condition_id,
                            "order placement UNCONFIRMED ({}); leaving Submitting for manual review",
                            reason
                        );
                        write_skip(&audit, sig, &format!("placement unconfirmed: {}", reason));
                        transition(
                            &entry_states,
                            &sig.token_id,
                            EntryState::Submitting { filled_size: 0.0 },
                        )
                        .await;
                    }
                }
            }
        }
        tracing::debug!("weatherbot executor exiting");
    });
}

/// Write the `WouldOrder` audit + open a shadow `PaperTrade`, but only once per
/// bracket token — the classifier re-fires every tick while a bracket stays
/// `Triggered`, and the track record needs exactly one entry per bracket.
async fn record_intent_once(
    audit: &AuditLog,
    paper_ledger: &PaperLedger,
    sig: &EntrySignal,
    paper_price: f64,
    paper_size: f64,
    entered_at: DateTime<Utc>,
) {
    let mut ledger = paper_ledger.lock().await;
    if ledger.iter().any(|t| t.token_id == sig.token_id) {
        return;
    }
    audit.append(&record(
        AuditKind::WouldOrder,
        &sig.bracket_condition_id,
        &sig.bracket_label,
        &sig.icao,
        serde_json::json!({
            "token_id": sig.token_id,
            "side": "buy",
            "order_type": "fok",
            "price": paper_price,
            "size": paper_size,
            "edge_to_one": sig.edge_to_one,
            "neg_risk": sig.neg_risk,
            // Gate context, so losses can be analyzed without re-deriving
            // what the bot saw (the June 2026 forensics had to infer it).
            "observed_extreme_c": sig.observed_extreme_c,
            "headroom_deg": sig.headroom_deg,
            "hours_to_resolution": sig.hours_to_resolution,
        }),
    ));
    let trade = PaperTrade {
        bracket_condition_id: sig.bracket_condition_id.clone(),
        token_id: sig.token_id.clone(),
        city: sig.city.clone(),
        metric: sig.metric,
        bracket_label: sig.bracket_label.clone(),
        paper_price,
        paper_size,
        entered_at,
        outcome: PaperOutcome::Open,
        pnl: 0.0,
    };
    audit.append(&record(
        AuditKind::PaperTrade,
        &sig.bracket_condition_id,
        &sig.bracket_label,
        &sig.icao,
        serde_json::json!({
            "token_id": sig.token_id,
            "paper_price": paper_price,
            "paper_size": paper_size,
        }),
    ));
    ledger.push(trade);
    save_paper_ledger(&ledger);
}

async fn transition(states: &EntryStateMap, key: &str, new_state: EntryState) {
    let mut map = states.lock().await;
    map.insert(key.to_string(), new_state);
    save_entry_states(&map);
}

fn write_skip(audit: &AuditLog, sig: &EntrySignal, reason: &str) {
    audit.append(&record(
        AuditKind::Skip,
        &sig.bracket_condition_id,
        &sig.bracket_label,
        &sig.icao,
        serde_json::json!({ "reason": reason }),
    ));
}

/// CLOB prices sit on a 0.001 tick. Round *up* so a buy still crosses the ask.
/// Deliberately the opposite of the Observer's floor-rounding sell
/// (`observer::executor::round_price`) — do not unify them.
fn round_price(p: f64) -> f64 {
    (p * 1000.0).ceil() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weatherbot::state::TempMetric;

    fn sig() -> EntrySignal {
        EntrySignal {
            group_key: "ZSPD-2026-05-29-H".into(),
            bracket_condition_id: "0xbracket".into(),
            token_id: "tok".into(),
            neg_risk: false,
            city: "Shanghai".into(),
            icao: "ZSPD".into(),
            metric: TempMetric::Highest,
            bracket_label: "≥29°C".into(),
            observed_extreme_c: 31,
            headroom_deg: None,
            hours_to_resolution: Some(6.0),
            price: 0.92,
            edge_to_one: 0.08,
        }
    }

    #[test]
    fn round_price_ceils_to_3dp() {
        // Buy must still cross the ask, so we round *up*.
        assert!((round_price(0.9201) - 0.921).abs() < 1e-9);
        assert!((round_price(0.920) - 0.920).abs() < 1e-9);
    }

    #[test]
    fn usd_cap_sizes_shares() {
        // $5 cap at 0.92 → 5 / 0.92 = 5.43 shares, floored to 5.43.
        let size = round_size(5.0 / 0.92);
        assert!((size - 5.43).abs() < 1e-9);
        assert!(clob_minimum_violation(size, 0.92).is_none());
    }

    #[test]
    fn clob_minimum_blocks_sub_five_shares() {
        // $5 cap at 0.99 → 5.05 shares, fine; but a tiny cap fails the 5-share floor.
        let size = round_size(2.0 / 0.99);
        assert!(clob_minimum_violation(size, 0.99).is_some());
    }

    #[test]
    fn skip_record_carries_bracket_condition() {
        let s = sig();
        let r = record(
            AuditKind::Skip,
            &s.bracket_condition_id,
            &s.bracket_label,
            &s.icao,
            serde_json::json!({ "reason": "x" }),
        );
        assert_eq!(r.condition_id, "0xbracket");
        assert_eq!(r.kind, AuditKind::Skip);
    }
}
