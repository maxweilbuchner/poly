//! Mirror executor — the only task allowed to place orders for the copy-trade
//! bot. It handles **both** legs through one channel: a BUY when the leader
//! builds a net position (adapted from `weatherbot::executor`, a FOK taker), and
//! a SELL when the leader unwinds one we hold (adapted from `observer::executor`,
//! an IOC taker).
//!
//! Every in-band buy produces a `WouldOrder` audit record **and** a shadow
//! `PaperTrade`, regardless of arm state or mode — so a dry-run/disarmed bot
//! still builds a measurable track record of the copy strategy against this
//! leader. A *real* order is placed only when the tab is **armed**
//! (`disarmed == false`) **and** the config mode is `Auto`. All safety rails
//! (idempotency, staleness, price band, slippage, book depth, deployed cap,
//! win-rate breaker, CLOB minimums, kill switch) live here so trade safety is
//! auditable in one place.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::{mpsc, Mutex};

use crate::client::PolyClient;
use crate::error::AppError;
use crate::mirror::audit::{record, AuditKind, AuditLog};
use crate::mirror::config::{MirrorExecutionConfig, MirrorMode};
use crate::mirror::persist::{
    paper_tally, save_entry_states, save_paper_ledger, PaperOutcome, PaperTrade,
};
use crate::mirror::state::{MirrorPositionState, MirrorSignal};
use crate::mirror::TempMetric;
use crate::types::{OrderStatus, OrderType, PlaceOrderParams, Side};

/// One trigger from the classifier into the executor, carrying the copy signal
/// plus the bookkeeping context (city/icao/metric) the audit + paper ledger need
/// but the bare [`MirrorSignal`] doesn't.
#[derive(Clone, Debug)]
pub struct MirrorEvent {
    pub signal: MirrorSignal,
    pub icao: String,
    pub city: String,
    pub metric: TempMetric,
    /// Timestamp of the METAR backing the buy gate. `None` → cannot confirm
    /// freshness, so a buy is refused (sells are never METAR-gated).
    pub observed_at: Option<DateTime<Utc>>,
    pub feed_fresh: bool,
    pub triggered_at: DateTime<Utc>,
}

/// Shared per-market position state, keyed by the bracket's real binary-market
/// condition id. Persisted after every transition so a restart never double-acts.
pub type MirrorStateMap = Arc<Mutex<HashMap<String, MirrorPositionState>>>;

/// Shared shadow ledger. The executor appends buys; the runtime's resolver
/// updates outcomes in place. Both persist atomically via `save_paper_ledger`.
pub type PaperLedger = Arc<Mutex<Vec<PaperTrade>>>;

/// Spawn the executor. Runs until `cancel` fires or `rx` closes. `our_address`
/// is the wallet we trade from — reconciled for deployed-cap (buys) and held
/// size (sells).
#[allow(clippy::too_many_arguments)]
pub fn spawn_mirror_executor(
    client: Arc<PolyClient>,
    audit: Arc<AuditLog>,
    cfg: MirrorExecutionConfig,
    our_address: String,
    states: MirrorStateMap,
    paper_ledger: PaperLedger,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    mut rx: mpsc::UnboundedReceiver<MirrorEvent>,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        // YES token-ids of every bracket we've mirrored this session — scopes
        // the deployed-capital sum to our mirror positions only.
        let mut mirrored_tokens: HashSet<String> = HashSet::new();

        loop {
            let event = tokio::select! {
                _ = cancel.cancelled() => break,
                e = rx.recv() => match e {
                    Some(e) => e,
                    None => break,
                },
            };
            match &event.signal {
                MirrorSignal::Buy { .. } => {
                    mirrored_tokens.insert(event.signal.signal_token_id().to_string());
                    handle_buy(
                        &client,
                        &audit,
                        &cfg,
                        &our_address,
                        &states,
                        &paper_ledger,
                        &disarmed,
                        &mirrored_tokens,
                        &event,
                    )
                    .await;
                }
                MirrorSignal::Sell { .. } => {
                    handle_sell(
                        &client,
                        &audit,
                        &cfg,
                        &our_address,
                        &states,
                        &disarmed,
                        &event,
                    )
                    .await;
                }
            }
        }
        tracing::debug!("mirror executor exiting");
    });
}

#[allow(clippy::too_many_arguments)]
async fn handle_buy(
    client: &Arc<PolyClient>,
    audit: &AuditLog,
    cfg: &MirrorExecutionConfig,
    our_address: &str,
    states: &MirrorStateMap,
    paper_ledger: &PaperLedger,
    disarmed: &Arc<std::sync::atomic::AtomicBool>,
    mirrored_tokens: &HashSet<String>,
    event: &MirrorEvent,
) {
    let MirrorSignal::Buy {
        condition_id,
        token_id,
        neg_risk,
        bracket_label,
        leader_price,
        leader_trigger_size,
        observed_extreme_c,
    } = &event.signal
    else {
        return;
    };
    let icao = &event.icao;

    // ── Idempotency: never enter the same market twice ───────────────────
    {
        let mut map = states.lock().await;
        if map
            .get(condition_id)
            .is_some_and(MirrorPositionState::blocks_new_buy)
        {
            drop(map);
            write_skip(
                audit,
                condition_id,
                bracket_label,
                icao,
                "already active/terminal",
            );
            return;
        }
        map.insert(condition_id.clone(), MirrorPositionState::Triggered);
        save_entry_states(&map);
    }

    // ── Staleness guard ──────────────────────────────────────────────────
    match event.observed_at {
        Some(obs_at) => {
            let age = (Utc::now() - obs_at).num_seconds();
            if age < 0 || age as u64 > cfg.metar_staleness_secs {
                let reason = format!(
                    "METAR stale: {}s old (max {}s)",
                    age, cfg.metar_staleness_secs
                );
                write_skip(audit, condition_id, bracket_label, icao, &reason);
                block(states, condition_id, reason).await;
                return;
            }
        }
        None => {
            let reason = "no METAR observation — cannot confirm freshness".to_string();
            write_skip(audit, condition_id, bracket_label, icao, &reason);
            block(states, condition_id, reason).await;
            return;
        }
    }

    // ── Price band on the leader's anchor price ──────────────────────────
    if *leader_price > cfg.price_ceiling {
        let reason = format!(
            "leader price {:.4} above ceiling {:.4}",
            leader_price, cfg.price_ceiling
        );
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }
    if *leader_price < cfg.price_floor {
        let reason = format!(
            "leader price {:.4} below floor {:.4}",
            leader_price, cfg.price_floor
        );
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }

    // ── Always record would-be order + open a shadow paper trade ─────────
    let paper_price = round_price(*leader_price);
    let paper_size = round_size((cfg.per_trade_usd / paper_price.max(0.001)).max(MIN_ORDER_SHARES));
    record_intent_once(
        audit,
        paper_ledger,
        event,
        condition_id,
        token_id,
        bracket_label,
        paper_price,
        paper_size,
        *observed_extreme_c,
    )
    .await;

    // ── Arm + mode gate ──────────────────────────────────────────────────
    let armed = !disarmed.load(std::sync::atomic::Ordering::Relaxed);
    if !armed || cfg.mode != MirrorMode::Auto {
        return;
    }

    // ── Win-rate circuit breaker (real orders only) ──────────────────────
    {
        let ledger = paper_ledger.lock().await;
        let tally = paper_tally(&ledger);
        let resolved = ledger
            .iter()
            .filter(|t| t.outcome != PaperOutcome::Open)
            .count();
        drop(ledger);
        if resolved >= cfg.breaker_min_trades {
            if let Some(wr) = tally.win_rate {
                if wr < cfg.breaker_win_rate {
                    disarmed.store(true, std::sync::atomic::Ordering::Relaxed);
                    audit.append(&record(
                        AuditKind::BreakerTripped,
                        condition_id,
                        bracket_label,
                        icao,
                        serde_json::json!({ "win_rate": wr, "resolved": resolved }),
                    ));
                    write_skip(
                        audit,
                        condition_id,
                        bracket_label,
                        icao,
                        "win-rate breaker tripped",
                    );
                    return;
                }
            }
        }
    }

    // ── Deployed-capital cap ─────────────────────────────────────────────
    let deployed = deployed_usd(client, our_address, mirrored_tokens).await;
    if deployed + cfg.per_trade_usd > cfg.deployed_cap_usd {
        let reason = format!(
            "deployed ${:.2} + ${:.2} exceeds cap ${:.2}",
            deployed, cfg.per_trade_usd, cfg.deployed_cap_usd
        );
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        return;
    }

    // ── Re-fetch the live book ───────────────────────────────────────────
    let book = match client.get_order_book(token_id).await {
        Ok(b) => b,
        Err(e) => {
            let reason = format!("order-book fetch failed: {}", e);
            write_skip(audit, condition_id, bracket_label, icao, &reason);
            block(states, condition_id, reason).await;
            return;
        }
    };
    let best_ask = book.asks.first().map(|l| l.price).unwrap_or(0.0);
    let ask_depth = book.asks.first().map(|l| l.size).unwrap_or(0.0);
    if best_ask <= 0.0 {
        let reason = "no ask liquidity on the book".to_string();
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }

    // ── Slippage guard: don't chase the leader's fill ────────────────────
    if best_ask > leader_price + cfg.slippage_band {
        let reason = format!(
            "live ask {:.4} above leader {:.4} + band {:.4}",
            best_ask, leader_price, cfg.slippage_band
        );
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }
    if best_ask > cfg.price_ceiling {
        let reason = format!(
            "live ask {:.4} above ceiling {:.4}",
            best_ask, cfg.price_ceiling
        );
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }

    // ── Book-depth guard: a thin book is cheap to spoof ──────────────────
    let min_depth = cfg.min_book_depth_ratio * leader_trigger_size;
    if ask_depth < min_depth {
        let reason = format!(
            "ask depth {:.2} below {:.2} ({:.2}× leader trigger {:.2})",
            ask_depth, min_depth, cfg.min_book_depth_ratio, leader_trigger_size
        );
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }

    // ── Stake → CLOB floor ───────────────────────────────────────────────
    let limit = round_price(best_ask.min(cfg.price_ceiling));
    let want = (cfg.per_trade_usd / limit.max(0.001)).max(MIN_ORDER_SHARES);
    let sized = round_size(want.min(ask_depth));
    if let Some(reason) = clob_minimum_violation(sized, limit) {
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
        return;
    }

    // ── Submit the real FOK buy ──────────────────────────────────────────
    transition(
        states,
        condition_id,
        MirrorPositionState::Submitting { filled_size: 0.0 },
    )
    .await;
    let params = PlaceOrderParams {
        token_id: token_id.clone(),
        price: limit,
        size: sized,
        side: Side::Buy,
        order_type: OrderType::Fok,
        expiry: None,
        neg_risk: *neg_risk,
    };
    match client.place_order(&params).await {
        Ok(order_id) => {
            audit.append(&record(
                AuditKind::MirrorBuy,
                condition_id,
                bracket_label,
                icao,
                serde_json::json!({
                    "token_id": token_id, "side": "buy", "order_type": "fok",
                    "price": limit, "size": sized, "best_ask": best_ask,
                    "leader_price": leader_price, "neg_risk": neg_risk, "order_id": order_id,
                }),
            ));
            confirm_into_state(
                client,
                audit,
                states,
                condition_id,
                bracket_label,
                icao,
                &order_id,
                params.size,
                /* is_buy */ true,
            )
            .await;
        }
        Err(e) => {
            handle_place_err(audit, states, condition_id, bracket_label, icao, &e).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_sell(
    client: &Arc<PolyClient>,
    audit: &AuditLog,
    cfg: &MirrorExecutionConfig,
    our_address: &str,
    states: &MirrorStateMap,
    disarmed: &Arc<std::sync::atomic::AtomicBool>,
    event: &MirrorEvent,
) {
    let MirrorSignal::Sell {
        condition_id,
        token_id,
        bracket_label,
        leader_price,
    } = &event.signal
    else {
        return;
    };
    let icao = &event.icao;

    // ── Idempotency: only exit a market we currently hold ────────────────
    {
        let map = states.lock().await;
        let held = map
            .get(condition_id)
            .is_some_and(MirrorPositionState::is_held);
        if !held {
            drop(map);
            write_skip(
                audit,
                condition_id,
                bracket_label,
                icao,
                "not currently held — nothing to exit",
            );
            return;
        }
    }

    // ── Arm + mode gate (sells move money too) ───────────────────────────
    let armed = !disarmed.load(std::sync::atomic::Ordering::Relaxed);
    if !armed || cfg.mode != MirrorMode::Auto {
        return;
    }

    // ── Reconcile held size from the live account ────────────────────────
    let our_holding = match client.get_positions_for_address(our_address).await {
        Ok(positions) => positions
            .iter()
            .find(|p| p.token_id == *token_id)
            .map(|p| p.size)
            .unwrap_or(0.0),
        Err(e) => {
            // Fall back to the persisted filled size rather than refuse the exit.
            tracing::warn!(cid = %condition_id, "positions reconcile failed: {}; using persisted size", e);
            let map = states.lock().await;
            match map.get(condition_id) {
                Some(MirrorPositionState::Bought { filled_size }) => *filled_size,
                _ => 0.0,
            }
        }
    };

    // ── Sub-5-share holdings cannot be sold (CLOB floor) → hold ──────────
    if our_holding < MIN_ORDER_SHARES {
        audit.append(&record(
            AuditKind::ExitHeld,
            condition_id,
            bracket_label,
            icao,
            serde_json::json!({ "our_holding": our_holding, "reason": "below 5-share CLOB floor" }),
        ));
        return;
    }

    // ── Price the all-or-nothing IOC sell against the bid ────────────────
    let book = match client.get_order_book(token_id).await {
        Ok(b) => b,
        Err(e) => {
            write_skip(
                audit,
                condition_id,
                bracket_label,
                icao,
                &format!("order-book fetch failed: {}", e),
            );
            return;
        }
    };
    let best_bid = book.bids.first().map(|l| l.price).unwrap_or(0.0);
    if best_bid <= 0.0 {
        audit.append(&record(
            AuditKind::ExitHeld,
            condition_id,
            bracket_label,
            icao,
            serde_json::json!({ "reason": "no bid liquidity to exit into" }),
        ));
        return;
    }
    let limit = round_price_down(best_bid);
    let sized = round_size(our_holding);
    if let Some(reason) = clob_minimum_violation(sized, limit) {
        audit.append(&record(
            AuditKind::ExitHeld,
            condition_id,
            bracket_label,
            icao,
            serde_json::json!({ "reason": reason, "our_holding": our_holding }),
        ));
        return;
    }

    transition(
        states,
        condition_id,
        MirrorPositionState::Exiting { filled_size: 0.0 },
    )
    .await;
    let params = PlaceOrderParams {
        token_id: token_id.clone(),
        price: limit,
        size: sized,
        side: Side::Sell,
        order_type: OrderType::Ioc,
        expiry: None,
        neg_risk: false,
    };
    match client.place_order(&params).await {
        Ok(order_id) => {
            audit.append(&record(
                AuditKind::MirrorSell,
                condition_id,
                bracket_label,
                icao,
                serde_json::json!({
                    "token_id": token_id, "side": "sell", "order_type": "ioc",
                    "price": limit, "size": sized, "best_bid": best_bid,
                    "leader_price": leader_price, "order_id": order_id,
                }),
            ));
            confirm_into_state(
                client,
                audit,
                states,
                condition_id,
                bracket_label,
                icao,
                &order_id,
                params.size,
                /* is_buy */ false,
            )
            .await;
        }
        Err(e) => {
            handle_place_err(audit, states, condition_id, bracket_label, icao, &e).await;
        }
    }
}

/// Sum size×avg_price over our positions whose token is a mirrored bracket.
async fn deployed_usd(client: &PolyClient, our_address: &str, mirrored: &HashSet<String>) -> f64 {
    match client.get_positions_for_address(our_address).await {
        Ok(positions) => positions
            .iter()
            .filter(|p| mirrored.contains(&p.token_id) && p.size > 0.0)
            .map(|p| p.size * p.avg_price)
            .sum(),
        Err(e) => {
            // Fail safe: an unknown deployed sum should not let us over-deploy,
            // so report the cap (caller will then skip). Returning the cap is
            // conservative; a transient error simply defers the buy.
            tracing::warn!("deployed-cap reconcile failed: {}; deferring buy", e);
            f64::INFINITY
        }
    }
}

/// Write the `WouldOrder` audit + open a shadow `PaperTrade`, once per market —
/// the classifier re-fires every tick while a bracket stays `Triggered`.
#[allow(clippy::too_many_arguments)]
async fn record_intent_once(
    audit: &AuditLog,
    paper_ledger: &PaperLedger,
    event: &MirrorEvent,
    condition_id: &str,
    token_id: &str,
    bracket_label: &str,
    paper_price: f64,
    paper_size: f64,
    observed_extreme_c: Option<i32>,
) {
    let mut ledger = paper_ledger.lock().await;
    if ledger
        .iter()
        .any(|t| t.bracket_condition_id == condition_id)
    {
        return;
    }
    audit.append(&record(
        AuditKind::WouldOrder,
        condition_id,
        bracket_label,
        &event.icao,
        serde_json::json!({
            "token_id": token_id, "side": "buy", "order_type": "fok",
            "price": paper_price, "size": paper_size, "observed_extreme_c": observed_extreme_c,
        }),
    ));
    let trade = PaperTrade {
        bracket_condition_id: condition_id.to_string(),
        token_id: token_id.to_string(),
        city: event.city.clone(),
        metric: event.metric,
        bracket_label: bracket_label.to_string(),
        paper_price,
        paper_size,
        entered_at: event.triggered_at,
        outcome: PaperOutcome::Open,
        pnl: 0.0,
    };
    audit.append(&record(
        AuditKind::PaperTrade,
        condition_id,
        bracket_label,
        &event.icao,
        serde_json::json!({ "token_id": token_id, "paper_price": paper_price, "paper_size": paper_size }),
    ));
    ledger.push(trade);
    save_paper_ledger(&ledger);
}

/// Confirm a placed order's fill and transition state. `is_buy` selects the
/// terminal state (`Bought` vs `Sold`) and the retry-on-no-fill state.
#[allow(clippy::too_many_arguments)]
async fn confirm_into_state(
    client: &PolyClient,
    audit: &AuditLog,
    states: &MirrorStateMap,
    condition_id: &str,
    bracket_label: &str,
    icao: &str,
    order_id: &str,
    requested_size: f64,
    is_buy: bool,
) {
    match confirm_fill(client, order_id, requested_size).await {
        FillOutcome::Filled(filled_size) => {
            audit.append(&record(
                AuditKind::Fill,
                condition_id,
                bracket_label,
                icao,
                serde_json::json!({ "order_id": order_id, "filled_size": filled_size }),
            ));
            let st = if is_buy {
                MirrorPositionState::Bought { filled_size }
            } else {
                MirrorPositionState::Sold { filled_size }
            };
            transition(states, condition_id, st).await;
        }
        FillOutcome::NotFilled(reason) => {
            let reason = format!("order did not fill: {}", reason);
            tracing::warn!(cid = %condition_id, oid = %order_id, "{}", reason);
            write_skip(audit, condition_id, bracket_label, icao, &reason);
            block(states, condition_id, reason).await;
        }
        FillOutcome::Indeterminate(reason) => {
            tracing::error!(
                cid = %condition_id, oid = %order_id,
                "fill UNCONFIRMED ({}); leaving in-flight for manual review", reason
            );
            write_skip(
                audit,
                condition_id,
                bracket_label,
                icao,
                &format!("fill unconfirmed: {}", reason),
            );
            // Leave a pending state so idempotency never re-fires.
            let st = if is_buy {
                MirrorPositionState::Submitting { filled_size: 0.0 }
            } else {
                MirrorPositionState::Exiting { filled_size: 0.0 }
            };
            transition(states, condition_id, st).await;
        }
    }
}

async fn handle_place_err(
    audit: &AuditLog,
    states: &MirrorStateMap,
    condition_id: &str,
    bracket_label: &str,
    icao: &str,
    e: &AppError,
) {
    let reason = format!("place_order failed: {}", e);
    if placement_definitely_failed(e) {
        tracing::warn!(cid = %condition_id, "{}", reason);
        write_skip(audit, condition_id, bracket_label, icao, &reason);
        block(states, condition_id, reason).await;
    } else {
        tracing::error!(
            cid = %condition_id,
            "order placement UNCONFIRMED ({}); leaving in-flight for manual review", reason
        );
        write_skip(
            audit,
            condition_id,
            bracket_label,
            icao,
            &format!("placement unconfirmed: {}", reason),
        );
        // Ambiguous fate → keep a pending state so we never double-act.
        transition(
            states,
            condition_id,
            MirrorPositionState::Submitting { filled_size: 0.0 },
        )
        .await;
    }
}

enum FillOutcome {
    Filled(f64),
    NotFilled(String),
    Indeterminate(String),
}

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
                        return FillOutcome::NotFilled("cancelled with 0 matched".into());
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

async fn transition(states: &MirrorStateMap, condition_id: &str, new_state: MirrorPositionState) {
    let mut map = states.lock().await;
    map.insert(condition_id.to_string(), new_state);
    save_entry_states(&map);
}

async fn block(states: &MirrorStateMap, condition_id: &str, reason: String) {
    transition(
        states,
        condition_id,
        MirrorPositionState::Blocked { reason },
    )
    .await;
}

fn write_skip(audit: &AuditLog, condition_id: &str, label: &str, icao: &str, reason: &str) {
    audit.append(&record(
        AuditKind::Skip,
        condition_id,
        label,
        icao,
        serde_json::json!({ "reason": reason }),
    ));
}

const MIN_ORDER_SHARES: f64 = 5.0;
const MIN_ORDER_USD: f64 = 1.0;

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

fn placement_definitely_failed(e: &AppError) -> bool {
    matches!(e, AppError::Api { .. } | AppError::Auth(_))
}

/// Buy prices round *up* so the order still crosses the ask.
fn round_price(p: f64) -> f64 {
    (p * 1000.0).ceil() / 1000.0
}

/// Sell prices round *down* so the order still crosses the bid.
fn round_price_down(p: f64) -> f64 {
    (p * 1000.0).floor() / 1000.0
}

/// Sizes carry 2 decimal places; floor so we never overspend.
fn round_size(s: f64) -> f64 {
    (s * 100.0).floor() / 100.0
}

impl MirrorSignal {
    fn signal_token_id(&self) -> &str {
        match self {
            MirrorSignal::Buy { token_id, .. } => token_id,
            MirrorSignal::Sell { token_id, .. } => token_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_price_buy_ceils_sell_floors() {
        assert!((round_price(0.9201) - 0.921).abs() < 1e-9);
        assert!((round_price_down(0.9209) - 0.920).abs() < 1e-9);
    }

    #[test]
    fn round_size_floors_to_2dp() {
        assert!((round_size(5.279) - 5.27).abs() < 1e-9);
    }

    #[test]
    fn per_trade_usd_sizes_shares_to_floor() {
        // $1.50 at 0.92 = 1.63 shares → below the 5-share floor, so .max(5.0).
        let want = (1.5 / 0.92_f64).max(MIN_ORDER_SHARES);
        let sized = round_size(want.min(100.0));
        assert!((sized - 5.0).abs() < 1e-9);
        assert!(clob_minimum_violation(sized, 0.92).is_none());
    }

    #[test]
    fn clob_minimum_blocks_sub_five_shares() {
        assert!(clob_minimum_violation(4.99, 0.50).is_some());
        assert!(clob_minimum_violation(5.0, 0.10).is_some()); // $0.50 notional
        assert!(clob_minimum_violation(5.0, 0.50).is_none());
    }

    #[test]
    fn server_rejection_is_safe_to_retry_transport_is_not() {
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
    fn signal_token_id_extracts_both_legs() {
        let buy = MirrorSignal::Buy {
            condition_id: "0xc".into(),
            token_id: "ytok".into(),
            neg_risk: false,
            bracket_label: "≥29°C".into(),
            leader_price: 0.9,
            leader_trigger_size: 10.0,
            observed_extreme_c: Some(30),
        };
        assert_eq!(buy.signal_token_id(), "ytok");
        let sell = MirrorSignal::Sell {
            condition_id: "0xc".into(),
            token_id: "stok".into(),
            bracket_label: "≥29°C".into(),
            leader_price: 0.9,
        };
        assert_eq!(sell.signal_token_id(), "stok");
    }
}
