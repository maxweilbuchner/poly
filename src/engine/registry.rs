//! Strategy kinds and the `strategies.toml` that instantiates them.
//!
//! A *kind* is code: one constructor in [`KINDS`]. An *instance* is config:
//! an entry in `strategies.toml` naming a kind and giving it parameters, so
//! several books of one kind run side by side and their parameters stay out
//! of the repository.

use serde::Deserialize;

use crate::engine::risk::RiskConfig;
use crate::engine::strategy::Strategy;

/// Builds a strategy from its instance's `params` table.
pub type Constructor = fn(&toml::Value) -> Result<Box<dyn Strategy>, String>;

/// Every strategy kind this build knows. Adding a strategy is one file plus
/// one row here.
pub const KINDS: &[(&str, Constructor)] = &[
    ("favourites", crate::engine::favourites::construct),
    ("follow", crate::engine::follow::construct),
    ("rewards", crate::engine::rewards::construct),
];

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    /// Seconds between strategy evaluations.
    pub tick_secs: u64,
    /// Seconds between settlement passes over open fills.
    pub settle_secs: u64,
    /// Cap on open exposure summed over all strategies.
    pub max_total_exposure_usd: f64,
    /// The market feed the quote guard watches; `None` runs without it.
    #[serde(skip)]
    pub market_ws_url: Option<String>,
    /// The one machine the engine runs on, by hostname (`poly`); elsewhere
    /// it refuses to start. `None`: any machine.
    pub host: Option<String>,
    /// Fetched after each round, for a service that raises the alarm when
    /// that stops (Healthchecks.io).
    pub ping_url: Option<String>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            tick_secs: 60,
            settle_secs: 300,
            max_total_exposure_usd: 200.0,
            market_ws_url: Some(crate::engine::guard::MARKET_WS_URL.to_string()),
            host: None,
            ping_url: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrategyEntry {
    id: String,
    kind: String,
    #[serde(default)]
    params: Option<toml::Value>,
    #[serde(default)]
    risk: RiskConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    engine: EngineConfig,
    #[serde(default)]
    strategy: Vec<StrategyEntry>,
}

/// One configured strategy, ready to run.
pub struct Instance {
    pub id: String,
    pub kind: String,
    pub risk: RiskConfig,
    pub strategy: Box<dyn Strategy>,
}

/// Parses `strategies.toml` and builds every instance from `kinds`. Errors
/// name the instance at fault.
pub fn build(
    toml_text: &str,
    kinds: &[(&str, Constructor)],
) -> Result<(EngineConfig, Vec<Instance>), String> {
    let file: FileConfig = toml::from_str(toml_text).map_err(|e| e.to_string())?;
    if file.engine.tick_secs == 0 || file.engine.settle_secs == 0 {
        return Err("[engine] tick_secs and settle_secs must be at least 1".into());
    }
    let cap = file.engine.max_total_exposure_usd;
    if !cap.is_finite() || cap <= 0.0 {
        return Err("[engine] max_total_exposure_usd must be positive".into());
    }
    let mut instances: Vec<Instance> = Vec::new();
    for entry in file.strategy {
        let id = entry.id.trim().to_string();
        if id.is_empty() {
            return Err("a [[strategy]] has an empty id".into());
        }
        if instances.iter().any(|i| i.id == id) {
            return Err(format!("strategy '{id}': id is used twice"));
        }
        entry
            .risk
            .validate()
            .map_err(|e| format!("strategy '{id}': {e}"))?;
        let Some((_, construct)) = kinds.iter().find(|(k, _)| *k == entry.kind) else {
            let known: Vec<&str> = kinds.iter().map(|(k, _)| *k).collect();
            return Err(format!(
                "strategy '{id}': unknown kind '{}' (known: {})",
                entry.kind,
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            ));
        };
        let params = entry
            .params
            .unwrap_or_else(|| toml::Value::Table(Default::default()));
        let strategy = construct(&params).map_err(|e| format!("strategy '{id}': {e}"))?;
        instances.push(Instance {
            id,
            kind: entry.kind,
            risk: entry.risk,
            strategy,
        });
    }
    Ok((file.engine, instances))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::strategy::{BoxFuture, Intent, TickContext};

    struct Idle;
    impl Strategy for Idle {
        fn evaluate<'a>(
            &'a mut self,
            _ctx: &'a TickContext,
        ) -> BoxFuture<'a, Result<Vec<Intent>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn idle(params: &toml::Value) -> Result<Box<dyn Strategy>, String> {
        if params.get("broken").is_some() {
            return Err("params are broken".into());
        }
        Ok(Box::new(Idle))
    }

    const TEST_KINDS: &[(&str, Constructor)] = &[("idle", idle)];

    fn err(text: &str) -> String {
        build(text, TEST_KINDS).err().expect("build should fail")
    }

    #[test]
    fn builds_two_books_of_one_kind_with_their_own_risk() {
        let (engine, instances) = build(
            r#"
            [engine]
            tick_secs = 30

            [[strategy]]
            id = "a"
            kind = "idle"

            [[strategy]]
            id = "b"
            kind = "idle"
            [strategy.risk]
            per_order_usd = 2.5
            "#,
            TEST_KINDS,
        )
        .unwrap();
        assert_eq!(engine.tick_secs, 30);
        assert_eq!(engine.settle_secs, 300);
        assert_eq!(instances.len(), 2);
        assert_eq!(instances[0].risk.per_order_usd, 5.0);
        assert_eq!(instances[1].risk.per_order_usd, 2.5);
    }

    #[test]
    fn the_engine_table_reads_host() {
        let (engine, _) = build("[engine]\nhost = \"poly\"", TEST_KINDS).unwrap();
        assert_eq!(engine.host.as_deref(), Some("poly"));
        let (engine, _) = build("", TEST_KINDS).unwrap();
        assert_eq!(engine.host, None);
    }

    #[test]
    fn empty_file_is_an_engine_with_no_strategies() {
        let (_, instances) = build("", TEST_KINDS).unwrap();
        assert!(instances.is_empty());
    }

    #[test]
    fn errors_name_the_instance() {
        let unknown = err("[[strategy]]\nid = \"x\"\nkind = \"nope\"");
        assert_eq!(unknown, "strategy 'x': unknown kind 'nope' (known: idle)");
        let dup = err(
            "[[strategy]]\nid = \"x\"\nkind = \"idle\"\n[[strategy]]\nid = \"x\"\nkind = \"idle\"",
        );
        assert_eq!(dup, "strategy 'x': id is used twice");
        let params =
            err("[[strategy]]\nid = \"x\"\nkind = \"idle\"\n[strategy.params]\nbroken = true");
        assert_eq!(params, "strategy 'x': params are broken");
        let risk =
            err("[[strategy]]\nid = \"x\"\nkind = \"idle\"\n[strategy.risk]\nper_order_usd = 0");
        assert!(risk.starts_with("strategy 'x': "), "{risk}");
    }

    #[test]
    fn no_kinds_reads_as_none() {
        let e = build("[[strategy]]\nid = \"x\"\nkind = \"follow\"", &[])
            .err()
            .unwrap();
        assert_eq!(e, "strategy 'x': unknown kind 'follow' (known: none)");
    }
}
