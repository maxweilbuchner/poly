//! Weather-bot runtime: discovers every open temperature ladder, polls METAR
//! per airport, classifies locks, and publishes a `WeatherBotSnapshot` over a
//! `watch` channel for the TUI.
//!
//! Unlike the observer (whose watched markets are a fixed hand-written config),
//! the weather bot's watched set is *dynamic* — re-discovered from the live
//! markets list every cycle. A supervisor spawns one METAR poller per distinct
//! airport ICAO and cancels pollers whose airport leaves the watched set, so
//! many brackets sharing one airport poll NOAA once, and a stalled fetch for
//! one city never delays another.
//!
//! Prices: the classifier fetches the *live CLOB best ask* only for brackets it
//! has already judged locked (a handful at a time) — the gamma midpoint on the
//! markets snapshot bifurcates to 0.00/1.00 and almost never lands in the
//! actionable band, so flagging on it produced no signals. Non-locked rows stay
//! off the CLOB entirely, and the executor re-fetches the book once more at the
//! submit chokepoint.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Timelike, Utc};
use chrono_tz::Tz;
use tokio::sync::{mpsc, watch, Mutex};

use crate::client::PolyClient;
use crate::execution::EVENT_CHANNEL_CAPACITY;
use crate::observer::metar::{fetch_observations, MetarObservation};
use crate::observer::persist::replay_observed_max_guarded;
use crate::observer::state::{bucket_index_of, Bucket};
use crate::types::Market;
use crate::weatherbot::alert::{Alert, Alerter};
use crate::weatherbot::audit::AuditLog;
use crate::weatherbot::config::WeatherBotConfig;
use crate::weatherbot::discover::{discover_open_temp_markets, WeatherBotMarket};
use crate::weatherbot::executor::{spawn_entry_executor, EntryEvent, EntryStateMap, PaperLedger};
use crate::weatherbot::persist::{
    load_entry_states, load_paper_ledger, paper_tally, replay_observed_min_guarded,
    save_paper_ledger,
};
use crate::weatherbot::signal::{detect_lock, entry_signal, EntryContext, LockState};
use crate::weatherbot::state::{
    bracket_label, EntrySignal, EntryState, LadderBucket, TempMetric, WatchedEntryMarket,
    WeatherBotSnapshot,
};

const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(60);
const CLASSIFIER_INTERVAL: Duration = Duration::from_secs(10);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// Refresh the forecast at most this often (Open-Meteo updates ~hourly).
const FORECAST_REFRESH_SECS: i64 = 15 * 60;
/// Local hour after which a resolution day's extreme is treated as final, so a
/// shadow paper trade can be settled against the day's realized winner.
const PAPER_RESOLVE_HOUR: u32 = 23;

/// Per-airport mutable state. One ICAO can back both a Highest and a Lowest
/// market, so we track both extremes and both forecast anchors.
#[derive(Debug, Default)]
struct IcaoState {
    observed_max_c: Option<i32>,
    observed_min_c: Option<i32>,
    latest_metar: Option<MetarObservation>,
    last_polled_at: Option<DateTime<Utc>>,
    feed_fresh: bool,
    forecast_high_c: Option<f64>,
    forecast_low_c: Option<f64>,
}

type IcaoStates = Arc<Mutex<HashMap<String, Arc<Mutex<IcaoState>>>>>;
type Discovered = Arc<Mutex<Vec<WeatherBotMarket>>>;

/// Spawn the weather-bot runtime. `markets` is the live markets list, refreshed
/// by the caller (the TUI market loop) so discovery and YES asks stay current.
/// `alert_tx` receives live-signal / kill-switch alerts; `None` runs headless
/// (the bell and webhook still fire).
#[allow(clippy::too_many_arguments)]
pub fn spawn_weatherbot_runtime(
    client: Arc<PolyClient>,
    config: Arc<WeatherBotConfig>,
    audit: Arc<AuditLog>,
    markets: Arc<Mutex<Vec<Market>>>,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    alert_tx: Option<tokio::sync::mpsc::UnboundedSender<Alert>>,
    cancel: tokio_util::sync::CancellationToken,
) -> watch::Receiver<WeatherBotSnapshot> {
    let (snapshot_tx, snapshot_rx) = watch::channel(WeatherBotSnapshot {
        disarmed: disarmed.load(std::sync::atomic::Ordering::Relaxed),
        entry_window: entry_window(&config),
        ..WeatherBotSnapshot::default()
    });

    let entry_states: EntryStateMap = Arc::new(Mutex::new(load_entry_states()));
    let paper_ledger: PaperLedger = Arc::new(Mutex::new(load_paper_ledger()));
    let icao_states: IcaoStates = Arc::new(Mutex::new(HashMap::new()));
    let discovered: Discovered = Arc::new(Mutex::new(Vec::new()));

    // EntryEvent channel: classifier → executor. Bounded so a stalled executor
    // shows up as a warning instead of silent unbounded queue growth. Dropping
    // is safe: entry state is only marked pending once the executor picks an
    // event up, so the classifier re-emits on its next poll.
    let (event_tx, event_rx) = mpsc::channel::<EntryEvent>(EVENT_CHANNEL_CAPACITY);

    spawn_entry_executor(
        Arc::clone(&client),
        Arc::clone(&audit),
        config.execution.clone(),
        Arc::clone(&entry_states),
        Arc::clone(&paper_ledger),
        Arc::clone(&disarmed),
        Arc::new(Alerter::new(alert_tx)),
        event_rx,
        cancel.clone(),
    );

    let http = Arc::new(
        reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .expect("reqwest client build"),
    );
    let staleness = config.execution.metar_staleness_secs;
    let max_icaos = config.execution.max_watched_icaos;

    // Supervisor: discover + manage per-airport pollers.
    spawn_supervisor(
        Arc::clone(&markets),
        Arc::clone(&discovered),
        Arc::clone(&icao_states),
        Arc::clone(&http),
        staleness,
        max_icaos,
        cancel.clone(),
    );

    // Classifier: lock detection, signal emission, snapshot publishing.
    spawn_classifier(
        Arc::clone(&client),
        Arc::clone(&markets),
        Arc::clone(&discovered),
        Arc::clone(&icao_states),
        Arc::clone(&entry_states),
        Arc::clone(&paper_ledger),
        Arc::clone(&config),
        Arc::clone(&disarmed),
        event_tx,
        snapshot_tx,
        cancel,
    );

    snapshot_rx
}

#[allow(clippy::too_many_arguments)]
fn spawn_supervisor(
    markets: Arc<Mutex<Vec<Market>>>,
    discovered: Discovered,
    icao_states: IcaoStates,
    http: Arc<reqwest::Client>,
    staleness: u64,
    max_icaos: usize,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let mut pollers: HashMap<String, tokio_util::sync::CancellationToken> = HashMap::new();
        let mut ticker = tokio::time::interval(SUPERVISOR_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }

            let mkts = markets.lock().await.clone();
            let found = discover_open_temp_markets(&mkts);

            // Distinct watched airports, capped for NOAA politeness. Iterate in
            // discovery order so the cap is deterministic across cycles.
            let mut want: HashMap<String, Tz> = HashMap::new();
            for m in &found {
                if want.contains_key(&m.icao) {
                    continue;
                }
                if want.len() >= max_icaos {
                    break;
                }
                want.insert(m.icao.clone(), m.tz);
            }

            // Spawn pollers for newly-watched airports.
            for (icao, tz) in &want {
                if pollers.contains_key(icao) {
                    continue;
                }
                let state = Arc::new(Mutex::new(IcaoState::default()));
                icao_states
                    .lock()
                    .await
                    .insert(icao.clone(), Arc::clone(&state));
                let child = cancel.child_token();
                spawn_poller(
                    Arc::clone(&http),
                    icao.clone(),
                    *tz,
                    state,
                    staleness,
                    child.clone(),
                );
                pollers.insert(icao.clone(), child);
            }

            // Cancel pollers whose airport left the watched set.
            let stale: Vec<String> = pollers
                .keys()
                .filter(|k| !want.contains_key(*k))
                .cloned()
                .collect();
            for icao in stale {
                if let Some(tok) = pollers.remove(&icao) {
                    tok.cancel();
                }
                icao_states.lock().await.remove(&icao);
            }

            *discovered.lock().await = found;
        }
        tracing::debug!("weatherbot supervisor exiting");
    });
}

fn spawn_poller(
    http: Arc<reqwest::Client>,
    icao: String,
    tz: Tz,
    state: Arc<Mutex<IcaoState>>,
    staleness: u64,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let airport = crate::weather::lookup_airport(&icao);
        let mut last_forecast_at: Option<DateTime<Utc>> = None;
        // Adaptive cadence: fast around the station's learned report minutes
        // (where a fresh METAR converts latency into edge), slow in the dead
        // stretch of the hour. First fetch is immediate.
        let mut delay = Duration::ZERO;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(delay) => {}
            }
            let now = Utc::now();
            let today_local = now.with_timezone(&tz).date_naive();

            // Forecast refresh on the first pass and every ~15 min thereafter.
            let forecast_due =
                last_forecast_at.is_none_or(|at| (now - at).num_seconds() >= FORECAST_REFRESH_SECS);
            if forecast_due {
                if let Some(ap) = airport {
                    match crate::forecast::fetch_forecast(&http, ap, today_local).await {
                        Ok(f) => {
                            last_forecast_at = Some(now);
                            let mut s = state.lock().await;
                            s.forecast_high_c = Some(f.high_anchor);
                            s.forecast_low_c = Some(f.low_anchor);
                        }
                        Err(e) => {
                            tracing::warn!(icao = %icao, "forecast fetch failed: {}", e);
                        }
                    }
                }
            }

            let observations = match fetch_observations(&http, &icao, now).await {
                Ok(obs) => obs,
                Err(e) => {
                    tracing::warn!(icao = %icao, "METAR fetch failed: {}", e);
                    let mut s = state.lock().await;
                    s.feed_fresh = false;
                    s.last_polled_at = Some(now);
                    delay = crate::observer::metar::METAR_POLL_BASE;
                    continue;
                }
            };
            delay = crate::observer::metar::metar_poll_delay(
                Utc::now().minute(),
                &crate::observer::metar::report_minutes(&observations),
            );

            let (fh, fl) = {
                let s = state.lock().await;
                (s.forecast_high_c, s.forecast_low_c)
            };
            let (observed_max, _) = replay_observed_max_guarded(&observations, tz, today_local, fh);
            let (observed_min, _) = replay_observed_min_guarded(&observations, tz, today_local, fl);
            let latest = observations.first().cloned();
            let feed_fresh = latest
                .as_ref()
                .is_some_and(|o| (now - o.observed_at).num_seconds() < staleness as i64);

            let mut s = state.lock().await;
            s.observed_max_c = observed_max;
            s.observed_min_c = observed_min;
            s.latest_metar = latest;
            s.last_polled_at = Some(now);
            s.feed_fresh = feed_fresh;
        }
        tracing::debug!(icao = %icao, "weatherbot poller exiting");
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_classifier(
    client: Arc<PolyClient>,
    markets: Arc<Mutex<Vec<Market>>>,
    discovered: Discovered,
    icao_states: IcaoStates,
    entry_states: EntryStateMap,
    paper_ledger: PaperLedger,
    config: Arc<WeatherBotConfig>,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    event_tx: mpsc::Sender<EntryEvent>,
    snapshot_tx: watch::Sender<WeatherBotSnapshot>,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        // Per-group memory of the last METAR timestamp we published, to flag a
        // newly-arrived poll with a dot the user clears by viewing the tab.
        let mut last_published_obs: HashMap<String, DateTime<Utc>> = HashMap::new();
        // Signals fire on the *paper* band; the executor applies the tighter
        // live floor (plus window/fee/kill-switch gates) to real orders only.
        let band = (
            config.execution.paper_floor_price,
            config.execution.ceiling_price,
        );
        let mut ticker = tokio::time::interval(CLASSIFIER_INTERVAL);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }

            let found = discovered.lock().await.clone();
            let asks = ask_map(&markets.lock().await);
            let states_map = icao_states.lock().await.clone();
            let now = Utc::now();

            let mut rows: Vec<WatchedEntryMarket> = Vec::new();
            for wm in &found {
                let Some(state_arc) = states_map.get(&wm.icao) else {
                    rows.push(empty_row(wm, &asks));
                    continue;
                };
                let today_local = now.with_timezone(&wm.tz).date_naive();
                let local_hour = now.with_timezone(&wm.tz).hour();

                // Snapshot the per-airport state, then drop the lock before any
                // network await (live book fetch below) to avoid holding it.
                let (observed_c, forecast_c, feed_fresh, latest_metar) = {
                    let s = state_arc.lock().await;
                    let observed = match wm.metric {
                        TempMetric::Highest => s.observed_max_c,
                        TempMetric::Lowest => s.observed_min_c,
                    };
                    let forecast = match wm.metric {
                        TempMetric::Highest => s.forecast_high_c,
                        TempMetric::Lowest => s.forecast_low_c,
                    };
                    (observed, forecast, s.feed_fresh, s.latest_metar.clone())
                };

                // METAR is °C; convert the observed extreme, forecast anchor and
                // safety margin into the market's native unit so the ladder
                // comparison is unit-consistent (most cities °C, US cities °F).
                let observed = observed_c.map(|c| wm.unit.celsius_to_native(c));
                let forecast = forecast_c.map(|f| wm.unit.celsius_f_to_native(f));
                let margin = wm.unit.margin_from_celsius(config.execution.margin_c);
                let window_end = match wm.metric {
                    TempMetric::Highest => config.execution.peak_heat_end_hour,
                    TempMetric::Lowest => config.execution.dawn_end_hour,
                };
                let buckets: Vec<Bucket> = wm.brackets.iter().map(|b| b.bucket.clone()).collect();

                // Locks are only meaningful on the market's own resolution day;
                // the banked extreme is "today" at this airport, so a market
                // resolving on another date can't be evaluated against it.
                let lock = if wm.date == today_local {
                    detect_lock(
                        wm.metric, observed, &buckets, local_hour, window_end, margin, forecast,
                    )
                } else {
                    LockState::NotLocked {
                        reason: "not resolution day",
                    }
                };

                // The ladder panel wants every bracket priced, not just the
                // winner: seeing where the money actually sits is the point.
                let mut ladder = ladder_of(wm, &asks);
                let observed_index = observed.and_then(|o| bucket_index_of(o, &buckets));
                let headroom_deg = match &lock {
                    LockState::Locked { headroom_deg, .. } => *headroom_deg,
                    LockState::NotLocked { .. } => None,
                };

                let hours_to_resolution = wm
                    .end_date
                    .map(|end| (end - now).num_seconds() as f64 / 3600.0);

                let mut winning_label = None;
                let mut win_token: Option<String> = None;
                let mut price = None;
                let mut edge = None;
                let mut signal: Option<EntrySignal> = None;

                if let LockState::Locked { winning_index, .. } = &lock {
                    if let Some(wb) = wm.brackets.get(*winning_index) {
                        let label = bracket_label(&wb.bucket, wm.unit);
                        let token = wb.bucket.yes_token_id.clone();
                        // Flag on the *live* CLOB best ask — the gamma midpoint
                        // on the markets snapshot bifurcates to 0.00/1.00 and
                        // rarely lands in the actionable band. Only locked
                        // candidates hit the book, so the load stays tiny. Fall
                        // back to the gamma ask (display only) if the fetch fails.
                        let live_ask = client
                            .get_order_book(&token)
                            .await
                            .ok()
                            .and_then(|b| b.asks.first().map(|l| l.price))
                            .filter(|p| *p > 0.0);
                        let ask = live_ask.or_else(|| asks.get(token.as_str()).copied());
                        winning_label = Some(label.clone());
                        win_token = Some(token.clone());
                        price = ask;
                        // Prefer the live book ask over the gamma snapshot for
                        // the winner, so the panel and the table agree.
                        if let Some(b) = ladder.get_mut(*winning_index) {
                            b.price = ask;
                        }
                        edge = ask.map(|a| 1.0 - a);
                        // Only flag on a live book ask; a stale gamma fallback is
                        // shown but never auto-fires a buy.
                        if let Some(a) = live_ask {
                            let ctx = EntryContext {
                                group_key: &wm.group_key,
                                bracket_condition_id: &wb.condition_id,
                                token_id: &token,
                                neg_risk: wb.neg_risk,
                                city: &wm.city,
                                icao: &wm.icao,
                                metric: wm.metric,
                                bracket_label: &label,
                                hours_to_resolution,
                            };
                            signal = entry_signal(&lock, a, band, &ctx);
                        }
                    }
                }

                // Fire a buy event when a fresh, unhandled signal exists.
                if let Some(sig) = &signal {
                    let already = entry_states
                        .lock()
                        .await
                        .get(&sig.token_id)
                        .is_some_and(|st| st.is_terminal_or_pending());
                    if !already {
                        let event = EntryEvent {
                            signal: sig.clone(),
                            observed_at: latest_metar.as_ref().map(|o| o.observed_at),
                            feed_fresh,
                            triggered_at: now,
                        };
                        if let Err(e) = event_tx.try_send(event) {
                            tracing::warn!(
                                "entry channel rejected signal for {}: {} (re-emitted next poll)",
                                sig.token_id,
                                e
                            );
                        }
                    }
                }

                // Unseen-poll dot: did a newer METAR land since we last published?
                let latest_at = latest_metar.as_ref().map(|o| o.observed_at);
                let has_unseen_poll = match (latest_at, last_published_obs.get(&wm.group_key)) {
                    (Some(l), Some(p)) => l > *p,
                    (Some(_), None) => true,
                    _ => false,
                };
                if let Some(l) = latest_at {
                    last_published_obs.insert(wm.group_key.clone(), l);
                }

                let entry_state = match &win_token {
                    Some(t) => entry_states
                        .lock()
                        .await
                        .get(t)
                        .cloned()
                        .unwrap_or_default(),
                    None => EntryState::Idle,
                };

                rows.push(WatchedEntryMarket {
                    group_key: wm.group_key.clone(),
                    city: wm.city.clone(),
                    icao: wm.icao.clone(),
                    date: wm.date,
                    metric: wm.metric,
                    observed_extreme_c: observed,
                    winning_bracket_label: winning_label,
                    price,
                    edge_to_one: edge,
                    signal,
                    entry_state,
                    feed_fresh,
                    latest_metar_at: latest_at,
                    has_unseen_poll,
                    ladder,
                    observed_index,
                    headroom_deg,
                    hours_to_resolution,
                });
            }

            resolve_paper_trades(&found, &states_map, &paper_ledger, now).await;
            let tally = {
                let l = paper_ledger.lock().await;
                paper_tally(&l)
            };

            let snapshot = WeatherBotSnapshot {
                rows,
                disarmed: disarmed.load(std::sync::atomic::Ordering::Relaxed),
                paper_realized: tally.realized,
                paper_open_count: tally.open_count,
                paper_win_rate: tally.win_rate,
                entry_window: entry_window(&config),
            };
            if snapshot_tx.send(snapshot).is_err() {
                break;
            }
        }
        tracing::debug!("weatherbot classifier exiting");
    });
}

/// Settle open shadow trades once their resolution day's extreme is final. We
/// recompute the winning bracket from the still-current daily extreme (which is
/// final this late in the day) and mark each trade Won/Lost accordingly.
async fn resolve_paper_trades(
    found: &[WeatherBotMarket],
    states_map: &HashMap<String, Arc<Mutex<IcaoState>>>,
    paper_ledger: &PaperLedger,
    now: DateTime<Utc>,
) {
    // Map each market's winning YES token (if its day is final) to detect wins.
    let mut winners: HashMap<String, Option<String>> = HashMap::new();
    for wm in found {
        let today_local = now.with_timezone(&wm.tz).date_naive();
        let local_hour = now.with_timezone(&wm.tz).hour();
        if wm.date != today_local || local_hour < PAPER_RESOLVE_HOUR {
            continue;
        }
        let Some(state_arc) = states_map.get(&wm.icao) else {
            continue;
        };
        let observed = {
            let s = state_arc.lock().await;
            match wm.metric {
                TempMetric::Highest => s.observed_max_c,
                TempMetric::Lowest => s.observed_min_c,
            }
        };
        let Some(obs) = observed else { continue };
        // Brackets are in the market's native unit; the banked extreme is °C.
        let obs = wm.unit.celsius_to_native(obs);
        let buckets: Vec<Bucket> = wm.brackets.iter().map(|b| b.bucket.clone()).collect();
        let winner = bucket_index_of(obs, &buckets)
            .and_then(|i| wm.brackets.get(i))
            .map(|b| b.bucket.yes_token_id.clone());
        // Record the winner for every token in this market, so trades on losing
        // brackets are resolved Lost rather than left open.
        for b in &wm.brackets {
            winners.insert(b.bucket.yes_token_id.clone(), winner.clone());
        }
    }
    if winners.is_empty() {
        return;
    }

    let mut ledger = paper_ledger.lock().await;
    let mut changed = false;
    for t in ledger.iter_mut() {
        if t.outcome != crate::weatherbot::persist::PaperOutcome::Open {
            continue;
        }
        if let Some(winner) = winners.get(&t.token_id) {
            let won = winner.as_deref() == Some(t.token_id.as_str());
            t.resolve(won);
            changed = true;
        }
    }
    if changed {
        save_paper_ledger(&ledger);
    }
}

/// Build a `token_id → best YES ask` map from the live markets snapshot.
fn ask_map(markets: &[Market]) -> HashMap<String, f64> {
    let mut map = HashMap::new();
    for m in markets {
        for o in &m.outcomes {
            if o.ask > 0.0 {
                map.insert(o.token_id.clone(), o.ask);
            }
        }
    }
    map
}

/// The executor's live entry window, as the TUI's countdown strip needs it.
fn entry_window(config: &WeatherBotConfig) -> (f64, f64) {
    (
        config.execution.min_hours_to_resolution,
        config.execution.max_hours_to_resolution,
    )
}

/// Price every bracket of `wm` from the markets snapshot, ascending.
fn ladder_of(wm: &WeatherBotMarket, asks: &HashMap<String, f64>) -> Vec<LadderBucket> {
    wm.brackets
        .iter()
        .map(|b| LadderBucket {
            label: bracket_label(&b.bucket, wm.unit),
            price: asks.get(b.bucket.yes_token_id.as_str()).copied(),
        })
        .collect()
}

fn empty_row(wm: &WeatherBotMarket, asks: &HashMap<String, f64>) -> WatchedEntryMarket {
    WatchedEntryMarket {
        group_key: wm.group_key.clone(),
        city: wm.city.clone(),
        icao: wm.icao.clone(),
        date: wm.date,
        metric: wm.metric,
        observed_extreme_c: None,
        winning_bracket_label: None,
        price: None,
        edge_to_one: None,
        signal: None,
        entry_state: EntryState::Idle,
        feed_fresh: false,
        latest_metar_at: None,
        has_unseen_poll: false,
        ladder: ladder_of(wm, asks),
        observed_index: None,
        headroom_deg: None,
        hours_to_resolution: None,
    }
}

/// A configured-but-empty snapshot for the TUI to render before the first
/// real classifier pass. Carries the arm state and the configured entry window;
/// rows fill in once discovery + polling produce data.
pub fn initial_snapshot(disarmed: bool, config: &WeatherBotConfig) -> WeatherBotSnapshot {
    WeatherBotSnapshot {
        disarmed,
        entry_window: entry_window(config),
        ..WeatherBotSnapshot::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Outcome;

    fn outcome(name: &str, tid: &str, ask: f64) -> Outcome {
        Outcome {
            name: name.into(),
            token_id: tid.into(),
            price: 0.0,
            bid: 0.0,
            ask,
            bid_depth: 0.0,
            ask_depth: 0.0,
        }
    }

    fn market(cond: &str, outcomes: Vec<Outcome>) -> Market {
        Market {
            condition_id: cond.into(),
            question: String::new(),
            description: None,
            slug: String::new(),
            group_slug: String::new(),
            status: crate::types::MarketStatus::Active,
            end_date: None,
            volume: 0.0,
            liquidity: 0.0,
            outcomes,
            category: None,
            tags: Vec::new(),
            neg_risk: false,
        }
    }

    #[test]
    fn ask_map_indexes_positive_asks_by_token() {
        let mkts = vec![
            market(
                "0xa",
                vec![outcome("Yes", "y1", 0.92), outcome("No", "n1", 0.08)],
            ),
            // Zero ask is skipped (no liquidity / unpriced).
            market("0xb", vec![outcome("Yes", "y2", 0.0)]),
        ];
        let map = ask_map(&mkts);
        assert_eq!(map.get("y1"), Some(&0.92));
        assert_eq!(map.get("n1"), Some(&0.08));
        assert!(!map.contains_key("y2"));
    }

    #[test]
    fn initial_snapshot_carries_disarmed_and_the_entry_window() {
        let cfg = WeatherBotConfig::default();
        assert!(initial_snapshot(true, &cfg).disarmed);
        assert!(!initial_snapshot(false, &cfg).disarmed);
        assert!(initial_snapshot(true, &cfg).rows.is_empty());
        // The strip counts down against the same window the executor gates on.
        assert_eq!(
            initial_snapshot(true, &cfg).entry_window,
            entry_window(&cfg)
        );
    }
}
