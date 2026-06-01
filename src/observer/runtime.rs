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
use crate::observer::audit::{classification_record, guard_rejected_record, AuditLog};
use crate::observer::config::ObserverConfig;
use crate::observer::executor::{spawn_executor, ExitStateMap, RiskEvent};
use crate::observer::metar::{fetch_observations, MetarObservation};
use crate::observer::persist::{load_exit_states, replay_observed_max_guarded};
use crate::observer::signal::{classify, PositionStatus};
use crate::observer::state::{
    bucket_index_of, ObserverSnapshot, WatchedMarketSnapshot, WatchedPosition,
};

const POLL_INTERVAL: Duration = Duration::from_secs(60);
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

    // RiskEvent channel: classifier → executor.
    let (risk_tx, risk_rx) = mpsc::unbounded_channel::<RiskEvent>();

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
            let mut ticker = tokio::time::interval(POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = ticker.tick() => {}
                }

                let now = Utc::now();
                let observations = match fetch_observations(&http, &market.icao, now).await {
                    Ok(obs) => obs,
                    Err(e) => {
                        tracing::warn!(icao = %market.icao, "METAR fetch failed: {}", e);
                        let mut s = state.lock().await;
                        s.feed_fresh = false;
                        s.last_polled_at = Some(now);
                        continue;
                    }
                };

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

                let position = join_position(market, positions_snapshot.as_slice());

                let status = match &position {
                    Some(p) => classify(
                        p.side,
                        p.bucket_index,
                        &market.buckets,
                        s.observed_max_c,
                        s.forecast_high_c,
                        minutes_left_in_local_day(&market.timezone),
                    ),
                    None => PositionStatus::Safe,
                };

                if let Some(p) = &position {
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
                        let _ = risk_tx.send(RiskEvent {
                            condition_id: market.condition_id.clone(),
                            label: market.label.clone(),
                            icao: market.icao.clone(),
                            token_id: held_token,
                            // PR 3.x adjusts when neg-risk weather markets land —
                            // none today.
                            neg_risk: false,
                            side_held: p.side,
                            size: p.size,
                            observed_at: s.latest_metar.as_ref().map(|o| o.observed_at),
                            feed_fresh: s.feed_fresh,
                            triggered_at: Utc::now(),
                        });
                    }
                }

                let held_bucket_label = position
                    .as_ref()
                    .and_then(|p| market.buckets.get(p.bucket_index))
                    .map(|b| b.label());
                snapshot.markets.push(WatchedMarketSnapshot {
                    condition_id: market.condition_id.clone(),
                    label: market.label.clone(),
                    icao: market.icao.clone(),
                    position,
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
            if snapshot_tx.send(snapshot).is_err() {
                break;
            }
        }
        tracing::debug!("classification loop exiting");
    });

    snapshot_rx
}

/// Find the user's held position (if any) in this configured market by
/// matching `token_id` against the bucket ladder. The `outcome` field
/// ("Yes"/"No"/"Yes (24°)" etc.) tells us which side they're on.
fn join_position(
    market: &crate::observer::config::MarketConfig,
    positions: &[crate::types::Position],
) -> Option<WatchedPosition> {
    for pos in positions {
        for (idx, bucket) in market.buckets.iter().enumerate() {
            if let Some(side) = bucket.side_of(&pos.token_id) {
                return Some(WatchedPosition {
                    side,
                    bucket_index: idx,
                    size: pos.size,
                    avg_entry: pos.avg_price,
                });
            }
        }
    }
    None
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
