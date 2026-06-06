//! Mirror copy-trade bot — follows one leader wallet's fills in a single city's
//! temperature-ladder markets and replays them onto our own (tiny) account.
//!
//! Same shape and conventions as the `weatherbot`/`observer` bots: disarmed +
//! dry-run default, always-on paper ledger, per-position idempotent state
//! persisted to JSON, append-only JSONL audit log, and an `Arc<AtomicBool>` kill
//! switch where real money requires BOTH `mode==Auto` AND `!disarmed`.
//!
//! Temperature primitives are reused wholesale from the weather bot — the Mirror
//! bot trades the exact same ladders.

pub mod audit;
pub mod config;
pub mod discover;
pub mod executor;
pub mod persist;
pub mod runtime;
pub mod signal;
pub mod state;

pub use crate::weatherbot::state::{bracket_label, TempMetric, TempUnit};

pub use config::{MirrorConfig, MirrorExecutionConfig, MirrorMode};
pub use discover::discover_city_ladders;
pub use executor::{spawn_mirror_executor, MirrorEvent, MirrorStateMap, PaperLedger};
pub use runtime::{initial_snapshot, spawn_mirror_runtime};
pub use signal::{evaluate_buy, evaluate_sell, LeaderBook, LeaderFill, MirrorContext};
pub use state::{MirrorPositionState, MirrorSignal, MirrorSnapshot, WatchedKey, WatchedMirrorRow};
