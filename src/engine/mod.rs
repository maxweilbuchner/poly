//! The strategy engine: runs every configured strategy on a timer, passes
//! each intent through risk, fills it — on paper or, for a strategy set
//! live, on the exchange — and settles the fills when their markets resolve.
//!
//! A GTC intent is a quote the strategy wants resting *now*: each tick the
//! engine keeps the resting orders that are still asked for, cancels the
//! rest and places the new ones ([`reconcile_resting`]). Paper quotes fill
//! from the trade tape; live ones as the exchange reports ([`sync_live`]).
//!
//! One runner at a time holds `engine.lock`; `poly engine run` and the TUI
//! are both front ends to [`run`]. Modes live in
//! `strategies_state.json`, which the runner re-reads every tick, so any
//! front end can switch a strategy without talking to the runner.

pub mod broker;
pub mod favourites;
pub mod follow;
pub mod guard;
pub mod ledger;
pub mod live_rewards;
pub mod registry;
pub mod rewards;
pub mod risk;
pub mod stats;
pub mod strategy;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::client::PolyClient;
use crate::engine::broker::{Broker, Execution};
use crate::engine::ledger::{IntentStatus, RestingOrder};
use crate::engine::registry::{EngineConfig, Instance};
use crate::engine::strategy::{Intent, TickContext};
use crate::types::{OrderFillStatus, OrderStatus, OrderType, Side, Trade};

/// How a strategy trades. A strategy the state file doesn't mention runs on
/// paper: being configured is the request to collect a trail.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    #[default]
    Paper,
    /// Real orders. Only the TUI sets it, behind its confirmation.
    Live,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Paper => "paper",
            Mode::Live => "live",
        }
    }
}

/// Where the engine keeps its files.
#[derive(Debug, Clone)]
pub struct EnginePaths {
    /// `strategies.toml` — the configured instances.
    pub config: PathBuf,
    /// `engine.db` — the ledger.
    pub db: PathBuf,
    /// `strategies_state.json` — the mode of each strategy.
    pub state: PathBuf,
    /// `engine.lock` — held by the one running engine.
    pub lock: PathBuf,
}

impl EnginePaths {
    pub fn under(config_dir: &Path, data_dir: &Path) -> Self {
        Self {
            config: config_dir.join("strategies.toml"),
            db: data_dir.join("engine.db"),
            state: data_dir.join("strategies_state.json"),
            lock: data_dir.join("engine.lock"),
        }
    }
}

impl Default for EnginePaths {
    fn default() -> Self {
        // Unit tests press keys that write modes: keep the config they read
        // beside the data they write, away from the real config folder.
        if cfg!(test) {
            let dir = crate::config::data_dir();
            return Self::under(&dir, &dir);
        }
        Self::under(&crate::config::config_dir(), &crate::config::data_dir())
    }
}

// ── Modes ─────────────────────────────────────────────────────────────────────

const STATE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct StateFile {
    version: u32,
    modes: HashMap<String, Mode>,
}

/// The saved mode of each strategy. A missing, unreadable or newer-versioned
/// file reads as empty, i.e. every strategy on paper.
pub fn load_modes(path: &Path) -> HashMap<String, Mode> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<StateFile>(&text).ok())
        .filter(|f| f.version <= STATE_VERSION)
        .map(|f| f.modes)
        .unwrap_or_default()
}

/// Saves `mode` for strategy `id`. The runner picks it up on its next tick.
pub fn set_mode(path: &Path, id: &str, mode: Mode) -> std::io::Result<()> {
    let mut modes = load_modes(path);
    modes.insert(id.to_string(), mode);
    save_modes(path, modes)
}

/// Takes every live strategy back to paper. Returns the ids it changed.
pub fn stop_live(path: &Path) -> std::io::Result<Vec<String>> {
    let mut modes = load_modes(path);
    let mut stopped = Vec::new();
    for (id, mode) in &mut modes {
        if *mode == Mode::Live {
            *mode = Mode::Paper;
            stopped.push(id.clone());
        }
    }
    if !stopped.is_empty() {
        save_modes(path, modes)?;
    }
    stopped.sort();
    Ok(stopped)
}

fn save_modes(path: &Path, modes: HashMap<String, Mode>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = StateFile {
        version: STATE_VERSION,
        modes,
    };
    // Written beside the target and renamed, so the runner never reads half
    // a file.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&file)?)?;
    std::fs::rename(&tmp, path)
}

// ── Single runner ─────────────────────────────────────────────────────────────

/// The right to run the engine, held as an exclusive `flock` on
/// `engine.lock`. The kernel releases it when the claim is dropped or the
/// process dies, so a killed runner never blocks the next one.
pub struct EngineClaim {
    _lock: std::fs::File,
}

/// Claims the engine. `Err` when another process (or task) is running it, or
/// when the lock file can't be used — two engines would double every trade,
/// so unlike a snapshot pass the engine does not run unlocked.
pub fn claim(lock: &Path) -> Result<EngineClaim, String> {
    if let Some(parent) = lock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock)
        .map_err(|e| format!("can't open {}: {e}", lock.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(EngineClaim { _lock: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err("the engine is already running".into()),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("can't lock {}: {e}", lock.display())),
    }
}

/// Whether some process is running the engine right now.
pub fn is_running(lock: &Path) -> bool {
    lock.exists() && claim(lock).is_err()
}

/// Whether the engine may run on the machine called `here`. An unset `host`
/// is any machine; otherwise the names match by what comes before their
/// first dot, in any case (`poly` is `POLY.local`), and a machine whose name
/// can't be read matches none.
pub fn runs_here(host: Option<&str>, here: &str) -> bool {
    let Some(host) = host else {
        return true;
    };
    let short = |name: &str| {
        name.split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    !here.is_empty() && short(host) == short(here)
}

/// The machine `[engine] host` names, when that is not this one.
pub fn runs_elsewhere(cfg: &EngineConfig) -> Option<String> {
    cfg.host
        .clone()
        .filter(|host| !runs_here(Some(host), &this_host()))
}

/// This machine's name, as `hostname` prints it; empty when it can't be read.
pub fn this_host() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

// ── Config ────────────────────────────────────────────────────────────────────

/// The engine settings and strategies configured in `strategies.toml`. A
/// missing file is an engine with no strategies, not an error.
pub fn load_instances(paths: &EnginePaths) -> Result<(EngineConfig, Vec<Instance>), String> {
    let text = match std::fs::read_to_string(&paths.config) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", paths.config.display())),
    };
    registry::build(&text, registry::KINDS).map_err(|e| format!("{}: {e}", paths.config.display()))
}

// ── Run loop ──────────────────────────────────────────────────────────────────

/// How old the exchange's count of the day's rewards may be and still stand
/// for what the day has earned: a few ticks it could not be read.
const EARNED_STALE_MINS: i64 = 10;

/// The wallet's liquidity rewards so far on one UTC day, as the exchange
/// counts them, and when that was read.
struct Earned {
    day: String,
    usd: f64,
    at: DateTime<Utc>,
}

/// What `strategy` has earned so far this UTC day in `mode`. Live, that is
/// what the exchange counts for the wallet — what the day is paid on — while
/// a reading of it for the day is at most `EARNED_STALE_MINS` old; else the
/// strategy's own estimate, from the ledger.
fn accrued_today(
    conn: &Connection,
    strategy: &str,
    mode: Mode,
    earned: Option<&Earned>,
    now: DateTime<Utc>,
) -> rusqlite::Result<f64> {
    let day = now.format("%Y-%m-%d").to_string();
    match earned {
        Some(e)
            if mode == Mode::Live
                && e.day == day
                && now - e.at <= chrono::Duration::minutes(EARNED_STALE_MINS) =>
        {
            Ok(e.usd)
        }
        _ => ledger::accrued_on(conn, strategy, mode, &day),
    }
}

/// Runs the engine until `max_ticks` evaluations have run (`None`: forever).
/// `log` receives one line per thing worth telling the operator. Fails when
/// `[engine] host` names another machine, another engine holds the lock or
/// the ledger can't be written — without its books the engine can't enforce
/// a single limit.
pub async fn run(
    client: Arc<PolyClient>,
    cfg: EngineConfig,
    mut instances: Vec<Instance>,
    paths: &EnginePaths,
    max_ticks: Option<u64>,
    log: &(dyn Fn(&str) + Sync),
) -> Result<(), String> {
    // Two machines would quote the one wallet twice; the lock can't see
    // across them.
    if let Some(host) = &cfg.host {
        let here = this_host();
        if !runs_here(Some(host), &here) {
            let here = if here.is_empty() {
                "this machine"
            } else {
                &here
            };
            return Err(format!("the engine runs on {host}, not on {here}"));
        }
    }
    let _claim = claim(&paths.lock)?;
    let mut conn = ledger::open(&paths.db).map_err(|e| format!("ledger: {e}"))?;
    let mut broker = Broker::default();
    let mut tick: u64 = 0;
    let mut last_settle: Option<DateTime<Utc>> = None;
    let mut last_ping: Option<DateTime<Utc>> = None;
    let mut pauses: Pauses = HashMap::new();
    // Which strategies asked the guard to watch each market, last tick.
    let mut watchers: HashMap<String, Vec<String>> = HashMap::new();
    // When each strategy was last evaluated: what it accrues is for the
    // time since.
    let mut evaluated: HashMap<String, DateTime<Utc>> = HashMap::new();
    let mut earned: Option<Earned> = None;
    let guard = cfg.market_ws_url.as_ref().map(|url| {
        let guard = guard::Guard::default();
        guard.spawn(url.clone());
        guard
    });

    loop {
        let modes = load_modes(&paths.state);
        // A market whose price ran at its quotes: buys off, and kept off a
        // while; what is held can still be offered.
        for (condition_id, reason) in guard.iter().flat_map(|g| g.take_trips()) {
            let now = Utc::now();
            let ours = watchers.get(&condition_id).cloned().unwrap_or_default();
            for order in ledger::open_resting_in(&conn, &condition_id)
                .map_err(|e| format!("ledger: {e}"))?
                .into_iter()
                .filter(|o| ours.contains(&o.strategy))
            {
                let key = (order.strategy.clone(), condition_id.clone());
                pause(&mut pauses, key, GUARD_PAUSE_MINS, false, now);
                if order.side == Side::Buy {
                    let reason = format!("{GUARD_TRIPPED}{reason}");
                    cancel(&mut conn, &client, &order, &reason, log)
                        .await
                        .map_err(|e| format!("ledger: {e}"))?;
                }
            }
        }
        let mut watches = Vec::new();
        watchers.clear();
        // Before anything is decided: what the market did to the quotes.
        let at_touch: HashSet<&str> = instances
            .iter()
            .filter(|i| i.strategy.fills_at_touch())
            .map(|i| i.id.as_str())
            .collect();
        sync_live(&mut conn, &client, log)
            .await
            .map_err(|e| format!("ledger: {e}"))?;
        let tapes = Arc::new(
            fill_resting(&mut conn, &client, &at_touch, log)
                .await
                .map_err(|e| format!("ledger: {e}"))?,
        );
        // Live, a day is paid on what the exchange counts for the wallet, not
        // on the strategies' own estimates.
        if instances
            .iter()
            .any(|i| modes.get(&i.id) == Some(&Mode::Live))
        {
            let now = Utc::now();
            let day = now.format("%Y-%m-%d").to_string();
            match client.get_reward_earnings(&day).await {
                Ok(rows) => {
                    let usd = rows.iter().map(|r| r.usd).sum();
                    earned = Some(Earned { day, usd, at: now });
                }
                Err(e) => tracing::warn!("engine: the day's reward earnings unreadable: {e}"),
            }
        }
        for inst in &mut instances {
            let mode = modes.get(&inst.id).copied().unwrap_or_default();
            // Quotes left in a mode the strategy is no longer in.
            let keep = (mode != Mode::Off).then_some(mode);
            for order in
                ledger::stale_resting(&conn, &inst.id, keep).map_err(|e| format!("ledger: {e}"))?
            {
                cancel(&mut conn, &client, &order, "strategy left this mode", log)
                    .await
                    .map_err(|e| format!("ledger: {e}"))?;
            }
            if mode == Mode::Off {
                continue;
            }
            let now = Utc::now();
            // A loss stop also takes off the buys already on the book, which
            // could still fill. It is the strategy's, whatever the market.
            let trail = inst.risk.kill_trailing_n;
            let state = ledger::portfolio_state(&conn, &inst.id, mode, "", "", trail, now)
                .map_err(|e| format!("ledger: {e}"))?;
            if let Some(reason) = risk::loss_stop(&inst.risk, &state) {
                let open = ledger::open_resting(&conn, &inst.id, mode)
                    .map_err(|e| format!("ledger: {e}"))?;
                for order in open.iter().filter(|o| o.side == Side::Buy) {
                    cancel(&mut conn, &client, order, &reason, log)
                        .await
                        .map_err(|e| format!("ledger: {e}"))?;
                }
            }
            let ctx = TickContext {
                client: client.clone(),
                now,
                stake_usd: inst.risk.per_order_usd,
                entered: ledger::entered_tokens(&conn, &inst.id, mode)
                    .map_err(|e| format!("ledger: {e}"))?,
                held: ledger::held_tokens(&conn, &inst.id, mode)
                    .map_err(|e| format!("ledger: {e}"))?,
                holdings: ledger::holdings(&conn, &inst.id, mode)
                    .map_err(|e| format!("ledger: {e}"))?,
                resting: ledger::open_resting(&conn, &inst.id, mode)
                    .map_err(|e| format!("ledger: {e}"))?,
                tapes: tapes.clone(),
                markouts: ledger::worst_markouts(&conn, &inst.id, mode, MARKOUT_HORIZONS[0])
                    .map_err(|e| format!("ledger: {e}"))?,
                accrued_today: accrued_today(&conn, &inst.id, mode, earned.as_ref(), now)
                    .map_err(|e| format!("ledger: {e}"))?,
            };
            let intents = match inst.strategy.evaluate(&ctx).await {
                Ok(intents) => intents,
                Err(e) => {
                    tracing::warn!("engine: strategy '{}' failed: {e}", inst.id);
                    let note = format!("evaluation failed: {e}");
                    log(&format!("{}: {note}", inst.id));
                    ledger::set_note(&conn, &inst.id, &note, ctx.now)
                        .map_err(|e| format!("ledger: {e}"))?;
                    continue;
                }
            };
            let since = evaluated.insert(inst.id.clone(), ctx.now);
            let accruals = inst.strategy.accruals();
            ledger::record_accruals(&conn, &inst.id, mode, &accruals, since, ctx.now)
                .map_err(|e| format!("ledger: {e}"))?;
            let upcoming = inst.strategy.upcoming(ctx.now);
            if !upcoming.is_empty() {
                ledger::set_upcoming(&conn, &inst.id, &upcoming, ctx.now)
                    .map_err(|e| format!("ledger: {e}"))?;
            }
            for note in inst.strategy.notes() {
                log(&format!("{}: {note}", inst.id));
                ledger::set_note(&conn, &inst.id, &note, ctx.now)
                    .map_err(|e| format!("ledger: {e}"))?;
            }
            for watch in inst.strategy.watches() {
                watchers
                    .entry(watch.condition_id.clone())
                    .or_default()
                    .push(inst.id.clone());
                watches.push(watch);
            }
            for (intent, reason) in inst.strategy.rejections() {
                ledger::record_intent(
                    &conn,
                    &inst.id,
                    mode,
                    &intent,
                    ctx.now,
                    IntentStatus::Rejected,
                    Some(&reason),
                )
                .map_err(|e| format!("ledger: {e}"))?;
                log(&format!("{}: skipped {} — {reason}", inst.id, intent.label));
            }
            // A GTC intent is a quote to keep resting.
            let (quotes, orders): (Vec<&Intent>, Vec<&Intent>) =
                intents.iter().partition(|i| i.order_type == OrderType::Gtc);
            let demoted = reconcile_resting(
                &mut conn,
                &mut broker,
                &client,
                &cfg,
                &inst.id,
                &inst.risk,
                mode,
                &quotes,
                inst.strategy.quotes_in_pairs(),
                &mut pauses,
                log,
            )
            .await
            .map_err(|e| format!("ledger: {e}"))?;
            if demoted {
                set_mode(&paths.state, &inst.id, Mode::Paper)
                    .map_err(|e| format!("{}: {e}", paths.state.display()))?;
                log(&format!("{}: taken off live trading", inst.id));
                continue;
            }
            for intent in orders {
                let demoted = handle_intent(
                    &mut conn,
                    &mut broker,
                    &client,
                    &cfg,
                    &inst.id,
                    &inst.risk,
                    mode,
                    intent,
                    log,
                )
                .await
                .map_err(|e| format!("ledger: {e}"))?;
                if demoted {
                    // The books no longer match the exchange for this
                    // strategy: no further live order until a person has
                    // looked. The rest of this tick's intents are dropped.
                    set_mode(&paths.state, &inst.id, Mode::Paper)
                        .map_err(|e| format!("{}: {e}", paths.state.display()))?;
                    log(&format!("{}: taken off live trading", inst.id));
                    break;
                }
            }
        }

        let now = Utc::now();
        let settle_due =
            last_settle.is_none_or(|at| (now - at).num_seconds() >= cfg.settle_secs as i64);
        if settle_due {
            settle_open(&mut conn, &client, log)
                .await
                .map_err(|e| format!("ledger: {e}"))?;
            mark_fills(&mut conn, &client, now)
                .await
                .map_err(|e| format!("ledger: {e}"))?;
            last_settle = Some(now);
        }

        if let Some(guard) = &guard {
            guard.set(watches);
        }

        tick += 1;
        if max_ticks.is_some_and(|max| tick >= max) {
            return Ok(());
        }
        // The round is done: say so while waiting for the next one.
        let ping = async {
            let Some(url) = &cfg.ping_url else { return };
            if last_ping.is_some_and(|at| (Utc::now() - at).num_seconds() < PING_SECS) {
                return;
            }
            if let Err(e) = client.ping(url).await {
                log(&format!("ping_url: {}", e.without_url()));
            }
            last_ping = Some(Utc::now());
        };
        let sleep = tokio::time::sleep(std::time::Duration::from_secs(cfg.tick_secs));
        let wait = async { tokio::join!(sleep, ping) };
        match &guard {
            Some(guard) => tokio::select! {
                _ = wait => {}
                // A trip runs the next tick now, once its burst has settled.
                _ = guard.tripped() => {
                    tokio::time::sleep(std::time::Duration::from_secs(GUARD_SETTLE_SECS)).await;
                }
            },
            None => {
                wait.await;
            }
        }
    }
}

/// Risk, then broker, then the books — for one intent. `Ok(true)` when a
/// live order's fate is unknown and the strategy must leave live trading.
// The TUI spawns the engine, so its future must be `Send`: nothing `!Sync`
// is borrowed across an await. Hence `&mut Connection` rather than `&`
// (`Connection` is `Send` but not `Sync`) and the instance's id and limits
// rather than the `Instance`, whose boxed strategy is not `Sync` either.
#[allow(clippy::too_many_arguments)]
async fn handle_intent(
    conn: &mut Connection,
    broker: &mut Broker,
    client: &PolyClient,
    cfg: &EngineConfig,
    id: &str,
    risk: &risk::RiskConfig,
    mode: Mode,
    intent: &Intent,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<bool> {
    let now = Utc::now();
    let state = ledger::portfolio_state(
        conn,
        id,
        mode,
        &intent.condition_id,
        &intent.event_slug,
        risk.kill_trailing_n,
        now,
    )?;
    // A quote is asked for again on every tick: one refused for the reason
    // it was refused for last time is not recorded or logged again.
    let repeat = |conn: &Connection, reason: &str| {
        Ok::<_, rusqlite::Error>(
            intent.order_type == OrderType::Gtc
                && ledger::repeats_rejection(conn, id, mode, intent, reason)?,
        )
    };
    if let Err(reason) = risk::approve(risk, cfg.max_total_exposure_usd, intent, &state) {
        reject(conn, id, mode, intent, &reason, log)?;
        return Ok(false);
    }
    let held = ledger::position(conn, id, mode, &intent.token_id)?
        - ledger::resting_sell_size(conn, id, mode, &intent.token_id)?;
    let mut order_id = None;
    let (status, fill, reason) = match broker.execute(client, mode, intent, held).await {
        Execution::Filled(fill) => (IntentStatus::Filled, Some(fill), None),
        Execution::Partial(fill) => (IntentStatus::Partial, Some(fill), None),
        Execution::Unfilled(reason) => (IntentStatus::Unfilled, None, Some(reason)),
        Execution::Rejected(reason) => (IntentStatus::Rejected, None, Some(reason)),
        Execution::Unknown(reason) => (IntentStatus::Unknown, None, Some(reason)),
        Execution::Resting(taken, id) => {
            order_id = id;
            (IntentStatus::Resting, taken, None)
        }
    };
    if let (IntentStatus::Rejected, Some(reason)) = (status, &reason) {
        if repeat(conn, reason)? {
            return Ok(false);
        }
    }
    let now = Utc::now();
    let tx = conn.transaction()?;
    let intent_id = ledger::record_intent(&tx, id, mode, intent, now, status, reason.as_deref())?;
    if let Some(fill) = &fill {
        ledger::record_fill(
            &tx, intent_id, id, mode, intent, now, fill.price, fill.size, fill.fee,
        )?;
    }
    if status == IntentStatus::Resting {
        let taken = fill.as_ref().map_or(0.0, |f| f.size);
        ledger::insert_resting(
            &tx,
            intent_id,
            id,
            mode,
            intent,
            now,
            taken,
            order_id.as_deref(),
        )?;
    }
    tx.commit()?;
    if let Some(fill) = &fill {
        log(&format!(
            "{}: {} {} {:.2} @ {:.3} (fee ${:.3}) — {}",
            id,
            mode.as_str(),
            intent.side,
            fill.size,
            fill.price,
            fill.fee,
            intent.label
        ));
    }
    if status == IntentStatus::Resting {
        log(&format!(
            "{}: {} resting {} {:.2} @ {:.3} — {}",
            id,
            mode.as_str(),
            intent.side,
            intent.size - fill.map_or(0.0, |f| f.size),
            intent.limit_price,
            intent.label
        ));
    } else if let (None, Some(reason)) = (&fill, reason) {
        log(&format!(
            "{}: {} {} — {reason}",
            id,
            status.as_str(),
            intent.label
        ));
    }
    Ok(status == IntentStatus::Unknown)
}

/// Makes the strategy's resting orders match the `quotes` it asked for this
/// tick: an order with a quote's token, side, price and size stays, every
/// other one is cancelled, and quotes without an order are placed. Cancels
/// come first, so a requote can reuse the cash the old quote had spoken for.
/// `Ok(true)`, like [`handle_intent`], when a live order's fate is unknown;
/// no further quote is placed then.
/// A market a strategy's quotes are kept out of for a while: its buys only,
/// or — when a sell was refused — everything.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pause {
    until: DateTime<Utc>,
    sells_too: bool,
}

/// Markets paused, by (strategy, condition id).
type Pauses = HashMap<(String, String), Pause>;

/// Pauses `market` for `mins`, unless it is paused as much already.
fn pause(
    pauses: &mut Pauses,
    key: (String, String),
    mins: i64,
    sells_too: bool,
    now: DateTime<Utc>,
) {
    let until = now + chrono::Duration::minutes(mins);
    let p = pauses.entry(key).or_insert(Pause { until, sells_too });
    p.until = p.until.max(until);
    p.sells_too |= sells_too;
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_resting(
    conn: &mut Connection,
    broker: &mut Broker,
    client: &PolyClient,
    cfg: &EngineConfig,
    id: &str,
    risk: &risk::RiskConfig,
    mode: Mode,
    quotes: &[&Intent],
    pairs: bool,
    pauses: &mut Pauses,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<bool> {
    let open = ledger::open_resting(conn, id, mode)?;
    let mut wanted = vec![false; open.len()];
    let mut new: Vec<&Intent> = Vec::new();
    for quote in quotes {
        // A sell sized to what is held shrinks as it fills: what is left of
        // it is still the quote.
        let same = |o: &RestingOrder| {
            o.token_id == quote.token_id
                && o.side == quote.side
                && (o.price - quote.limit_price).abs() < 1e-9
                && ((o.size - quote.size).abs() < 1e-9
                    || (o.side == Side::Sell && (o.remaining() - quote.size).abs() < 1e-6))
        };
        match (0..open.len()).find(|&n| !wanted[n] && same(&open[n])) {
            Some(n) => wanted[n] = true,
            None => new.push(quote),
        }
    }
    for (order, wanted) in open.iter().zip(wanted) {
        if !wanted {
            cancel(conn, client, order, NOT_QUOTED, log).await?;
        }
    }
    if !pairs {
        for quote in new {
            if handle_intent(conn, broker, client, cfg, id, risk, mode, quote, log).await? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    // A pair's buys go on together or not at all: one alone earns nothing
    // and can still be filled. A sell only ever lowers the risk, so it goes
    // on whatever happens to the buys — unless sells there were refused.
    let mut markets: Vec<&str> = Vec::new();
    for q in quotes {
        if !markets.contains(&q.condition_id.as_str()) {
            markets.push(&q.condition_id);
        }
    }
    // Live, what the wallet holds, read once when there is a buy to place.
    let mut cash: Option<Option<f64>> = None;
    let now = Utc::now();
    pauses.retain(|_, p| p.until > now);
    for market in markets {
        let key = (id.to_string(), market.to_string());
        let paused = pauses.get(&key).copied();
        let (buys, sells): (Vec<&Intent>, Vec<&Intent>) = new
            .iter()
            .copied()
            .filter(|q| q.condition_id == market)
            .partition(|q| q.side == Side::Buy);
        let in_market = |q: &&&Intent| q.condition_id == market;
        let resting_here = |conn: &Connection| -> rusqlite::Result<Vec<RestingOrder>> {
            Ok(ledger::open_resting(conn, id, mode)?
                .into_iter()
                .filter(|o| o.condition_id == market)
                .collect())
        };
        // Sells first. One that did not go on was refused (or filled at
        // once, and then there is little left to sell): the market is left
        // alone, and its buys stay off rather than go on alone.
        let mut sells_refused = false;
        if paused.is_none_or(|p| !p.sells_too) && !sells.is_empty() {
            for leg in &sells {
                if handle_intent(conn, broker, client, cfg, id, risk, mode, leg, log).await? {
                    return Ok(true);
                }
            }
            let wanted_sells = quotes
                .iter()
                .filter(in_market)
                .filter(|q| q.side == Side::Sell)
                .count();
            let resting_sells = resting_here(conn)?
                .iter()
                .filter(|o| o.side == Side::Sell)
                .count();
            if resting_sells < wanted_sells {
                pause(pauses, key.clone(), BROKEN_PAIR_MINS, true, now);
                sells_refused = true;
            }
        }
        let mut short = false;
        if let (None, false, Some(first)) = (paused, sells_refused, buys.first()) {
            let state = ledger::portfolio_state(
                conn,
                id,
                mode,
                market,
                &first.event_slug,
                risk.kill_trailing_n,
                now,
            )?;
            // The market's buys against the limits, then against the cash.
            let mut fits = risk::approve_all(risk, cfg.max_total_exposure_usd, &buys, &state);
            if fits.is_ok() && mode == Mode::Live {
                if cash.is_none() {
                    cash = Some(wallet_cash(client).await);
                }
                let resting: f64 = resting_here(conn)?
                    .iter()
                    .filter(|o| o.side == Side::Buy)
                    .map(|o| o.remaining() * o.price)
                    .sum();
                let new: f64 = buys.iter().map(|q| q.size * q.limit_price).sum();
                fits = covered(resting + new, cash.flatten());
                short = fits.is_err();
            }
            match fits {
                Ok(()) => {
                    for leg in &buys {
                        if handle_intent(conn, broker, client, cfg, id, risk, mode, leg, log)
                            .await?
                        {
                            return Ok(true);
                        }
                    }
                }
                Err(reason) => {
                    for leg in &buys {
                        reject(conn, id, mode, leg, &reason, log)?;
                    }
                }
            }
        }
        // A buy resting without the rest of its quote is taken off — again
        // each tick until it is. Short of cash, the market isn't paused: the
        // quote goes back on as soon as the cash is there.
        let wanted = quotes.iter().filter(in_market).count();
        let resting = resting_here(conn)?;
        if resting.len() < wanted {
            let lone_buys: Vec<&RestingOrder> =
                resting.iter().filter(|o| o.side == Side::Buy).collect();
            if !lone_buys.is_empty() {
                for order in lone_buys {
                    let reason = if short { NO_CASH } else { PAIR_REFUSED };
                    cancel(conn, client, order, reason, log).await?;
                }
                if !short {
                    pause(pauses, key, BROKEN_PAIR_MINS, false, now);
                }
            }
        }
    }
    Ok(false)
}

/// The wallet's cash, or `None` when it can't be read in time.
async fn wallet_cash(client: &PolyClient) -> Option<f64> {
    let limit = std::time::Duration::from_secs(CASH_READ_SECS);
    match tokio::time::timeout(limit, client.get_balance()).await {
        Ok(Ok(usd)) => Some(usd),
        Ok(Err(e)) => {
            tracing::warn!("engine: the wallet's cash is unreadable: {e}");
            None
        }
        Err(_) => {
            tracing::warn!("engine: the wallet's cash is unreadable: timed out");
            None
        }
    }
}

/// Whether `cash` covers the buys of one market, `cost` together: the
/// exchange refuses the one that goes past it. It holds each market to the
/// whole wallet, so other markets' buys don't count. Unread cash passes: the
/// exchange still has its say.
fn covered(cost: f64, cash: Option<f64>) -> Result<(), String> {
    match cash {
        Some(cash) if cost > cash + 1e-6 => Err(format!(
            "not enough cash: the quote needs ${cost:.2}, the wallet holds ${cash:.2}"
        )),
        _ => Ok(()),
    }
}

/// Why an order came off the book: its strategy stopped asking for it, the
/// other side of its quote was refused, or there was no cash for it, or the
/// guard tripped (and on what).
const NOT_QUOTED: &str = "no longer quoted";
const PAIR_REFUSED: &str = "its pair could not be placed";
const NO_CASH: &str = "no cash for its pair";
const GUARD_TRIPPED: &str = "guard: ";

/// How long a market whose pair the exchange broke is left alone.
const BROKEN_PAIR_MINS: i64 = 30;
/// How long a market the guard tripped gets no buys.
const GUARD_PAUSE_MINS: i64 = 2;
/// How long the read of the wallet's cash may hold up a round.
const CASH_READ_SECS: u64 = 5;
/// How long the run loop lets a trip's burst of messages settle.
const GUARD_SETTLE_SECS: u64 = 2;

/// Least time between two pings of `ping_url`. A tripping guard runs rounds
/// seconds apart, and Healthchecks.io takes five pings a minute at most.
const PING_SECS: i64 = 30;

/// Records `intent` as refused for `reason` — unless it is a quote refused
/// for that same reason last time: a quote is asked for on every tick.
fn reject(
    conn: &Connection,
    id: &str,
    mode: Mode,
    intent: &Intent,
    reason: &str,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<()> {
    if intent.order_type == OrderType::Gtc
        && ledger::repeats_rejection(conn, id, mode, intent, reason)?
    {
        return Ok(());
    }
    ledger::record_intent(
        conn,
        id,
        mode,
        intent,
        Utc::now(),
        IntentStatus::Rejected,
        Some(reason),
    )?;
    log(&format!("{}: rejected {} — {reason}", id, intent.label));
    Ok(())
}

/// Takes a resting order off the book: off the exchange first when live.
/// A live order the exchange would not cancel is left as its status says —
/// filled or gone it closes, otherwise the next tick tries again.
async fn cancel(
    conn: &mut Connection,
    client: &PolyClient,
    order: &RestingOrder,
    reason: &str,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<()> {
    if let (Mode::Live, Some(order_id)) = (order.mode, order.order_id.as_deref()) {
        if let Err(e) = client.cancel_order(order_id).await {
            if !sync_order(conn, client, order, log).await? {
                log(&format!(
                    "{}: could not cancel {} — {e}; trying again next tick",
                    order.strategy, order.label
                ));
            }
            return Ok(());
        }
        // Cancelled: book what matched before it went. Unread, the next
        // tick's look books it and closes the order.
        match client.get_order_status(order_id).await {
            Ok(Some(status)) => {
                if book_matched(conn, order, &status, log)? {
                    return Ok(());
                }
            }
            Ok(None) => {}
            Err(_) => return Ok(()),
        }
    }
    ledger::cancel_resting(conn, order.id, reason, Utc::now())?;
    log(&format!(
        "{}: cancelled {} {:.2} @ {:.3} — {} ({reason})",
        order.strategy,
        order.side,
        order.remaining(),
        order.price,
        order.label
    ));
    Ok(())
}

/// Brings every live resting order in line with the exchange: books what
/// matched since the last look and closes the orders the exchange closed —
/// filled, cancelled or expired. A status that can't be read is read again
/// next tick.
async fn sync_live(
    conn: &mut Connection,
    client: &PolyClient,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<()> {
    for order in ledger::open_live_resting(conn)? {
        sync_order(conn, client, &order, log).await?;
    }
    Ok(())
}

/// [`sync_live`] for one order. `Ok(true)` when the order is now closed.
async fn sync_order(
    conn: &mut Connection,
    client: &PolyClient,
    order: &RestingOrder,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<bool> {
    let Some(order_id) = order.order_id.as_deref() else {
        return Ok(false);
    };
    let status = match client.get_order_status(order_id).await {
        Ok(Some(status)) => status,
        // The exchange no longer lists it: expired and purged.
        Ok(None) => {
            ledger::cancel_resting(conn, order.id, "no longer on the exchange", Utc::now())?;
            log(&format!(
                "{}: {} is no longer on the exchange",
                order.strategy, order.label
            ));
            return Ok(true);
        }
        Err(e) => {
            tracing::warn!("engine: status of order {order_id} failed: {e}");
            return Ok(false);
        }
    };
    if book_matched(conn, order, &status, log)? {
        return Ok(true);
    }
    // Past its expiry the order is gone, whatever its status reads.
    let expired = Utc::now().timestamp() > order.placed + broker::LIVE_REST_SECS as i64 + 120;
    let reason = match status.status {
        OrderStatus::Filled | OrderStatus::Cancelled => "closed on the exchange",
        _ if expired => "expired on the exchange",
        _ => return Ok(false),
    };
    ledger::cancel_resting(conn, order.id, reason, Utc::now())?;
    log(&format!("{}: {} {reason}", order.strategy, order.label));
    Ok(true)
}

/// Books what the exchange matched of `order` beyond what is booked, at the
/// order's price and without a fee: makers pay none. `Ok(true)` when that
/// fills it.
fn book_matched(
    conn: &mut Connection,
    order: &RestingOrder,
    status: &OrderFillStatus,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<bool> {
    let new = status.size_matched.min(order.size) - order.filled;
    if new <= 1e-9 {
        return Ok(false);
    }
    ledger::fill_resting(conn, order.id, new, order.tape_ts, Utc::now())?;
    log(&format!(
        "{}: resting {} filled {:.2} @ {:.3} — {}",
        order.strategy, order.side, new, order.price, order.label
    ));
    Ok(order.filled + new >= order.size - 1e-9)
}

/// Fills resting orders from the trades their markets printed since the
/// last pass: one tape request per market with an open order. Returns the
/// tapes it read, for the strategies to use rather than read again.
async fn fill_resting(
    conn: &mut Connection,
    client: &PolyClient,
    at_touch: &HashSet<&str>,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<HashMap<String, Vec<Trade>>> {
    let conditions = ledger::resting_conditions(conn)?;
    // Read together; the client caps how many requests are in flight.
    let reads = futures_util::future::join_all(
        conditions
            .iter()
            .map(|condition_id| client.get_trades(condition_id, TAPE_PAGE)),
    )
    .await;
    let mut tapes = HashMap::new();
    for (condition_id, read) in conditions.into_iter().zip(reads) {
        let trades = match read {
            Ok(trades) => trades,
            Err(e) => {
                tracing::warn!("engine: trade tape for {condition_id} failed: {e}");
                continue;
            }
        };
        for order in ledger::open_resting_in(conn, &condition_id)? {
            let touch = at_touch.contains(order.strategy.as_str());
            // A live order fills as the exchange says. What the tape would
            // have filled of it is only counted, to set the two side by side.
            if order.mode == Mode::Live {
                let counted = RestingOrder {
                    filled: order.tape_filled,
                    ..order.clone()
                };
                let (size, mark) = broker::tape_fill(&counted, &trades, touch);
                if size > 0.0 || mark > order.tape_ts {
                    ledger::count_tape(conn, order.id, size, mark)?;
                }
                continue;
            }
            let (size, mark) = broker::tape_fill(&order, &trades, touch);
            if size > 0.0 {
                ledger::fill_resting(conn, order.id, size, mark, Utc::now())?;
                log(&format!(
                    "{}: resting {} filled {:.2} @ {:.3} — {}",
                    order.strategy, order.side, size, order.price, order.label
                ));
            } else if mark > order.tape_ts {
                ledger::mark_tape(conn, order.id, mark)?;
            }
        }
        tapes.insert(condition_id, trades);
    }
    Ok(tapes)
}

/// Trade prints read per market and tick — the tape endpoint's largest page.
const TAPE_PAGE: u32 = 1000;

/// How long after a fill its price is recorded: an hour and a day.
const MARKOUT_HORIZONS: [i64; 2] = [3600, 86_400];
/// Price lookups per horizon and pass.
const MARKOUTS_PER_PASS: usize = 20;

/// Records where the price stood a while after each fill, for the fills
/// that have come of age: what a fill cost shows long before its market
/// resolves. A lookup that fails is tried again on a later pass.
async fn mark_fills(
    conn: &mut Connection,
    client: &PolyClient,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    for horizon in MARKOUT_HORIZONS {
        for due in ledger::due_markouts(conn, horizon, now, MARKOUTS_PER_PASS)? {
            match client.get_price_at(&due.token_id, due.at).await {
                Ok(price) => ledger::record_markout(conn, due.fill_id, horizon, price)?,
                Err(e) => tracing::warn!("engine: markout for fill {} failed: {e}", due.fill_id),
            }
        }
    }
    Ok(())
}

/// Settles the fills of every market that has resolved since the last pass,
/// and takes the orders still resting in it off the book.
async fn settle_open(
    conn: &mut Connection,
    client: &PolyClient,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<()> {
    let mut conditions = ledger::open_conditions(conn)?;
    for condition_id in ledger::resting_conditions(conn)? {
        if !conditions.contains(&condition_id) {
            conditions.push(condition_id);
        }
    }
    for condition_id in conditions {
        match client.get_market_resolution(&condition_id).await {
            Ok(Some(res)) => {
                for order in ledger::open_resting_in(conn, &condition_id)? {
                    cancel(conn, client, &order, "market resolved", log).await?;
                }
                let n = ledger::settle(conn, &condition_id, &res.resolution, Utc::now())?;
                if n > 0 {
                    log(&format!(
                        "settled {n} fill(s): {} → {}",
                        res.question, res.resolution
                    ));
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("engine: resolution lookup for {condition_id} failed: {e}"),
        }
    }
    Ok(())
}

// ── Reporting ─────────────────────────────────────────────────────────────────

/// One strategy's standing: its mode, what it has asked for, and its trail.
#[derive(Debug, Clone, Serialize)]
pub struct StrategyReport {
    pub id: String,
    /// `None` for a strategy the ledger knows but the config no longer lists.
    pub kind: Option<String>,
    pub mode: Mode,
    /// Its limits; `None` with `kind`.
    pub risk: Option<risk::RiskConfig>,
    /// Paper intents per status (`filled`, `partial`, `unfilled`, `rejected`).
    pub intents: HashMap<String, u64>,
    /// Time of the latest paper intent.
    pub last_intent: Option<String>,
    /// The paper trail — what a promotion to live is judged on.
    pub stats: stats::Stats,
    /// The record of its real orders.
    pub live: stats::Stats,
    /// Its latest intents in any mode, newest first.
    pub recent: Vec<ledger::IntentRow>,
    /// Orders it has resting — on the exchange while live, else on the
    /// paper book — and the cash its resting buys have spoken for.
    pub resting: usize,
    pub committed: f64,
    /// Non-trade income it estimates it earned on paper (liquidity rewards).
    /// Unverified, and not part of `stats`.
    pub accrued: f64,
    /// The same estimate for its live quotes: what the exchange's real
    /// payouts (`poly rewards`) check it against.
    pub live_accrued: f64,
    /// The live estimate for today (UTC), and the first day it has one.
    pub live_today: f64,
    pub live_since: Option<String>,
    /// Where it stops for the UTC day (`day_target_usd`), if it does.
    pub day_target: Option<f64>,
    /// Its worst closed live position: label and P&L, when it lost.
    pub live_worst: Option<(String, f64)>,
    /// How it stands while it quotes live for income it estimates
    /// (liquidity rewards); `None` for any other strategy.
    pub live_rewards: Option<live_rewards::LiveRewards>,
    /// The trades it last said it expects next, those still to come, and
    /// when it said so.
    pub upcoming: Vec<strategy::Upcoming>,
    pub upcoming_at: Option<String>,
    /// The games a `favourites` strategy has bet on, by kick-off.
    pub games: Vec<ledger::Game>,
    /// What the exchange filled of its live quotes against what the tape
    /// says paper would have; `None` until it quotes live.
    pub same_quotes: Option<ledger::SameQuotes>,
    /// How its paper fills stood an hour and a day on. Not part of `stats`.
    pub markouts: Vec<ledger::Markout>,
    /// The markets it quoted on paper, and what they add up to. `None` for
    /// a strategy that estimates no income.
    pub quoted: Vec<ledger::QuotedMarket>,
    pub quoting: Option<QuotingNet>,
}

/// Whether quoting pays, as far as paper can tell: the income a strategy
/// estimates against what its settled fills cost. As unverified as the
/// estimate in it, and not part of the record or the verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuotingNet {
    pub est_rewards: f64,
    /// P&L of the fills that have settled.
    pub fill_pnl: f64,
    pub net: f64,
    /// Markets times days with an estimate.
    pub market_days: u64,
    pub fills: u64,
    /// Fills not settled yet, and so in neither figure.
    pub open_fills: u64,
    /// Fills per 100 market-days so far.
    pub fill_rate: Option<f64>,
    /// The fill rate at which the estimate and the fills cancel, at the
    /// mean loss of a settled fill. `None` until a fill has settled at a
    /// loss on balance.
    pub break_even_rate: Option<f64>,
}

impl QuotingNet {
    pub fn of(markets: &[ledger::QuotedMarket]) -> Option<Self> {
        let est_rewards: f64 = markets.iter().map(|m| m.est_rewards).sum();
        if est_rewards <= 0.0 {
            return None;
        }
        let fill_pnl: f64 = markets.iter().map(|m| m.fill_pnl).sum();
        let market_days: u64 = markets.iter().map(|m| m.quote_days).sum();
        let fills: u64 = markets.iter().map(|m| m.fills).sum();
        let open_fills: u64 = markets.iter().map(|m| m.open_fills).sum();
        let settled = fills - open_fills;
        let per_100_days = |n: f64| (market_days > 0).then(|| 100.0 * n / market_days as f64);
        Some(Self {
            est_rewards,
            fill_pnl,
            net: est_rewards + fill_pnl,
            market_days,
            fills,
            open_fills,
            fill_rate: per_100_days(fills as f64),
            break_even_rate: (settled > 0 && fill_pnl < 0.0)
                .then(|| est_rewards / (-fill_pnl / settled as f64))
                .and_then(per_100_days),
        })
    }

    /// The figures as short phrases, for a report line.
    pub fn parts(&self) -> Vec<String> {
        let plural = |n: u64| if n == 1 { "" } else { "s" };
        let mut parts = vec![
            format!("{:+.2} est. rewards", self.est_rewards),
            format!("{:+.2} on settled fills", self.fill_pnl),
            format!("net {:+.2}", self.net),
        ];
        let rate = self
            .fill_rate
            .map(|r| format!(" ({r:.1} per 100)"))
            .unwrap_or_default();
        parts.push(format!(
            "{} fill{} in {} market-day{}{rate}",
            self.fills,
            plural(self.fills),
            self.market_days,
            plural(self.market_days),
        ));
        parts.push(match self.break_even_rate {
            Some(r) => format!("breaks even at {r:.1} per 100"),
            None => "no settled loss to break even against yet".to_string(),
        });
        if self.open_fills > 0 {
            parts.push(format!(
                "{} fill{} still open, not counted",
                self.open_fills,
                plural(self.open_fills)
            ));
        }
        parts
    }
}

/// How many intents a report carries per strategy: enough for the tallest
/// pane to fill with quotes of two sides each.
const RECENT_INTENTS: usize = 120;

/// Reports every configured strategy, plus any the ledger still has books
/// for.
pub fn report(
    paths: &EnginePaths,
    configured: &[Instance],
    now: DateTime<Utc>,
) -> rusqlite::Result<Vec<StrategyReport>> {
    let conn = ledger::open(&paths.db)?;
    let modes = load_modes(&paths.state);
    let mut ids: Vec<(String, Option<&Instance>)> = configured
        .iter()
        .map(|inst| (inst.id.clone(), Some(inst)))
        .collect();
    for id in ledger::known_strategies(&conn)? {
        if !ids.iter().any(|(known, _)| *known == id) {
            ids.push((id, None));
        }
    }
    ids.into_iter()
        .map(|(id, inst)| {
            let (intents, last_paper) = ledger::intent_counts(&conn, &id, Mode::Paper)?;
            // RFC 3339 in UTC throughout: the later string is the later time.
            let last_intent = last_paper.max(ledger::intent_counts(&conn, &id, Mode::Live)?.1);
            let mode = modes.get(&id).copied().unwrap_or_default();
            let book = if mode == Mode::Live {
                Mode::Live
            } else {
                Mode::Paper
            };
            let (resting, committed) = ledger::resting_summary(&conn, &id, book)?;
            let quoted = ledger::quoted_markets(&conn, &id, Mode::Paper)?;
            let live_positions = ledger::positions(&conn, &id, Mode::Live)?;
            let (upcoming, upcoming_at) = ledger::upcoming(&conn, &id)?;
            let live_worst = live_positions
                .iter()
                .filter_map(|p| p.pnl.filter(|v| *v < 0.0).map(|v| (p.label.clone(), v)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let live_accrued = ledger::accrued(&conn, &id, Mode::Live)?;
            let day_target = inst.and_then(|i| i.strategy.day_target_usd());
            let live_rewards = if mode == Mode::Live && (live_accrued > 0.0 || day_target.is_some())
            {
                Some(live_rewards::read(&conn, &id, now)?)
            } else {
                None
            };
            Ok(StrategyReport {
                mode,
                kind: inst.map(|i| i.kind.clone()),
                risk: inst.map(|i| i.risk.clone()),
                stats: stats::compute(&ledger::positions(&conn, &id, Mode::Paper)?, now),
                live: stats::compute(&live_positions, now),
                recent: ledger::recent_intents(&conn, &id, RECENT_INTENTS)?,
                resting,
                committed,
                accrued: ledger::accrued(&conn, &id, Mode::Paper)?,
                live_accrued,
                live_today: ledger::accrued_on(
                    &conn,
                    &id,
                    Mode::Live,
                    &now.format("%Y-%m-%d").to_string(),
                )?,
                live_since: ledger::first_accrual_day(&conn, &id, Mode::Live)?,
                day_target,
                live_worst,
                live_rewards,
                upcoming: upcoming
                    .into_iter()
                    .filter(|u| u.start > now.timestamp())
                    .collect(),
                upcoming_at,
                games: match inst.map(|i| i.kind.as_str()) {
                    Some("favourites") => ledger::games(&conn, &id)?,
                    _ => Vec::new(),
                },
                same_quotes: ledger::same_quotes(&conn, &id)?,
                markouts: ledger::markouts(&conn, &id, Mode::Paper)?,
                quoting: QuotingNet::of(&quoted),
                quoted,
                id,
                intents,
                last_intent,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_runs_only_on_its_host() {
        assert!(runs_here(None, "x"));
        assert!(runs_here(Some("poly"), "poly"));
        assert!(runs_here(Some("poly"), "POLY.local"));
        assert!(!runs_here(Some("poly"), "Maximilians-MacBook-Pro.local"));
        assert!(!runs_here(Some("poly"), "poly2"));
        // A machine whose name can't be read runs nothing.
        assert!(!runs_here(Some("poly"), ""));
    }

    #[tokio::test]
    async fn run_refuses_another_host_without_taking_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let paths = EnginePaths::under(dir.path(), dir.path());
        let cfg = EngineConfig {
            host: Some("no-such-host".into()),
            market_ws_url: None,
            ..Default::default()
        };
        let client = Arc::new(PolyClient::new_test(
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
            "http://127.0.0.1:9",
        ));
        let err = run(client, cfg, Vec::new(), &paths, Some(1), &|_| {})
            .await
            .unwrap_err();
        assert!(
            err.starts_with("the engine runs on no-such-host, not on "),
            "{err}"
        );
        // Refused before it claimed the engine or opened the ledger.
        assert!(!paths.lock.exists());
        assert!(!paths.db.exists());
    }

    #[test]
    fn an_unlisted_strategy_runs_on_paper() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("strategies_state.json");
        assert!(load_modes(&state).is_empty());
        assert_eq!(Mode::default(), Mode::Paper);

        set_mode(&state, "a", Mode::Off).unwrap();
        set_mode(&state, "b", Mode::Paper).unwrap();
        let modes = load_modes(&state);
        assert_eq!(modes.get("a"), Some(&Mode::Off));
        assert_eq!(modes.get("b"), Some(&Mode::Paper));
        assert_eq!(modes.get("c"), None);
    }

    #[test]
    fn live_a_day_is_judged_on_what_the_exchange_counts() {
        let dir = tempfile::tempdir().unwrap();
        let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
        let now: DateTime<Utc> = "2026-12-17T23:33:00Z".parse().unwrap();
        // The strategy's own estimates: $0.92 live, $0.40 on paper.
        for (mode, usd) in [(Mode::Live, 0.92), (Mode::Paper, 0.40)] {
            let accrual = strategy::Accrual {
                condition_id: "c".into(),
                usd,
                note: String::new(),
            };
            ledger::record_accruals(&conn, "pilot", mode, &[accrual], None, now).unwrap();
        }
        // The exchange counted $0.97 for the wallet, `mins` ago.
        let read = |day: &str, mins: i64| Earned {
            day: day.into(),
            usd: 0.97,
            at: now - chrono::Duration::minutes(mins),
        };
        let accrued = |mode, earned: Option<Earned>| {
            accrued_today(&conn, "pilot", mode, earned.as_ref(), now).unwrap()
        };
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(
            accrued(Mode::Live, Some(read("2026-12-17", 1))),
            0.97
        ));
        // Not read, read too long ago, or for the day before: the estimate.
        assert!(close(accrued(Mode::Live, None), 0.92));
        assert!(close(
            accrued(Mode::Live, Some(read("2026-12-17", 11))),
            0.92
        ));
        assert!(close(
            accrued(Mode::Live, Some(read("2026-12-16", 1))),
            0.92
        ));
        // On paper nothing is paid: the estimate is all there is.
        assert!(close(
            accrued(Mode::Paper, Some(read("2026-12-17", 1))),
            0.40
        ));
    }

    #[test]
    fn a_newer_or_broken_state_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("strategies_state.json");
        std::fs::write(&state, r#"{"version": 99, "modes": {"a": "off"}}"#).unwrap();
        assert!(load_modes(&state).is_empty());
        std::fs::write(&state, "not json").unwrap();
        assert!(load_modes(&state).is_empty());
    }

    #[tokio::test]
    async fn a_fill_is_marked_once_its_horizon_has_passed() {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::tempdir().unwrap();
        let mut conn = ledger::open(&dir.path().join("engine.db")).unwrap();
        let now = Utc::now();
        // Two hours ago: 10 shares bought at 0.47, and 10 sold at 0.60.
        let then = now - chrono::Duration::hours(2);
        for (token, side, price) in [
            ("bought", crate::types::Side::Buy, 0.47),
            ("sold", crate::types::Side::Sell, 0.60),
        ] {
            let intent = Intent {
                token_id: token.into(),
                condition_id: "c".into(),
                event_slug: "e".into(),
                outcome: "Yes".into(),
                side,
                limit_price: price,
                size: 10.0,
                order_type: OrderType::Gtc,
                label: "Question? — Yes".into(),
                context: serde_json::Value::Null,
            };
            let id = ledger::record_intent(
                &conn,
                "book",
                Mode::Paper,
                &intent,
                then,
                IntentStatus::Filled,
                None,
            )
            .unwrap();
            ledger::record_fill(
                &conn,
                id,
                "book",
                Mode::Paper,
                &intent,
                then,
                price,
                10.0,
                0.0,
            )
            .unwrap();
        }
        // An hour after the fills both tokens stood at 0.40.
        let server = MockServer::start().await;
        let an_hour_on = (then.timestamp() + 3600).to_string();
        Mock::given(method("GET"))
            .and(path("/v2/prices-history"))
            .and(query_param("as_of", an_hour_on.as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "data": [{ "timestamp": 1, "price": 0.40 }] }),
                ),
            )
            .expect(2)
            .mount(&server)
            .await;
        let uri = server.uri();
        let client = PolyClient::new_test(&uri, &uri, &uri);

        mark_fills(&mut conn, &client, now).await.unwrap();
        // Marked once; the day's horizon has not come.
        mark_fills(&mut conn, &client, now).await.unwrap();

        let marks = ledger::markouts(&conn, "book", Mode::Paper).unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!((marks[0].horizon_secs, marks[0].fills), (3600, 2));
        // The buy is 7¢ a share under water, the sale 20¢ ahead: +$1.30 on
        // 20 shares.
        assert!((marks[0].usd - 1.30).abs() < 1e-9, "{}", marks[0].usd);
        assert!((marks[0].per_share - 0.065).abs() < 1e-9);
        assert_eq!(marks[0].label(), "1h +6.5¢/share (+$1.30, 2 fills)");
        // The market's worst: the buy, 7¢ under water.
        let worst = ledger::worst_markouts(&conn, "book", Mode::Paper, 3600).unwrap();
        assert_eq!(worst.len(), 1);
        assert_eq!(
            (worst[0].condition_id.as_str(), worst[0].event_slug.as_str()),
            ("c", "e")
        );
        assert!((worst[0].per_share + 0.07).abs() < 1e-9, "{worst:?}");
        assert!(ledger::worst_markouts(&conn, "book", Mode::Live, 3600)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn holdings_net_sells_and_date_from_the_latest_buy() {
        let dir = tempfile::tempdir().unwrap();
        let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
        let now = Utc::now();
        let fill = |token: &str, side, size: f64, price: f64, hours_ago: i64| {
            let intent = Intent {
                token_id: token.into(),
                condition_id: "c".into(),
                event_slug: "e".into(),
                outcome: "Yes".into(),
                side,
                limit_price: 0.5,
                size,
                order_type: OrderType::Gtc,
                label: "Question? — Yes".into(),
                context: serde_json::Value::Null,
            };
            let at = now - chrono::Duration::hours(hours_ago);
            let id = ledger::record_intent(
                &conn,
                "book",
                Mode::Live,
                &intent,
                at,
                IntentStatus::Filled,
                None,
            )
            .unwrap();
            ledger::record_fill(&conn, id, "book", Mode::Live, &intent, at, price, size, 0.0)
                .unwrap();
        };
        fill("held", Side::Buy, 20.0, 0.50, 30);
        fill("held", Side::Buy, 10.0, 0.80, 5);
        fill("held", Side::Sell, 12.0, 0.70, 2);
        fill("flat", Side::Buy, 20.0, 0.50, 3);
        fill("flat", Side::Sell, 20.0, 0.50, 1);

        let held = ledger::holdings(&conn, "book", Mode::Live).unwrap();
        assert_eq!(held.len(), 1);
        let h = &held[0];
        assert_eq!(
            (
                h.token_id.as_str(),
                h.condition_id.as_str(),
                h.label.as_str()
            ),
            ("held", "c", "Question? — Yes")
        );
        assert!((h.shares - 18.0).abs() < 1e-9);
        // The buys' average price: (20 × 0.50 + 10 × 0.80) / 30.
        assert!((h.cost - 0.60).abs() < 1e-9, "{}", h.cost);
        let since = (now - h.bought_at).num_minutes();
        assert!((5 * 60 - 1..=5 * 60 + 1).contains(&since), "{since}");
        assert!(ledger::holdings(&conn, "book", Mode::Paper)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn estimated_rewards_are_set_against_settled_fills_market_by_market() {
        let dir = tempfile::tempdir().unwrap();
        let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
        let now = Utc::now();
        let accrual = |condition_id: &str, usd: f64| strategy::Accrual {
            condition_id: condition_id.into(),
            usd,
            note: String::new(),
        };
        // Two markets quoted for two days each: $3 and $1 a day.
        for day in [now - chrono::Duration::days(1), now] {
            let both = [accrual("quiet", 3.0), accrual("hit", 1.0)];
            ledger::record_accruals(&conn, "book", Mode::Paper, &both, None, day).unwrap();
        }
        // In `hit` a quote filled — 20 shares at 0.47 — and resolved No.
        let intent = Intent {
            token_id: "hit-yes".into(),
            condition_id: "hit".into(),
            event_slug: "e".into(),
            outcome: "Yes".into(),
            side: crate::types::Side::Buy,
            limit_price: 0.47,
            size: 20.0,
            order_type: OrderType::Gtc,
            label: "Will it? — Yes".into(),
            context: serde_json::Value::Null,
        };
        let id = ledger::record_intent(
            &conn,
            "book",
            Mode::Paper,
            &intent,
            now,
            IntentStatus::Filled,
            None,
        )
        .unwrap();
        ledger::record_fill(
            &conn,
            id,
            "book",
            Mode::Paper,
            &intent,
            now,
            0.47,
            20.0,
            0.0,
        )
        .unwrap();

        // Before it settles the fill is open and in no figure.
        let open = ledger::quoted_markets(&conn, "book", Mode::Paper).unwrap();
        let net = QuotingNet::of(&open).unwrap();
        assert_eq!((net.fills, net.open_fills, net.fill_pnl), (1, 1, 0.0));
        assert_eq!(net.break_even_rate, None);

        ledger::settle(&conn, "hit", "No", now).unwrap();
        let markets = ledger::quoted_markets(&conn, "book", Mode::Paper).unwrap();
        // Worst first: `hit` lost 20 × 0.47 against $2 of estimate.
        assert_eq!(markets[0].condition_id, "hit");
        assert_eq!(markets[0].label, "Will it?");
        assert_eq!((markets[0].quote_days, markets[0].fills), (2, 1));
        assert!((markets[0].net() - (2.0 - 9.4)).abs() < 1e-9);
        assert!((markets[1].net() - 6.0).abs() < 1e-9);

        let net = QuotingNet::of(&markets).unwrap();
        assert!((net.est_rewards - 8.0).abs() < 1e-9);
        assert!((net.net - (8.0 - 9.4)).abs() < 1e-9);
        // One fill in four market-days is 25 per 100; $8 pays for 8 / 9.4
        // fills in those four days, 21.3 per 100.
        assert_eq!(net.fill_rate, Some(25.0));
        let break_even = net.break_even_rate.unwrap();
        assert!((break_even - 100.0 * (8.0 / 9.4) / 4.0).abs() < 1e-9);
        assert_eq!(
            net.parts(),
            [
                "+8.00 est. rewards",
                "-9.40 on settled fills",
                "net -1.40",
                "1 fill in 4 market-days (25.0 per 100)",
                "breaks even at 21.3 per 100",
            ]
        );
        // A strategy that estimates nothing has no such figure.
        assert_eq!(QuotingNet::of(&[]), None);
    }

    #[test]
    fn only_one_claim_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("engine.lock");
        assert!(!is_running(&lock));
        let first = claim(&lock).unwrap();
        assert_eq!(claim(&lock).err().unwrap(), "the engine is already running");
        assert!(is_running(&lock));
        drop(first);
        assert!(!is_running(&lock));
        assert!(claim(&lock).is_ok());
    }
}
