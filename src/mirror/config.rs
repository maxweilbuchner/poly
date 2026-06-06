//! Config for the Mirror copy-trade bot.
//!
//! The Mirror bot follows one leader wallet's fills in a single city's
//! temperature-ladder markets and replays them onto our own (tiny) account.
//! Like the weather bot it only needs *execution policy* — the leader address,
//! the city ICAO, the net-position threshold that turns his churn into a
//! signal, and the guard rails (slippage band, book-depth floor, per-trade
//! stake, deployed cap, win-rate breaker). Mirrors the weather bot's
//! `serde(default)` pattern so a partial TOML still validates.
//!
//! Defaults to **dry-run** and the runtime additionally starts *disarmed* every
//! launch — money is never spent until the user consciously arms the tab.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How the mirror executor behaves. **Defaults to dry-run.**
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MirrorMode {
    /// Record would-be orders and paper-trade only; never call the CLOB.
    #[default]
    DryRun,
    /// Auto-mirror the leader's fills (subject to every guard).
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorExecutionConfig {
    #[serde(default)]
    pub mode: MirrorMode,
    /// Wallet whose fills we follow.
    #[serde(default = "default_leader_address")]
    pub leader_address: String,
    /// ICAO of the single city we mirror (Wuhan = `ZHHH`).
    #[serde(default = "default_icao")]
    pub icao: String,
    /// How often to poll the leader's activity feed.
    #[serde(default = "default_activity_poll_secs")]
    pub activity_poll_secs: u64,
    /// How many of the leader's most-recent fills to pull each poll.
    #[serde(default = "default_activity_limit")]
    pub activity_limit: usize,
    /// Rolling window (minutes) over which the leader's fills are netted.
    #[serde(default = "default_window_mins")]
    pub window_mins: i64,
    /// Net signed shares the leader must hold within the window before we copy.
    #[serde(default = "default_net_shares_threshold")]
    pub net_shares_threshold: f64,
    /// Most we will pay above the leader's fill price (anti-chase slippage band).
    #[serde(default = "default_slippage_band")]
    pub slippage_band: f64,
    /// Refuse buys above this ask — the CLOB hard max is 0.99.
    #[serde(default = "default_price_ceiling")]
    pub price_ceiling: f64,
    /// Refuse buys below this ask — the CLOB hard min is 0.01.
    #[serde(default = "default_price_floor")]
    pub price_floor: f64,
    /// Target USD per mirrored entry (the 5-share/$1 CLOB floor still applies).
    #[serde(default = "default_per_trade_usd")]
    pub per_trade_usd: f64,
    /// Hard cap on total USD deployed across open mirrored positions.
    #[serde(default = "default_deployed_cap_usd")]
    pub deployed_cap_usd: f64,
    /// Skip a buy if top-of-book ask depth < this ratio of the leader's trigger
    /// size (a thin book is cheap to spoof).
    #[serde(default = "default_min_book_depth_ratio")]
    pub min_book_depth_ratio: f64,
    /// Win-rate breaker only engages after at least this many resolved trades.
    #[serde(default = "default_breaker_min_trades")]
    pub breaker_min_trades: usize,
    /// Auto-disarm if the resolved win-rate drops below this.
    #[serde(default = "default_breaker_win_rate")]
    pub breaker_win_rate: f64,
    /// Refuse to act on METAR data older than this.
    #[serde(default = "default_metar_staleness")]
    pub metar_staleness_secs: u64,
    /// Local hour after which a daily *high* is considered locked in.
    #[serde(default = "default_peak_heat_end_hour")]
    pub peak_heat_end_hour: u32,
    /// Local hour after which a daily *low* is considered locked in.
    #[serde(default = "default_dawn_end_hour")]
    pub dawn_end_hour: u32,
    /// Required °C margin from the bracket edge before a METAR denial is trusted.
    #[serde(default = "default_margin_c")]
    pub margin_c: i32,
}

impl Default for MirrorExecutionConfig {
    fn default() -> Self {
        Self {
            mode: MirrorMode::default(),
            leader_address: default_leader_address(),
            icao: default_icao(),
            activity_poll_secs: default_activity_poll_secs(),
            activity_limit: default_activity_limit(),
            window_mins: default_window_mins(),
            net_shares_threshold: default_net_shares_threshold(),
            slippage_band: default_slippage_band(),
            price_ceiling: default_price_ceiling(),
            price_floor: default_price_floor(),
            per_trade_usd: default_per_trade_usd(),
            deployed_cap_usd: default_deployed_cap_usd(),
            min_book_depth_ratio: default_min_book_depth_ratio(),
            breaker_min_trades: default_breaker_min_trades(),
            breaker_win_rate: default_breaker_win_rate(),
            metar_staleness_secs: default_metar_staleness(),
            peak_heat_end_hour: default_peak_heat_end_hour(),
            dawn_end_hour: default_dawn_end_hour(),
            margin_c: default_margin_c(),
        }
    }
}

fn default_leader_address() -> String {
    "0x919698b19427cbe6945b0dc823f2d9e126a4d934".into()
}
fn default_icao() -> String {
    "ZHHH".into()
}
fn default_activity_poll_secs() -> u64 {
    30
}
fn default_activity_limit() -> usize {
    150
}
fn default_window_mins() -> i64 {
    30
}
fn default_net_shares_threshold() -> f64 {
    5.0
}
fn default_slippage_band() -> f64 {
    0.03
}
fn default_price_ceiling() -> f64 {
    0.99
}
fn default_price_floor() -> f64 {
    0.01
}
fn default_per_trade_usd() -> f64 {
    1.5
}
fn default_deployed_cap_usd() -> f64 {
    60.0
}
fn default_min_book_depth_ratio() -> f64 {
    0.5
}
fn default_breaker_min_trades() -> usize {
    8
}
fn default_breaker_win_rate() -> f64 {
    0.45
}
fn default_metar_staleness() -> u64 {
    2400
}
fn default_peak_heat_end_hour() -> u32 {
    17
}
fn default_dawn_end_hour() -> u32 {
    9
}
fn default_margin_c() -> i32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MirrorConfig {
    #[serde(default)]
    pub execution: MirrorExecutionConfig,
}

impl MirrorConfig {
    /// `$XDG_CONFIG_HOME/poly/mirror.toml`.
    pub fn default_path() -> PathBuf {
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::home_dir()
                    .map(|h| h.join(".config"))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
        base.join("poly").join("mirror.toml")
    }

    /// Load from `path`, falling back to all-defaults if the file is absent.
    /// A *present but malformed* file is a hard error.
    pub fn load_or_default(path: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: MirrorConfig = toml::from_str(&text)
                    .map_err(|e| format!("parse {}: {}", path.display(), e))?;
                cfg.validate()?;
                Ok(cfg)
            }
            Err(_) => Ok(Self::default()),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let e = &self.execution;
        if !(0.0..=1.0).contains(&e.price_floor) || !(0.0..=1.0).contains(&e.price_ceiling) {
            return Err("price band must be within 0.0..=1.0".into());
        }
        if e.price_floor >= e.price_ceiling {
            return Err(format!(
                "price_floor ({}) must be below price_ceiling ({})",
                e.price_floor, e.price_ceiling
            ));
        }
        if e.per_trade_usd < 1.0 {
            return Err("per_trade_usd must be at least 1.0 (CLOB minimum)".into());
        }
        if e.deployed_cap_usd <= 0.0 {
            return Err("deployed_cap_usd must be positive".into());
        }
        if e.net_shares_threshold < 5.0 {
            return Err("net_shares_threshold must be at least 5.0 (CLOB minimum)".into());
        }
        if !(0.0..=1.0).contains(&e.breaker_win_rate) {
            return Err("breaker_win_rate must be within 0.0..=1.0".into());
        }
        if !e.leader_address.starts_with("0x") || e.leader_address.len() < 3 {
            return Err("leader_address must be a 0x-prefixed wallet address".into());
        }
        if e.peak_heat_end_hour > 23 || e.dawn_end_hour > 23 {
            return Err("window-end hours must be 0..=23".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_conservative() {
        let cfg = MirrorConfig::default();
        assert_eq!(cfg.execution.mode, MirrorMode::DryRun);
        assert_eq!(cfg.execution.icao, "ZHHH");
        assert!((cfg.execution.deployed_cap_usd - 60.0).abs() < 1e-9);
        assert!(cfg.execution.net_shares_threshold >= 5.0);
        cfg.validate().unwrap();
    }

    #[test]
    fn parses_partial_toml_with_defaults() {
        let cfg: MirrorConfig = toml::from_str(
            r#"
[execution]
mode = "auto"
per_trade_usd = 2.0
"#,
        )
        .unwrap();
        assert_eq!(cfg.execution.mode, MirrorMode::Auto);
        assert!((cfg.execution.per_trade_usd - 2.0).abs() < 1e-9);
        // Untouched fields fall back to defaults.
        assert_eq!(cfg.execution.icao, "ZHHH");
        cfg.validate().unwrap();
    }

    #[test]
    fn rejects_sub_minimum_stake() {
        let cfg: MirrorConfig = toml::from_str(
            r#"
[execution]
per_trade_usd = 0.5
"#,
        )
        .unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_inverted_band() {
        let cfg: MirrorConfig = toml::from_str(
            r#"
[execution]
price_floor = 0.97
price_ceiling = 0.50
"#,
        )
        .unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn missing_file_is_defaults() {
        let cfg = MirrorConfig::load_or_default(std::path::Path::new("/nonexistent/mirror.toml"))
            .unwrap();
        assert_eq!(cfg.execution.mode, MirrorMode::DryRun);
    }
}
