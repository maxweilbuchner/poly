//! Strategy engine — a headless runtime that runs any [`Strategy`] against
//! Polymarket with central risk management, paper/live execution, settlement,
//! and a persistent performance ledger.
//!
//! ```text
//! ┌──────────┐ intents ┌─────────────┐ approved ┌──────────┐ fills ┌────────┐
//! │ Strategy │────────▶│ RiskManager │─────────▶│ Executor │──────▶│ Ledger │
//! └──────────┘         └─────────────┘          └──────────┘       └────────┘
//!      ▲                     ▲                      paper|live          │
//!      │ tick                │ portfolio state rebuilt per tick         │
//!      └─────────────────────┴───────────────────────────────settlement─┘
//! ```
//!
//! Design constraints, in priority order:
//! 1. **Paper-first.** Live trading requires `--live` *and* per-run interactive
//!    confirmation; there is no way to configure the engine to start live.
//! 2. **One chokepoint.** Every intent passes [`risk::RiskManager::approve`];
//!    rejections are audited with the specific control that fired.
//! 3. **Honest accounting.** Paper fills charge the estimated taker fee, and
//!    settlement uses on-chain market resolutions — not the strategy's own
//!    opinion of whether it won.
//!
//! A note on "HFT": Polymarket's CLOB is REST/WebSocket with matching in the
//! hundreds of milliseconds, and this engine polls on a seconds-scale tick.
//! It is a *systematic* trading engine, not a low-latency one — genuinely
//! latency-competitive strategies (sub-second queue position games) are out of
//! scope and would lose to colocated takers anyway.

pub mod ledger;
pub mod risk;
pub mod strategies;
pub mod strategy;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::PolyClient;
use crate::engine::ledger::{
    metrics, portfolio_state, EngineAudit, EngineAuditKind, EngineTrade, TradeMode, TradeStatus,
};
use crate::engine::risk::{RiskConfig, RiskManager};
use crate::engine::strategy::{Intent, Strategy, TickContext};
use crate::execution::{confirm_fill, FillOutcome};
use crate::types::{PlaceOrderParams, Side};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    /// Seconds between strategy evaluation ticks.
    #[serde(default = "default_tick_secs")]
    pub tick_secs: u64,
    /// Seconds between settlement sweeps of open trades.
    #[serde(default = "default_settle_secs")]
    pub settle_secs: u64,
    /// Taker fee rate assumed when the live per-token rate is unavailable.
    #[serde(default = "default_fee_rate_bps")]
    pub assumed_fee_rate_bps: u64,
    #[serde(default)]
    pub risk: RiskConfig,
    /// Strategy-specific tables, passed through opaquely (each strategy
    /// deserializes its own section, e.g. `[lock_harvest]`).
    #[serde(flatten)]
    pub extra: toml::value::Table,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            tick_secs: default_tick_secs(),
            settle_secs: default_settle_secs(),
            assumed_fee_rate_bps: default_fee_rate_bps(),
            risk: RiskConfig::default(),
            extra: toml::value::Table::new(),
        }
    }
}

fn default_tick_secs() -> u64 {
    30
}
fn default_settle_secs() -> u64 {
    600
}
fn default_fee_rate_bps() -> u64 {
    1000
}

impl EngineConfig {
    /// `$XDG_CONFIG_HOME/poly/engine.toml`.
    pub fn default_path() -> PathBuf {
        crate::config::config_dir().join("engine.toml")
    }

    /// Load from `path`; absent file → defaults, malformed file → hard error
    /// (silently trading on defaults the user didn't intend is worse).
    pub fn load_or_default(path: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: EngineConfig = toml::from_str(&text)
                    .map_err(|e| format!("parse {}: {}", path.display(), e))?;
                cfg.risk.validate()?;
                Ok(cfg)
            }
            Err(_) => Ok(Self::default()),
        }
    }
}

/// Run `strategy` until Ctrl-C. `live == false` (the default) paper-trades:
/// every approved intent is recorded as a simulated fill at its limit price
/// with the estimated fee — no order ever reaches the CLOB.
pub async fn run<S: Strategy>(
    client: Arc<PolyClient>,
    mut strategy: S,
    cfg: EngineConfig,
    live: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let name = strategy.name();
    let mode = if live {
        TradeMode::Live
    } else {
        TradeMode::Paper
    };
    let risk = RiskManager::new(cfg.risk.clone());
    let audit = EngineAudit::open(EngineAudit::default_path())?;
    let ledger_path = ledger::ledger_path();
    let mut trades = ledger::load_ledger_from(&ledger_path);

    let http = Arc::new(
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()?,
    );

    println!(
        "engine: strategy={} mode={} tick={}s | risk: ${:.2}/order, {}/day, daily-loss ${:.2}, exposure ${:.2} total / ${:.2} per market, kill-switch {}@${:.2}",
        name,
        if live { "LIVE" } else { "paper" },
        cfg.tick_secs,
        cfg.risk.per_order_usd,
        cfg.risk.max_orders_per_day,
        cfg.risk.max_daily_loss_usd,
        cfg.risk.max_total_exposure_usd,
        cfg.risk.max_market_exposure_usd,
        cfg.risk.kill_trailing_n,
        cfg.risk.kill_min_ev,
    );

    let mut ticker = tokio::time::interval(Duration::from_secs(cfg.tick_secs.max(5)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_settle = std::time::Instant::now() - Duration::from_secs(cfg.settle_secs);
    let mut tick: u64 = 0;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = ticker.tick() => {}
        }

        let ctx = TickContext {
            client: Arc::clone(&client),
            http: Arc::clone(&http),
            now: chrono::Utc::now(),
            tick,
        };
        tick += 1;

        let intents = strategy.evaluate(&ctx).await;
        for intent in intents {
            handle_intent(
                &client,
                &risk,
                &audit,
                &mut trades,
                &ledger_path,
                name,
                mode,
                &cfg,
                &intent,
                live,
            )
            .await;
        }

        if last_settle.elapsed() >= Duration::from_secs(cfg.settle_secs) {
            last_settle = std::time::Instant::now();
            settle_open_trades(&client, &audit, &mut trades, &ledger_path).await;
            let m = metrics(&trades);
            println!(
                "[{}] {} trades ({} open) | realized ${:+.2} | win rate {} | max DD ${:.2} | exposure ${:.2}",
                ctx.now.format("%H:%M:%S"),
                m.trades,
                m.open,
                m.realized,
                m.win_rate.map_or("n/a".into(), |w| format!("{:.1}%", w * 100.0)),
                m.max_drawdown,
                m.open_exposure,
            );
        }
    }

    println!("\nengine stopped; final report:");
    print_status(&trades);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_intent(
    client: &PolyClient,
    risk: &RiskManager,
    audit: &EngineAudit,
    trades: &mut Vec<EngineTrade>,
    ledger_path: &std::path::Path,
    name: &str,
    mode: TradeMode,
    cfg: &EngineConfig,
    intent: &Intent,
    live: bool,
) {
    // Per-token idempotency: one open/settled trade per token per strategy.
    // Strategies re-emit while a signal holds; the ledger must not double up.
    if trades
        .iter()
        .any(|t| t.token_id == intent.token_id && t.strategy == name)
    {
        return;
    }

    audit.append(
        name,
        EngineAuditKind::Intent,
        &intent.token_id,
        &intent.label,
        serde_json::json!({
            "side": intent.side,
            "price": intent.limit_price,
            "size": intent.size,
            "context": intent.context,
        }),
    );

    let portfolio = portfolio_state(trades, risk.config().kill_trailing_n);
    if let Err(reason) = risk.approve(intent, &portfolio) {
        tracing::info!(token = %intent.token_id, "risk rejected: {}", reason);
        audit.append(
            name,
            EngineAuditKind::RiskRejected,
            &intent.token_id,
            &intent.label,
            serde_json::json!({ "reason": reason }),
        );
        return;
    }

    let fee_rate = client
        .get_fee_rate(&intent.token_id)
        .await
        .unwrap_or(cfg.assumed_fee_rate_bps);
    let fee = PolyClient::calculate_fee(intent.size, intent.limit_price, fee_rate);

    let mut trade = EngineTrade {
        strategy: name.to_string(),
        mode,
        token_id: intent.token_id.clone(),
        condition_id: intent.condition_id.clone(),
        side: intent.side,
        label: intent.label.clone(),
        price: intent.limit_price,
        size: intent.size,
        fee,
        entered_at: chrono::Utc::now(),
        status: TradeStatus::Open,
        pnl: 0.0,
        settled_at: None,
        order_id: None,
    };

    if !live {
        audit.append(
            name,
            EngineAuditKind::PaperFill,
            &intent.token_id,
            &intent.label,
            serde_json::json!({ "price": intent.limit_price, "size": intent.size, "fee": fee }),
        );
        println!(
            "paper fill: {} {} {:.2} @ {:.3} (fee est ${:.4}) — {}",
            match intent.side {
                Side::Buy => "BUY",
                Side::Sell => "SELL",
            },
            intent.token_id_short(),
            intent.size,
            intent.limit_price,
            fee,
            intent.label
        );
        trades.push(trade);
        ledger::save_ledger_to(ledger_path, trades);
        return;
    }

    // ── Live path ────────────────────────────────────────────────────────
    let params = PlaceOrderParams {
        token_id: intent.token_id.clone(),
        price: intent.limit_price,
        size: intent.size,
        side: intent.side,
        order_type: intent.order_type,
        expiry: None,
        neg_risk: intent.neg_risk,
    };
    match client.place_order(&params).await {
        Ok(order_id) => {
            audit.append(
                name,
                EngineAuditKind::OrderSubmitted,
                &intent.token_id,
                &intent.label,
                serde_json::json!({ "order_id": order_id, "price": intent.limit_price, "size": intent.size, "fee_rate_bps": fee_rate }),
            );
            match confirm_fill(client, &order_id, intent.size, "engine").await {
                FillOutcome::Filled(filled) => {
                    audit.append(
                        name,
                        EngineAuditKind::Fill,
                        &intent.token_id,
                        &intent.label,
                        serde_json::json!({ "order_id": order_id, "filled_size": filled }),
                    );
                    println!(
                        "LIVE fill: {:.2} @ {:.3} — {}",
                        filled, intent.limit_price, intent.label
                    );
                    trade.size = filled;
                    trade.fee = PolyClient::calculate_fee(filled, intent.limit_price, fee_rate);
                    trade.order_id = Some(order_id);
                    trades.push(trade);
                    ledger::save_ledger_to(ledger_path, trades);
                }
                FillOutcome::NotFilled(reason) => {
                    audit.append(
                        name,
                        EngineAuditKind::NotFilled,
                        &intent.token_id,
                        &intent.label,
                        serde_json::json!({ "order_id": order_id, "reason": reason }),
                    );
                }
                FillOutcome::Indeterminate(reason) => {
                    // Fate unknown: record the trade as open with the order id
                    // so a human reconciles it — never resubmit.
                    tracing::error!(order_id = %order_id, "fill unconfirmed: {}", reason);
                    audit.append(
                        name,
                        EngineAuditKind::NotFilled,
                        &intent.token_id,
                        &intent.label,
                        serde_json::json!({ "order_id": order_id, "reason": format!("UNCONFIRMED: {}", reason) }),
                    );
                    trade.order_id = Some(order_id);
                    trades.push(trade);
                    ledger::save_ledger_to(ledger_path, trades);
                }
            }
        }
        Err(e) => {
            audit.append(
                name,
                EngineAuditKind::NotFilled,
                &intent.token_id,
                &intent.label,
                serde_json::json!({ "reason": format!("place_order failed: {}", e) }),
            );
            tracing::warn!("place_order failed: {}", e);
        }
    }
}

/// Settle open trades against on-chain resolutions. The market's settlement —
/// not the strategy's opinion — decides won/lost.
async fn settle_open_trades(
    client: &PolyClient,
    audit: &EngineAudit,
    trades: &mut [EngineTrade],
    ledger_path: &std::path::Path,
) {
    let mut changed = false;
    for t in trades.iter_mut() {
        if t.status != TradeStatus::Open {
            continue;
        }
        let Ok(Some(res)) = client.get_market_resolution(&t.condition_id).await else {
            continue;
        };
        // Buy-side YES token wins iff the market resolved "Yes".
        let won = res.resolution.eq_ignore_ascii_case("yes");
        t.settle(won, chrono::Utc::now());
        audit.append(
            &t.strategy.clone(),
            EngineAuditKind::Settled,
            &t.token_id.clone(),
            &t.label.clone(),
            serde_json::json!({ "won": won, "pnl": t.pnl }),
        );
        changed = true;
    }
    if changed {
        ledger::save_ledger_to(ledger_path, trades);
    }
}

/// Print the ledger report for `poly engine status`.
pub fn print_status(trades: &[EngineTrade]) {
    let m = metrics(trades);
    println!("trades:        {} ({} open)", m.trades, m.open);
    println!("wins/losses:   {}/{}", m.wins, m.losses);
    println!(
        "win rate:      {}",
        m.win_rate
            .map_or("n/a".into(), |w| format!("{:.1}%", w * 100.0))
    );
    println!("realized PnL:  ${:+.2}", m.realized);
    println!(
        "avg PnL/trade: {}",
        m.avg_pnl.map_or("n/a".into(), |a| format!("${:+.4}", a))
    );
    println!(
        "profit factor: {}",
        m.profit_factor
            .map_or("n/a".into(), |p| format!("{:.2}", p))
    );
    println!("max drawdown:  ${:.2}", m.max_drawdown);
    println!("open exposure: ${:.2}", m.open_exposure);
}

impl Intent {
    /// First 8 chars of the token id for log lines.
    fn token_id_short(&self) -> &str {
        &self.token_id[..self.token_id.len().min(8)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_strategy_passthrough() {
        let cfg: EngineConfig = toml::from_str(
            r#"
tick_secs = 15

[risk]
per_order_usd = 3.0

[lock_harvest]
floor_price = 0.98
"#,
        )
        .unwrap();
        assert_eq!(cfg.tick_secs, 15);
        assert!((cfg.risk.per_order_usd - 3.0).abs() < 1e-9);
        // Unknown tables are kept for the strategy to deserialize.
        let lh = cfg.extra.get("lock_harvest").unwrap();
        assert!((lh.get("floor_price").unwrap().as_float().unwrap() - 0.98).abs() < 1e-9);
        // Untouched risk fields fall back to defaults.
        assert_eq!(cfg.risk.max_orders_per_day, 10);
    }

    #[test]
    fn missing_config_is_defaults() {
        let cfg = EngineConfig::load_or_default(std::path::Path::new("/nonexistent/engine.toml"))
            .unwrap();
        assert_eq!(cfg.tick_secs, 30);
        assert_eq!(cfg.assumed_fee_rate_bps, 1000);
    }
}
