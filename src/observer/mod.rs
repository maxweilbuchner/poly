//! Weather-market observer & METAR-triggered stop-loss.
//!
//! The observer polls METAR (aviation weather) for held weather markets,
//! tracks the running daily maximum temperature at each station, and
//! classifies positions as `Safe | Winning | SoftAdverse | HardKill` so a
//! downstream executor can exit irreversibly-losing positions. See
//! `/Users/maximilian/Downloads/weather_observer_spec.md` for the full spec.
//!
//! This first slice (PR 1) contains only pure logic: TOML config, the METAR
//! parser, the signal engine, the exit-state machine, and JSON persistence.
//! No network calls, no orders. PR 2 adds the polling runtime and a read-only
//! TUI tab; PR 3 wires the executor.

pub mod audit;
pub mod config;
pub mod discover;
pub mod executor;
pub mod metar;
pub mod persist;
pub mod runtime;
pub mod signal;
pub mod state;

pub use audit::{AuditKind, AuditLog, AuditRecord};
pub use config::{ExecutionConfig, ExecutionMode, MarketConfig, ObserverConfig};
pub use discover::auto_discover_markets;
pub use metar::{fetch_observations, is_implausible, parse_metar, MetarObservation};
pub use persist::{load_exit_states, replay_observed_max, save_exit_states};
pub use runtime::{initial_snapshot, spawn_observer_runtime};
pub use signal::{classify, PositionStatus};
pub use state::{
    bucket_index_of, Bucket, ExitState, ObserverSnapshot, PositionSide, WatchedMarketSnapshot,
    WatchedPosition,
};
