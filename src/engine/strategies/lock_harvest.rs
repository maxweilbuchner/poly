//! LockHarvest — the evidence-backed weather strategy, ported to the engine.
//!
//! Thesis (June 2026 study, 263 resolved paper trades + 1,713 backfilled
//! price histories): once a city's daily temperature extreme is physically
//! locked, the winning bracket's ask in the **0.97–0.99** band inside the
//! **T−7h…T−4h** window converges to $1.00 with a realized win rate above the
//! price (141/141 in-band; leaders outside the window flip 13–33% of the
//! time and are −EV). The strategy buys exactly that band, that window, and
//! nothing else. Sub-0.97 "bargains" are deliberately excluded: every June
//! loss came from there — the market's residual flip-risk pricing beat the
//! METAR lock heuristic.
//!
//! Reuses the WeatherBot's battle-tested primitives (ladder discovery, METAR
//! replay with plausibility guards, lock detection); execution, risk, and
//! accounting belong to the engine.

use std::collections::HashMap;

use chrono::{Timelike, Utc};
use serde::{Deserialize, Serialize};

use crate::engine::strategy::{Intent, Strategy, TickContext};
use crate::observer::metar::fetch_observations;
use crate::observer::persist::replay_observed_max_guarded;
use crate::observer::state::Bucket;
use crate::types::{OrderType, Side};
use crate::weatherbot::discover::{discover_open_temp_markets, WeatherBotMarket};
use crate::weatherbot::persist::replay_observed_min_guarded;
use crate::weatherbot::signal::{detect_lock, LockState};
use crate::weatherbot::state::{bracket_label, TempMetric};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockHarvestConfig {
    /// Ask band for entries. Floor 0.97 is the June-study separator between
    /// the −EV and the (so far) 141/141 region; above 0.99 nothing is left.
    #[serde(default = "default_floor_price")]
    pub floor_price: f64,
    #[serde(default = "default_ceiling_price")]
    pub ceiling_price: f64,
    /// Entry window in hours-to-resolution (flip-curve T−7h…T−4h).
    #[serde(default = "default_min_hours")]
    pub min_hours_to_resolution: f64,
    #[serde(default = "default_max_hours")]
    pub max_hours_to_resolution: f64,
    /// USD to spend per entry (risk manager enforces its own cap on top).
    #[serde(default = "default_usd_per_entry")]
    pub usd_per_entry: f64,
    /// °C margin required between the observed extreme and the adjacent
    /// bracket's flip point.
    #[serde(default = "default_margin_c")]
    pub margin_c: i32,
    /// Local hour after which a daily high / low is considered in.
    #[serde(default = "default_peak_heat_end_hour")]
    pub peak_heat_end_hour: u32,
    #[serde(default = "default_dawn_end_hour")]
    pub dawn_end_hour: u32,
    /// Refuse to act on METAR older than this.
    #[serde(default = "default_metar_staleness_secs")]
    pub metar_staleness_secs: u64,
    /// Markets to pull per discovery sweep (paged at 100).
    #[serde(default = "default_max_markets")]
    pub max_markets: usize,
    /// Re-discover the market set every N ticks.
    #[serde(default = "default_discovery_every_ticks")]
    pub discovery_every_ticks: u64,
}

impl Default for LockHarvestConfig {
    fn default() -> Self {
        Self {
            floor_price: default_floor_price(),
            ceiling_price: default_ceiling_price(),
            min_hours_to_resolution: default_min_hours(),
            max_hours_to_resolution: default_max_hours(),
            usd_per_entry: default_usd_per_entry(),
            margin_c: default_margin_c(),
            peak_heat_end_hour: default_peak_heat_end_hour(),
            dawn_end_hour: default_dawn_end_hour(),
            metar_staleness_secs: default_metar_staleness_secs(),
            max_markets: default_max_markets(),
            discovery_every_ticks: default_discovery_every_ticks(),
        }
    }
}

fn default_floor_price() -> f64 {
    0.97
}
fn default_ceiling_price() -> f64 {
    0.99
}
fn default_min_hours() -> f64 {
    4.0
}
fn default_max_hours() -> f64 {
    7.0
}
fn default_usd_per_entry() -> f64 {
    5.0
}
fn default_margin_c() -> i32 {
    1
}
fn default_peak_heat_end_hour() -> u32 {
    17
}
fn default_dawn_end_hour() -> u32 {
    9
}
fn default_metar_staleness_secs() -> u64 {
    2400
}
fn default_max_markets() -> usize {
    1500
}
fn default_discovery_every_ticks() -> u64 {
    20
}

/// Pure entry filter: everything that must hold *besides* the lock itself.
/// Returns the sized shares to buy, or `None` with no side effects — kept
/// pure so the June-study scenarios can be replayed against it in tests.
pub fn entry_size(
    ask: f64,
    hours_to_resolution: Option<f64>,
    metar_age_secs: Option<i64>,
    cfg: &LockHarvestConfig,
) -> Option<f64> {
    let hours = hours_to_resolution?;
    if hours < cfg.min_hours_to_resolution || hours > cfg.max_hours_to_resolution {
        return None;
    }
    if !(cfg.floor_price..=cfg.ceiling_price).contains(&ask) {
        return None;
    }
    let age = metar_age_secs?;
    if age < 0 || age as u64 > cfg.metar_staleness_secs {
        return None;
    }
    // Round like the CLOB expects (2 dp); the risk manager enforces minimums.
    Some((cfg.usd_per_entry / ask * 100.0).floor() / 100.0)
}

pub struct LockHarvest {
    cfg: LockHarvestConfig,
    discovered: Vec<WeatherBotMarket>,
    /// Banked daily extremes per ICAO, replayed fresh from each METAR fetch.
    extremes: HashMap<String, IcaoExtremes>,
}

#[derive(Debug, Default, Clone)]
struct IcaoExtremes {
    observed_max_c: Option<i32>,
    observed_min_c: Option<i32>,
    latest_at: Option<chrono::DateTime<Utc>>,
}

impl LockHarvest {
    pub fn new(cfg: LockHarvestConfig) -> Self {
        Self {
            cfg,
            discovered: Vec::new(),
            extremes: HashMap::new(),
        }
    }

    /// Groups whose entry window could open this tick — resolution day, past
    /// the local extreme window, and inside (a slightly padded) T-window. Only
    /// these get METAR + book traffic.
    fn eligible_groups(&self, now: chrono::DateTime<Utc>) -> Vec<&WeatherBotMarket> {
        self.discovered
            .iter()
            .filter(|wm| {
                let local = now.with_timezone(&wm.tz);
                if wm.date != local.date_naive() {
                    return false;
                }
                let window_end = match wm.metric {
                    TempMetric::Highest => self.cfg.peak_heat_end_hour,
                    TempMetric::Lowest => self.cfg.dawn_end_hour,
                };
                if local.hour() < window_end {
                    return false;
                }
                match wm.end_date {
                    Some(end) => {
                        let hours = (end - now).num_seconds() as f64 / 3600.0;
                        hours >= self.cfg.min_hours_to_resolution - 0.5
                            && hours <= self.cfg.max_hours_to_resolution + 1.0
                    }
                    None => false,
                }
            })
            .collect()
    }
}

impl Strategy for LockHarvest {
    fn name(&self) -> &'static str {
        "lock-harvest"
    }

    async fn evaluate(&mut self, ctx: &TickContext) -> Vec<Intent> {
        // ── Discovery (paced) ────────────────────────────────────────────
        if self.discovered.is_empty() || ctx.tick.is_multiple_of(self.cfg.discovery_every_ticks) {
            let mut markets = Vec::new();
            let mut offset = 0;
            while markets.len() < self.cfg.max_markets {
                match ctx.client.get_markets_page(offset, 100).await {
                    Ok(page) => {
                        let short = page.len() < 100;
                        markets.extend(page);
                        if short {
                            break;
                        }
                        offset += 100;
                    }
                    Err(e) => {
                        tracing::warn!("lock-harvest discovery page failed: {}", e);
                        break;
                    }
                }
            }
            if !markets.is_empty() {
                self.discovered = discover_open_temp_markets(&markets);
                tracing::info!(
                    groups = self.discovered.len(),
                    "lock-harvest discovery refreshed"
                );
            }
        }

        let eligible: Vec<WeatherBotMarket> =
            self.eligible_groups(ctx.now).into_iter().cloned().collect();
        if eligible.is_empty() {
            return Vec::new();
        }

        // ── METAR per distinct airport among eligible groups ─────────────
        let mut icaos: Vec<(&str, chrono_tz::Tz)> = Vec::new();
        for wm in &eligible {
            if !icaos.iter().any(|(i, _)| *i == wm.icao) {
                icaos.push((&wm.icao, wm.tz));
            }
        }
        for (icao, tz) in icaos {
            match fetch_observations(&ctx.http, icao, ctx.now).await {
                Ok(obs) => {
                    let today = ctx.now.with_timezone(&tz).date_naive();
                    // No forecast anchor in headless mode; the guards'
                    // absolute band + jump checks still apply.
                    let (max_c, _) = replay_observed_max_guarded(&obs, tz, today, None);
                    let (min_c, _) = replay_observed_min_guarded(&obs, tz, today, None);
                    self.extremes.insert(
                        icao.to_string(),
                        IcaoExtremes {
                            observed_max_c: max_c,
                            observed_min_c: min_c,
                            latest_at: obs.first().map(|o| o.observed_at),
                        },
                    );
                }
                Err(e) => tracing::warn!(icao = %icao, "METAR fetch failed: {}", e),
            }
        }

        // ── Lock detection + entry filter ────────────────────────────────
        let mut intents = Vec::new();
        for wm in &eligible {
            let Some(ex) = self.extremes.get(&wm.icao) else {
                continue;
            };
            let observed_c = match wm.metric {
                TempMetric::Highest => ex.observed_max_c,
                TempMetric::Lowest => ex.observed_min_c,
            };
            let observed = observed_c.map(|c| wm.unit.celsius_to_native(c));
            let margin = wm.unit.margin_from_celsius(self.cfg.margin_c);
            let window_end = match wm.metric {
                TempMetric::Highest => self.cfg.peak_heat_end_hour,
                TempMetric::Lowest => self.cfg.dawn_end_hour,
            };
            let local_hour = ctx.now.with_timezone(&wm.tz).hour();
            let buckets: Vec<Bucket> = wm.brackets.iter().map(|b| b.bucket.clone()).collect();

            let lock = detect_lock(
                wm.metric, observed, &buckets, local_hour, window_end, margin, None,
            );
            let LockState::Locked {
                winning_index,
                observed_extreme_c,
                headroom_deg,
            } = lock
            else {
                continue;
            };
            let Some(wb) = wm.brackets.get(winning_index) else {
                continue;
            };

            let token = &wb.bucket.yes_token_id;
            let ask = match ctx.client.get_order_book(token).await {
                Ok(book) => match book.asks.first().map(|l| l.price).filter(|p| *p > 0.0) {
                    Some(a) => a,
                    None => continue,
                },
                Err(e) => {
                    tracing::warn!(token = %token, "book fetch failed: {}", e);
                    continue;
                }
            };

            let hours = wm
                .end_date
                .map(|end| (end - ctx.now).num_seconds() as f64 / 3600.0);
            let metar_age = ex.latest_at.map(|at| (ctx.now - at).num_seconds());
            let Some(size) = entry_size(ask, hours, metar_age, &self.cfg) else {
                continue;
            };

            let label = format!(
                "{} {} {}",
                wm.city,
                wm.metric.short(),
                bracket_label(&wb.bucket, wm.unit)
            );
            intents.push(Intent {
                token_id: token.clone(),
                condition_id: wb.condition_id.clone(),
                side: Side::Buy,
                limit_price: ask,
                size,
                order_type: OrderType::Fok,
                neg_risk: wb.neg_risk,
                label,
                context: serde_json::json!({
                    "icao": wm.icao,
                    "observed_extreme": observed_extreme_c,
                    "headroom_deg": headroom_deg,
                    "hours_to_resolution": hours,
                    "metar_age_secs": metar_age,
                    "ask": ask,
                }),
            });
        }
        intents
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> LockHarvestConfig {
        LockHarvestConfig::default()
    }

    #[test]
    fn defaults_encode_the_study() {
        let c = cfg();
        assert!((c.floor_price - 0.97).abs() < 1e-9);
        assert!((c.ceiling_price - 0.99).abs() < 1e-9);
        assert!((c.min_hours_to_resolution - 4.0).abs() < 1e-9);
        assert!((c.max_hours_to_resolution - 7.0).abs() < 1e-9);
    }

    // Golden scenarios replayed from the June 2026 study.

    #[test]
    fn accepts_in_band_in_window_fresh() {
        // Seoul-style winner: ask 0.98 at T−6h with a 5-minute-old METAR.
        let size = entry_size(0.98, Some(6.0), Some(300), &cfg()).unwrap();
        assert!((size - 5.10).abs() < 1e-9); // $5 / 0.98 floored to 2dp
    }

    #[test]
    fn rejects_the_june_loss_profile() {
        // Madrid 2026-06-28: flagged 0.95 at T−6.4h — lost $5 live. The
        // price floor must exclude it.
        assert_eq!(entry_size(0.95, Some(6.4), Some(300), &cfg()), None);
        // Milan 2026-06-09: 0.85 at T−6.9h — lost. Also excluded.
        assert_eq!(entry_size(0.85, Some(6.9), Some(300), &cfg()), None);
    }

    #[test]
    fn rejects_outside_entry_window() {
        // Shanghai 2026-06-08: entered T−14.7h — leader flipped. Too early.
        assert_eq!(entry_size(0.98, Some(14.7), Some(300), &cfg()), None);
        // Inside T−4h the fee eats the edge.
        assert_eq!(entry_size(0.98, Some(2.0), Some(300), &cfg()), None);
        // Unknown resolution time: refuse.
        assert_eq!(entry_size(0.98, None, Some(300), &cfg()), None);
    }

    #[test]
    fn rejects_stale_or_missing_metar() {
        assert_eq!(entry_size(0.98, Some(6.0), Some(3600), &cfg()), None);
        assert_eq!(entry_size(0.98, Some(6.0), None, &cfg()), None);
        assert_eq!(entry_size(0.98, Some(6.0), Some(-10), &cfg()), None);
    }

    #[test]
    fn rejects_above_ceiling() {
        // 0.995 leaves nothing after the fee.
        assert_eq!(entry_size(0.995, Some(6.0), Some(300), &cfg()), None);
    }

    #[test]
    fn config_section_parses_from_engine_toml() {
        let table: toml::value::Table = toml::from_str(
            r#"
[lock_harvest]
floor_price = 0.98
usd_per_entry = 4.0
"#,
        )
        .unwrap();
        let c: LockHarvestConfig = table
            .get("lock_harvest")
            .cloned()
            .unwrap()
            .try_into()
            .unwrap();
        assert!((c.floor_price - 0.98).abs() < 1e-9);
        assert!((c.usd_per_entry - 4.0).abs() < 1e-9);
        // Untouched fields keep defaults.
        assert!((c.ceiling_price - 0.99).abs() < 1e-9);
    }
}
