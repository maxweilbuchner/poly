//! Strategy registry: maps CLI names to constructors so `poly engine run
//! <name>` stays a one-line addition per new strategy.

pub mod lock_harvest;

use std::sync::Arc;

use crate::client::PolyClient;
use crate::engine::EngineConfig;

/// `(name, description)` for `poly engine list` and CLI errors.
pub const STRATEGIES: &[(&str, &str)] = &[(
    "lock-harvest",
    "Buy locked weather brackets at 0.97–0.99 inside T−7h…T−4h (June 2026 evidence)",
)];

/// Construct and run the named strategy. Each arm deserializes its own
/// `[section]` from the engine config.
pub async fn run_by_name(
    name: &str,
    client: Arc<PolyClient>,
    cfg: EngineConfig,
    live: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    match name {
        "lock-harvest" => {
            let strat_cfg: lock_harvest::LockHarvestConfig = match cfg.extra.get("lock_harvest") {
                Some(v) => v
                    .clone()
                    .try_into()
                    .map_err(|e| format!("[lock_harvest] config: {}", e))?,
                None => Default::default(),
            };
            let strategy = lock_harvest::LockHarvest::new(strat_cfg);
            crate::engine::run(client, strategy, cfg, live).await
        }
        other => Err(format!(
            "unknown strategy '{}'; available: {}",
            other,
            STRATEGIES
                .iter()
                .map(|(n, _)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into()),
    }
}
