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

/// How the entry executor behaves. **Defaults to dry-run** and the runtime
/// additionally starts *disarmed* every launch — money is never spent until
/// the user consciously arms the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WeatherBotMode {
    /// Flag and paper-trade only; never call the CLOB.
    #[default]
    DryRun,
    /// Auto-buy flagged locks (subject to every guard).
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryExecutionConfig {
    #[serde(default)]
    pub mode: WeatherBotMode,
    /// Below this ask we *distrust* our own lock (market disagrees) and skip.
    #[serde(default = "default_floor_price")]
    pub floor_price: f64,
    /// Above this ask there is no edge left to capture; skip.
    #[serde(default = "default_ceiling_price")]
    pub ceiling_price: f64,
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
            mode: WeatherBotMode::DryRun,
            floor_price: default_floor_price(),
            ceiling_price: default_ceiling_price(),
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
    0.85
}
fn default_ceiling_price() -> f64 {
    0.99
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
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::home_dir()
                    .map(|h| h.join(".config"))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
        base.join("poly").join("weatherbot.toml")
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
        if !(0.0..=1.0).contains(&e.floor_price) || !(0.0..=1.0).contains(&e.ceiling_price) {
            return Err("price band must be within 0.0..=1.0".into());
        }
        if e.floor_price >= e.ceiling_price {
            return Err(format!(
                "floor_price ({}) must be below ceiling_price ({})",
                e.floor_price, e.ceiling_price
            ));
        }
        if e.usd_cap <= 0.0 {
            return Err("usd_cap must be positive".into());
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
        let cfg = WeatherBotConfig::default();
        assert_eq!(cfg.execution.mode, WeatherBotMode::DryRun);
        assert!((cfg.execution.floor_price - 0.85).abs() < 1e-9);
        assert!((cfg.execution.ceiling_price - 0.99).abs() < 1e-9);
        assert!((cfg.execution.usd_cap - 5.0).abs() < 1e-9);
        assert_eq!(cfg.execution.max_buys_per_day, 3);
        cfg.validate().unwrap();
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
        assert_eq!(cfg.execution.mode, WeatherBotMode::Auto);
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
        assert_eq!(cfg.execution.mode, WeatherBotMode::DryRun);
    }
}
