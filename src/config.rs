//! Environment-variable and standard-path resolution.
//!
//! This module is the single audit point for every environment variable poly
//! reads. No other module may call `std::env::var` — add a helper here
//! instead, so the full set of recognized variables stays visible in one
//! place:
//!
//! | Variable              | Purpose                                            |
//! |-----------------------|----------------------------------------------------|
//! | `POLY_PRIVATE_KEY`    | EOA private key (signs EIP-712 orders)             |
//! | `POLY_MARKET_KEY`     | Legacy alias for `POLY_PRIVATE_KEY`                |
//! | `POLY_API_KEY`        | CLOB API key UUID                                  |
//! | `POLY_KEY`            | Legacy alias for `POLY_API_KEY`                    |
//! | `POLY_API_SECRET`     | CLOB HMAC secret                                   |
//! | `POLY_API_PASSPHRASE` | CLOB passphrase                                    |
//! | `POLY_FUNDER_ADDRESS` | Proxy/funder wallet address                        |
//! | `POLYGON_RPC_URL`     | RPC endpoint for on-chain balance/redemption       |
//! | `POLY_CONFIG`         | Config file path override                          |
//! | `POLY_CLOB_URL`       | CLOB base URL override (staging, mocks)            |
//! | `POLY_ALERT_WEBHOOK`  | URL that weather-bot alerts are POSTed to          |
//! | `XDG_CONFIG_HOME`     | Config directory root (default `~/.config`)        |
//! | `XDG_DATA_HOME`       | Data directory root (default `~/.local/share`)     |
//! | `RUST_LOG`            | Enables file logging; filter read by `tracing`     |

use std::path::PathBuf;

// ── Standard directories ─────────────────────────────────────────────────────

/// `$XDG_DATA_HOME/poly`, falling back to `~/.local/share/poly`.
pub fn data_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::home_dir()
                .map(|h| h.join(".local").join("share"))
                .unwrap_or_else(|| PathBuf::from("."))
        });
    base.join("poly")
}

/// `$XDG_CONFIG_HOME/poly`, falling back to `~/.config/poly`.
pub fn config_dir() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::home_dir()
                .map(|h| h.join(".config"))
                .unwrap_or_else(|| PathBuf::from("."))
        });
    base.join("poly")
}

/// Pre-XDG config location, kept readable for existing installs.
fn legacy_config_file() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".poly").join("config.toml"))
}

// ── Config file location ─────────────────────────────────────────────────────

/// Explicit config-file path override (`POLY_CONFIG`), if set.
pub fn config_file_override() -> Option<PathBuf> {
    std::env::var("POLY_CONFIG").ok().map(PathBuf::from)
}

/// Resolve the config file to read:
///   1. `POLY_CONFIG` env var
///   2. `$XDG_CONFIG_HOME/poly/config.toml` (or `~/.config/poly/config.toml`)
///   3. `~/.poly/config.toml` (legacy fallback)
///
/// Returns `None` when no candidate exists on disk.
pub fn config_read_path() -> Option<PathBuf> {
    if let Some(p) = config_file_override() {
        return Some(p);
    }
    let xdg_path = config_dir().join("config.toml");
    if xdg_path.exists() {
        return Some(xdg_path);
    }
    legacy_config_file().filter(|p| p.exists())
}

/// Resolve the config file to write: same precedence as
/// [`config_read_path`], but always yields a path — when neither location
/// exists yet, the legacy `~/.poly/config.toml` is used.
pub fn config_write_path() -> PathBuf {
    if let Some(p) = config_file_override() {
        return p;
    }
    let xdg_path = config_dir().join("config.toml");
    if xdg_path.exists() {
        return xdg_path;
    }
    legacy_config_file().unwrap_or(xdg_path)
}

// ── Credentials from the environment ─────────────────────────────────────────

/// Credentials read from environment variables only. Callers merge these
/// with the config file (env always wins).
#[derive(Default)]
pub struct EnvCredentials {
    pub private_key: Option<String>,
    pub api_key: Option<String>,
    pub api_secret: Option<String>,
    pub api_passphrase: Option<String>,
    pub funder_address: Option<String>,
    pub rpc_url: Option<String>,
}

// Manual `Debug` so a stray `{:?}` (error context, tracing) can never leak the
// wallet private key or CLOB secret. Only presence is reported, never the
// value. `funder_address` and `rpc_url` are not secrets but are redacted the
// same way for uniformity.
impl std::fmt::Debug for EnvCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let present = |o: &Option<String>| {
            if o.is_some() {
                "Some(<redacted>)"
            } else {
                "None"
            }
        };
        f.debug_struct("EnvCredentials")
            .field(
                "private_key",
                &format_args!("{}", present(&self.private_key)),
            )
            .field("api_key", &format_args!("{}", present(&self.api_key)))
            .field("api_secret", &format_args!("{}", present(&self.api_secret)))
            .field(
                "api_passphrase",
                &format_args!("{}", present(&self.api_passphrase)),
            )
            .field(
                "funder_address",
                &format_args!("{}", present(&self.funder_address)),
            )
            .field("rpc_url", &format_args!("{}", present(&self.rpc_url)))
            .finish()
    }
}

/// Read all credential variables (including legacy aliases) from the
/// environment.
pub fn env_credentials() -> EnvCredentials {
    let ev = |key: &str| std::env::var(key).ok();
    EnvCredentials {
        private_key: ev("POLY_PRIVATE_KEY").or_else(|| ev("POLY_MARKET_KEY")),
        api_key: ev("POLY_API_KEY").or_else(|| ev("POLY_KEY")),
        api_secret: ev("POLY_API_SECRET"),
        api_passphrase: ev("POLY_API_PASSPHRASE"),
        funder_address: ev("POLY_FUNDER_ADDRESS"),
        rpc_url: ev("POLYGON_RPC_URL"),
    }
}

// ── Service overrides / logging ──────────────────────────────────────────────

/// `POLY_CLOB_URL` — overrides the CLOB base URL (staging tests, local
/// mocks, endpoint migrations).
pub fn clob_url_override() -> Option<String> {
    std::env::var("POLY_CLOB_URL").ok()
}

/// `POLY_ALERT_WEBHOOK` — URL the weather bot POSTs alerts to (live signal,
/// kill-switch trip). Absent or blank → alerting stays local (bell + flash).
pub fn alert_webhook() -> Option<String> {
    std::env::var("POLY_ALERT_WEBHOOK")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Whether `RUST_LOG` is set (the filter itself is consumed by
/// `tracing_subscriber::EnvFilter`).
pub fn rust_log_set() -> bool {
    std::env::var("RUST_LOG").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_leaks_secret_values() {
        let creds = EnvCredentials {
            private_key: Some("0xdeadbeefprivatekey".into()),
            api_key: Some("api-key-uuid".into()),
            api_secret: Some("super-secret-hmac".into()),
            api_passphrase: Some("passphrase-value".into()),
            funder_address: Some("0xfunder".into()),
            rpc_url: Some("https://rpc.example".into()),
        };
        let dbg = format!("{:?}", creds);
        for secret in [
            "0xdeadbeefprivatekey",
            "super-secret-hmac",
            "passphrase-value",
            "api-key-uuid",
        ] {
            assert!(!dbg.contains(secret), "debug output leaked `{}`", secret);
        }
        assert!(dbg.contains("Some(<redacted>)"));
    }

    #[test]
    fn debug_reports_absence_as_none() {
        let dbg = format!("{:?}", EnvCredentials::default());
        assert!(dbg.contains("private_key: None"));
        assert!(!dbg.contains("<redacted>"));
    }
}
