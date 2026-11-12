//! The strategy engine: runs every configured strategy on a timer, passes
//! each intent through risk, fills it on paper, and settles the fills when
//! their markets resolve.
//!
//! One runner at a time holds `engine.lock`; `poly engine run` and (later)
//! the TUI are both front ends to [`run`]. Modes live in
//! `strategies_state.json`, which the runner re-reads every tick, so any
//! front end can switch a strategy without talking to the runner.

pub mod broker;
pub mod ledger;
pub mod registry;
pub mod risk;
pub mod stats;
pub mod strategy;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::client::PolyClient;
use crate::engine::broker::{Execution, PaperBroker};
use crate::engine::ledger::IntentStatus;
use crate::engine::registry::{EngineConfig, Instance};
use crate::engine::strategy::{Intent, TickContext};

/// How a strategy trades. A strategy the state file doesn't mention runs on
/// paper: being configured is the request to collect a trail.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    #[default]
    Paper,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Paper => "paper",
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

// ── Run loop ──────────────────────────────────────────────────────────────────

/// Runs the engine until `max_ticks` evaluations have run (`None`: forever).
/// `log` receives one line per thing worth telling the operator. Fails when
/// another engine holds the lock or the ledger can't be written — without
/// its books the engine can't enforce a single limit.
pub async fn run(
    client: Arc<PolyClient>,
    cfg: EngineConfig,
    mut instances: Vec<Instance>,
    paths: &EnginePaths,
    max_ticks: Option<u64>,
    log: &(dyn Fn(&str) + Sync),
) -> Result<(), String> {
    let _claim = claim(&paths.lock)?;
    let mut conn = ledger::open(&paths.db).map_err(|e| format!("ledger: {e}"))?;
    let mut broker = PaperBroker::default();
    let mut tick: u64 = 0;
    let mut last_settle: Option<DateTime<Utc>> = None;

    loop {
        let modes = load_modes(&paths.state);
        for inst in &mut instances {
            let mode = modes.get(&inst.id).copied().unwrap_or_default();
            if mode == Mode::Off {
                continue;
            }
            let ctx = TickContext {
                client: client.clone(),
                now: Utc::now(),
                tick,
                stake_usd: inst.risk.per_order_usd,
            };
            let intents = match inst.strategy.evaluate(&ctx).await {
                Ok(intents) => intents,
                Err(e) => {
                    tracing::warn!("engine: strategy '{}' failed: {e}", inst.id);
                    log(&format!("{}: evaluation failed: {e}", inst.id));
                    continue;
                }
            };
            for intent in &intents {
                handle_intent(
                    &mut conn,
                    &mut broker,
                    &client,
                    &cfg,
                    inst,
                    mode,
                    intent,
                    log,
                )
                .await
                .map_err(|e| format!("ledger: {e}"))?;
            }
        }

        let now = Utc::now();
        let settle_due =
            last_settle.is_none_or(|at| (now - at).num_seconds() >= cfg.settle_secs as i64);
        if settle_due {
            settle_open(&mut conn, &client, log)
                .await
                .map_err(|e| format!("ledger: {e}"))?;
            last_settle = Some(now);
        }

        tick += 1;
        if max_ticks.is_some_and(|max| tick >= max) {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(cfg.tick_secs)).await;
    }
}

/// Risk, then broker, then the books — for one intent.
// `&mut Connection`, not `&`: a shared reference held across an await would
// make the engine's future `!Send` (`Connection` is `Send` but not `Sync`).
#[allow(clippy::too_many_arguments)]
async fn handle_intent(
    conn: &mut Connection,
    broker: &mut PaperBroker,
    client: &PolyClient,
    cfg: &EngineConfig,
    inst: &Instance,
    mode: Mode,
    intent: &Intent,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<()> {
    let now = Utc::now();
    let state = ledger::portfolio_state(
        conn,
        &inst.id,
        mode,
        &intent.condition_id,
        &intent.event_slug,
        inst.risk.kill_trailing_n,
        now,
    )?;
    if let Err(reason) = risk::approve(&inst.risk, cfg.max_total_exposure_usd, intent, &state) {
        ledger::record_intent(
            conn,
            &inst.id,
            mode,
            intent,
            now,
            IntentStatus::Rejected,
            Some(&reason),
        )?;
        log(&format!(
            "{}: rejected {} — {reason}",
            inst.id, intent.label
        ));
        return Ok(());
    }
    let held = ledger::position(conn, &inst.id, mode, &intent.token_id)?;
    let (status, fill, reason) = match broker.execute(client, intent, held).await {
        Execution::Filled(fill) => (IntentStatus::Filled, Some(fill), None),
        Execution::Partial(fill) => (IntentStatus::Partial, Some(fill), None),
        Execution::Unfilled(reason) => (IntentStatus::Unfilled, None, Some(reason)),
        Execution::Rejected(reason) => (IntentStatus::Rejected, None, Some(reason)),
    };
    let now = Utc::now();
    let tx = conn.transaction()?;
    let intent_id =
        ledger::record_intent(&tx, &inst.id, mode, intent, now, status, reason.as_deref())?;
    if let Some(fill) = &fill {
        ledger::record_fill(
            &tx, intent_id, &inst.id, mode, intent, now, fill.price, fill.size, fill.fee,
        )?;
    }
    tx.commit()?;
    match (fill, reason) {
        (Some(fill), _) => log(&format!(
            "{}: {} {} {:.2} @ {:.3} (fee ${:.3}) — {}",
            inst.id,
            mode.as_str(),
            intent.side,
            fill.size,
            fill.price,
            fill.fee,
            intent.label
        )),
        (None, Some(reason)) => log(&format!(
            "{}: {} {} — {reason}",
            inst.id,
            status.as_str(),
            intent.label
        )),
        (None, None) => {}
    }
    Ok(())
}

/// Settles the fills of every market that has resolved since the last pass.
async fn settle_open(
    conn: &mut Connection,
    client: &PolyClient,
    log: &(dyn Fn(&str) + Sync),
) -> rusqlite::Result<()> {
    for condition_id in ledger::open_conditions(conn)? {
        match client.get_market_resolution(&condition_id).await {
            Ok(Some(res)) => {
                let n = ledger::settle(conn, &condition_id, &res.resolution, Utc::now())?;
                log(&format!(
                    "settled {n} fill(s): {} → {}",
                    res.question, res.resolution
                ));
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
    /// Intents per status (`filled`, `partial`, `unfilled`, `rejected`).
    pub intents: HashMap<String, u64>,
    pub last_intent: Option<String>,
    pub stats: stats::Stats,
}

/// Reports every configured strategy (`configured`: id and kind), plus any
/// the ledger still has books for.
pub fn report(
    paths: &EnginePaths,
    configured: &[(String, String)],
    now: DateTime<Utc>,
) -> rusqlite::Result<Vec<StrategyReport>> {
    let conn = ledger::open(&paths.db)?;
    let modes = load_modes(&paths.state);
    let mut ids: Vec<(String, Option<String>)> = configured
        .iter()
        .map(|(id, kind)| (id.clone(), Some(kind.clone())))
        .collect();
    for id in ledger::known_strategies(&conn)? {
        if !ids.iter().any(|(known, _)| *known == id) {
            ids.push((id, None));
        }
    }
    ids.into_iter()
        .map(|(id, kind)| {
            let (intents, last_intent) = ledger::intent_counts(&conn, &id, Mode::Paper)?;
            let positions = ledger::positions(&conn, &id, Mode::Paper)?;
            Ok(StrategyReport {
                mode: modes.get(&id).copied().unwrap_or_default(),
                stats: stats::compute(&positions, now),
                id,
                kind,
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
    fn a_newer_or_broken_state_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("strategies_state.json");
        std::fs::write(&state, r#"{"version": 99, "modes": {"a": "off"}}"#).unwrap();
        assert!(load_modes(&state).is_empty());
        std::fs::write(&state, "not json").unwrap();
        assert!(load_modes(&state).is_empty());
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
