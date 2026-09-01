//! Weather-market *entry* bot — the buy-side counterpart to the observer.
//!
//! The observer is the exit side: METAR-driven stop-loss sells on positions
//! the user already holds. The weather bot is the entry side: it auto-discovers
//! every open high/low °C temperature ladder, detects when a city's daily
//! extreme has *locked in* the winning bracket, and — when that bracket still
//! trades a few percent below $1.00 — flags (disarmed) or auto-buys (armed) the
//! near-riskless favorite.
//!
//! It reuses the observer's pure METAR/bucket machinery (`observer::metar`,
//! `observer::state::{Bucket, bucket_index_of}`) and copies the small private
//! executor helpers rather than pub-widening them, since the two executors
//! (sell vs. buy) will diverge.
//!
//! On every launch the bot starts **disarmed** — arm/disarm is the single
//! live/paper switch, so money is never spent until the user consciously arms
//! the tab. A disarmed bot still paper-trades. An always-on paper ledger
//! records would-be fills and resolves them to a running PnL/win-rate so the
//! lock heuristic builds a measurable track record before going live.

pub mod alert;
pub mod audit;
pub mod config;
pub mod discover;
pub mod executor;
pub mod persist;
pub mod runtime;
pub mod signal;
pub mod state;

pub use alert::{Alert, AlertKind, Alerter};
pub use config::{EntryExecutionConfig, WeatherBotConfig};
pub use discover::{discover_open_temp_markets, WeatherBotMarket, WeatherBracket};
pub use executor::{spawn_entry_executor, EntryEvent, EntryStateMap, PaperLedger};
pub use persist::{
    is_implausible_low, load_entry_states, load_paper_ledger, paper_tally, replay_observed_min,
    replay_observed_min_guarded, save_entry_states, save_paper_ledger, PaperOutcome, PaperTally,
    PaperTrade,
};
pub use runtime::{initial_snapshot, spawn_weatherbot_runtime};
pub use signal::{detect_lock, entry_signal, EntryContext, LockState};
pub use state::{
    BracketQuote, EntrySignal, EntryState, TempMetric, WatchedEntryMarket, WatchedKey,
    WeatherBotSnapshot,
};
