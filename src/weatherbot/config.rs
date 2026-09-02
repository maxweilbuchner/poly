//! Config for the weather *entry* bot.
//!
//! Unlike the observer (which reads a hand-written `observer.toml` of held
//! markets), the weather bot auto-discovers every open temperature market and
//! only needs execution policy: the price band it considers a "locked
//! favorite", the per-trade USD cap, the daily count cap, and the climate
//! windows after which a daily extreme is considered set. Mirrors the
//! observer's `serde(default)` pattern so a partial TOML still validates.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

// Arm/disarm is the single live/paper switch; the runtime starts *disarmed*
// every launch, so money is never spent until the user consciously arms the
// tab. A disarmed bot still paper-trades to build a track record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryExecutionConfig {
    /// Below this ask a *real* order is refused. Calibrated from the June 2026
    /// paper ledger: every one of the 15 losses entered below 0.97 (the market
    /// priced 4–15% flip risk and was right), while entries at ≥0.97 went
    /// 141/141. Paper trades still record down to `paper_floor_price` so the
    /// sub-floor band keeps building a track record without risking capital.
    #[serde(default = "default_floor_price")]
    pub floor_price: f64,
    /// Below this ask even a *paper* trade is skipped — the market disagrees
    /// with our lock so strongly the signal is noise, not research.
    #[serde(default = "default_paper_floor_price")]
    pub paper_floor_price: f64,
    /// Above this ask there is no edge left to capture; skip.
    #[serde(default = "default_ceiling_price")]
    pub ceiling_price: f64,
    /// A real order requires at least this many hours to resolution. Closer in,
    /// the price has converged to ~0.99 and the taker fee eats the residual
    /// edge (flip-curve study: net EV ≈ 0 inside T−4h).
    #[serde(default = "default_min_hours_to_resolution")]
    pub min_hours_to_resolution: f64,
    /// A real order requires at most this many hours to resolution. Further
    /// out, the day's extreme is not in yet — leaders at T−8h+ flipped 13–33%
    /// of the time in the June 2026 flip-curve study and buying them was
    /// firmly −EV.
    #[serde(default = "default_max_hours_to_resolution")]
    pub max_hours_to_resolution: f64,
    /// Minimum per-share edge net of the estimated taker fee for a real order:
    /// `(1 − price) − fee_per_share ≥ min_net_edge`.
    #[serde(default = "default_min_net_edge")]
    pub min_net_edge: f64,
    /// Taker fee rate assumed when the live per-token rate can't be fetched.
    /// 500 bps × p × (1−p) matches the published weather-category taker rate
    /// (0.05, docs.polymarket.com/trading/fees as of 2026-09).
    #[serde(default = "default_assumed_fee_rate_bps")]
    pub assumed_fee_rate_bps: u64,
    /// Kill switch: refuse real orders when the mean fee-adjusted PnL of the
    /// last `kill_switch_trailing_n` resolved live-eligible paper trades drops
    /// below `kill_switch_min_ev`. An edge that disappears must disable the
    /// strategy automatically; fewer resolved trades than the window → no
    /// verdict yet, trading allowed.
    #[serde(default = "default_kill_switch_trailing_n")]
    pub kill_switch_trailing_n: usize,
    /// Trailing mean net PnL (USD/trade) below which the kill switch trips.
    #[serde(default = "default_kill_switch_min_ev")]
    pub kill_switch_min_ev: f64,
    /// Most USD to spend on any single bracket buy.
    #[serde(default = "default_usd_cap")]
    pub usd_cap: f64,
    /// Circuit breaker — at most this many buys per UTC day.
    #[serde(default = "default_max_buys_per_day")]
    pub max_buys_per_day: u32,
    /// Refuse to act on METAR data older than this.
    #[serde(default = "default_metar_staleness")]
    pub metar_staleness_secs: u64,
    /// Local hour after which a daily *high* is considered locked in.
    #[serde(default = "default_peak_heat_end_hour")]
    pub peak_heat_end_hour: u32,
    /// Local hour after which a daily *low* is considered locked in.
    #[serde(default = "default_dawn_end_hour")]
    pub dawn_end_hour: u32,
    /// Required °C margin between the observed extreme and the nearest open
    /// bracket edge before the lock is trusted.
    #[serde(default = "default_margin_c")]
    pub margin_c: i32,
    /// Cap on distinct airports polled concurrently (NOAA politeness).
    #[serde(default = "default_max_watched_icaos")]
    pub max_watched_icaos: usize,
}

impl Default for EntryExecutionConfig {
    fn default() -> Self {
        Self {
            floor_price: default_floor_price(),
            paper_floor_price: default_paper_floor_price(),
            ceiling_price: default_ceiling_price(),
            min_hours_to_resolution: default_min_hours_to_resolution(),
            max_hours_to_resolution: default_max_hours_to_resolution(),
            min_net_edge: default_min_net_edge(),
            assumed_fee_rate_bps: default_assumed_fee_rate_bps(),
            kill_switch_trailing_n: default_kill_switch_trailing_n(),
            kill_switch_min_ev: default_kill_switch_min_ev(),
            usd_cap: default_usd_cap(),
            max_buys_per_day: default_max_buys_per_day(),
            metar_staleness_secs: default_metar_staleness(),
            peak_heat_end_hour: default_peak_heat_end_hour(),
            dawn_end_hour: default_dawn_end_hour(),
            margin_c: default_margin_c(),
            max_watched_icaos: default_max_watched_icaos(),
        }
    }
}

fn default_floor_price() -> f64 {
    0.97
}
fn default_paper_floor_price() -> f64 {
    0.85
}
fn default_ceiling_price() -> f64 {
    0.99
}
fn default_min_hours_to_resolution() -> f64 {
    4.0
}
fn default_max_hours_to_resolution() -> f64 {
    7.0
}
fn default_min_net_edge() -> f64 {
    0.005
}
fn default_assumed_fee_rate_bps() -> u64 {
    500
}
fn default_kill_switch_trailing_n() -> usize {
    40
}
fn default_kill_switch_min_ev() -> f64 {
    0.0
}
fn default_usd_cap() -> f64 {
    5.0
}
fn default_max_buys_per_day() -> u32 {
    3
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
fn default_max_watched_icaos() -> usize {
    40
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WeatherBotConfig {
    #[serde(default)]
    pub execution: EntryExecutionConfig,
}

impl WeatherBotConfig {
    /// `$XDG_CONFIG_HOME/poly/weatherbot.toml`.
    pub fn default_path() -> PathBuf {
        crate::config::config_dir().join("weatherbot.toml")
    }

    /// Load from `path`, falling back to all-defaults if the file is absent.
    /// A *present but malformed* file is a hard error — silently trading on
    /// defaults the user didn't intend would be worse than refusing.
    pub fn load_or_default(path: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: WeatherBotConfig = toml::from_str(&text)
                    .map_err(|e| format!("parse {}: {}", path.display(), e))?;
                cfg.validate()?;
                Ok(cfg)
            }
            Err(_) => Ok(Self::default()),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let e = &self.execution;
        if !(0.0..=1.0).contains(&e.floor_price)
            || !(0.0..=1.0).contains(&e.paper_floor_price)
            || !(0.0..=1.0).contains(&e.ceiling_price)
        {
            return Err("price band must be within 0.0..=1.0".into());
        }
        if e.floor_price >= e.ceiling_price {
            return Err(format!(
                "floor_price ({}) must be below ceiling_price ({})",
                e.floor_price, e.ceiling_price
            ));
        }
        if e.paper_floor_price > e.floor_price {
            return Err(format!(
                "paper_floor_price ({}) must not exceed floor_price ({})",
                e.paper_floor_price, e.floor_price
            ));
        }
        if e.usd_cap <= 0.0 {
            return Err("usd_cap must be positive".into());
        }
        if e.peak_heat_end_hour > 23 || e.dawn_end_hour > 23 {
            return Err("window-end hours must be 0..=23".into());
        }
        if !(e.min_hours_to_resolution > 0.0
            && e.min_hours_to_resolution < e.max_hours_to_resolution)
        {
            return Err(format!(
                "resolution window requires 0 < min ({}) < max ({})",
                e.min_hours_to_resolution, e.max_hours_to_resolution
            ));
        }
        if e.min_net_edge < 0.0 {
            return Err("min_net_edge must be non-negative".into());
        }
        if e.kill_switch_trailing_n == 0 {
            return Err("kill_switch_trailing_n must be positive".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_conservative() {
        let cfg = WeatherBotConfig::default();
        // Calibrated on the June 2026 paper ledger: real orders only ≥0.97.
        assert!((cfg.execution.floor_price - 0.97).abs() < 1e-9);
        assert!((cfg.execution.paper_floor_price - 0.85).abs() < 1e-9);
        assert!((cfg.execution.ceiling_price - 0.99).abs() < 1e-9);
        assert!((cfg.execution.usd_cap - 5.0).abs() < 1e-9);
        assert_eq!(cfg.execution.max_buys_per_day, 3);
        // Flip-curve entry window: T−7h .. T−4h.
        assert!((cfg.execution.min_hours_to_resolution - 4.0).abs() < 1e-9);
        assert!((cfg.execution.max_hours_to_resolution - 7.0).abs() < 1e-9);
        assert_eq!(cfg.execution.assumed_fee_rate_bps, 500);
        assert_eq!(cfg.execution.kill_switch_trailing_n, 40);
        cfg.validate().unwrap();
    }

    #[test]
    fn rejects_paper_floor_above_floor() {
        let cfg: WeatherBotConfig = toml::from_str(
            r#"
[execution]
floor_price = 0.90
paper_floor_price = 0.95
"#,
        )
        .unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_inverted_resolution_window() {
        let cfg: WeatherBotConfig = toml::from_str(
            r#"
[execution]
min_hours_to_resolution = 8.0
max_hours_to_resolution = 4.0
"#,
        )
        .unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn parses_partial_toml_with_defaults() {
        let cfg: WeatherBotConfig = toml::from_str(
            r#"
[execution]
mode = "auto"
usd_cap = 10.0
"#,
        )
        .unwrap();
        // A stale `mode` key from an old config is harmlessly ignored.
        assert!((cfg.execution.usd_cap - 10.0).abs() < 1e-9);
        // Untouched fields fall back to defaults.
        assert!((cfg.execution.ceiling_price - 0.99).abs() < 1e-9);
        cfg.validate().unwrap();
    }

    #[test]
    fn rejects_inverted_band() {
        let cfg: WeatherBotConfig = toml::from_str(
            r#"
[execution]
floor_price = 0.97
ceiling_price = 0.90
"#,
        )
        .unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn missing_file_is_defaults() {
        let cfg =
            WeatherBotConfig::load_or_default(std::path::Path::new("/nonexistent/weatherbot.toml"))
                .unwrap();
        assert!((cfg.execution.floor_price - 0.97).abs() < 1e-9);
    }
}
