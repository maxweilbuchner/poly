use colored::Colorize;

use crate::tui::screens::rewards::Amount;
use crate::types::{Market, MarketStatus, Order, OrderBook, OrderStatus, Position, Side};

const COL_SEP: &str = "  ";

// ── Market search results ─────────────────────────────────────────────────────

pub fn print_market_list(markets: &[Market]) {
    if markets.is_empty() {
        println!("{}", "No markets found.".yellow());
        return;
    }

    let q_width = 60usize;
    println!(
        "{:<width$}{}{}",
        "QUESTION".bold(),
        COL_SEP,
        "STATUS   VOL($M)  ENDS".bold(),
        width = q_width
    );
    println!("{}", "─".repeat(100).dimmed());

    for m in markets {
        let q = truncate(&m.question, q_width);
        let vol = if m.volume >= 1_000_000.0 {
            format!("{:.1}M", m.volume / 1_000_000.0)
        } else if m.volume >= 1_000.0 {
            format!("{:.1}K", m.volume / 1_000.0)
        } else {
            format!("{:.0}", m.volume)
        };

        let end = m
            .end_date
            .as_deref()
            .and_then(|s| s.get(..10))
            .unwrap_or("—");

        let status_str = match m.status {
            MarketStatus::Active => "ACTIVE".green().to_string(),
            MarketStatus::Closed => "CLOSED".red().to_string(),
            MarketStatus::Unknown => "UNKNWN".yellow().to_string(),
        };

        println!(
            "{:<width$}{}{}   {:>7}  {}",
            q,
            COL_SEP,
            status_str,
            vol,
            end,
            width = q_width
        );
    }
}

// ── Single market detail ──────────────────────────────────────────────────────

pub fn print_market_detail(market: &Market) {
    let status_str = match market.status {
        MarketStatus::Active => "ACTIVE".green().bold(),
        MarketStatus::Closed => "CLOSED".red().bold(),
        MarketStatus::Unknown => "UNKNOWN".yellow().bold(),
    };

    println!();
    println!("{}", "═".repeat(80).dimmed());
    println!("{}", market.question.bold().white());
    println!("{}", "─".repeat(80).dimmed());
    if let Some(desc) = &market.description {
        if !desc.is_empty() {
            println!("  {}", desc.dimmed());
            println!("{}", "─".repeat(80).dimmed());
        }
    }
    println!("  Condition ID : {}", market.condition_id.cyan());
    println!("  Slug         : {}", market.slug.dimmed());
    println!("  Status       : {}", status_str);
    if let Some(end) = &market.end_date {
        println!("  Ends         : {}", end.get(..10).unwrap_or(end));
    }
    if let Some(cat) = &market.category {
        println!("  Category     : {}", cat);
    }
    let vol = format_volume(market.volume);
    let liq = format_volume(market.liquidity);
    println!("  Volume       : {}", vol.yellow());
    println!("  Liquidity    : {}", liq);

    if !market.outcomes.is_empty() {
        println!();
        println!("{}", "  OUTCOMES".bold());
        println!(
            "  {:<30} {:>8} {:>8} {:>8} {:>10}  TOKEN ID",
            "NAME", "BID", "ASK", "MID", "ASK DEPTH"
        );
        println!("  {}", "─".repeat(90).dimmed());
        for o in &market.outcomes {
            println!(
                "  {:<30} {:>8} {:>8} {:>8} {:>10}  {}",
                o.name,
                format!("{:.3}", o.bid).green().to_string(),
                format!("{:.3}", o.ask).red().to_string(),
                format!("{:.3}", o.price),
                format!("{:.1}", o.ask_depth),
                o.token_id.dimmed()
            );
        }
    }
    println!("{}", "═".repeat(80).dimmed());
    println!();
}

// ── Order book ────────────────────────────────────────────────────────────────

pub fn print_order_book(book: &OrderBook, outcome_name: &str) {
    let depth = 10usize;

    println!();
    println!("  {} {}", "ORDER BOOK —".bold(), outcome_name.bold().cyan());
    println!("  Token ID: {}", book.token_id.dimmed());
    println!();
    println!(
        "  {:>10}  {:>12}    {:>12}  {:>10}",
        "BID QTY".bold(),
        "BID PRICE".bold(),
        "ASK PRICE".bold(),
        "ASK QTY".bold()
    );
    println!("  {}", "─".repeat(54).dimmed());

    let bids: Vec<_> = book.bids.iter().take(depth).collect();
    let asks: Vec<_> = book.asks.iter().take(depth).collect();
    let rows = bids.len().max(asks.len());

    for i in 0..rows {
        let bid_str = bids
            .get(i)
            .map(|l| format!("{:>10.1}  {:>12.4}", l.size, l.price));
        let ask_str = asks
            .get(i)
            .map(|l| format!("{:>12.4}  {:>10.1}", l.price, l.size));

        let bid_display = bid_str
            .as_deref()
            .unwrap_or("                        ")
            .green()
            .to_string();
        let ask_display = ask_str
            .as_deref()
            .unwrap_or("                        ")
            .red()
            .to_string();

        println!("  {}    {}", bid_display, ask_display);
    }

    let spread = match (book.bids.first(), book.asks.first()) {
        (Some(b), Some(a)) => format!("{:.4}", a.price - b.price),
        _ => "—".to_string(),
    };
    println!();
    println!("  Spread: {}", spread.yellow());
    println!();
}

// ── Orders list ───────────────────────────────────────────────────────────────

/// One market of `poly rewards`: what it paid, and what the engine's live
/// quotes estimated it would.
#[derive(Debug, Clone, PartialEq)]
pub struct RewardRow {
    pub question: String,
    pub usd: f64,
    /// `None` without a live estimate for the market.
    pub estimated: Option<f64>,
}

/// The paid markets in payout order, each with its estimate, then the
/// markets estimated but not paid.
pub fn reward_rows(
    earned: &[crate::types::RewardEarning],
    estimated: &[crate::engine::ledger::EstimatedReward],
) -> Vec<RewardRow> {
    let estimate = |cid: &str| {
        estimated
            .iter()
            .find(|e| e.condition_id == cid)
            .map(|e| e.usd)
    };
    let mut rows: Vec<RewardRow> = earned
        .iter()
        .map(|e| RewardRow {
            question: e.question.clone(),
            usd: e.usd,
            estimated: estimate(&e.condition_id),
        })
        .collect();
    rows.extend(
        estimated
            .iter()
            .filter(|e| !earned.iter().any(|p| p.condition_id == e.condition_id))
            .map(|e| RewardRow {
                question: e.question.clone(),
                usd: 0.0,
                estimated: Some(e.usd),
            }),
    );
    rows
}

/// `amount` is what the day came to, which for a day the exchange has
/// forgotten is not the sum of `earned`.
pub fn print_reward_earnings(
    date: &str,
    earned: &[crate::types::RewardEarning],
    estimated: &[crate::engine::ledger::EstimatedReward],
    amount: Amount,
) {
    let rows = reward_rows(earned, estimated);
    // Paid or estimated, but the exchange lists no markets for it.
    let forgotten = earned.is_empty() && amount != Amount::Usd(0.0);
    if rows.is_empty() {
        let text = match amount {
            Amount::Usd(paid) if forgotten => {
                format!("${paid:.2} paid for {date}. The exchange no longer lists its markets.")
            }
            _ => format!("No liquidity rewards earned on {date}."),
        };
        println!("{}", text.yellow());
        return;
    }
    let est = !estimated.is_empty();
    let est_col = |v: String| {
        if est {
            format!("  {v:>9}")
        } else {
            String::new()
        }
    };
    let width = if est { 82 } else { 71 };
    println!(
        "{:<60}  {:>9}{}",
        "MARKET".bold(),
        "EARNED".bold(),
        est_col("ESTIMATED".bold().to_string())
    );
    println!("{}", "─".repeat(width).dimmed());
    for r in &rows {
        let usd = if forgotten {
            "—".to_string()
        } else {
            format!("${:.2}", r.usd)
        };
        println!(
            "{:<60}  {:>9}{}",
            truncate(&r.question, 60),
            usd,
            est_col(r.estimated.map_or("—".to_string(), |v| format!("${v:.2}")))
        );
    }
    let total_est: f64 = rows.iter().filter_map(|r| r.estimated).sum();
    let n = earned.len();
    let label = match amount {
        Amount::Usd(_) if forgotten => format!("Paid for {date}"),
        Amount::Estimate(_) => format!("Nothing paid for {date}"),
        Amount::Usd(_) => format!("{n} market{} paid on {date}", if n == 1 { "" } else { "s" }),
    };
    println!("{}", "─".repeat(width).dimmed());
    println!(
        "{:<60}  {:>9}{}",
        label,
        earned_cell(amount).bold(),
        est_col(format!("${total_est:.2}"))
    );
    if est {
        println!(
            "{}",
            "ESTIMATED is the engine's own estimate for its live quotes that day; — means none."
                .dimmed()
        );
    }
    if forgotten {
        println!("{}", FORGOTTEN_NOTE.dimmed());
    }
}

const FORGOTTEN_NOTE: &str =
    "The exchange keeps a day's earnings for about a week; — under EARNED means it has none.";

/// What the exchange counted or paid; an estimate is not that.
fn earned_cell(amount: Amount) -> String {
    match amount {
        Amount::Usd(v) => format!("${v:.2}"),
        Amount::Estimate(_) => "—".to_string(),
    }
}

/// One day of `poly rewards <first> <second>`: what was paid, by market, and
/// what the engine's live quotes estimated.
pub type RewardDay = (
    String,
    Vec<crate::types::RewardEarning>,
    Vec<crate::engine::ledger::EstimatedReward>,
);

/// `amounts` is what each of `days` came to.
pub fn print_reward_range(days: &[RewardDay], amounts: &[Amount]) {
    let est = days.iter().any(|(_, _, e)| !e.is_empty());
    let est_col = |v: String| {
        if est {
            format!("  {v:>9}")
        } else {
            String::new()
        }
    };
    let width = if est { 42 } else { 31 };
    println!(
        "{:<10}  {:>8}  {:>9}{}",
        "DAY".bold(),
        "MARKETS".bold(),
        "EARNED".bold(),
        est_col("ESTIMATED".bold().to_string())
    );
    println!("{}", "─".repeat(width).dimmed());
    // Folded from +0: an empty f64 sum is -0, printed "$-0.00".
    let guess = |estimated: &[crate::engine::ledger::EstimatedReward]| {
        estimated.iter().fold(0.0, |a, e| a + e.usd)
    };
    let mut forgotten = false;
    for ((date, earned, estimated), amount) in days.iter().zip(amounts) {
        let markets = if earned.is_empty() && *amount != Amount::Usd(0.0) {
            forgotten = true;
            "—".to_string()
        } else {
            earned.len().to_string()
        };
        println!(
            "{:<10}  {:>8}  {:>9}{}",
            date,
            markets,
            earned_cell(*amount),
            est_col(if estimated.is_empty() {
                "—".to_string()
            } else {
                format!("${:.2}", guess(estimated))
            })
        );
    }
    // The days that are only estimated are in neither the total nor the
    // average.
    let known: Vec<f64> = amounts
        .iter()
        .filter_map(|a| match a {
            Amount::Usd(v) => Some(*v),
            Amount::Estimate(_) => None,
        })
        .collect();
    let total = known.iter().fold(0.0, |a, v| a + v);
    let total_est: f64 = days.iter().map(|(_, _, e)| guess(e)).sum();
    let n = days.len();
    println!("{}", "─".repeat(width).dimmed());
    println!(
        "{:<20}  {:>9}{}",
        format!("{n} day{}", if n == 1 { "" } else { "s" }),
        format!("${total:.2}").bold(),
        est_col(format!("${total_est:.2}"))
    );
    println!(
        "{}",
        format!(
            "${:.2} a day. `poly rewards <day>` lists a day's markets.",
            total / known.len().max(1) as f64
        )
        .dimmed()
    );
    if forgotten {
        println!("{}", FORGOTTEN_NOTE.dimmed());
    }
}

pub fn print_orders(orders: &[Order]) {
    if orders.is_empty() {
        println!("{}", "No open orders.".yellow());
        return;
    }

    println!(
        "{:<44}  {:<5}  {:>8}  {:>8}  {:>8}  {}",
        "ORDER ID".bold(),
        "SIDE".bold(),
        "PRICE".bold(),
        "SIZE".bold(),
        "MATCHED".bold(),
        "STATUS".bold()
    );
    println!("{}", "─".repeat(100).dimmed());

    for o in orders {
        let side_str = match o.side {
            Side::Buy => "BUY".green().to_string(),
            Side::Sell => "SELL".red().to_string(),
        };
        let status_str = match o.status {
            OrderStatus::Live => "LIVE".cyan().to_string(),
            OrderStatus::Filled => "FILLED".green().to_string(),
            OrderStatus::PartiallyFilled => "PARTIAL".yellow().to_string(),
            OrderStatus::Cancelled => "CANCELLED".dimmed().to_string(),
            OrderStatus::Unknown => "UNKNOWN".dimmed().to_string(),
        };

        println!(
            "{:<44}  {:<5}  {:>8.4}  {:>8.2}  {:>8.2}  {}",
            o.id, side_str, o.price, o.original_size, o.size_matched, status_str
        );
        if !o.market.is_empty() {
            println!("  → {}", truncate(&o.market, 80).dimmed());
        }
    }
}

// ── Trade history ─────────────────────────────────────────────────────────────

pub fn print_history(fills: &[crate::types::Fill]) {
    if fills.is_empty() {
        println!("{}", "No trade history found.".yellow());
        return;
    }

    println!(
        "{:<19}  {:<4}  {:<8}  {:>8}  {:>8}  {}",
        "TIME (UTC)".bold(),
        "SIDE".bold(),
        "OUTCOME".bold(),
        "PRICE".bold(),
        "SIZE".bold(),
        "MARKET".bold(),
    );
    println!("{}", "─".repeat(104).dimmed());

    for f in fills {
        let side_str = match f.side {
            Side::Buy => "BUY ".green().to_string(),
            Side::Sell => "SELL".red().to_string(),
        };
        let time = chrono::DateTime::from_timestamp(f.timestamp, 0)
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        println!(
            "{}  {}  {:<8}  {:>8.4}  {:>8.2}  {}",
            time.dimmed(),
            side_str,
            truncate(&f.outcome, 8),
            f.price,
            f.size,
            truncate(&f.market, 50),
        );
    }
}

// ── Positions list ────────────────────────────────────────────────────────────

pub fn print_positions(positions: &[Position]) {
    if positions.is_empty() {
        println!("{}", "No open positions.".yellow());
        return;
    }

    let total_unrealized: f64 = positions.iter().map(|p| p.unrealized_pnl).sum();
    let total_realized: f64 = positions.iter().map(|p| p.realized_pnl).sum();

    println!(
        "{:<40}  {:<20}  {:>8}  {:>8}  {:>8}  {:>10}",
        "MARKET".bold(),
        "OUTCOME".bold(),
        "SIZE".bold(),
        "AVG".bold(),
        "CURR".bold(),
        "UNRLZD PNL".bold()
    );
    println!("{}", "─".repeat(110).dimmed());

    for p in positions {
        let pnl_str = if p.unrealized_pnl >= 0.0 {
            format!("{:>+.4}", p.unrealized_pnl).green().to_string()
        } else {
            format!("{:>+.4}", p.unrealized_pnl).red().to_string()
        };

        println!(
            "{:<40}  {:<20}  {:>8.2}  {:>8.4}  {:>8.4}  {}",
            truncate(&p.market_question, 40),
            truncate(&p.outcome, 20),
            p.size,
            p.avg_price,
            p.current_price,
            pnl_str
        );
    }

    println!("{}", "─".repeat(110).dimmed());
    let unrlzd = if total_unrealized >= 0.0 {
        format!("{:>+.4}", total_unrealized).green().to_string()
    } else {
        format!("{:>+.4}", total_unrealized).red().to_string()
    };
    println!(
        "{:<40}  {:<20}  {:>8}  {:>8}  {:>8}  {}",
        "TOTAL".bold(),
        "",
        "",
        "",
        "",
        unrlzd
    );

    let cost_basis: f64 = positions.iter().map(|p| p.size * p.avg_price).sum();
    let portfolio_value: f64 = positions.iter().map(|p| p.size * p.current_price).sum();
    let return_pct = if cost_basis > 0.0 {
        (portfolio_value - cost_basis) / cost_basis * 100.0
    } else {
        0.0
    };
    let val_str = format!("${:.2}", portfolio_value).bold();
    let cost_str = format!("${:.2}", cost_basis);
    println!(
        "  Portfolio value: {}  Cost basis: {}  Return: {}",
        val_str,
        cost_str,
        format_pnl_pct(return_pct),
    );
    println!("  Realized PnL: {}", format_pnl(total_realized));
}

// ── Balance ───────────────────────────────────────────────────────────────────

pub fn print_balance(balance: f64, allowance: f64, allowance_v2: f64) {
    let shown = |allowance: f64| {
        if allowance > 1e18 {
            "Unlimited".green().to_string()
        } else if allowance >= 10.0 {
            format!("${:.2}", allowance).green().to_string()
        } else {
            format!("${:.2} ⚠ low", allowance).yellow().to_string()
        }
    };
    println!();
    println!(
        "  pUSD Balance  : {}",
        format!("${:.2}", balance).green().bold()
    );
    println!("  CTF Allowance : {}", shown(allowance));
    println!("  V2 Allowance  : {}", shown(allowance_v2));
    println!();
}

// ── Order confirmation ────────────────────────────────────────────────────────

pub fn print_order_placed(order_id: &str, side: &Side, token_id: &str, price: f64, size: f64) {
    let side_str = match side {
        Side::Buy => "BUY".green().bold(),
        Side::Sell => "SELL".red().bold(),
    };
    println!();
    println!(
        "  {} {} shares @ {} on token {}",
        side_str,
        size,
        format!("{:.4}", price).yellow(),
        token_id.dimmed()
    );
    println!("  Order ID: {}", order_id.cyan().bold());
    println!();
}

pub fn print_cancelled(order_id: &str) {
    println!(
        "  {} order {}",
        "Cancelled".yellow().bold(),
        order_id.dimmed()
    );
}

pub fn print_cancelled_all() {
    println!("  {} all open orders.", "Cancelled".yellow().bold());
}

pub fn print_order_status(order_id: &str, status: Option<&crate::types::OrderFillStatus>) {
    println!();
    match status {
        Some(s) => {
            let remaining = (s.original_size - s.size_matched).max(0.0);
            println!("  Order {}", order_id.cyan().bold());
            println!("  Status:    {}", s.status.to_string().yellow());
            println!(
                "  Filled:    {} / {} ({} remaining)",
                format!("{}", s.size_matched).green(),
                s.original_size,
                remaining
            );
        }
        None => {
            println!("  Order {}", order_id.cyan().bold());
            println!(
                "  {}",
                "Not in the live order store (fully filled/cancelled, or unknown ID).".dimmed()
            );
        }
    }
    println!();
}

pub fn print_redeem(tx_hash: &str) {
    println!();
    println!("  {} winning position", "Redeemed".green().bold());
    println!("  Tx: {}", tx_hash.cyan().bold());
    println!(
        "  {}",
        format!("https://polygonscan.com/tx/{}", tx_hash).dimmed()
    );
    println!();
}

pub fn print_price_history(points: &[crate::types::PricePoint]) {
    if points.is_empty() {
        print_info("No price history available.");
        return;
    }
    println!();
    println!("  {:<22} {}", "Time (UTC)".bold(), "Price".bold());
    for (ts, price) in points {
        let when = chrono::DateTime::from_timestamp(*ts as i64, 0)
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| ts.to_string());
        println!("  {:<22} {}", when, format!("{:.4}", price).yellow());
    }
    println!();
}

// ── Error / info helpers ──────────────────────────────────────────────────────

pub fn print_error(msg: &str) {
    eprintln!("{} {}", "error:".red().bold(), msg);
}

pub fn print_warning(msg: &str) {
    eprintln!("{} {}", "warning:".yellow().bold(), msg);
}

pub fn print_info(msg: &str) {
    println!("{} {}", "→".dimmed(), msg);
}

// ── Engine ────────────────────────────────────────────────────────────────────

pub fn print_engine_status(
    running: bool,
    runs_on: Option<&str>,
    config: &std::path::Path,
    reports: &[crate::engine::StrategyReport],
) {
    if running {
        println!("Engine: {}", "running".green().bold());
    } else if let Some(host) = runs_on {
        println!(
            "Engine: {} — not on this machine. The books below are this machine's old copy.",
            format!("runs on {host}").yellow().bold()
        );
    } else {
        println!("Engine: {}", "not running".yellow().bold());
    }
    if reports.is_empty() {
        println!(
            "{}",
            format!("No strategies configured in {}.", config.display()).yellow()
        );
        return;
    }
    println!(
        "{:<20}  {:<12}  {:<6}  {:>5}  {:>9}  {:>12}  {:>7}  {:<19}",
        "STRATEGY".bold(),
        "KIND".bold(),
        "MODE".bold(),
        "OPEN".bold(),
        "EXPOSURE".bold(),
        "LIVE".bold(),
        "RESTING".bold(),
        "LAST INTENT".bold()
    );
    for r in reports {
        // Real money: positions the strategy holds on the exchange.
        let live = if r.live.open > 0 {
            format!("{} · ${:.2}", r.live.open, r.live.exposure)
        } else {
            "—".to_string()
        };
        println!(
            "{:<20}  {:<12}  {:<6}  {:>5}  {:>9}  {:>12}  {:>7}  {:<19}",
            truncate(&r.id, 20),
            truncate(r.kind.as_deref().unwrap_or("(removed)"), 12),
            r.mode.as_str(),
            r.stats.open,
            format!("${:.2}", r.stats.exposure),
            live,
            r.resting,
            r.last_intent
                .as_deref()
                .map(|ts| ts.chars().take(19).collect::<String>().replace('T', " "))
                .unwrap_or_else(|| "—".to_string()),
        );
    }
}

/// One strategy's quoting, market by market: what it estimates it earned
/// against what its fills came to.
pub fn print_engine_quoting(r: &crate::engine::StrategyReport) {
    let Some(net) = &r.quoting else {
        println!(
            "{}",
            format!("{} has no estimated income to set against its fills.", r.id).yellow()
        );
        return;
    };
    println!(
        "{:<44}  {:>4}  {:>11}  {:>5}  {:>4}  {:>9}  {:>9}",
        "MARKET".bold(),
        "DAYS".bold(),
        "EST REWARDS".bold(),
        "FILLS".bold(),
        "OPEN".bold(),
        "FILL PNL".bold(),
        "NET".bold()
    );
    for m in &r.quoted {
        let net = format!("{:+.2}", m.net());
        println!(
            "{:<44}  {:>4}  {:>11}  {:>5}  {:>4}  {:>9}  {:>9}",
            truncate(&m.label, 44),
            m.quote_days,
            format!("{:+.2}", m.est_rewards),
            m.fills,
            m.open_fills,
            format!("{:+.2}", m.fill_pnl),
            if m.net() < 0.0 {
                net.red()
            } else {
                net.normal()
            },
        );
    }
    println!();
    println!("{}", net.parts().join("  ·  "));
    println!(
        "{}",
        "EST REWARDS is the strategy's own estimate: unverified. FILL PNL counts settled fills only; rates are fills per 100 market-days. None of this is in NET PNL or the verdict."
            .dimmed()
    );
}

pub fn print_engine_report(reports: &[crate::engine::StrategyReport]) {
    if reports.is_empty() {
        println!("{}", "No strategies have a track record yet.".yellow());
        return;
    }
    println!(
        "{:<20}  {:<10}  {:>8}  {:>5}  {:>5}  {:>9}  {:>7}  {:>5}  {:>6}  {:>8}  {:>11}",
        "STRATEGY".bold(),
        "VERDICT".bold(),
        "CLOSED".bold(),
        "WIN%".bold(),
        "DAYS".bold(),
        "NET PNL".bold(),
        "RET/$".bold(),
        "T".bold(),
        "FILLED".bold(),
        "REJECTED".bold(),
        "EST REWARDS".bold()
    );
    for r in reports {
        let s = &r.stats;
        let dash = || "—".to_string();
        let count = |status: &str| r.intents.get(status).copied().unwrap_or(0);
        let pnl = format!("{:+.2}", s.pnl);
        println!(
            "{:<20}  {:<10}  {:>8}  {:>5}  {:>5.0}  {:>9}  {:>7}  {:>5}  {:>6}  {:>8}  {:>11}",
            truncate(&r.id, 20),
            s.verdict.label(),
            s.resolved,
            if s.resolved > 0 {
                format!("{:.0}", 100.0 * s.wins as f64 / s.resolved as f64)
            } else {
                dash()
            },
            s.days_active,
            if s.pnl > 0.0 {
                pnl.green()
            } else if s.pnl < 0.0 {
                pnl.red()
            } else {
                pnl.normal()
            },
            s.return_per_usd
                .map(|v| format!("{:+.1}%", 100.0 * v))
                .unwrap_or_else(dash),
            s.t.map(|v| format!("{v:+.1}")).unwrap_or_else(dash),
            count("filled") + count("partial"),
            count("rejected"),
            if r.accrued > 0.0 {
                format!("{:+.2}", r.accrued)
            } else {
                dash()
            },
        );
    }
    println!(
        "{}",
        format!(
            "A trail is too short below {} closed positions or {:.0} days; proven at t ≥ 2.",
            crate::engine::stats::MIN_RESOLVED,
            crate::engine::stats::MIN_DAYS
        )
        .dimmed()
    );
    if reports.iter().any(|r| r.accrued > 0.0) {
        println!(
            "{}",
            "EST REWARDS is a strategy's own estimate of liquidity rewards: unverified, and not in NET PNL or the verdict."
                .dimmed()
        );
    }
    let traded: Vec<_> = reports
        .iter()
        .filter(|r| r.live.open + r.live.resolved > 0)
        .collect();
    if !traded.is_empty() {
        println!();
        println!("{}", "LIVE RECORD".bold());
        for r in traded {
            println!(
                "{:<20}  {} open (${:.2} at cost)  ·  {} closed, {:+.2}",
                truncate(&r.id, 20),
                r.live.open,
                r.live.exposure,
                r.live.resolved,
                r.live.pnl
            );
        }
        println!(
            "{}",
            "Real money on the exchange, apart from the paper record above.".dimmed()
        );
    }
    let live: Vec<_> = reports
        .iter()
        .filter(|r| r.live_accrued > 0.0 || r.same_quotes.is_some())
        .collect();
    if !live.is_empty() {
        println!();
        println!("{}", "LIVE QUOTES".bold());
        for r in live {
            let mut parts = vec![format!("{:+.2} est. rewards", r.live_accrued)];
            if let Some(same) = &r.same_quotes {
                parts.push(format!("fills: {}", same.parts().join(", ")));
            }
            println!("{:<20}  {}", truncate(&r.id, 20), parts.join("  ·  "));
        }
        println!(
            "{}",
            "Quotes on the exchange: the reward estimate (`poly rewards <day>` shows what was paid), and the shares the exchange filled against those the tape would have filled on paper. The tape includes our own fills."
                .dimmed()
        );
    }
    if reports.iter().any(|r| r.quoting.is_some()) {
        println!();
        println!("{}", "REWARDS AGAINST FILLS".bold());
        for r in reports {
            if let Some(net) = &r.quoting {
                println!("{:<20}  {}", truncate(&r.id, 20), net.parts().join("  ·  "));
            }
        }
        println!(
            "{}",
            "Estimated rewards plus settled fills, with fills per 100 market-days; `poly engine report <id>` lists it by market. An estimate, not in NET PNL or the verdict."
                .dimmed()
        );
    }
    let marked: Vec<_> = reports.iter().filter(|r| !r.markouts.is_empty()).collect();
    if !marked.is_empty() {
        println!();
        println!("{}", "MARKOUT".bold());
        for r in &marked {
            let parts: Vec<String> = r.markouts.iter().map(|m| m.label()).collect();
            println!("{:<20}  {}", truncate(&r.id, 20), parts.join("  ·  "));
        }
        println!(
            "{}",
            "The price an hour and a day after each fill against the price paid: a reading of positions still open, not in NET PNL or the verdict."
                .dimmed()
        );
    }
}

// ── Private helpers ───────────────────────────────────────────────────────────

fn truncate(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        s.to_string()
    } else {
        format!("{}…", chars[..max - 1].iter().collect::<String>())
    }
}

fn format_volume(v: f64) -> String {
    if v >= 1_000_000.0 {
        format!("${:.2}M", v / 1_000_000.0)
    } else if v >= 1_000.0 {
        format!("${:.1}K", v / 1_000.0)
    } else {
        format!("${:.2}", v)
    }
}

fn format_pnl(v: f64) -> String {
    if v >= 0.0 {
        format!("{:>+.4}", v).green().to_string()
    } else {
        format!("{:>+.4}", v).red().to_string()
    }
}

fn format_pnl_pct(v: f64) -> String {
    if v >= 0.0 {
        format!("{:>+.1}%", v).green().to_string()
    } else {
        format!("{:>+.1}%", v).red().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ledger::EstimatedReward;
    use crate::types::RewardEarning;

    #[test]
    fn reward_rows_set_payouts_against_the_live_estimate() {
        let earned = vec![RewardEarning {
            condition_id: "0xa".into(),
            question: "A?".into(),
            usd: 1.5,
        }];
        let estimated = vec![
            EstimatedReward {
                condition_id: "0xa".into(),
                question: "A?".into(),
                usd: 3.0,
            },
            EstimatedReward {
                condition_id: "0xb".into(),
                question: "B?".into(),
                usd: 2.0,
            },
        ];
        let rows = reward_rows(&earned, &estimated);
        let flat: Vec<_> = rows
            .iter()
            .map(|r| (r.question.as_str(), r.usd, r.estimated))
            .collect();
        assert_eq!(
            flat,
            [
                ("A?", 1.5, Some(3.0)),
                // Estimated but not paid.
                ("B?", 0.0, Some(2.0)),
            ]
        );
        // Without a live estimate the rows are the payouts alone.
        assert_eq!(reward_rows(&earned, &[])[0].estimated, None);
    }
}
