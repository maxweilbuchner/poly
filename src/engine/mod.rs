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
//! 3. **Honest accounting.** Paper fills charge the estimated fee for the
//!    execution style that produced them (taker crossing the spread, maker
//!    resting inside it), and settlement uses on-chain market resolutions —
//!    not the strategy's own opinion of whether it won.
//!
//! A note on "HFT": Polymarket's CLOB is REST/WebSocket with matching in the
//! hundreds of milliseconds, and this engine polls on a seconds-scale tick.
//! It is a *systematic* trading engine, not a low-latency one — genuinely
//! latency-competitive strategies (sub-second queue position games) are out of
//! scope and would lose to colocated takers anyway.

pub mod ledger;
pub mod maker;
pub mod report;
pub mod risk;
pub mod strategies;
pub mod strategy;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::PolyClient;
use crate::engine::ledger::{
    comparable_win_rate, metrics, portfolio_state, EngineAudit, EngineAuditKind, EngineTrade,
    TradeMode, TradeStatus,
};
use crate::engine::maker::{BookTop, MakerAction, PendingMakerOrder};
use crate::engine::risk::{RiskConfig, RiskManager, SizingConfig, SizingMode, SizingOutcome};
use crate::engine::strategy::{Intent, Strategy, TickContext};
use crate::execution::{clob_minimum_violation, confirm_fill, FillOutcome};
use crate::types::{OrderStatus, OrderType, PlaceOrderParams, Side};

/// Where the maker fee rate came from when a maker fill is booked. Recorded on
/// every maker audit record so PnL provenance is never guesswork.
const MAKER_FEE_SOURCE: &str = "assumed_maker_fee_rate_bps (engine.toml)";

/// How an approved intent reaches the book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStyle {
    /// Cross the spread immediately at the intent's limit price, paying the
    /// taker fee. The engine's original and default behaviour.
    #[default]
    Taker,
    /// Rest inside the spread and wait to be lifted, paying the maker fee.
    Maker,
    /// Choose per intent from the live book ([`maker::choose_style`]): rest
    /// when posting inside the spread is possible (or crossing is not), cross
    /// when the spread is one tick and the far side is within the limit — the
    /// price improvement without maker mode's risk of missing fills a taker
    /// would have taken.
    Auto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineConfig {
    /// Seconds between strategy evaluation ticks.
    #[serde(default = "default_tick_secs")]
    pub tick_secs: u64,
    /// Seconds between settlement sweeps of open trades.
    #[serde(default = "default_settle_secs")]
    pub settle_secs: u64,
    /// Taker fee rate assumed when the live per-token rate is unavailable.
    /// 500 bps matches the published weather-category taker rate (0.05, per
    /// docs.polymarket.com/trading/fees as of 2026-09); the fee itself follows
    /// the bell curve `rate × p × (1−p)`, so this is cents at 0.97+ entries.
    #[serde(default = "default_fee_rate_bps")]
    pub assumed_fee_rate_bps: u64,
    /// How approved intents are executed. Defaults to `taker`, so an existing
    /// config keeps its current behaviour untouched.
    #[serde(default)]
    pub execution: ExecutionStyle,
    /// Maker mode: abandon a resting order after this many seconds without a
    /// fill. Measured from the first post, so repricing cannot keep an attempt
    /// alive forever.
    #[serde(default = "default_maker_timeout_secs")]
    pub maker_timeout_secs: u64,
    /// Maker mode: minimum seconds between repricings of a resting order.
    #[serde(default = "default_maker_reprice_secs")]
    pub maker_reprice_secs: u64,
    /// Maker mode: fee rate (bps) assumed for a passive fill.
    ///
    /// Polymarket applies fees at match time and charges maker fills at the
    /// maker rate, which this client cannot query per token — no live maker
    /// rate is available, so this assumption is what gets charged, and it is
    /// stamped into every maker audit record alongside its source so PnL
    /// provenance stays explicit. 0 matches Polymarket's current maker
    /// schedule; raise it to model a fee-bearing venue.
    #[serde(default)]
    pub assumed_maker_fee_rate_bps: u64,
    /// Redeem settled winners on-chain as they resolve. Off by default: it
    /// spends gas and signs a transaction, so it is an explicit opt-in. Paper
    /// mode ignores it entirely.
    #[serde(default)]
    pub auto_redeem: bool,
    #[serde(default)]
    pub risk: RiskConfig,
    #[serde(default)]
    pub sizing: SizingConfig,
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
            execution: ExecutionStyle::default(),
            maker_timeout_secs: default_maker_timeout_secs(),
            maker_reprice_secs: default_maker_reprice_secs(),
            assumed_maker_fee_rate_bps: 0,
            auto_redeem: false,
            risk: RiskConfig::default(),
            sizing: SizingConfig::default(),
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
    500
}
fn default_maker_timeout_secs() -> u64 {
    900
}
fn default_maker_reprice_secs() -> u64 {
    60
}

impl EngineConfig {
    /// `$XDG_CONFIG_HOME/poly/engine.toml`.
    pub fn default_path() -> PathBuf {
        crate::config::config_dir().join("engine.toml")
    }

    /// Reject a config that cannot be executed as written, naming the field.
    pub fn validate(&self) -> Result<(), String> {
        if self.execution != ExecutionStyle::Taker {
            if self.maker_timeout_secs == 0 {
                return Err("maker_timeout_secs must be positive".into());
            }
            if self.maker_reprice_secs == 0 {
                return Err("maker_reprice_secs must be positive".into());
            }
            if self.maker_reprice_secs > self.maker_timeout_secs {
                return Err(format!(
                    "maker_reprice_secs ({}) exceeds maker_timeout_secs ({}) — the order would expire before it could ever reprice",
                    self.maker_reprice_secs, self.maker_timeout_secs
                ));
            }
        }
        if self.assumed_maker_fee_rate_bps > 10_000 {
            return Err("assumed_maker_fee_rate_bps must be ≤ 10000 (100%)".into());
        }
        self.sizing.validate()?;
        self.risk.validate()
    }

    /// Load from `path`; absent file → defaults, malformed file → hard error
    /// (silently trading on defaults the user didn't intend is worse).
    pub fn load_or_default(path: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: EngineConfig = toml::from_str(&text)
                    .map_err(|e| format!("parse {}: {}", path.display(), e))?;
                cfg.validate()?;
                Ok(cfg)
            }
            Err(_) => Ok(Self::default()),
        }
    }
}

/// Run `strategy` until Ctrl-C. `live == false` (the default) paper-trades —
/// no order ever reaches the CLOB. Under `execution = "taker"` every approved
/// intent is recorded as a simulated fill at its limit price with the estimated
/// taker fee; under `"maker"` it is modelled as resting inside the spread and
/// only fills once the book trades through it (see [`maker`]).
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
        "engine: strategy={} mode={} exec={} tick={}s | risk: ${:.2}/order, {}/day, daily-loss ${:.2}, exposure ${:.2} total / ${:.2} per market, kill-switch {}@${:.2}",
        name,
        if live { "LIVE" } else { "paper" },
        match cfg.execution {
            ExecutionStyle::Taker => "taker".to_string(),
            ExecutionStyle::Maker => format!(
                "maker (repost {}s, timeout {}s, fee {}bps assumed)",
                cfg.maker_reprice_secs, cfg.maker_timeout_secs, cfg.assumed_maker_fee_rate_bps
            ),
            ExecutionStyle::Auto => format!(
                "auto (rest inside 2-tick+ spreads, cross 1-tick; repost {}s, timeout {}s)",
                cfg.maker_reprice_secs, cfg.maker_timeout_secs
            ),
        },
        cfg.tick_secs,
        cfg.risk.per_order_usd,
        cfg.risk.max_orders_per_day,
        cfg.risk.max_daily_loss_usd,
        cfg.risk.max_total_exposure_usd,
        cfg.risk.max_market_exposure_usd,
        cfg.risk.kill_trailing_n,
        cfg.risk.kill_min_ev,
    );
    println!(
        "sizing: {} | auto-redeem: {}",
        match cfg.sizing.mode {
            SizingMode::Fixed => "fixed (strategy's own size)".to_string(),
            SizingMode::Kelly => format!(
                "{:.2}× Kelly, ≥{} comparable resolved trades",
                cfg.sizing.kelly_fraction, cfg.sizing.kelly_min_trades
            ),
        },
        if cfg.auto_redeem && live {
            "on"
        } else if cfg.auto_redeem {
            "on (ignored in paper mode)"
        } else {
            "off"
        },
    );

    let mut ticker = tokio::time::interval(Duration::from_secs(cfg.tick_secs.max(5)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_settle = std::time::Instant::now() - Duration::from_secs(cfg.settle_secs);
    let mut tick: u64 = 0;
    // Maker orders resting on the book. Lives in the loop, never persisted:
    // an attempt that never fills leaves audit records only, so the ledger
    // stays a record of fills and a expired attempt cannot block a retry.
    let mut pending: Vec<PendingMakerOrder> = Vec::new();
    // Refreshed on the settlement cadence, never per intent: reading it live
    // is an RPC round trip.
    let mut bankroll = read_bankroll(&client, &cfg, live).await;
    if cfg.sizing.mode == SizingMode::Kelly {
        println!("bankroll: ${:.2} ({})", bankroll.usd, bankroll.source);
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = ticker.tick() => {}
        }

        // Resolve resting orders before evaluating: a fill this tick must be
        // visible to the risk manager and the per-token dedupe below.
        if !pending.is_empty() {
            poll_pending_makers(
                &client,
                &audit,
                &mut trades,
                &ledger_path,
                &cfg,
                &mut pending,
                mode,
                live,
            )
            .await;
        }

        let ctx = TickContext {
            client: Arc::clone(&client),
            http: Arc::clone(&http),
            now: chrono::Utc::now(),
            tick,
            live,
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
                &mut pending,
                bankroll,
            )
            .await;
        }

        if last_settle.elapsed() >= Duration::from_secs(cfg.settle_secs) {
            last_settle = std::time::Instant::now();
            settle_open_trades(&client, &audit, &mut trades, &ledger_path, &cfg, live).await;
            if cfg.sizing.mode == SizingMode::Kelly {
                bankroll = read_bankroll(&client, &cfg, live).await;
            }
            let m = metrics(&trades);
            println!(
                "[{}] {} trades ({} open) | realized ${:+.2} | win rate {} | max DD ${:.2} | exposure ${:.2}{}",
                ctx.now.format("%H:%M:%S"),
                m.trades,
                m.open,
                m.realized,
                m.win_rate.map_or("n/a".into(), |w| format!("{:.1}%", w * 100.0)),
                m.max_drawdown,
                m.open_exposure,
                // Resting attempts are not trades and never enter the metrics;
                // report them separately so the line is not silently short.
                if pending.is_empty() {
                    String::new()
                } else {
                    format!(" | {} maker resting", pending.len())
                },
            );
        }
    }

    // Shutdown: a live order left resting would trade unsupervised.
    if !pending.is_empty() {
        drain_pending_makers(
            &client,
            &audit,
            &mut trades,
            &ledger_path,
            &mut pending,
            mode,
            live,
        )
        .await;
    }

    println!("\nengine stopped; final report:");
    print_status(&trades);
    Ok(())
}

/// The capital Kelly sizes against, and where that number came from.
#[derive(Debug, Clone, Copy)]
struct Bankroll {
    usd: f64,
    source: &'static str,
}

/// Read the bankroll for sizing. Live mode reads the on-chain balance, which
/// is an RPC round trip — callers refresh it on the slow settlement cadence,
/// never once per intent. Paper mode, and any live read that fails, uses the
/// configured bankroll and says so, so the audit never implies a real balance
/// it did not see.
async fn read_bankroll(client: &PolyClient, cfg: &EngineConfig, live: bool) -> Bankroll {
    let configured = |source| Bankroll {
        usd: cfg.sizing.paper_bankroll,
        source,
    };
    if !live {
        return configured("paper_bankroll (config)");
    }
    match client.get_balance().await {
        Ok(usd) if usd > 0.0 => Bankroll {
            usd,
            source: "on-chain balance",
        },
        Ok(_) => configured("paper_bankroll (config; on-chain balance read as zero)"),
        Err(e) => {
            tracing::warn!(
                "bankroll: on-chain balance unavailable, using paper_bankroll: {}",
                e
            );
            configured("paper_bankroll (config; on-chain balance unavailable)")
        }
    }
}

/// Flatten a sizing decision for the audit trail.
fn sizing_audit(decision: &SizingOutcome, bankroll: &Bankroll) -> serde_json::Value {
    let detail = |kelly: &crate::engine::risk::KellyDetail| {
        serde_json::json!({
            "win_prob": kelly.win_prob,
            "samples": kelly.samples,
            "full_kelly": kelly.full_kelly,
            "applied_fraction": kelly.applied_fraction,
            "stake_usd": kelly.stake_usd,
            "bankroll": kelly.bankroll,
            "bankroll_source": bankroll.source,
        })
    };
    match decision {
        SizingOutcome::Fixed { reason } => {
            serde_json::json!({ "decision": "fixed", "reason": reason })
        }
        SizingOutcome::Scaled { size, kelly } => {
            let mut v = detail(kelly);
            v["decision"] = "scaled".into();
            v["size"] = (*size).into();
            v
        }
        SizingOutcome::Skip { reason, kelly } => {
            let mut v = kelly
                .as_ref()
                .map(detail)
                .unwrap_or_else(|| serde_json::json!({}));
            v["decision"] = "skipped".into();
            v["reason"] = reason.as_str().into();
            v
        }
    }
}

/// Per-token idempotency: one open/settled trade per token per strategy, plus
/// at most one resting maker attempt. Strategies re-emit while a signal holds
/// and the ledger must not double up — but an *expired* maker attempt appears
/// in neither list, deliberately, so the strategy is free to try again.
fn already_engaged(
    trades: &[EngineTrade],
    pending: &[PendingMakerOrder],
    name: &str,
    token_id: &str,
) -> bool {
    trades
        .iter()
        .any(|t| t.token_id == token_id && t.strategy == name)
        || pending
            .iter()
            .any(|p| p.token_id == token_id && p.strategy == name)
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
    proposed: &Intent,
    live: bool,
    pending: &mut Vec<PendingMakerOrder>,
    bankroll: Bankroll,
) {
    if already_engaged(trades, pending, name, &proposed.token_id) {
        return;
    }

    let portfolio = portfolio_state(trades, risk.config().kill_trailing_n);
    // Size before approving: the caps must judge the order that will actually
    // be traded, not the one the strategy proposed. `q` is measured off the
    // ledger over the same trailing window the kill switch uses.
    let evidence = comparable_win_rate(
        trades,
        name,
        proposed.side,
        proposed.limit_price,
        risk.config().kill_trailing_n,
    );
    let decision = risk.size(&cfg.sizing, proposed, evidence, bankroll.usd, &portfolio);
    let resized;
    let intent = match &decision {
        SizingOutcome::Scaled { size, .. } => {
            resized = Intent {
                size: *size,
                ..proposed.clone()
            };
            &resized
        }
        SizingOutcome::Fixed { .. } | SizingOutcome::Skip { .. } => proposed,
    };

    audit.append(
        name,
        EngineAuditKind::Intent,
        &intent.token_id,
        &intent.label,
        serde_json::json!({
            "side": intent.side,
            "outcome": intent.outcome,
            "price": intent.limit_price,
            "size": intent.size,
            "requested_size": proposed.size,
            "sizing": sizing_audit(&decision, &bankroll),
            "context": intent.context,
        }),
    );

    if let SizingOutcome::Skip { reason, .. } = &decision {
        tracing::info!(token = %intent.token_id, "sizing declined: {}", reason);
        return;
    }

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

    let style = match cfg.execution {
        ExecutionStyle::Auto => match client.get_order_book(&intent.token_id).await {
            Ok(book) => {
                let top = BookTop::from_book(&book);
                let chosen = maker::choose_style(intent.side, intent.limit_price, &top);
                tracing::info!(
                    token = %intent.token_id_short(),
                    bid = ?top.best_bid,
                    ask = ?top.best_ask,
                    "auto execution chose {:?}",
                    chosen
                );
                chosen
            }
            // No book, no basis to rest on — attempt the cross, which
            // re-validates against the live book at submit time.
            Err(e) => {
                tracing::warn!(token = %intent.token_id_short(), "auto style book fetch failed: {} — crossing", e);
                ExecutionStyle::Taker
            }
        },
        s => s,
    };
    if style == ExecutionStyle::Maker {
        post_maker_order(client, audit, cfg, pending, name, intent, live).await;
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
        outcome: intent.outcome,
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

// ── Maker execution ───────────────────────────────────────────────────────
//
// A risk-approved intent does not fill on arrival: it is posted inside the
// spread and revisited each tick. Paper mode models the resting order against
// the public book; live mode asks the exchange about our actual order and uses
// the book only to decide when to reprice or give up.

/// Post a risk-approved intent passively. Nothing enters the ledger here — a
/// posted order is an *attempt*, and only a fill is a trade.
async fn post_maker_order(
    client: &PolyClient,
    audit: &EngineAudit,
    cfg: &EngineConfig,
    pending: &mut Vec<PendingMakerOrder>,
    name: &str,
    intent: &Intent,
    live: bool,
) {
    let top = match client.get_order_book(&intent.token_id).await {
        Ok(book) => BookTop::from_book(&book),
        Err(e) => {
            audit_maker_abandoned(audit, name, intent, &format!("book fetch failed: {}", e));
            return;
        }
    };
    let Some(price) = maker::post_price(intent.side, intent.limit_price, &top) else {
        audit_maker_abandoned(
            audit,
            name,
            intent,
            "no non-crossing price available inside the spread",
        );
        return;
    };
    // Posting below the limit shrinks the notional, which can drop a
    // just-legal order under a CLOB minimum.
    if let Some(v) = clob_minimum_violation(intent.size, price) {
        audit_maker_abandoned(audit, name, intent, &format!("post at {:.3}: {}", price, v));
        return;
    }

    let now = chrono::Utc::now();
    let mut p = PendingMakerOrder {
        strategy: name.to_string(),
        token_id: intent.token_id.clone(),
        condition_id: intent.condition_id.clone(),
        label: intent.label.clone(),
        side: intent.side,
        outcome: intent.outcome,
        limit_price: intent.limit_price,
        posted_price: price,
        size: intent.size,
        neg_risk: intent.neg_risk,
        fee_rate_bps: cfg.assumed_maker_fee_rate_bps,
        fee_rate_source: MAKER_FEE_SOURCE,
        posted_at: now,
        repriced_at: now,
        order_id: None,
    };

    if live {
        match client.place_order(&maker_order_params(&p)).await {
            Ok(order_id) => {
                audit.append(
                    name,
                    EngineAuditKind::OrderSubmitted,
                    &intent.token_id,
                    &intent.label,
                    serde_json::json!({ "order_id": order_id, "price": price, "size": p.size, "order_type": "GTC" }),
                );
                p.order_id = Some(order_id);
            }
            Err(e) => {
                audit_maker_abandoned(audit, name, intent, &format!("place_order failed: {}", e));
                tracing::warn!("maker place_order failed: {}", e);
                return;
            }
        }
    }

    audit.append(
        name,
        EngineAuditKind::MakerPosted,
        &intent.token_id,
        &intent.label,
        serde_json::json!({
            "price": price,
            "limit_price": intent.limit_price,
            "size": p.size,
            "best_bid": top.best_bid,
            "best_ask": top.best_ask,
            "tick": top.tick,
            "fee_rate_bps": p.fee_rate_bps,
            "fee_rate_source": p.fee_rate_source,
            "order_id": p.order_id,
            "context": intent.context,
        }),
    );
    println!(
        "maker post: {} {} {:.2} @ {:.3} (limit {:.3}) — {}",
        match intent.side {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        },
        intent.token_id_short(),
        p.size,
        price,
        intent.limit_price,
        intent.label
    );
    pending.push(p);
}

fn maker_order_params(p: &PendingMakerOrder) -> PlaceOrderParams {
    PlaceOrderParams {
        token_id: p.token_id.clone(),
        price: p.posted_price,
        size: p.size,
        side: p.side,
        order_type: OrderType::Gtc,
        expiry: None,
        neg_risk: p.neg_risk,
    }
}

/// An attempt that never reached the book. Audited as `not_filled` (nothing
/// was ever posted, so it is not a maker expiry) and left out of the ledger.
fn audit_maker_abandoned(audit: &EngineAudit, name: &str, intent: &Intent, reason: &str) {
    tracing::info!(token = %intent.token_id, "maker post skipped: {}", reason);
    audit.append(
        name,
        EngineAuditKind::NotFilled,
        &intent.token_id,
        &intent.label,
        serde_json::json!({ "reason": reason }),
    );
}

/// Advance every resting order by one tick.
#[allow(clippy::too_many_arguments)]
async fn poll_pending_makers(
    client: &PolyClient,
    audit: &EngineAudit,
    trades: &mut Vec<EngineTrade>,
    ledger_path: &std::path::Path,
    cfg: &EngineConfig,
    pending: &mut Vec<PendingMakerOrder>,
    mode: TradeMode,
    live: bool,
) {
    let now = chrono::Utc::now();
    let mut keep: Vec<PendingMakerOrder> = Vec::with_capacity(pending.len());

    for mut p in std::mem::take(pending) {
        // Live: our own order's fate is the exchange's to report, never the
        // book's to imply.
        if live {
            match live_rest_outcome(client, &p).await {
                LiveRestOutcome::Filled(size) => {
                    record_maker_fill(audit, trades, ledger_path, &p, size, mode);
                    continue;
                }
                LiveRestOutcome::Gone(reason) => {
                    audit_maker_expired(audit, &p, &reason);
                    continue;
                }
                LiveRestOutcome::Resting => {}
            }
        }

        let top = match client.get_order_book(&p.token_id).await {
            Ok(book) => BookTop::from_book(&book),
            Err(e) => {
                // No book this tick: hold, but never past the timeout — a
                // stale attempt must not linger just because reads are failing.
                if (now - p.posted_at).num_seconds().max(0) as u64 >= cfg.maker_timeout_secs {
                    finish_maker(
                        client,
                        audit,
                        trades,
                        ledger_path,
                        &p,
                        "timeout (order book unavailable)",
                        mode,
                        live,
                    )
                    .await;
                } else {
                    tracing::warn!(token = %p.token_id, "maker book poll failed: {}", e);
                    keep.push(p);
                }
                continue;
            }
        };

        match maker::evaluate(
            &p,
            &top,
            now,
            cfg.maker_reprice_secs,
            cfg.maker_timeout_secs,
        ) {
            // Paper only: the ask traded down to our bid, so the market
            // provably cleared our price. Booked at our price, not the ask's.
            MakerAction::Fill if !live => {
                record_maker_fill(audit, trades, ledger_path, &p, p.size, mode);
            }
            // Live: the book crossing us is not a fill until the CLOB says so.
            MakerAction::Fill | MakerAction::Hold => keep.push(p),
            MakerAction::Reprice(new_price) => {
                let from = p.posted_price;
                if live {
                    // Cancel first; anything that matched in the meantime is
                    // reconciled and ends the attempt.
                    if cancel_live_rest(client, audit, trades, ledger_path, &p, "repriced", mode)
                        .await
                    {
                        continue;
                    }
                    let mut next = p.clone();
                    next.posted_price = new_price;
                    match client.place_order(&maker_order_params(&next)).await {
                        Ok(order_id) => next.order_id = Some(order_id),
                        Err(e) => {
                            audit_maker_expired(
                                audit,
                                &p,
                                &format!("repost failed: {} — attempt abandoned", e),
                            );
                            continue;
                        }
                    }
                    p = next;
                }
                p.posted_price = new_price;
                p.repriced_at = now;
                audit.append(
                    &p.strategy,
                    EngineAuditKind::MakerRepriced,
                    &p.token_id,
                    &p.label,
                    serde_json::json!({
                        "from": from,
                        "to": new_price,
                        "best_bid": top.best_bid,
                        "best_ask": top.best_ask,
                        "order_id": p.order_id,
                    }),
                );
                keep.push(p);
            }
            MakerAction::Expire => {
                finish_maker(
                    client,
                    audit,
                    trades,
                    ledger_path,
                    &p,
                    "timeout without a fill",
                    mode,
                    live,
                )
                .await;
            }
        }
    }
    *pending = keep;
}

/// Cancel every resting order at shutdown. Paper attempts simply evaporate.
async fn drain_pending_makers(
    client: &PolyClient,
    audit: &EngineAudit,
    trades: &mut Vec<EngineTrade>,
    ledger_path: &std::path::Path,
    pending: &mut Vec<PendingMakerOrder>,
    mode: TradeMode,
    live: bool,
) {
    for p in std::mem::take(pending) {
        finish_maker(
            client,
            audit,
            trades,
            ledger_path,
            &p,
            "engine stopped",
            mode,
            live,
        )
        .await;
    }
}

/// End an attempt: cancel the live order (reconciling any late match) and
/// audit the expiry. Nothing enters the ledger unless shares actually moved.
#[allow(clippy::too_many_arguments)]
async fn finish_maker(
    client: &PolyClient,
    audit: &EngineAudit,
    trades: &mut Vec<EngineTrade>,
    ledger_path: &std::path::Path,
    p: &PendingMakerOrder,
    reason: &str,
    mode: TradeMode,
    live: bool,
) {
    if live && cancel_live_rest(client, audit, trades, ledger_path, p, reason, mode).await {
        return;
    }
    audit_maker_expired(audit, p, reason);
}

fn audit_maker_expired(audit: &EngineAudit, p: &PendingMakerOrder, reason: &str) {
    audit.append(
        &p.strategy,
        EngineAuditKind::MakerExpired,
        &p.token_id,
        &p.label,
        serde_json::json!({
            "reason": reason,
            "price": p.posted_price,
            "size": p.size,
            "resting_secs": (chrono::Utc::now() - p.posted_at).num_seconds(),
            "order_id": p.order_id,
        }),
    );
    println!(
        "maker {}: {:.2} @ {:.3} — {} ({})",
        if reason.starts_with("engine stopped") {
            "cancelled"
        } else {
            "expired"
        },
        p.size,
        p.posted_price,
        p.label,
        reason
    );
}

/// Cancel a live resting order and reconcile whatever matched before the
/// cancel landed. Returns `true` when the attempt has been accounted for (a
/// fill or an unconfirmed row was written), `false` when the order is
/// confirmed dead with nothing matched and the caller may repost.
async fn cancel_live_rest(
    client: &PolyClient,
    audit: &EngineAudit,
    trades: &mut Vec<EngineTrade>,
    ledger_path: &std::path::Path,
    p: &PendingMakerOrder,
    reason: &str,
    mode: TradeMode,
) -> bool {
    let Some(order_id) = p.order_id.as_deref() else {
        return false;
    };
    if let Err(e) = client.cancel_order(order_id).await {
        // A cancel can fail because the order already matched — confirm below
        // rather than assuming either way.
        tracing::warn!(oid = %order_id, "maker cancel failed: {}", e);
    }
    match confirm_fill(client, order_id, p.size, "GTC").await {
        FillOutcome::Filled(filled) => {
            record_maker_fill(audit, trades, ledger_path, p, filled, mode);
            true
        }
        FillOutcome::NotFilled(_) => false,
        FillOutcome::Indeterminate(r) => {
            // Fate unknown: record it open with the order id for a human to
            // reconcile, exactly as the taker path does. Never repost.
            tracing::error!(oid = %order_id, "maker fill unconfirmed: {}", r);
            audit.append(
                &p.strategy,
                EngineAuditKind::NotFilled,
                &p.token_id,
                &p.label,
                serde_json::json!({ "order_id": order_id, "reason": format!("UNCONFIRMED after {}: {}", reason, r) }),
            );
            trades.push(maker_trade(p, p.size, mode));
            ledger::save_ledger_to(ledger_path, trades);
            true
        }
    }
}

enum LiveRestOutcome {
    /// Still working on the book.
    Resting,
    /// Matched, carrying the filled size.
    Filled(f64),
    /// Terminal without a match (cancelled elsewhere, or vanished).
    Gone(String),
}

/// Ask the CLOB what became of our resting order this tick.
async fn live_rest_outcome(client: &PolyClient, p: &PendingMakerOrder) -> LiveRestOutcome {
    let Some(order_id) = p.order_id.as_deref() else {
        return LiveRestOutcome::Resting;
    };
    match client.get_order_status(order_id).await {
        Ok(Some(st)) => match st.status {
            OrderStatus::Filled => LiveRestOutcome::Filled(if st.size_matched > 0.0 {
                st.size_matched
            } else {
                p.size
            }),
            OrderStatus::Cancelled => {
                if st.size_matched > 0.0 {
                    LiveRestOutcome::Filled(st.size_matched)
                } else {
                    LiveRestOutcome::Gone("order cancelled outside the engine".into())
                }
            }
            // A partial match keeps working the remainder; the rest is
            // captured when we cancel on reprice or timeout.
            OrderStatus::Live | OrderStatus::PartiallyFilled | OrderStatus::Unknown => {
                LiveRestOutcome::Resting
            }
        },
        // Out of the live store: a fully matched order rolls into history.
        Ok(None) => match client.get_order_history(50).await {
            Ok(history) => match history.iter().find(|o| o.id == order_id) {
                Some(o) if o.size_matched > 0.0 => LiveRestOutcome::Filled(o.size_matched),
                Some(_) => LiveRestOutcome::Gone("order closed in history with 0 matched".into()),
                None => LiveRestOutcome::Resting,
            },
            Err(_) => LiveRestOutcome::Resting,
        },
        Err(e) => {
            tracing::warn!(oid = %order_id, "maker status poll failed: {}", e);
            LiveRestOutcome::Resting
        }
    }
}

/// The ledger row for a maker fill: our posted price and the maker fee — the
/// whole point of the mode.
fn maker_trade(p: &PendingMakerOrder, size: f64, mode: TradeMode) -> EngineTrade {
    EngineTrade {
        strategy: p.strategy.clone(),
        mode,
        token_id: p.token_id.clone(),
        condition_id: p.condition_id.clone(),
        side: p.side,
        outcome: p.outcome,
        label: p.label.clone(),
        price: p.posted_price,
        size,
        fee: PolyClient::calculate_fee(size, p.posted_price, p.fee_rate_bps),
        entered_at: chrono::Utc::now(),
        status: TradeStatus::Open,
        pnl: 0.0,
        settled_at: None,
        order_id: p.order_id.clone(),
    }
}

fn record_maker_fill(
    audit: &EngineAudit,
    trades: &mut Vec<EngineTrade>,
    ledger_path: &std::path::Path,
    p: &PendingMakerOrder,
    size: f64,
    mode: TradeMode,
) {
    let trade = maker_trade(p, size, mode);
    audit.append(
        &p.strategy,
        EngineAuditKind::MakerFilled,
        &p.token_id,
        &p.label,
        serde_json::json!({
            "price": trade.price,
            "size": trade.size,
            "fee": trade.fee,
            "fee_rate_bps": p.fee_rate_bps,
            "fee_rate_source": p.fee_rate_source,
            "mode": mode,
            "resting_secs": (trade.entered_at - p.posted_at).num_seconds(),
            "order_id": p.order_id,
        }),
    );
    println!(
        "{} maker fill: {} {:.2} @ {:.3} (fee ${:.4} @ {}bps) — {}",
        match mode {
            TradeMode::Paper => "paper",
            TradeMode::Live => "LIVE",
        },
        p.token_id_short(),
        trade.size,
        trade.price,
        trade.fee,
        p.fee_rate_bps,
        p.label
    );
    trades.push(trade);
    ledger::save_ledger_to(ledger_path, trades);
}

/// Settle open trades against on-chain resolutions. The market's settlement —
/// not the strategy's opinion — decides won/lost.
async fn settle_open_trades(
    client: &PolyClient,
    audit: &EngineAudit,
    trades: &mut [EngineTrade],
    ledger_path: &std::path::Path,
    cfg: &EngineConfig,
    live: bool,
) {
    let mut changed = false;
    let mut redeem: Vec<(String, String, String)> = Vec::new();
    for t in trades.iter_mut() {
        if t.status != TradeStatus::Open {
            continue;
        }
        let Ok(Some(res)) = client.get_market_resolution(&t.condition_id).await else {
            continue;
        };
        // The held leg wins iff the market resolved its way — a NO buy profits
        // from a "No" resolution.
        let won = t.outcome.wins_on(&res.resolution);
        t.settle(won, chrono::Utc::now());
        audit.append(
            &t.strategy.clone(),
            EngineAuditKind::Settled,
            &t.token_id.clone(),
            &t.label.clone(),
            serde_json::json!({
                "won": won,
                "outcome": t.outcome,
                "resolution": res.resolution,
                "pnl": t.pnl,
            }),
        );
        if should_redeem(cfg, live, won, t.mode) {
            redeem.push((t.strategy.clone(), t.condition_id.clone(), t.label.clone()));
        }
        changed = true;
    }
    if changed {
        // Persist before redeeming: settlement bookkeeping must survive even
        // if the on-chain call hangs or the process dies during it.
        ledger::save_ledger_to(ledger_path, trades);
    }
    for (strategy, condition_id, label) in dedupe_redemptions(redeem) {
        redeem_winner(client, audit, &strategy, &condition_id, &label).await;
    }
}

/// Whether a just-settled trade earns an on-chain redemption. Opt-in, live
/// only, winners only — a paper "position" has nothing to redeem, and a loser
/// has nothing to collect.
fn should_redeem(cfg: &EngineConfig, live: bool, won: bool, mode: TradeMode) -> bool {
    won && cfg.auto_redeem && live && mode == TradeMode::Live
}

/// One redemption per market: `redeemPositions` settles the whole condition,
/// so two winning trades in the same market must not send two transactions.
fn dedupe_redemptions(mut targets: Vec<(String, String, String)>) -> Vec<(String, String, String)> {
    let mut seen = std::collections::HashSet::new();
    targets.retain(|(_, condition_id, _)| seen.insert(condition_id.clone()));
    targets
}

/// Redeem one resolved winner on-chain. Best effort by construction: the
/// ledger is already saved, so any failure here is audited and reported, never
/// allowed to disturb settlement bookkeeping.
async fn redeem_winner(
    client: &PolyClient,
    audit: &EngineAudit,
    strategy: &str,
    condition_id: &str,
    label: &str,
) {
    match client.redeem_position(condition_id).await {
        Ok(tx) => {
            println!("redeemed {} — tx {}", label, tx);
            audit.append(
                strategy,
                EngineAuditKind::Redeemed,
                condition_id,
                label,
                serde_json::json!({ "condition_id": condition_id, "tx_hash": tx }),
            );
        }
        Err(e) => {
            // `redeem_position` already fails with actionable text (missing
            // POLYGON_RPC_URL / POLY_PRIVATE_KEY, or a proxy-held position
            // that must be redeemed on polymarket.com). Pass it through
            // verbatim rather than flattening it to "redeem failed".
            tracing::warn!(condition_id = %condition_id, "auto-redeem failed: {}", e);
            println!("auto-redeem skipped for {} — {}", label, e);
            audit.append(
                strategy,
                EngineAuditKind::RedeemFailed,
                condition_id,
                label,
                serde_json::json!({ "condition_id": condition_id, "reason": e.to_string() }),
            );
        }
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
        assert_eq!(cfg.assumed_fee_rate_bps, 500);
    }

    #[test]
    fn execution_defaults_to_taker_so_existing_configs_are_unchanged() {
        let cfg: EngineConfig = toml::from_str("tick_secs = 15\n").unwrap();
        assert_eq!(cfg.execution, ExecutionStyle::Taker);
        assert_eq!(cfg.maker_timeout_secs, 900);
        assert_eq!(cfg.maker_reprice_secs, 60);
        assert_eq!(cfg.assumed_maker_fee_rate_bps, 0);
        assert!(cfg.validate().is_ok());

        let cfg: EngineConfig = toml::from_str("execution = \"maker\"\n").unwrap();
        assert_eq!(cfg.execution, ExecutionStyle::Maker);
    }

    #[test]
    fn auto_execution_parses_and_shares_the_maker_validation() {
        let cfg: EngineConfig = toml::from_str("execution = \"auto\"\n").unwrap();
        assert_eq!(cfg.execution, ExecutionStyle::Auto);
        assert!(cfg.validate().is_ok());
        // Auto rests orders too, so the maker timing rules apply to it.
        let cfg: EngineConfig =
            toml::from_str("execution = \"auto\"\nmaker_timeout_secs = 0\n").unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn maker_config_ranges_are_validated() {
        let cfg: EngineConfig =
            toml::from_str("execution = \"maker\"\nmaker_reprice_secs = 1200\n").unwrap();
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("maker_reprice_secs"), "{}", err);

        let cfg: EngineConfig =
            toml::from_str("execution = \"maker\"\nmaker_timeout_secs = 0\n").unwrap();
        assert!(cfg.validate().is_err());

        // The same nonsense under taker execution is inert, not an error.
        let cfg: EngineConfig = toml::from_str("maker_reprice_secs = 1200\n").unwrap();
        assert!(cfg.validate().is_ok());

        let cfg: EngineConfig = toml::from_str("assumed_maker_fee_rate_bps = 10001\n").unwrap();
        assert!(cfg.validate().is_err());
    }

    fn pending_order(fee_rate_bps: u64) -> PendingMakerOrder {
        let now = chrono::Utc::now();
        PendingMakerOrder {
            strategy: "lock-harvest".into(),
            token_id: "tok".into(),
            condition_id: "0xc".into(),
            label: "Madrid H 34°C".into(),
            side: Side::Buy,
            outcome: crate::engine::ledger::Outcome::Yes,
            limit_price: 0.98,
            posted_price: 0.96,
            size: 5.0,
            neg_risk: false,
            fee_rate_bps,
            fee_rate_source: MAKER_FEE_SOURCE,
            posted_at: now,
            repriced_at: now,
            order_id: None,
        }
    }

    #[test]
    fn maker_fill_books_the_posted_price_and_the_maker_fee() {
        let ledger = tempfile::NamedTempFile::new().unwrap();
        let audit_file = tempfile::NamedTempFile::new().unwrap();
        let audit = EngineAudit::open(audit_file.path().to_path_buf()).unwrap();
        let p = pending_order(20);
        let mut trades = Vec::new();
        record_maker_fill(
            &audit,
            &mut trades,
            ledger.path(),
            &p,
            p.size,
            TradeMode::Paper,
        );

        assert_eq!(trades.len(), 1);
        // Booked at where we rested (0.96), not at the intent's 0.98 limit.
        assert!((trades[0].price - 0.96).abs() < 1e-9);
        // Maker fee at 20bps, not the 1000bps taker assumption.
        let maker_fee = PolyClient::calculate_fee(5.0, 0.96, 20);
        let taker_fee = PolyClient::calculate_fee(5.0, 0.96, 1000);
        assert!((trades[0].fee - maker_fee).abs() < 1e-12);
        assert!(trades[0].fee < taker_fee);

        // Fee provenance is on the record, not implied.
        let line = std::fs::read_to_string(audit_file.path()).unwrap();
        assert!(line.contains("maker_filled"), "{}", line);
        assert!(line.contains("\"fee_rate_bps\":20"), "{}", line);
        assert!(line.contains(MAKER_FEE_SOURCE), "{}", line);
        // The fill is persisted, so a restart does not re-enter the position.
        assert_eq!(ledger::load_ledger_from(ledger.path()).len(), 1);
    }

    #[test]
    fn expired_attempt_leaves_the_ledger_clean_and_allows_a_retry() {
        let audit_file = tempfile::NamedTempFile::new().unwrap();
        let audit = EngineAudit::open(audit_file.path().to_path_buf()).unwrap();
        let p = pending_order(0);
        let mut pending = vec![p.clone()];
        let trades: Vec<EngineTrade> = Vec::new();

        // While resting, the same token is refused.
        assert!(already_engaged(&trades, &pending, &p.strategy, &p.token_id));

        // Expiry: audited, but nothing enters the ledger…
        audit_maker_expired(&audit, &p, "timeout without a fill");
        pending.clear();

        // …so the next tick's intent for the same token is free to post again.
        assert!(!already_engaged(
            &trades,
            &pending,
            &p.strategy,
            &p.token_id
        ));
        // …and the never-filled attempt cannot pollute metrics or exposure.
        let m = metrics(&trades);
        assert_eq!(m.trades, 0);
        assert_eq!(m.open, 0);
        assert!((m.open_exposure - 0.0).abs() < 1e-12);
        assert_eq!(portfolio_state(&trades, 40).orders_today, 0);

        let line = std::fs::read_to_string(audit_file.path()).unwrap();
        assert!(line.contains("maker_expired"), "{}", line);
    }

    #[test]
    fn sizing_and_redemption_defaults_preserve_current_behaviour() {
        let cfg: EngineConfig = toml::from_str("tick_secs = 15\n").unwrap();
        assert_eq!(cfg.sizing.mode, SizingMode::Fixed);
        assert!(!cfg.auto_redeem, "auto-redeem must be opt-in");
        assert!(cfg.validate().is_ok());

        // The tables parse where a user would put them.
        let cfg: EngineConfig = toml::from_str(
            r#"
auto_redeem = true

[sizing]
mode = "kelly"
kelly_fraction = 0.5
kelly_min_trades = 10
paper_bankroll = 250.0
"#,
        )
        .unwrap();
        assert_eq!(cfg.sizing.mode, SizingMode::Kelly);
        assert!(cfg.auto_redeem);
        assert!((cfg.sizing.kelly_fraction - 0.5).abs() < 1e-12);
        assert_eq!(cfg.sizing.kelly_min_trades, 10);
        assert!(cfg.validate().is_ok());

        // A broken sizing table is a hard error, not a silent default.
        let cfg: EngineConfig =
            toml::from_str("[sizing]\nmode = \"kelly\"\nkelly_fraction = 3.0\n").unwrap();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn redemption_is_opt_in_live_and_for_winners_only() {
        let off = EngineConfig::default();
        let on = EngineConfig {
            auto_redeem: true,
            ..EngineConfig::default()
        };
        // Default config: settlement behaves exactly as before.
        assert!(!should_redeem(&off, true, true, TradeMode::Live));
        // Opted in, live, won → redeem.
        assert!(should_redeem(&on, true, true, TradeMode::Live));
        // …but never for a loser, a paper run, or a paper row in a live run.
        assert!(!should_redeem(&on, true, false, TradeMode::Live));
        assert!(!should_redeem(&on, false, true, TradeMode::Paper));
        assert!(!should_redeem(&on, true, true, TradeMode::Paper));
    }

    #[test]
    fn redemption_is_one_transaction_per_market() {
        // Two winning trades in the same market settle with one redeemPositions.
        let targets = vec![
            (
                "s".to_string(),
                "0xaaa".to_string(),
                "bucket 33".to_string(),
            ),
            (
                "s".to_string(),
                "0xaaa".to_string(),
                "bucket 34".to_string(),
            ),
            (
                "s".to_string(),
                "0xbbb".to_string(),
                "other market".to_string(),
            ),
        ];
        let deduped = dedupe_redemptions(targets);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].1, "0xaaa");
        assert_eq!(deduped[0].2, "bucket 33", "first winner keeps the label");
        assert_eq!(deduped[1].1, "0xbbb");
    }

    #[test]
    fn maker_fills_carry_the_intent_outcome() {
        let mut p = pending_order(0);
        p.outcome = crate::engine::ledger::Outcome::No;
        let trade = maker_trade(&p, p.size, TradeMode::Paper);
        assert_eq!(trade.outcome, crate::engine::ledger::Outcome::No);
        // …so it settles on a "No" resolution, not against it.
        let mut settled = trade.clone();
        settled.settle(settled.outcome.wins_on("No"), chrono::Utc::now());
        assert_eq!(settled.status, TradeStatus::Won);
    }

    #[test]
    fn sizing_audit_records_the_whole_derivation() {
        let bankroll = Bankroll {
            usd: 39.2,
            source: "paper_bankroll (config)",
        };
        let kelly = crate::engine::risk::KellyDetail {
            win_prob: 0.99,
            samples: 40,
            full_kelly: 0.5,
            applied_fraction: 0.125,
            bankroll: 39.2,
            stake_usd: 4.9,
        };
        let v = sizing_audit(&SizingOutcome::Scaled { size: 5.0, kelly }, &bankroll);
        assert_eq!(v["decision"], "scaled");
        assert_eq!(v["win_prob"], 0.99);
        assert_eq!(v["samples"], 40);
        assert_eq!(v["bankroll_source"], "paper_bankroll (config)");
        assert_eq!(v["size"], 5.0);

        let v = sizing_audit(
            &SizingOutcome::Fixed {
                reason: "sizing=fixed".into(),
            },
            &bankroll,
        );
        assert_eq!(v["decision"], "fixed");
        assert_eq!(v["reason"], "sizing=fixed");

        // A skip carries the arithmetic that produced it, not just a verdict.
        let v = sizing_audit(
            &SizingOutcome::Skip {
                reason: "no Kelly edge".into(),
                kelly: Some(kelly),
            },
            &bankroll,
        );
        assert_eq!(v["decision"], "skipped");
        assert_eq!(v["reason"], "no Kelly edge");
        assert_eq!(v["full_kelly"], 0.5);
    }

    #[test]
    fn a_filled_attempt_still_blocks_a_duplicate() {
        let p = pending_order(0);
        let trades = vec![maker_trade(&p, p.size, TradeMode::Paper)];
        assert!(already_engaged(&trades, &[], &p.strategy, &p.token_id));
        // A different strategy on the same token is a separate book.
        assert!(!already_engaged(&trades, &[], "other", &p.token_id));
    }
}
