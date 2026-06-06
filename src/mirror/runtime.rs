//! Mirror-bot runtime: polls one leader wallet's fills, nets them over a rolling
//! window per bracket, cross-checks a single city's realized METAR extreme, and
//! emits copy `MirrorEvent`s to the executor while publishing a `MirrorSnapshot`
//! over a `watch` channel for the TUI.
//!
//! Three tasks: (1) the executor (buys + sells); (2) **one** METAR poller for
//! the single configured ICAO — no supervisor, since we mirror exactly one city;
//! (3) the activity+classifier loop that drives everything else.
//!
//! The leader's net-over-window position is the primary anti-manipulation
//! defense: a fast buy-then-dump nets ≈0 and never fires. The `LeaderBook` is
//! rebuilt from the live feed each poll (ingest is idempotent by tx-hash), so the
//! window stays correct across restarts; the persisted seen-set only suppresses
//! duplicate `LeaderFillSeen` audit spam, while the idempotent position state
//! (`mirror_entries.json`) is what actually prevents double-acting.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Timelike, Utc};
use chrono_tz::Tz;
use tokio::sync::{mpsc, watch, Mutex};

use crate::client::PolyClient;
use crate::mirror::audit::{record, AuditKind, AuditLog};
use crate::mirror::config::MirrorConfig;
use crate::mirror::discover::discover_city_ladders;
use crate::mirror::executor::{spawn_mirror_executor, MirrorEvent, MirrorStateMap, PaperLedger};
use crate::mirror::persist::{
    load_entry_states, load_paper_ledger, load_seen, paper_tally, prune_seen, save_paper_ledger,
    save_seen, PaperOutcome,
};
use crate::mirror::signal::{evaluate_buy, evaluate_sell, LeaderBook, LeaderFill, MirrorContext};
use crate::mirror::state::{MirrorPositionState, MirrorSignal, MirrorSnapshot, WatchedMirrorRow};
use crate::mirror::TempMetric;
use crate::observer::metar::{fetch_observations, MetarObservation};
use crate::observer::persist::replay_observed_max_guarded;
use crate::observer::state::{bucket_index_of, Bucket};
use crate::types::Market;
use crate::weatherbot::discover::WeatherBotMarket;
use crate::weatherbot::persist::replay_observed_min_guarded;

const METAR_POLL_INTERVAL: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const FORECAST_EVERY_N_TICKS: u32 = 15;
/// Local hour after which a resolution day's extreme is treated as final, so a
/// shadow paper trade can be settled against the day's realized winner.
const PAPER_RESOLVE_HOUR: u32 = 23;
/// How long a leader tx-hash stays remembered before age-pruning.
const SEEN_MAX_AGE_HOURS: i64 = 36;

/// Mutable state for the one mirrored airport.
#[derive(Debug, Default)]
struct IcaoState {
    observed_max_c: Option<i32>,
    observed_min_c: Option<i32>,
    latest_metar: Option<MetarObservation>,
    feed_fresh: bool,
    forecast_high_c: Option<f64>,
    forecast_low_c: Option<f64>,
}

type SharedIcao = Arc<Mutex<IcaoState>>;
type SharedBook = Arc<Mutex<LeaderBook>>;
type SharedSeen = Arc<Mutex<HashMap<String, DateTime<Utc>>>>;

/// Spawn the mirror runtime. `markets` is the live markets list (refreshed by the
/// TUI market loop) used to discover the city's open ladders. `our_address` is
/// the wallet we trade from. Returns the snapshot receiver for the TUI tab.
#[allow(clippy::too_many_arguments)]
pub fn spawn_mirror_runtime(
    client: Arc<PolyClient>,
    config: Arc<MirrorConfig>,
    audit: Arc<AuditLog>,
    markets: Arc<Mutex<Vec<Market>>>,
    our_address: String,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    cancel: tokio_util::sync::CancellationToken,
) -> watch::Receiver<MirrorSnapshot> {
    let (snapshot_tx, snapshot_rx) = watch::channel(MirrorSnapshot {
        disarmed: disarmed.load(std::sync::atomic::Ordering::Relaxed),
        deployed_cap_usd: config.execution.deployed_cap_usd,
        ..MirrorSnapshot::default()
    });

    let states: MirrorStateMap = Arc::new(Mutex::new(load_entry_states()));
    let paper_ledger: PaperLedger = Arc::new(Mutex::new(load_paper_ledger()));
    let leader_book: SharedBook = Arc::new(Mutex::new(LeaderBook::new()));
    let seen: SharedSeen = Arc::new(Mutex::new(load_seen()));
    let icao_state: SharedIcao = Arc::new(Mutex::new(IcaoState::default()));

    let (event_tx, event_rx) = mpsc::unbounded_channel::<MirrorEvent>();

    spawn_mirror_executor(
        Arc::clone(&client),
        Arc::clone(&audit),
        config.execution.clone(),
        our_address.clone(),
        Arc::clone(&states),
        Arc::clone(&paper_ledger),
        Arc::clone(&disarmed),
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
    let icao = config.execution.icao.clone();
    let tz: Tz = crate::weather::lookup_airport(&icao)
        .and_then(|a| a.tz.parse().ok())
        .unwrap_or(chrono_tz::UTC);

    spawn_poller(
        Arc::clone(&http),
        icao,
        tz,
        Arc::clone(&icao_state),
        staleness,
        cancel.clone(),
    );

    spawn_classifier(
        Arc::clone(&client),
        Arc::clone(&config),
        Arc::clone(&audit),
        Arc::clone(&markets),
        our_address,
        tz,
        Arc::clone(&icao_state),
        Arc::clone(&leader_book),
        Arc::clone(&seen),
        Arc::clone(&states),
        Arc::clone(&paper_ledger),
        Arc::clone(&disarmed),
        event_tx,
        snapshot_tx,
        cancel,
    );

    snapshot_rx
}

fn spawn_poller(
    http: Arc<reqwest::Client>,
    icao: String,
    tz: Tz,
    state: SharedIcao,
    staleness: u64,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let airport = crate::weather::lookup_airport(&icao);
        let mut ticker = tokio::time::interval(METAR_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut tick: u32 = 0;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }
            let now = Utc::now();
            let today_local = now.with_timezone(&tz).date_naive();

            if tick.is_multiple_of(FORECAST_EVERY_N_TICKS) {
                if let Some(ap) = airport {
                    match crate::forecast::fetch_forecast(&http, ap, today_local).await {
                        Ok(f) => {
                            let mut s = state.lock().await;
                            s.forecast_high_c = Some(f.high_anchor);
                            s.forecast_low_c = Some(f.low_anchor);
                        }
                        Err(e) => tracing::warn!(icao = %icao, "forecast fetch failed: {}", e),
                    }
                }
            }
            tick = tick.wrapping_add(1);

            let observations = match fetch_observations(&http, &icao, now).await {
                Ok(obs) => obs,
                Err(e) => {
                    tracing::warn!(icao = %icao, "METAR fetch failed: {}", e);
                    let mut s = state.lock().await;
                    s.feed_fresh = false;
                    continue;
                }
            };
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
            s.feed_fresh = feed_fresh;
        }
        tracing::debug!(icao = %icao, "mirror poller exiting");
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_classifier(
    client: Arc<PolyClient>,
    config: Arc<MirrorConfig>,
    audit: Arc<AuditLog>,
    markets: Arc<Mutex<Vec<Market>>>,
    our_address: String,
    tz: Tz,
    icao_state: SharedIcao,
    leader_book: SharedBook,
    seen: SharedSeen,
    states: MirrorStateMap,
    paper_ledger: PaperLedger,
    disarmed: Arc<std::sync::atomic::AtomicBool>,
    event_tx: mpsc::UnboundedSender<MirrorEvent>,
    snapshot_tx: watch::Sender<MirrorSnapshot>,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let exec = &config.execution;
        let window = chrono::Duration::minutes(exec.window_mins);
        // Per-market memory of the last leader fill we published, for the
        // unseen-dot the user clears by viewing the tab.
        let mut last_published_fill: HashMap<String, DateTime<Utc>> = HashMap::new();
        let mut ticker = tokio::time::interval(Duration::from_secs(exec.activity_poll_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }
            let now = Utc::now();

            // ── Pull the leader's recent fills and fold them into the book ──
            let mut last_fill_at: Option<DateTime<Utc>> = None;
            match client
                .get_user_activity(&exec.leader_address, exec.activity_limit)
                .await
            {
                Ok(mut trades) => {
                    // Oldest → newest so window/ingest order is deterministic.
                    trades.sort_by_key(|t| t.timestamp);
                    let mut book = leader_book.lock().await;
                    let mut seen_set = seen.lock().await;
                    for t in &trades {
                        let ts = DateTime::from_timestamp(t.timestamp, 0).unwrap_or(now);
                        last_fill_at = Some(last_fill_at.map_or(ts, |p| p.max(ts)));
                        book.ingest(LeaderFill {
                            tx_hash: t.transaction_hash.clone(),
                            ts,
                            condition_id: t.condition_id.clone(),
                            asset: t.asset.clone(),
                            side: t.side,
                            size: t.size,
                            price: t.price,
                        });
                        if !seen_set.contains_key(&t.transaction_hash) {
                            seen_set.insert(t.transaction_hash.clone(), now);
                            audit.append(&record(
                                AuditKind::LeaderFillSeen,
                                &t.condition_id,
                                &t.title,
                                &exec.icao,
                                serde_json::json!({
                                    "tx": t.transaction_hash, "side": t.side.to_string(),
                                    "size": t.size, "price": t.price, "asset": t.asset,
                                }),
                            ));
                        }
                    }
                    book.prune(now, window);
                    prune_seen(
                        &mut seen_set,
                        now,
                        chrono::Duration::hours(SEEN_MAX_AGE_HOURS),
                    );
                    save_seen(&seen_set);
                }
                Err(e) => tracing::warn!("leader activity fetch failed: {}", e),
            }

            // ── Discover the city's ladders + snapshot METAR/positions ─────
            let found = discover_city_ladders(&markets.lock().await, &exec.icao);
            let (observed_max, observed_min, feed_fresh) = {
                let s = icao_state.lock().await;
                (s.observed_max_c, s.observed_min_c, s.feed_fresh)
            };
            let pos_map = fetch_positions(&client, &our_address).await;

            let book = leader_book.lock().await.clone();
            let mut rows: Vec<WatchedMirrorRow> = Vec::new();
            let mut deployed_usd = 0.0;

            for wm in &found {
                let local_hour = now.with_timezone(&tz).hour();
                let observed_c = match wm.metric {
                    TempMetric::Highest => observed_max,
                    TempMetric::Lowest => observed_min,
                };
                for wb in &wm.brackets {
                    let cid = &wb.condition_id;
                    let token = &wb.bucket.yes_token_id;
                    let net = book.net_shares(cid, token);
                    let last_price = book.last_price(cid, token);
                    let touched = last_price.is_some() || net.abs() > f64::EPSILON;

                    let our_state = states.lock().await.get(cid).cloned().unwrap_or_default();
                    let our_holding = pos_map
                        .get(token)
                        .map(|(size, _)| *size)
                        .or(match &our_state {
                            MirrorPositionState::Bought { filled_size } => Some(*filled_size),
                            _ => None,
                        })
                        .unwrap_or(0.0);
                    if let Some((size, avg)) = pos_map.get(token) {
                        if our_state.blocks_new_buy() {
                            deployed_usd += size * avg;
                        }
                    }

                    // Only surface markets the leader has touched or we hold.
                    if !touched && matches!(our_state, MirrorPositionState::Idle) {
                        continue;
                    }

                    let ctx = MirrorContext {
                        condition_id: cid,
                        token_id: token,
                        neg_risk: wb.neg_risk,
                        bracket_label: &crate::mirror::bracket_label(&wb.bucket, wm.unit),
                        bracket: &wb.bucket,
                        metric: wm.metric,
                        unit: wm.unit,
                        peak_heat_end_hour: exec.peak_heat_end_hour,
                        dawn_end_hour: exec.dawn_end_hour,
                        margin_c: exec.margin_c,
                        local_hour,
                    };

                    // Evaluate buy then sell; at most one fires per bracket.
                    let mut last_signal = None;
                    let buy = evaluate_buy(
                        &ctx,
                        &book,
                        observed_c,
                        exec.net_shares_threshold,
                        our_state.blocks_new_buy(),
                    );
                    if let Some(sig) = buy {
                        emit(
                            &event_tx,
                            &sig,
                            wm,
                            observed_c,
                            &icao_state,
                            feed_fresh,
                            now,
                        )
                        .await;
                        last_signal = Some(sig);
                    } else if our_state.is_held() {
                        if let Some(sig) = evaluate_sell(&ctx, &book, our_holding) {
                            emit(
                                &event_tx,
                                &sig,
                                wm,
                                observed_c,
                                &icao_state,
                                feed_fresh,
                                now,
                            )
                            .await;
                            last_signal = Some(sig);
                        }
                    }

                    let has_unseen_fill =
                        match (last_price.and(last_fill_at), last_published_fill.get(cid)) {
                            (Some(l), Some(p)) => l > *p,
                            (Some(_), None) => true,
                            _ => false,
                        };
                    if touched {
                        if let Some(l) = last_fill_at {
                            last_published_fill.insert(cid.clone(), l);
                        }
                    }

                    rows.push(WatchedMirrorRow {
                        condition_id: cid.clone(),
                        bracket_label: crate::mirror::bracket_label(&wb.bucket, wm.unit),
                        leader_net_shares: net,
                        leader_last_price: last_price,
                        observed_extreme_c: observed_c,
                        our_state,
                        our_holding,
                        last_signal,
                        feed_fresh,
                        has_unseen_fill,
                    });
                }
            }

            resolve_paper_trades(&found, observed_max, observed_min, tz, &paper_ledger, now).await;
            let tally = {
                let l = paper_ledger.lock().await;
                paper_tally(&l)
            };

            let snapshot = MirrorSnapshot {
                rows,
                disarmed: disarmed.load(std::sync::atomic::Ordering::Relaxed),
                deployed_usd,
                deployed_cap_usd: exec.deployed_cap_usd,
                paper_realized: tally.realized,
                paper_open_count: tally.open_count,
                paper_win_rate: tally.win_rate,
                breaker_tripped: disarmed.load(std::sync::atomic::Ordering::Relaxed)
                    && tally.win_rate.is_some_and(|wr| wr < exec.breaker_win_rate),
                last_fill_at,
            };
            if snapshot_tx.send(snapshot).is_err() {
                break;
            }
        }
        tracing::debug!("mirror classifier exiting");
    });
}

/// Send a `MirrorEvent` carrying the signal plus city/icao/metric context.
#[allow(clippy::too_many_arguments)]
async fn emit(
    event_tx: &mpsc::UnboundedSender<MirrorEvent>,
    sig: &MirrorSignal,
    wm: &WeatherBotMarket,
    _observed_c: Option<i32>,
    icao_state: &SharedIcao,
    feed_fresh: bool,
    now: DateTime<Utc>,
) {
    let observed_at = icao_state
        .lock()
        .await
        .latest_metar
        .as_ref()
        .map(|o| o.observed_at);
    let _ = event_tx.send(MirrorEvent {
        signal: sig.clone(),
        icao: wm.icao.clone(),
        city: wm.city.clone(),
        metric: wm.metric,
        observed_at,
        feed_fresh,
        triggered_at: now,
    });
}

/// Best-effort `token_id → (size, avg_price)` for our own wallet.
async fn fetch_positions(client: &PolyClient, our_address: &str) -> HashMap<String, (f64, f64)> {
    match client.get_positions_for_address(our_address).await {
        Ok(positions) => positions
            .into_iter()
            .map(|p| (p.token_id, (p.size, p.avg_price)))
            .collect(),
        Err(e) => {
            tracing::warn!("mirror positions fetch failed: {}", e);
            HashMap::new()
        }
    }
}

/// Settle open shadow trades once their resolution day's extreme is final.
async fn resolve_paper_trades(
    found: &[WeatherBotMarket],
    observed_max: Option<i32>,
    observed_min: Option<i32>,
    tz: Tz,
    paper_ledger: &PaperLedger,
    now: DateTime<Utc>,
) {
    let mut winners: HashMap<String, Option<String>> = HashMap::new();
    for wm in found {
        let today_local = now.with_timezone(&tz).date_naive();
        let local_hour = now.with_timezone(&tz).hour();
        if wm.date != today_local || local_hour < PAPER_RESOLVE_HOUR {
            continue;
        }
        let observed = match wm.metric {
            TempMetric::Highest => observed_max,
            TempMetric::Lowest => observed_min,
        };
        let Some(obs) = observed else { continue };
        let obs = wm.unit.celsius_to_native(obs);
        let buckets: Vec<Bucket> = wm.brackets.iter().map(|b| b.bucket.clone()).collect();
        let winner = bucket_index_of(obs, &buckets)
            .and_then(|i| wm.brackets.get(i))
            .map(|b| b.bucket.yes_token_id.clone());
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
        if t.outcome != PaperOutcome::Open {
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

/// A configured-but-empty snapshot for the TUI to render before the first pass.
pub fn initial_snapshot(disarmed: bool, deployed_cap_usd: f64) -> MirrorSnapshot {
    MirrorSnapshot {
        disarmed,
        deployed_cap_usd,
        ..MirrorSnapshot::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_snapshot_carries_disarmed_and_cap() {
        let s = initial_snapshot(true, 60.0);
        assert!(s.disarmed);
        assert!((s.deployed_cap_usd - 60.0).abs() < 1e-9);
        assert!(s.rows.is_empty());
        assert!(!initial_snapshot(false, 60.0).disarmed);
    }
}
