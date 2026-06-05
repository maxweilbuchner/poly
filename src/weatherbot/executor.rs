//! Entry executor — the only task allowed to place *buy* orders for the
//! weather bot. The mirror image of `observer::executor` (which sells to exit
//! a losing position); this one buys into a locked-favorite bracket.
//!
//! Every in-band signal produces a `WouldOrder` audit record **and** a shadow
//! `PaperTrade`, regardless of arm state or mode — so a dry-run/disarmed bot
//! still builds a measurable track record of the lock heuristic. A *real* buy
//! is placed only when the tab is **armed** (`disarmed == false`) **and** the
//! config mode is `Auto`; everything else is paper-only. All safety rails
//! (idempotency, staleness, price band, USD cap, CLOB minimums, circuit
//! breaker, kill switch) live here so buy safety is auditable in one place.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::{mpsc, Mutex};

use crate::client::PolyClient;
use crate::error::AppError;
use crate::types::{OrderStatus, OrderType, PlaceOrderParams, Side};
use crate::weatherbot::audit::{record, AuditKind, AuditLog};
use crate::weatherbot::config::{EntryExecutionConfig, WeatherBotMode};
use crate::weatherbot::persist::{save_entry_states, save_paper_ledger, PaperOutcome, PaperTrade};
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
    mut rx: mpsc::UnboundedReceiver<EntryEvent>,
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

            // ── Price band (re-affirm the classifier's gate) ─────────────
            if sig.price > cfg.ceiling_price {
                let reason = format!(
                    "ask {:.4} above ceiling {:.4}",
                    sig.price, cfg.ceiling_price
                );
                write_skip(&audit, sig, &reason);
                transition(&entry_states, &sig.token_id, EntryState::Blocked { reason }).await;
                continue;
            }
            if sig.price < cfg.floor_price {
                let reason = format!("ask {:.4} below floor {:.4}", sig.price, cfg.floor_price);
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

            // ── Arm + mode gate ──────────────────────────────────────────
            // Real money requires both the kill switch off AND Auto mode.
            // Disarmed or DryRun → paper-only; stay `Triggered` so arming
            // later still lets this bracket buy.
            let armed = !disarmed.load(std::sync::atomic::Ordering::Relaxed);
            if !armed || cfg.mode != WeatherBotMode::Auto {
                continue;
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
                        }),
                    ));
                    remaining_buys = remaining_buys.saturating_sub(1);
                    match confirm_fill(&client, &order_id, params.size).await {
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

/// Outcome of confirming a placed order filled.
enum FillOutcome {
    Filled(f64),
    NotFilled(String),
    Indeterminate(String),
}

/// Poll the CLOB for the fate of a just-placed FOK buy. A FOK either matches in
/// full immediately or is killed, but the status may take a beat to be
/// queryable, so we poll a handful of times. Any matched size is a fill.
async fn confirm_fill(client: &PolyClient, order_id: &str, requested_size: f64) -> FillOutcome {
    const MAX_ATTEMPTS: u32 = 6;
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
                    OrderStatus::Cancelled => {
                        if st.size_matched > 0.0 {
                            return FillOutcome::Filled(st.size_matched);
                        }
                        return FillOutcome::NotFilled("FOK cancelled with 0 matched".into());
                    }
                    OrderStatus::Live | OrderStatus::PartiallyFilled | OrderStatus::Unknown => {}
                }
            }
            Ok(None) => {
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
        return FillOutcome::Filled(best_matched);
    }
    FillOutcome::Indeterminate("fill status unconfirmed after polling".into())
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

/// Midnight UTC at the start of the current day — the circuit-breaker boundary.
fn start_of_utc_day() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or_else(Utc::now)
}

const MIN_ORDER_SHARES: f64 = 5.0;
const MIN_ORDER_USD: f64 = 1.0;

/// Returns a rejection reason if the rounded order violates a CLOB minimum
/// (5 shares / $1.00 notional).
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

/// A retry re-submits with a fresh salt, so only allow it when the order
/// *definitely* never landed (server rejection / auth), never on a transport
/// timeout whose fate is unknown (double-buy risk).
fn placement_definitely_failed(e: &AppError) -> bool {
    matches!(e, AppError::Api { .. } | AppError::Auth(_))
}

/// CLOB prices sit on a 0.001 tick. Round *up* so a buy still crosses the ask.
fn round_price(p: f64) -> f64 {
    (p * 1000.0).ceil() / 1000.0
}

/// Sizes carry 2 decimal places; floor so we never overspend the cap.
fn round_size(s: f64) -> f64 {
    (s * 100.0).floor() / 100.0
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
    fn round_size_floors_to_2dp() {
        assert!((round_size(5.279) - 5.27).abs() < 1e-9);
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
    fn server_rejection_is_safe_to_retry() {
        assert!(placement_definitely_failed(&AppError::Api {
            status: 400,
            message: "bad".into(),
        }));
        assert!(placement_definitely_failed(&AppError::Auth(
            "no creds".into()
        )));
        assert!(!placement_definitely_failed(&AppError::Network(
            "timeout".into()
        )));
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
