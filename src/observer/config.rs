//! TOML config for the observer. Mirrors spec §5 verbatim.
//!
//! The runtime layer reads this from a file (default
//! `$XDG_CONFIG_HOME/poly/observer.toml`) and validates it before standing
//! up any tasks. Validation rules:
//! - At least one `[[market]]` entry.
//! - Each market's `buckets` are ordered ascending and cover the integer
//!   line without gaps (open-ended on each end, single-degree in the middle).
//! - Timezone resolves via `chrono_tz`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::observer::state::Bucket;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Log classifications and would-be orders, never call the CLOB.
    #[default]
    DryRun,
    /// HARD KILL raises a confirm prompt in the TUI before submitting.
    ArmAndConfirm,
    /// HARD KILL fires without a prompt (subject to all other guards).
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketConfig {
    pub condition_id: String,
    pub label: String,
    pub icao: String,
    pub latitude: f64,
    pub longitude: f64,
    /// IANA timezone name, e.g. `Asia/Shanghai`.
    pub timezone: String,
    pub buckets: Vec<Bucket>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionConfig {
    #[serde(default)]
    pub mode: ExecutionMode,
    /// Don't cross worse than this many basis points from best bid.
    #[serde(default = "default_slippage_bps")]
    pub max_slippage_bps: u32,
    /// Never sell below this price.
    #[serde(default = "default_floor_price")]
    pub floor_price: f64,
    /// Circuit breaker — halt auto-execution after this many sells per session.
    #[serde(default = "default_max_autosells")]
    pub max_autosells_per_session: u32,
    /// Refuse to act on METAR data older than this.
    #[serde(default = "default_metar_staleness")]
    pub metar_staleness_secs: u64,
    /// If true, sell even when best bid is below `floor_price`.
    #[serde(default)]
    pub force_sell_below_floor: bool,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            mode: ExecutionMode::DryRun,
            max_slippage_bps: default_slippage_bps(),
            floor_price: default_floor_price(),
            max_autosells_per_session: default_max_autosells(),
            metar_staleness_secs: default_metar_staleness(),
            force_sell_below_floor: false,
        }
    }
}

fn default_slippage_bps() -> u32 {
    800
}
fn default_floor_price() -> f64 {
    0.02
}
fn default_max_autosells() -> u32 {
    3
}
fn default_metar_staleness() -> u64 {
    2400
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObserverConfig {
    #[serde(rename = "market", default)]
    pub markets: Vec<MarketConfig>,
    #[serde(default)]
    pub execution: ExecutionConfig,
}

impl ObserverConfig {
    /// Standard config path: `$XDG_CONFIG_HOME/poly/observer.toml`.
    pub fn default_path() -> PathBuf {
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                dirs::home_dir()
                    .map(|h| h.join(".config"))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
        base.join("poly").join("observer.toml")
    }

    pub fn load_from(path: &std::path::Path) -> Result<Self, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {}", path.display(), e))?;
        let cfg: ObserverConfig =
            toml::from_str(&text).map_err(|e| format!("parse {}: {}", path.display(), e))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Structural sanity checks. Catches the kinds of config bugs that would
    /// mis-map money to the wrong bucket.
    pub fn validate(&self) -> Result<(), String> {
        if self.markets.is_empty() {
            return Err("observer config has no [[market]] entries".into());
        }
        for m in &self.markets {
            if m.buckets.is_empty() {
                return Err(format!("market {}: no buckets", m.label));
            }
            if m.timezone.parse::<chrono_tz::Tz>().is_err() {
                return Err(format!(
                    "market {}: timezone {:?} is not a valid IANA name",
                    m.label, m.timezone
                ));
            }
            validate_buckets(&m.label, &m.buckets)?;
        }
        Ok(())
    }
}

/// Buckets must be (a) ascending, (b) the first either single-degree or
/// open-low (`lower = None`), (c) the last either single-degree or open-high
/// (`upper = None`), (d) contiguous integers in between.
fn validate_buckets(label: &str, buckets: &[Bucket]) -> Result<(), String> {
    let n = buckets.len();
    for (i, b) in buckets.iter().enumerate() {
        if let (Some(lo), Some(hi)) = (b.lower, b.upper) {
            if lo > hi {
                return Err(format!("{label}: bucket {i} has lower > upper"));
            }
        }
        if i == 0 {
            // First bucket may be open-low.
        } else if i == n - 1 {
            // Last bucket may be open-high.
        } else if b.lower.is_none() || b.upper.is_none() {
            return Err(format!(
                "{label}: bucket {i} is open-ended in the middle of the ladder"
            ));
        }
        if i > 0 {
            let prev = &buckets[i - 1];
            let prev_top = prev.upper.unwrap_or(i32::MIN);
            let this_bot = b.lower.unwrap_or(i32::MAX);
            if this_bot != prev_top + 1 {
                return Err(format!(
                    "{label}: bucket {i} starts at {this_bot} but previous ends at {prev_top}"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[[market]]
condition_id = "0xabc"
label = "Shanghai high, May 29"
icao = "ZSPD"
latitude = 31.143
longitude = 121.805
timezone = "Asia/Shanghai"
buckets = [
  { token_id = "0x01", lower = -1, upper = 23 },
  { token_id = "0x02", lower = 24, upper = 24 },
  { token_id = "0x03", lower = 25, upper = 25 },
  { token_id = "0x04", lower = 26, upper = 26 },
  { token_id = "0x05", lower = 27, upper = 27 },
  { token_id = "0x06", lower = 28, upper = 28 },
  { token_id = "0x07", lower = 29, upper = 999 },
]

[execution]
mode = "arm_and_confirm"
"#;

    #[test]
    fn parses_full_config() {
        let cfg: ObserverConfig = toml::from_str(SAMPLE).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.markets.len(), 1);
        assert_eq!(cfg.markets[0].icao, "ZSPD");
        assert_eq!(cfg.markets[0].buckets.len(), 7);
        assert_eq!(cfg.execution.mode, ExecutionMode::ArmAndConfirm);
    }

    #[test]
    fn defaults_execution() {
        let cfg: ObserverConfig = toml::from_str(
            r#"
[[market]]
condition_id = "0xabc"
label = "x"
icao = "ZSPD"
latitude = 0.0
longitude = 0.0
timezone = "Asia/Shanghai"
buckets = [
  { token_id = "0x01", lower = 24, upper = 24 },
  { token_id = "0x02", lower = 25, upper = 25 },
]
"#,
        )
        .unwrap();
        assert_eq!(cfg.execution.mode, ExecutionMode::DryRun);
        assert_eq!(cfg.execution.max_slippage_bps, 800);
        assert!((cfg.execution.floor_price - 0.02).abs() < 1e-9);
    }

    #[test]
    fn rejects_bucket_gap() {
        let toml = r#"
[[market]]
condition_id = "x"
label = "x"
icao = "ZSPD"
latitude = 0.0
longitude = 0.0
timezone = "Asia/Shanghai"
buckets = [
  { token_id = "a", lower = 24, upper = 24 },
  { token_id = "b", lower = 26, upper = 26 },
]
"#;
        let cfg: ObserverConfig = toml::from_str(toml).unwrap();
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("starts at 26"), "got: {err}");
    }

    #[test]
    fn rejects_bad_timezone() {
        let toml = r#"
[[market]]
condition_id = "x"
label = "x"
icao = "ZSPD"
latitude = 0.0
longitude = 0.0
timezone = "Not/A_Zone"
buckets = [
  { token_id = "a", lower = 24, upper = 24 },
]
"#;
        let cfg: ObserverConfig = toml::from_str(toml).unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn rejects_open_ended_middle_bucket() {
        let toml = r#"
[[market]]
condition_id = "x"
label = "x"
icao = "ZSPD"
latitude = 0.0
longitude = 0.0
timezone = "Asia/Shanghai"
buckets = [
  { token_id = "a", lower = 24, upper = 24 },
  { token_id = "b", lower = 25, upper = 25 },
  { token_id = "c", lower = 26 },
  { token_id = "d", lower = 27, upper = 27 },
]
"#;
        let cfg: ObserverConfig = toml::from_str(toml).unwrap();
        assert!(cfg.validate().is_err());
    }
}
