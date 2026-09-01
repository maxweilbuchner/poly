//! Strategy registry: maps CLI names to constructors so `poly engine run
//! <name>` stays a one-line addition per new strategy.

pub mod ladder_sum;
pub mod lock_harvest;

use std::sync::Arc;

use crate::client::PolyClient;
use crate::engine::EngineConfig;

/// Does a `cities` allowlist admit this ladder? Matches the city display name
/// or the station ICAO, case-insensitively after trimming. `None` admits
/// everything — the default, and the behaviour before the option existed.
///
/// Shared by every ladder-based strategy so `cities` means exactly one thing
/// across `engine.toml`.
pub fn city_allowed(cities: Option<&[String]>, city: &str, icao: &str) -> bool {
    match cities {
        None => true,
        Some(list) => list
            .iter()
            .any(|c| c.trim().eq_ignore_ascii_case(city) || c.trim().eq_ignore_ascii_case(icao)),
    }
}

/// `(name, description)` for `poly engine list` and CLI errors.
pub const STRATEGIES: &[(&str, &str)] = &[
    (
        "lock-harvest",
        "Buy locked weather brackets at 0.97–0.99 inside T−7h…T−4h (June 2026 evidence)",
    ),
    (
        "ladder-sum",
        "Buy a whole temperature ladder when its YES asks sum below $1 (consistency arb)",
    ),
];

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
            strat_cfg
                .validate()
                .map_err(|e| format!("[lock_harvest] config: {}", e))?;
            let strategy = lock_harvest::LockHarvest::new(strat_cfg);
            crate::engine::run(client, strategy, cfg, live).await
        }
        "ladder-sum" => {
            let strat_cfg: ladder_sum::LadderSumConfig = match cfg.extra.get("ladder_sum") {
                Some(v) => v
                    .clone()
                    .try_into()
                    .map_err(|e| format!("[ladder_sum] config: {}", e))?,
                None => Default::default(),
            };
            // The fee estimate the signal nets out comes from the engine's own
            // assumed rate, so both agree on what a leg costs.
            let strategy = ladder_sum::LadderSum::new(strat_cfg, cfg.assumed_fee_rate_bps);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn city_allowed_admits_everything_without_a_list() {
        assert!(city_allowed(None, "Shanghai", "ZSPD"));
        assert!(city_allowed(None, "anything", "XXXX"));
    }

    #[test]
    fn city_allowed_matches_display_name_or_icao() {
        let list = vec!["Shanghai".to_string(), " zbaa ".to_string()];
        // By display name, case-insensitively.
        assert!(city_allowed(Some(&list), "Shanghai", "ZSPD"));
        assert!(city_allowed(Some(&list), "shanghai", "ZSPD"));
        // By ICAO, case-insensitively and after trimming the config entry.
        assert!(city_allowed(Some(&list), "Beijing", "ZBAA"));
        // Anything else is excluded.
        assert!(!city_allowed(Some(&list), "Madrid", "LEMD"));
        // An empty allowlist trades nothing.
        assert!(!city_allowed(Some(&[]), "Shanghai", "ZSPD"));
    }

    #[test]
    fn every_registered_strategy_is_constructible() {
        // A name in STRATEGIES that run_by_name does not know would be a
        // listing that 404s at the CLI.
        for (name, _) in STRATEGIES {
            assert!(
                matches!(*name, "lock-harvest" | "ladder-sum"),
                "unregistered strategy in the list: {}",
                name
            );
        }
        assert_eq!(STRATEGIES.len(), 2);
    }
}
