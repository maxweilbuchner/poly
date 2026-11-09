//! Observer runtime: spawns one polling task per watched ICAO, fans the
//! results into a single classification loop, and publishes a coalesced
//! `ObserverSnapshot` over a `watch` channel for the TUI.
//!
//! The per-market parallelism is the load-bearing property. A stalled NOAA
//! request for KSFO must never delay the next ZSPD poll, and an executor
//! that fires for one market never blocks the classification loop from
//! continuing on the others.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::{mpsc, watch, Mutex};

use crate::client::PolyClient;
use crate::execution::EVENT_CHANNEL_CAPACITY;
use crate::observer::audit::{classification_record, guard_rejected_record, AuditLog};
use crate::observer::config::ObserverConfig;
use crate::observer::executor::{spawn_executor, ExitStateMap, RiskEvent};
use crate::observer::metar::{fetch_observations, MetarObservation};
use crate::observer::persist::{load_exit_states, replay_observed_max_guarded};
use crate::observer::signal::{classify, PositionStatus};
use crate::observer::state::{
    bucket_index_of, ObserverSnapshot, WatchedMarketSnapshot, WatchedPosition,
};

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Per-market mutable state held inside the runtime. Wrapped in an `Arc<Mutex>`
/// so the poller task can update it and the classification loop can read it.
#[derive(Debug, Default)]
struct MarketState {
    observed_max_c: Option<i32>,
    latest_metar: Option<MetarObservation>,
    last_polled_at: Option<chrono::DateTime<chrono::Utc>>,
    feed_fresh: bool,
    // Populated by the (not-yet-wired) forecast task; default None.
    forecast_high_c: Option<f64>,
}

/// Spawn the read-only observer runtime. Returns a `watch::Receiver` that
/// the TUI subscribes to; the sender side is held by the runtime tasks and
/// stays alive until the cancellation token is tripped.
///
/// PR 2 is read-only: no position is auto-exited from this loop. PR 3 wires
/// the executor on top of the same snapshot stream.
pub fn spawn_observer_runtime(
    client: Arc<PolyClient>,
    config: Arc<ObserverConfig>,
    audit: Arc<AuditLog>,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    cancel: tokio_util::sync::CancellationToken,
) -> watch::Receiver<ObserverSnapshot> {
    let (snapshot_tx, snapshot_rx) = watch::channel(ObserverSnapshot::default());

    // Persisted per-position exit state, shared with the executor.
    let exit_states: ExitStateMap = Arc::new(Mutex::new(load_exit_states()));

    // RiskEvent channel: classifier → executor. Bounded so a stalled executor
    // shows up as a warning instead of silent unbounded queue growth. Dropping
    // is safe: suppression state is only set once the executor picks an event
    // up, so the classifier re-emits on its next tick.
    let (risk_tx, risk_rx) = mpsc::channel::<RiskEvent>(EVENT_CHANNEL_CAPACITY);

    spawn_executor(
        Arc::clone(&client),
        Arc::clone(&audit),
        config.execution.clone(),
        Arc::clone(&exit_states),
        Arc::clone(&disarmed),
        risk_rx,
        cancel.clone(),
    );

    // Live position cache, refreshed every 60 s by a portfolio-sync task
    // (spec §6.4). The classifier joins on `token_id` to find the held side
    // + bucket index per market.
    let live_positions: Arc<Mutex<Vec<crate::types::Position>>> = Arc::new(Mutex::new(Vec::new()));
    let positions_clone = Arc::clone(&live_positions);
    let client_for_sync = Arc::clone(&client);
    let cancel_for_sync = cancel.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = cancel_for_sync.cancelled() => break,
                _ = ticker.tick() => {}
            }
            match client_for_sync.get_positions().await {
                Ok(p) => {
                    let mut guard = positions_clone.lock().await;
                    *guard = p;
                }
                Err(e) => {
                    tracing::warn!("observer position sync failed: {}", e);
                }
            }
        }
    });

    // Per-market mutable state, keyed by `condition_id`. Each poller task
    // owns one entry through a clone of the `Arc<Mutex<_>>`.
    let mut states: HashMap<String, Arc<Mutex<MarketState>>> = HashMap::new();
    for m in &config.markets {
        states.insert(
            m.condition_id.clone(),
            Arc::new(Mutex::new(MarketState::default())),
        );
    }
    let states = Arc::new(states);

    // Dedicated HTTP client for METAR fetches — separate from PolyClient so
    // a wedged CLOB request can't starve the weather poll budget.
    let http = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .expect("reqwest client build");
    let http = Arc::new(http);

    // Authoritative freshness window for the feed-fresh flag; the executor
    // enforces the same bound independently before any sell.
    let staleness_secs = config.execution.metar_staleness_secs;

    // 1) One poller task per watched market.
    for market in &config.markets {
        let market = market.clone();
        let state = Arc::clone(states.get(&market.condition_id).expect("state present"));
        let http = Arc::clone(&http);
        let audit = Arc::clone(&audit);
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let tz: chrono_tz::Tz = match market.timezone.parse() {
                Ok(tz) => tz,
                Err(_) => {
                    tracing::warn!(label = %market.label, "invalid timezone in config; skipping market");
                    return;
                }
            };
            // Adaptive cadence: fast around the station's learned report
            // minutes (a flip is detected from a fresh METAR, so this is
            // exit latency), slow in the dead stretch of the hour.
            let mut delay = std::time::Duration::ZERO;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(delay) => {}
                }

                let now = Utc::now();
                let observations = match fetch_observations(&http, &market.icao, now).await {
                    Ok(obs) => obs,
                    Err(e) => {
                        tracing::warn!(icao = %market.icao, "METAR fetch failed: {}", e);
                        let mut s = state.lock().await;
                        s.feed_fresh = false;
                        s.last_polled_at = Some(now);
                        delay = super::metar::METAR_POLL_BASE;
                        continue;
                    }
                };
                delay = super::metar::metar_poll_delay(
                    chrono::Timelike::minute(&Utc::now()),
                    &super::metar::report_minutes(&observations),
                );

                // Rebuild observed_max from the 24 h window. Re-computing
                // every minute is cheap (≤ 48 readings) and recovers
                // correctly if a poll skipped some intermediate observations.
                // Each reading passes the §9 plausibility guard before banking,
                // so a garbled spike can never inflate the daily max.
                let today_local = now.with_timezone(&tz).date_naive();
                let forecast_high = state.lock().await.forecast_high_c;
                let (observed_max, rejected) =
                    replay_observed_max_guarded(&observations, tz, today_local, forecast_high);
                for r in &rejected {
                    audit.append(&guard_rejected_record(
                        &market.condition_id,
                        &market.label,
                        &market.icao,
                        r.temp_c,
                        r.observed_at,
                        &r.raw,
                        r.reason,
                    ));
                }
                let latest = observations.first().cloned();
                let feed_fresh = latest
                    .as_ref()
                    .is_some_and(|o| (now - o.observed_at).num_seconds() < staleness_secs as i64);

                let mut s = state.lock().await;
                s.observed_max_c = observed_max;
                s.latest_metar = latest;
                s.last_polled_at = Some(now);
                s.feed_fresh = feed_fresh;
            }
            tracing::debug!(icao = %market.icao, "poller exiting");
        });
    }

    // 1b) One forecast task per watched market — 15 min cadence (Open-Meteo
    //     ensemble + deterministic models). Resolution date = today in the
    //     market's local timezone.
    for market in &config.markets {
        let market = market.clone();
        let state = Arc::clone(states.get(&market.condition_id).expect("state present"));
        let http = Arc::clone(&http);
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let tz: chrono_tz::Tz = match market.timezone.parse() {
                Ok(tz) => tz,
                Err(_) => return,
            };
            let Some(airport) = crate::weather::lookup_airport(&market.icao) else {
                tracing::warn!(icao = %market.icao, "forecast task: unknown ICAO");
                return;
            };
            let mut ticker = tokio::time::interval(Duration::from_secs(900));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = ticker.tick() => {}
                }
                let today_local = Utc::now().with_timezone(&tz).date_naive();
                match crate::forecast::fetch_forecast(&http, airport, today_local).await {
                    Ok(f) => {
                        let mut s = state.lock().await;
                        s.forecast_high_c = Some(f.high_anchor);
                    }
                    Err(e) => {
                        tracing::warn!(icao = %market.icao, "forecast fetch failed: {}", e);
                    }
                }
            }
        });
    }

    // 2) Classification loop: every 10 s, read each market's current state,
    //    join live positions, classify, publish snapshot, fire RiskEvents.
    let config_c = Arc::clone(&config);
    let states_c = Arc::clone(&states);
    let audit_c = Arc::clone(&audit);
    let positions_c = Arc::clone(&live_positions);
    let disarmed_c = Arc::clone(&disarmed);
    let exit_states_c = Arc::clone(&exit_states);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(10));
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }

            let positions_snapshot = positions_c.lock().await.clone();

            let mut snapshot = ObserverSnapshot {
                disarmed: disarmed_c.load(std::sync::atomic::Ordering::Relaxed),
                ..ObserverSnapshot::default()
            };
            for market in &config_c.markets {
                let Some(state) = states_c.get(&market.condition_id) else {
                    continue;
                };
                let s = state.lock().await;

                let held = join_positions(market, positions_snapshot.as_slice());

                if held.is_empty() {
                    // No held buckets in this group: emit a single "safe/monitored"
                    // row so the location still shows up in the table.
                    snapshot.markets.push(WatchedMarketSnapshot {
                        condition_id: market.condition_id.clone(),
                        label: market.label.clone(),
                        icao: market.icao.clone(),
                        position: None,
                        held_bucket_label: None,
                        observed_max_c: s.observed_max_c,
                        latest_metar_at: s.latest_metar.as_ref().map(|o| o.observed_at),
                        latest_metar_raw: s.latest_metar.as_ref().map(|o| o.raw.clone()),
                        forecast_high_c: s.forecast_high_c,
                        status: PositionStatus::Safe,
                        feed_fresh: s.feed_fresh,
                        last_polled_at: s.last_polled_at.unwrap_or_else(Utc::now),
                    });
                    continue;
                }

                // One snapshot row per held bucket — each classified, audited,
                // and (if HardKill) escalated independently.
                for p in &held {
                    let status = classify(
                        p.side,
                        p.bucket_index,
                        &market.buckets,
                        s.observed_max_c,
                        s.forecast_high_c,
                        minutes_left_in_local_day(&market.timezone),
                    );

                    audit_c.append(&classification_record(
                        &market.condition_id,
                        &market.label,
                        &market.icao,
                        p.side,
                        p.bucket_index,
                        s.observed_max_c,
                        s.forecast_high_c,
                        &status,
                        s.latest_metar.as_ref(),
                    ));

                    // Only HardKill ever reaches the executor (spec §2).
                    if status == PositionStatus::HardKill {
                        // HardKill only fires for YES-held positions per
                        // spec §2, so the YES-side token is what we sell.
                        let held_token = market
                            .buckets
                            .get(p.bucket_index)
                            .map(|b| b.yes_token_id.clone())
                            .unwrap_or_default();
                        // Suppress re-emission for a position that's already
                        // exited or mid-exit. The classifier ticks every 10 s, so
                        // an unfiltered HardKill would enqueue thousands of events
                        // a day, each costing the executor a Skip audit record.
                        // Blocked stays retryable, so it is intentionally not
                        // suppressed here. Keyed by `token_id` to match the
                        // executor's exit-state map.
                        let already_handled = exit_states_c
                            .lock()
                            .await
                            .get(&held_token)
                            .is_some_and(|s| s.is_terminal_or_pending());
                        if !already_handled {
                            let event = RiskEvent {
                                condition_id: market.condition_id.clone(),
                                label: market.label.clone(),
                                icao: market.icao.clone(),
                                token_id: held_token,
                                // PR 3.x adjusts when neg-risk weather markets
                                // land — none today.
                                neg_risk: false,
                                side_held: p.side,
                                size: p.size,
                                observed_at: s.latest_metar.as_ref().map(|o| o.observed_at),
                                feed_fresh: s.feed_fresh,
                                triggered_at: Utc::now(),
                            };
                            if let Err(e) = risk_tx.try_send(event) {
                                tracing::warn!(
                                    "risk channel rejected HardKill for {}: {} (re-emitted next tick)",
                                    market.condition_id,
                                    e
                                );
                            }
                        }
                    }

                    let held_bucket_label = market.buckets.get(p.bucket_index).map(|b| b.label());
                    snapshot.markets.push(WatchedMarketSnapshot {
                        condition_id: market.condition_id.clone(),
                        label: market.label.clone(),
                        icao: market.icao.clone(),
                        position: Some(p.clone()),
                        held_bucket_label,
                        observed_max_c: s.observed_max_c,
                        latest_metar_at: s.latest_metar.as_ref().map(|o| o.observed_at),
                        latest_metar_raw: s.latest_metar.as_ref().map(|o| o.raw.clone()),
                        forecast_high_c: s.forecast_high_c,
                        status,
                        feed_fresh: s.feed_fresh,
                        last_polled_at: s.last_polled_at.unwrap_or_else(Utc::now),
                    });
                }
            }
            if snapshot_tx.send(snapshot).is_err() {
                break;
            }
        }
        tracing::debug!("classification loop exiting");
    });

    snapshot_rx
}

/// Find every position the user holds (if any) in this configured market by
/// matching `token_id` against the bucket ladder. A single (icao, date) market
/// group spans the full bucket ladder, so the user may hold several buckets at
/// once (e.g. 27°C and 28°C for the same city) — each is returned as its own
/// `WatchedPosition`. The `outcome` field ("Yes"/"No"/"Yes (24°)" etc.) tells
/// us which side they're on.
fn join_positions(
    market: &crate::observer::config::MarketConfig,
    positions: &[crate::types::Position],
) -> Vec<WatchedPosition> {
    let mut held = Vec::new();
    for pos in positions {
        for (idx, bucket) in market.buckets.iter().enumerate() {
            if let Some(side) = bucket.side_of(&pos.token_id) {
                held.push(WatchedPosition {
                    side,
                    bucket_index: idx,
                    size: pos.size,
                    avg_entry: pos.avg_price,
                });
            }
        }
    }
    held
}

// Suppress the "unused" warning for `bucket_index_of` until a future bot
// reuses the helper directly from this module.
#[allow(dead_code)]
fn _anchor_bucket_index_of() {
    let _ = bucket_index_of as fn(i32, &[crate::observer::state::Bucket]) -> Option<usize>;
}

/// Minutes remaining until `00:00` local at `tz`. Used by the SoftAdverse
/// reachability heuristics (PR 1 signal engine).
fn minutes_left_in_local_day(tz_name: &str) -> i64 {
    let tz: chrono_tz::Tz = match tz_name.parse() {
        Ok(tz) => tz,
        Err(_) => return 720, // default: half a day, harmless fallback
    };
    let now_local = Utc::now().with_timezone(&tz);
    let next_day = now_local
        .date_naive()
        .succ_opt()
        .unwrap_or(now_local.date_naive());
    let midnight = chrono::TimeZone::from_local_datetime(
        &tz,
        &next_day.and_hms_opt(0, 0, 0).unwrap_or_default(),
    )
    .single();
    match midnight {
        Some(m) => (m - now_local).num_minutes(),
        None => 720,
    }
}

/// Build a configured-but-empty ObserverSnapshot, for the TUI to render
/// before the runtime has produced its first real snapshot.
pub fn initial_snapshot(config: &ObserverConfig) -> ObserverSnapshot {
    ObserverSnapshot {
        markets: config
            .markets
            .iter()
            .map(|m| WatchedMarketSnapshot {
                condition_id: m.condition_id.clone(),
                label: m.label.clone(),
                icao: m.icao.clone(),
                position: None,
                held_bucket_label: None,
                observed_max_c: None,
                latest_metar_at: None,
                latest_metar_raw: None,
                forecast_high_c: None,
                status: PositionStatus::Safe,
                feed_fresh: false,
                last_polled_at: Utc::now(),
            })
            .collect(),
        disarmed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observer::config::MarketConfig;
    use crate::observer::state::{Bucket, PositionSide};
    use crate::types::Position;

    fn bucket(deg: i32, yes: &str, no: &str) -> Bucket {
        Bucket {
            yes_token_id: yes.into(),
            no_token_id: Some(no.into()),
            lower: Some(deg),
            upper: Some(deg),
        }
    }

    fn market_with_buckets(buckets: Vec<Bucket>) -> MarketConfig {
        MarketConfig {
            condition_id: "ZSPD-2026-06-02".into(),
            label: "Shanghai".into(),
            icao: "ZSPD".into(),
            latitude: 0.0,
            longitude: 0.0,
            timezone: "Asia/Shanghai".into(),
            buckets,
        }
    }

    fn held(token_id: &str, size: f64) -> Position {
        Position {
            market_id: String::new(),
            market_question: String::new(),
            outcome: "Yes".into(),
            token_id: token_id.into(),
            size,
            avg_price: 0.5,
            current_price: 0.5,
            realized_pnl: 0.0,
            unrealized_pnl: 0.0,
            end_date: None,
            neg_risk: false,
            market_closed: false,
            won: None,
            redeemable: false,
            protocol_v2: false,
        }
    }

    #[test]
    fn join_positions_returns_every_held_bucket_in_group() {
        // User holds YES on both the 27°C and 28°C buckets of the same
        // (icao, date) group — the original first-match join dropped one.
        let market = market_with_buckets(vec![
            bucket(27, "yes27", "no27"),
            bucket(28, "yes28", "no28"),
            bucket(29, "yes29", "no29"),
        ]);
        let positions = vec![held("yes27", 5.0), held("yes28", 7.0)];

        let held = join_positions(&market, &positions);

        assert_eq!(held.len(), 2);
        assert_eq!(held[0].bucket_index, 0);
        assert_eq!(held[0].side, PositionSide::Yes);
        assert!((held[0].size - 5.0).abs() < 1e-9);
        assert_eq!(held[1].bucket_index, 1);
        assert!((held[1].size - 7.0).abs() < 1e-9);
    }

    #[test]
    fn join_positions_empty_when_no_bucket_held() {
        let market = market_with_buckets(vec![bucket(27, "yes27", "no27")]);
        let positions = vec![held("some-other-token", 5.0)];
        assert!(join_positions(&market, &positions).is_empty());
    }

    #[test]
    fn join_positions_matches_no_side() {
        let market = market_with_buckets(vec![bucket(27, "yes27", "no27")]);
        let positions = vec![held("no27", 5.0)];
        let held = join_positions(&market, &positions);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].side, PositionSide::No);
    }
}
