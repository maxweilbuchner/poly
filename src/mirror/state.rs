//! Domain state for the Mirror copy-trade bot: the per-position lifecycle
//! (which adds an exit/sell leg on top of the weather bot's buy-only one), the
//! emitted mirror signal, and the snapshot rendered by the TUI tab.
//!
//! Temperature primitives (`TempMetric`, `TempUnit`, `bracket_label`) are reused
//! from the weather bot — the Mirror bot trades the same temperature ladders.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::types::Side;

/// Per-position lifecycle, keyed by the bracket's real binary-market condition
/// id. Persisted so a restart never double-acts and never forgets an in-flight
/// order. Unlike the weather bot's buy-only `EntryState`, this carries an exit
/// (sell) leg because the Mirror bot follows the leader *out* as well as *in*.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MirrorPositionState {
    /// Nothing has fired for this market.
    #[default]
    Idle,
    /// A buy signal fired; pre-trade checks not yet complete.
    Triggered,
    /// Buy submitted; carries partial-fill progress.
    Submitting { filled_size: f64 },
    /// We hold the bracket (mirrored the leader's entry).
    Bought { filled_size: f64 },
    /// Exit (sell) submitted; carries partial-fill progress.
    Exiting { filled_size: f64 },
    /// We exited the bracket (mirrored the leader's exit), or it resolved.
    Sold { filled_size: f64 },
    /// A guard refused the action (reason for the row/detail).
    Blocked { reason: String },
}

impl MirrorPositionState {
    /// True if a buy must be refused — already entered, exiting, sold, or a buy
    /// is in-flight. **Never enter the same market twice.**
    pub fn blocks_new_buy(&self) -> bool {
        matches!(
            self,
            MirrorPositionState::Submitting { .. }
                | MirrorPositionState::Bought { .. }
                | MirrorPositionState::Exiting { .. }
                | MirrorPositionState::Sold { .. }
        )
    }

    /// True if we currently hold the bracket and could mirror an exit.
    pub fn is_held(&self) -> bool {
        matches!(self, MirrorPositionState::Bought { .. })
    }
}

/// A fully-formed copy action derived from the leader's netted fills.
#[derive(Clone, Debug, PartialEq)]
pub enum MirrorSignal {
    /// Mirror the leader *into* a bracket.
    Buy {
        condition_id: String,
        /// CLOB YES token id to buy.
        token_id: String,
        neg_risk: bool,
        bracket_label: String,
        /// The leader's most-recent fill price (anchors the slippage guard).
        leader_price: f64,
        /// Net shares the leader accumulated in-window (anchors the depth guard).
        leader_trigger_size: f64,
        /// Realized daily extreme (°C) at signal time, if known.
        observed_extreme_c: Option<i32>,
    },
    /// Mirror the leader *out* of a bracket we hold.
    Sell {
        condition_id: String,
        token_id: String,
        bracket_label: String,
        leader_price: f64,
    },
}

impl MirrorSignal {
    pub fn condition_id(&self) -> &str {
        match self {
            MirrorSignal::Buy { condition_id, .. } => condition_id,
            MirrorSignal::Sell { condition_id, .. } => condition_id,
        }
    }

    pub fn side(&self) -> Side {
        match self {
            MirrorSignal::Buy { .. } => Side::Buy,
            MirrorSignal::Sell { .. } => Side::Sell,
        }
    }
}

/// One row in the Mirror tab — a market the leader has touched in our city.
#[derive(Clone, Debug)]
pub struct WatchedMirrorRow {
    pub condition_id: String,
    pub bracket_label: String,
    /// Leader's signed net shares in-window (BUY +, SELL −).
    pub leader_net_shares: f64,
    /// Leader's most-recent fill price in this market.
    pub leader_last_price: Option<f64>,
    pub observed_extreme_c: Option<i32>,
    pub our_state: MirrorPositionState,
    /// Shares we currently hold (reconciled from positions), if any.
    pub our_holding: f64,
    pub last_signal: Option<MirrorSignal>,
    pub feed_fresh: bool,
    /// True iff a new leader fill landed since the user last viewed the tab.
    pub has_unseen_fill: bool,
}

/// Snapshot of the whole Mirror bot for the TUI render loop.
#[derive(Clone, Debug, Default)]
pub struct MirrorSnapshot {
    pub rows: Vec<WatchedMirrorRow>,
    /// True iff the user has hit the kill switch (default true on launch).
    pub disarmed: bool,
    /// USD currently deployed across open mirrored positions.
    pub deployed_usd: f64,
    pub deployed_cap_usd: f64,
    /// Realized paper PnL (USD) over resolved shadow trades.
    pub paper_realized: f64,
    /// Open paper positions not yet resolved.
    pub paper_open_count: usize,
    /// Win rate over resolved paper trades, if any have resolved.
    pub paper_win_rate: Option<f64>,
    /// True iff the win-rate circuit breaker has auto-disarmed the bot.
    pub breaker_tripped: bool,
    /// Most-recent leader fill seen (for the header), if any.
    pub last_fill_at: Option<DateTime<Utc>>,
}

/// A discovered watched market keyed for runtime bookkeeping.
#[derive(Clone, Debug)]
pub struct WatchedKey {
    pub condition_id: String,
    pub icao: String,
    pub date: NaiveDate,
    pub metric: super::TempMetric,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buy_is_blocked_once_active() {
        assert!(!MirrorPositionState::Idle.blocks_new_buy());
        assert!(!MirrorPositionState::Triggered.blocks_new_buy());
        assert!(MirrorPositionState::Submitting { filled_size: 0.0 }.blocks_new_buy());
        assert!(MirrorPositionState::Bought { filled_size: 5.0 }.blocks_new_buy());
        assert!(MirrorPositionState::Exiting { filled_size: 0.0 }.blocks_new_buy());
        assert!(MirrorPositionState::Sold { filled_size: 5.0 }.blocks_new_buy());
        assert!(!MirrorPositionState::Blocked {
            reason: "slippage".into()
        }
        .blocks_new_buy());
    }

    #[test]
    fn only_bought_is_held() {
        assert!(MirrorPositionState::Bought { filled_size: 5.0 }.is_held());
        assert!(!MirrorPositionState::Triggered.is_held());
        assert!(!MirrorPositionState::Sold { filled_size: 5.0 }.is_held());
    }

    #[test]
    fn state_serde_roundtrip() {
        let s = MirrorPositionState::Bought { filled_size: 7.5 };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, r#"{"kind":"bought","filled_size":7.5}"#);
        let back: MirrorPositionState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
    }
}
