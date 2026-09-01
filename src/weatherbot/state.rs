//! Domain state for the weather entry bot: which temperature metric a market
//! resolves on, the per-bracket entry lifecycle, the emitted entry signal, and
//! the snapshot rendered by the TUI tab.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::observer::state::Bucket;

/// The unit a market's brackets are expressed in. METAR readings are always
/// °C, so the classifier converts the observed extreme into this unit before
/// comparing it against the ladder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TempUnit {
    Celsius,
    Fahrenheit,
}

impl TempUnit {
    pub fn symbol(&self) -> &'static str {
        match self {
            TempUnit::Celsius => "°C",
            TempUnit::Fahrenheit => "°F",
        }
    }

    /// Convert an integer °C reading into this unit (rounded to the nearest
    /// degree). °F has finer resolution than °C, so this never collides
    /// adjacent °F brackets.
    pub fn celsius_to_native(&self, c: i32) -> i32 {
        match self {
            TempUnit::Celsius => c,
            TempUnit::Fahrenheit => (c as f64 * 9.0 / 5.0 + 32.0).round() as i32,
        }
    }

    /// Convert a °C float (e.g. a forecast anchor) into this unit.
    pub fn celsius_f_to_native(&self, c: f64) -> f64 {
        match self {
            TempUnit::Celsius => c,
            TempUnit::Fahrenheit => c * 9.0 / 5.0 + 32.0,
        }
    }

    /// Scale a °C safety margin into this unit. We `ceil` so a °F market is
    /// held to at least the same physical margin as its °C config value.
    pub fn margin_from_celsius(&self, m: i32) -> i32 {
        match self {
            TempUnit::Celsius => m,
            TempUnit::Fahrenheit => (m as f64 * 9.0 / 5.0).ceil() as i32,
        }
    }
}

/// Render a bucket's label in the given unit. Mirrors `Bucket::label` (which is
/// °C-only) but honours °F markets.
pub fn bracket_label(bucket: &Bucket, unit: TempUnit) -> String {
    let s = unit.symbol();
    match (bucket.lower, bucket.upper) {
        (None, Some(u)) => format!("≤{}{}", u, s),
        (Some(l), None) => format!("≥{}{}", l, s),
        (Some(l), Some(u)) if l == u => format!("{}{}", l, s),
        (Some(l), Some(u)) => format!("{}–{}{}", l, u, s),
        (None, None) => "any".to_string(),
    }
}

/// Which daily extreme a market resolves against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TempMetric {
    Highest,
    Lowest,
}

impl TempMetric {
    pub fn label(&self) -> &'static str {
        match self {
            TempMetric::Highest => "Highest",
            TempMetric::Lowest => "Lowest",
        }
    }
    /// One-char column tag.
    pub fn short(&self) -> &'static str {
        match self {
            TempMetric::Highest => "H",
            TempMetric::Lowest => "L",
        }
    }
}

/// Per-bracket entry lifecycle. Persisted so a restart never double-buys and
/// never forgets an in-flight buy. Keyed by the bracket's YES token id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryState {
    /// Nothing has fired for this bracket.
    #[default]
    Idle,
    /// A lock+price signal fired; pre-trade checks not yet complete.
    Triggered,
    /// Buy submitted; carries partial-fill progress.
    Submitting { filled_size: f64 },
    /// Bracket bought.
    Bought { filled_size: f64 },
    /// A guard refused the buy (reason for the row/detail).
    Blocked { reason: String },
}

impl EntryState {
    /// True if the executor must refuse a new order — already bought, or an
    /// attempt is in-flight. **Never buy the same bracket twice.**
    pub fn is_terminal_or_pending(&self) -> bool {
        matches!(
            self,
            EntryState::Submitting { .. } | EntryState::Bought { .. }
        )
    }
}

/// A fully-formed buy suggestion: the bracket is locked and priced in-band.
#[derive(Clone, Debug, PartialEq)]
pub struct EntrySignal {
    /// Stable per-market group key `"{icao}-{date}-{H|L}"`.
    pub group_key: String,
    /// The bracket's real binary-market condition id (not the group key).
    pub bracket_condition_id: String,
    /// CLOB YES token id to buy.
    pub token_id: String,
    pub neg_risk: bool,
    pub city: String,
    pub icao: String,
    pub metric: TempMetric,
    pub bracket_label: String,
    pub observed_extreme_c: i32,
    /// Degrees of headroom to the adjacent bracket's flip point at signal
    /// time; `None` for an open-ended winning bracket. Audit context.
    pub headroom_deg: Option<i32>,
    /// Hours until resolution at signal time; `None` when the market has no
    /// parseable end date. Gates the executor's entry window.
    pub hours_to_resolution: Option<f64>,
    /// YES ask used to compute edge — what the executor will try to cross.
    pub price: f64,
    /// `1.00 - price`: riskless edge if the lock holds.
    pub edge_to_one: f64,
}

/// One bracket of a market's ladder, priced, for the ladder histogram panel.
#[derive(Clone, Debug)]
pub struct LadderBucket {
    /// Bracket label in the market's native unit (see [`bracket_label`]).
    pub label: String,
    /// Best YES ask; `None` when the bracket is unpriced on the snapshot.
    pub price: Option<f64>,
}

/// One row in the WeatherBot tab.
#[derive(Clone, Debug)]
pub struct WatchedEntryMarket {
    pub group_key: String,
    pub city: String,
    pub icao: String,
    pub date: NaiveDate,
    pub metric: TempMetric,
    pub observed_extreme_c: Option<i32>,
    pub winning_bracket_label: Option<String>,
    pub price: Option<f64>,
    pub edge_to_one: Option<f64>,
    pub signal: Option<EntrySignal>,
    pub entry_state: EntryState,
    pub feed_fresh: bool,
    pub latest_metar_at: Option<DateTime<Utc>>,
    /// True iff a new METAR landed since the user last viewed the tab.
    pub has_unseen_poll: bool,
    /// The market's full bracket ladder, ascending, for the histogram panel.
    pub ladder: Vec<LadderBucket>,
    /// Index into `ladder` of the bracket containing the observed extreme.
    /// Computed whether or not the market is locked — a reading that has landed
    /// somewhere other than the favored bracket is exactly what the panel is
    /// for. `None` before the first observation, or when it falls off the ladder.
    pub observed_index: Option<usize>,
    /// Degrees to the adjacent bracket's flip point; `Some` only once the lock
    /// gates have run and produced a verdict.
    pub headroom_deg: Option<i32>,
    /// Hours until this ladder's market resolves; `None` when the end date is
    /// missing or unparseable. Drives the entry-window countdown strip and is
    /// the same quantity the executor's window gate reads.
    pub hours_to_resolution: Option<f64>,
}

/// Snapshot of the whole weather bot for the TUI render loop.
#[derive(Clone, Debug, Default)]
pub struct WeatherBotSnapshot {
    pub rows: Vec<WatchedEntryMarket>,
    /// True iff the user has hit the kill switch (default true on launch).
    pub disarmed: bool,
    /// Realized paper PnL (USD) over resolved shadow trades.
    pub paper_realized: f64,
    /// Open paper positions not yet resolved.
    pub paper_open_count: usize,
    /// Win rate over resolved paper trades, if any have resolved.
    pub paper_win_rate: Option<f64>,
    /// The live entry window as `(min_hours, max_hours)` to resolution, copied
    /// from the executor config so the TUI can count down to it without
    /// re-reading `weatherbot.toml`.
    pub entry_window: (f64, f64),
}

/// Live quote for one bracket, plumbed from the markets snapshot into the
/// classifier loop so the hot path never touches the CLOB.
#[derive(Clone, Debug)]
pub struct BracketQuote {
    pub yes_token: String,
    pub yes_ask: f64,
    pub neg_risk: bool,
}

/// A discovered watched market keyed for runtime bookkeeping. `tz` is carried
/// so the classifier can compute the local hour for the lock window.
#[derive(Clone, Debug)]
pub struct WatchedKey {
    pub group_key: String,
    pub icao: String,
    pub date: NaiveDate,
    pub metric: TempMetric,
    pub tz: Tz,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_state_terminal_or_pending() {
        assert!(!EntryState::Idle.is_terminal_or_pending());
        assert!(!EntryState::Triggered.is_terminal_or_pending());
        assert!(EntryState::Submitting { filled_size: 0.0 }.is_terminal_or_pending());
        assert!(EntryState::Bought { filled_size: 5.0 }.is_terminal_or_pending());
        assert!(!EntryState::Blocked {
            reason: "ceiling".into()
        }
        .is_terminal_or_pending());
    }

    #[test]
    fn entry_state_serde_roundtrip() {
        let s = EntryState::Bought { filled_size: 7.5 };
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, r#"{"kind":"bought","filled_size":7.5}"#);
        let back: EntryState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn metric_tags() {
        assert_eq!(TempMetric::Highest.short(), "H");
        assert_eq!(TempMetric::Lowest.short(), "L");
    }

    #[test]
    fn temp_unit_conversions() {
        assert_eq!(TempUnit::Celsius.celsius_to_native(24), 24);
        assert_eq!(TempUnit::Fahrenheit.celsius_to_native(24), 75); // 75.2 → 75
        assert_eq!(TempUnit::Fahrenheit.celsius_to_native(25), 77); // 77.0
                                                                    // Adjacent °C map to distinct °F (no collision).
        assert_ne!(
            TempUnit::Fahrenheit.celsius_to_native(24),
            TempUnit::Fahrenheit.celsius_to_native(25)
        );
        assert_eq!(TempUnit::Celsius.margin_from_celsius(1), 1);
        assert_eq!(TempUnit::Fahrenheit.margin_from_celsius(1), 2); // ceil(1.8)
        assert_eq!(TempUnit::Fahrenheit.symbol(), "°F");
    }

    #[test]
    fn fahrenheit_bracket_label() {
        let b = Bucket {
            yes_token_id: "y".into(),
            no_token_id: None,
            lower: Some(76),
            upper: None,
        };
        assert_eq!(bracket_label(&b, TempUnit::Fahrenheit), "≥76°F");
        assert_eq!(bracket_label(&b, TempUnit::Celsius), "≥76°C");
    }
}
