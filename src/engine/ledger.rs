//! Engine trade ledger + performance metrics.
//!
//! Every executed intent — paper or live — lands here as an [`EngineTrade`].
//! The engine settles open trades against on-chain market resolutions, and the
//! metrics feed both the risk manager (daily loss, trailing EV for the kill
//! switch) and the `poly engine status` report. Persisted atomically to
//! `$XDG_DATA_HOME/poly/engine_ledger.json`; the append-only audit JSONL at
//! `engine_audit.jsonl` records every decision, including rejections.

use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::data_dir;
use crate::engine::risk::PortfolioState;
use crate::types::Side;

const LEDGER_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradeMode {
    Paper,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradeStatus {
    #[default]
    Open,
    Won,
    Lost,
}

/// Which side of a binary market a token represents. The engine settles a
/// trade by comparing this against the market's resolution, so a strategy that
/// buys the NO leg of a bracket books its PnL with the right sign instead of
/// inverted — which would poison the daily-loss control, the trailing-EV kill
/// switch and every reported metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    #[default]
    Yes,
    No,
}

impl Outcome {
    /// True when a market resolving to `resolution` pays this outcome.
    pub fn wins_on(&self, resolution: &str) -> bool {
        let resolved_yes = resolution.eq_ignore_ascii_case("yes");
        resolved_yes == (*self == Outcome::Yes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineTrade {
    pub strategy: String,
    pub mode: TradeMode,
    pub token_id: String,
    pub condition_id: String,
    pub side: Side,
    /// Which leg of the binary market `token_id` is. Absent in ledgers written
    /// before the engine could trade the NO leg — those are all YES buys.
    #[serde(default)]
    pub outcome: Outcome,
    pub label: String,
    pub price: f64,
    pub size: f64,
    /// Estimated taker fee at fill time (USD).
    pub fee: f64,
    pub entered_at: DateTime<Utc>,
    #[serde(default)]
    pub status: TradeStatus,
    /// Realized net PnL (after `fee`) once settled; 0 while open.
    #[serde(default)]
    pub pnl: f64,
    #[serde(default)]
    pub settled_at: Option<DateTime<Utc>>,
    /// Live order id, when a real order was placed.
    #[serde(default)]
    pub order_id: Option<String>,
}

impl EngineTrade {
    /// Settle a buy-side binary trade: the held outcome won → collect
    /// `1 − price`; lost → forfeit `price`. Fees were paid either way. Whether
    /// the trade `won` is [`Outcome::wins_on`]'s call, not this function's.
    /// No-op if already settled.
    pub fn settle(&mut self, won: bool, at: DateTime<Utc>) {
        if self.status != TradeStatus::Open {
            return;
        }
        let gross = if won {
            self.size * (1.0 - self.price)
        } else {
            -self.size * self.price
        };
        self.status = if won {
            TradeStatus::Won
        } else {
            TradeStatus::Lost
        };
        self.pnl = gross - self.fee;
        self.settled_at = Some(at);
    }
}

/// Point-in-time performance summary over a set of trades.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Metrics {
    pub trades: usize,
    pub open: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate: Option<f64>,
    /// Sum of settled net PnL.
    pub realized: f64,
    /// Gross wins / gross losses (settled, absolute values).
    pub profit_factor: Option<f64>,
    /// Mean net PnL per settled trade.
    pub avg_pnl: Option<f64>,
    /// Peak-to-trough drawdown of the cumulative settled PnL curve.
    pub max_drawdown: f64,
    /// Cost basis of open trades.
    pub open_exposure: f64,
}

pub fn metrics(trades: &[EngineTrade]) -> Metrics {
    let mut m = Metrics {
        trades: trades.len(),
        ..Default::default()
    };
    let mut settled: Vec<&EngineTrade> = trades
        .iter()
        .filter(|t| t.status != TradeStatus::Open)
        .collect();
    settled.sort_by_key(|t| t.settled_at);
    let mut gross_win = 0.0;
    let mut gross_loss = 0.0;
    let mut equity = 0.0;
    let mut peak = 0.0_f64;
    for t in &settled {
        match t.status {
            TradeStatus::Won => {
                m.wins += 1;
                gross_win += t.pnl.max(0.0);
            }
            TradeStatus::Lost => {
                m.losses += 1;
                gross_loss += (-t.pnl).max(0.0);
            }
            TradeStatus::Open => unreachable!("filtered"),
        }
        m.realized += t.pnl;
        equity += t.pnl;
        peak = peak.max(equity);
        m.max_drawdown = m.max_drawdown.max(peak - equity);
    }
    for t in trades.iter().filter(|t| t.status == TradeStatus::Open) {
        m.open += 1;
        m.open_exposure += t.size * t.price;
    }
    let n = settled.len();
    if n > 0 {
        m.win_rate = Some(m.wins as f64 / n as f64);
        m.avg_pnl = Some(m.realized / n as f64);
    }
    if gross_loss > 0.0 {
        m.profit_factor = Some(gross_win / gross_loss);
    }
    m
}

/// How far an old entry price may sit from a proposed one and still count as
/// evidence about it. A 62% win rate on 0.60 entries says nothing about a fill
/// at 0.98, so the sample is restricted to a neighbourhood of the price.
pub const COMPARABLE_PRICE_BAND: f64 = 0.05;

/// Ledger-derived win rate for entries comparable to `price`, plus the sample
/// size behind it. Returns `None` when nothing comparable has resolved.
///
/// "Comparable" is the same strategy, the same side, and an entry price within
/// [`COMPARABLE_PRICE_BAND`]; the estimate is the most recent `window` such
/// trades, so it tracks the same trailing evidence the kill switch judges.
///
/// This is the engine's *measured* win probability — read off settled outcomes
/// exactly as settlement reads the on-chain resolution, never the strategy's
/// own opinion of how likely it is to be right.
pub fn comparable_win_rate(
    trades: &[EngineTrade],
    strategy: &str,
    side: Side,
    price: f64,
    window: usize,
) -> Option<(f64, usize)> {
    if window == 0 {
        return None;
    }
    let mut sample: Vec<&EngineTrade> = trades
        .iter()
        .filter(|t| {
            t.strategy == strategy
                && t.side == side
                && t.status != TradeStatus::Open
                && (t.price - price).abs() <= COMPARABLE_PRICE_BAND + 1e-9
        })
        .collect();
    if sample.is_empty() {
        return None;
    }
    sample.sort_by_key(|t| t.settled_at);
    let start = sample.len().saturating_sub(window);
    let window = &sample[start..];
    let wins = window
        .iter()
        .filter(|t| t.status == TradeStatus::Won)
        .count();
    Some((wins as f64 / window.len() as f64, window.len()))
}

/// Build the risk manager's view of the book from the ledger.
pub fn portfolio_state(trades: &[EngineTrade], kill_trailing_n: usize) -> PortfolioState {
    let today = crate::execution::start_of_utc_day();
    let mut p = PortfolioState::default();
    for t in trades {
        if t.entered_at >= today {
            p.orders_today += 1;
        }
        match t.status {
            TradeStatus::Open => {
                let notional = t.size * t.price;
                p.total_exposure += notional;
                *p.market_exposure
                    .entry(t.condition_id.clone())
                    .or_insert(0.0) += notional;
            }
            _ => {
                if t.settled_at.is_some_and(|s| s >= today) {
                    p.realized_today += t.pnl;
                }
            }
        }
    }
    let mut settled: Vec<&EngineTrade> = trades
        .iter()
        .filter(|t| t.status != TradeStatus::Open)
        .collect();
    if settled.len() >= kill_trailing_n && kill_trailing_n > 0 {
        settled.sort_by_key(|t| t.settled_at);
        let window = &settled[settled.len() - kill_trailing_n..];
        p.trailing_ev = Some(window.iter().map(|t| t.pnl).sum::<f64>() / kill_trailing_n as f64);
    }
    p
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct LedgerFile {
    version: u32,
    trades: Vec<EngineTrade>,
}

pub fn ledger_path() -> PathBuf {
    data_dir().join("engine_ledger.json")
}

pub fn load_ledger_from(path: &std::path::Path) -> Vec<EngineTrade> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let version = value.get("version").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    if version > LEDGER_VERSION {
        return Vec::new();
    }
    serde_json::from_value::<LedgerFile>(value)
        .map(|f| f.trades)
        .unwrap_or_default()
}

/// Atomic write (temp + fsync + rename), mirroring the bots' persistence: a
/// torn ledger would forget open live trades and risk double-entry.
pub fn save_ledger_to(path: &std::path::Path, trades: &[EngineTrade]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = LedgerFile {
        version: LEDGER_VERSION,
        trades: trades.to_vec(),
    };
    let Ok(text) = serde_json::to_string(&file) else {
        return;
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let wrote = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    match wrote {
        Ok(()) => {
            let _ = std::fs::rename(&tmp, path);
        }
        Err(e) => {
            tracing::warn!("failed to persist {}: {}", path.display(), e);
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

// ---------------------------------------------------------------------------
// Append-only audit JSONL
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineAuditRecord {
    pub version: u32,
    pub ts: DateTime<Utc>,
    pub strategy: String,
    pub kind: EngineAuditKind,
    pub token_id: String,
    pub label: String,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineAuditKind {
    /// Strategy emitted an intent.
    Intent,
    /// Risk manager rejected it (reason in details).
    RiskRejected,
    /// Paper fill recorded.
    PaperFill,
    /// Live order submitted.
    OrderSubmitted,
    /// Live order confirmed filled.
    Fill,
    /// Live order did not fill / placement failed (reason in details).
    NotFilled,
    /// An open trade settled against the market resolution.
    Settled,
    /// Maker mode: an order was posted inside the spread and is now resting.
    MakerPosted,
    /// Maker mode: a resting order was cancelled and reposted at a new price.
    MakerRepriced,
    /// Maker mode: a resting order filled at its posted price (maker fee).
    MakerFilled,
    /// Maker mode: a resting order was abandoned without filling. No ledger
    /// row is written, so the strategy may try the token again.
    MakerExpired,
    /// A settled winner was redeemed on-chain (tx hash in details).
    Redeemed,
    /// Auto-redemption was skipped or failed (actionable reason in details).
    /// Never blocks settlement bookkeeping.
    RedeemFailed,
}

/// How much of the audit file's tail [`load_audit_tail`] is willing to read.
/// The log is append-only and unbounded; readers only ever want the recent end.
const AUDIT_TAIL_BYTES: u64 = 256 * 1024;

/// Read up to the last `n` audit records, oldest-first.
///
/// Seeks to the end and reads at most [`AUDIT_TAIL_BYTES`], so a multi-megabyte
/// audit log costs the same as a small one. The first line of the read window is
/// dropped when the window did not start at the beginning of the file (it is
/// almost certainly a partial record). Malformed lines are skipped rather than
/// failing the whole read — the display is diagnostic, not authoritative.
pub fn load_audit_tail(path: &std::path::Path, n: usize) -> Vec<EngineAuditRecord> {
    use std::io::{Read, Seek, SeekFrom};

    if n == 0 {
        return Vec::new();
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let take = len.min(AUDIT_TAIL_BYTES);
    if f.seek(SeekFrom::End(-(take as i64))).is_err() {
        return Vec::new();
    }
    let mut buf = String::new();
    if f.take(take).read_to_string(&mut buf).is_err() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = buf.lines().collect();
    if take < len && !lines.is_empty() {
        lines.remove(0);
    }
    let start = lines.len().saturating_sub(n);
    lines[start..]
        .iter()
        .filter_map(|l| serde_json::from_str::<EngineAuditRecord>(l).ok())
        .collect()
}

pub struct EngineAudit {
    path: PathBuf,
    lock: std::sync::Mutex<()>,
}

impl EngineAudit {
    pub fn default_path() -> PathBuf {
        data_dir().join("engine_audit.jsonl")
    }

    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        Ok(Self {
            path,
            lock: std::sync::Mutex::new(()),
        })
    }

    pub fn append(
        &self,
        strategy: &str,
        kind: EngineAuditKind,
        token_id: &str,
        label: &str,
        details: serde_json::Value,
    ) {
        let record = EngineAuditRecord {
            version: 1,
            ts: Utc::now(),
            strategy: strategy.to_string(),
            kind,
            token_id: token_id.to_string(),
            label: label.to_string(),
            details,
        };
        let _guard = match self.lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let Ok(line) = serde_json::to_string(&record) else {
            return;
        };
        match std::fs::OpenOptions::new().append(true).open(&self.path) {
            Ok(mut f) => {
                if let Err(e) = writeln!(f, "{}", line) {
                    tracing::warn!("engine audit write failed: {}", e);
                }
            }
            Err(e) => tracing::warn!("engine audit open failed: {}", e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn trade(price: f64, size: f64, status: TradeStatus, secs: i64) -> EngineTrade {
        let entered = Utc.timestamp_opt(1_780_000_000 + secs, 0).unwrap();
        let mut t = EngineTrade {
            strategy: "test".into(),
            mode: TradeMode::Paper,
            token_id: format!("tok{}", secs),
            condition_id: "0xc".into(),
            side: Side::Buy,
            outcome: Outcome::Yes,
            label: "t".into(),
            price,
            size,
            fee: 0.01,
            entered_at: entered,
            status: TradeStatus::Open,
            pnl: 0.0,
            settled_at: None,
            order_id: None,
        };
        match status {
            TradeStatus::Won => t.settle(true, entered + chrono::Duration::hours(1)),
            TradeStatus::Lost => t.settle(false, entered + chrono::Duration::hours(1)),
            TradeStatus::Open => {}
        }
        t
    }

    #[test]
    fn settle_computes_net_pnl_and_is_idempotent() {
        let mut t = trade(0.98, 5.0, TradeStatus::Open, 0);
        t.settle(true, Utc::now());
        // 5 * 0.02 − 0.01 fee = 0.09
        assert!((t.pnl - 0.09).abs() < 1e-9);
        let pnl = t.pnl;
        t.settle(false, Utc::now()); // second settle must be a no-op
        assert_eq!(t.status, TradeStatus::Won);
        assert!((t.pnl - pnl).abs() < 1e-12);

        let mut l = trade(0.98, 5.0, TradeStatus::Open, 1);
        l.settle(false, Utc::now());
        // −5 * 0.98 − 0.01 = −4.91
        assert!((l.pnl + 4.91).abs() < 1e-9);
    }

    #[test]
    fn outcome_decides_who_won_the_resolution() {
        assert!(Outcome::Yes.wins_on("Yes"));
        assert!(!Outcome::Yes.wins_on("No"));
        // The NO leg is the one that pays when the market resolves No.
        assert!(Outcome::No.wins_on("no"));
        assert!(!Outcome::No.wins_on("YES"));

        // Sign check end to end: identical entries, opposite legs, one
        // resolution — exactly one of them may profit.
        let mut yes = trade(0.98, 5.0, TradeStatus::Open, 0);
        let mut no = trade(0.98, 5.0, TradeStatus::Open, 1);
        no.outcome = Outcome::No;
        let resolution = "No";
        yes.settle(yes.outcome.wins_on(resolution), Utc::now());
        no.settle(no.outcome.wins_on(resolution), Utc::now());
        assert_eq!(yes.status, TradeStatus::Lost);
        assert_eq!(no.status, TradeStatus::Won);
        assert!(yes.pnl < 0.0 && no.pnl > 0.0);
    }

    #[test]
    fn legacy_ledger_rows_load_as_yes() {
        // A row written before `outcome` existed must not shift meaning.
        let legacy = r#"{"version":1,"trades":[{"strategy":"lock-harvest","mode":"paper",
            "token_id":"tok","condition_id":"0xc","side":"Buy","label":"l","price":0.98,
            "size":5.0,"fee":0.01,"entered_at":"2026-06-01T00:00:00Z","status":"won","pnl":0.09}]}"#;
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), legacy).unwrap();
        let loaded = load_ledger_from(tmp.path());
        assert_eq!(loaded.len(), 1, "legacy row must still load");
        assert_eq!(loaded[0].outcome, Outcome::Yes);
    }

    #[test]
    fn comparable_win_rate_reads_like_entries_only() {
        let mut trades = vec![
            trade(0.98, 5.0, TradeStatus::Won, 0),
            trade(0.98, 5.0, TradeStatus::Won, 1),
            trade(0.97, 5.0, TradeStatus::Lost, 2),
            // Far from the proposed price — different bet, not evidence.
            trade(0.60, 5.0, TradeStatus::Lost, 3),
            // Unresolved — no outcome to learn from.
            trade(0.98, 5.0, TradeStatus::Open, 4),
        ];
        let (q, n) = comparable_win_rate(&trades, "test", Side::Buy, 0.98, 40).unwrap();
        assert_eq!(n, 3, "0.60 entry and the open trade are excluded");
        assert!((q - 2.0 / 3.0).abs() < 1e-9);

        // The window keeps only the most recent settlements.
        let (q, n) = comparable_win_rate(&trades, "test", Side::Buy, 0.98, 1).unwrap();
        assert_eq!(n, 1);
        assert!((q - 0.0).abs() < 1e-12, "most recent comparable was a loss");

        // Another strategy's history is not this strategy's evidence.
        assert!(comparable_win_rate(&trades, "other", Side::Buy, 0.98, 40).is_none());
        // Nor is the other side of the book.
        assert!(comparable_win_rate(&trades, "test", Side::Sell, 0.98, 40).is_none());
        // Nothing comparable at all → no estimate rather than a fabricated one.
        assert!(comparable_win_rate(&trades, "test", Side::Buy, 0.20, 40).is_none());

        trades.clear();
        assert!(comparable_win_rate(&trades, "test", Side::Buy, 0.98, 40).is_none());
    }

    #[test]
    fn metrics_aggregates() {
        let trades = vec![
            trade(0.98, 5.0, TradeStatus::Won, 0),
            trade(0.98, 5.0, TradeStatus::Won, 1),
            trade(0.98, 5.0, TradeStatus::Lost, 2),
            trade(0.98, 5.0, TradeStatus::Open, 3),
        ];
        let m = metrics(&trades);
        assert_eq!(m.trades, 4);
        assert_eq!(m.open, 1);
        assert_eq!(m.wins, 2);
        assert_eq!(m.losses, 1);
        assert!((m.win_rate.unwrap() - 2.0 / 3.0).abs() < 1e-9);
        // 0.09 + 0.09 − 4.91
        assert!((m.realized + 4.73).abs() < 1e-9);
        assert!((m.open_exposure - 4.9).abs() < 1e-9);
        // Equity walks +0.09, +0.18, −4.73 → drawdown 4.91 from the 0.18 peak.
        assert!((m.max_drawdown - 4.91).abs() < 1e-9);
        assert!(m.profit_factor.unwrap() < 1.0);
    }

    #[test]
    fn portfolio_state_counts_today_and_exposure() {
        let mut old = trade(0.98, 5.0, TradeStatus::Won, 0);
        old.entered_at = Utc::now() - chrono::Duration::days(3);
        old.settled_at = Some(Utc::now() - chrono::Duration::days(2));
        let mut open_now = trade(0.98, 5.0, TradeStatus::Open, 1);
        open_now.entered_at = Utc::now();
        let trades = vec![old, open_now];
        let p = portfolio_state(&trades, 40);
        assert_eq!(p.orders_today, 1);
        assert!((p.total_exposure - 4.9).abs() < 1e-9);
        assert!(
            (p.realized_today - 0.0).abs() < 1e-12,
            "old settle not today"
        );
        assert_eq!(p.trailing_ev, None, "not enough settled for a verdict");
        // With a window of 1 the single settled trade produces a verdict.
        let p = portfolio_state(&trades, 1);
        assert!((p.trailing_ev.unwrap() - 0.09).abs() < 1e-9);
    }

    #[test]
    fn ledger_roundtrip_and_version_guard() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let trades = vec![trade(0.98, 5.0, TradeStatus::Won, 0)];
        save_ledger_to(tmp.path(), &trades);
        let loaded = load_ledger_from(tmp.path());
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].status, TradeStatus::Won);

        std::fs::write(tmp.path(), r#"{"version": 999, "trades": []}"#).unwrap();
        assert!(load_ledger_from(tmp.path()).is_empty());
    }

    #[test]
    fn audit_appends_jsonl() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let audit = EngineAudit::open(tmp.path().to_path_buf()).unwrap();
        audit.append(
            "lock-harvest",
            EngineAuditKind::RiskRejected,
            "tok",
            "Madrid H 34°C",
            serde_json::json!({ "reason": "kill switch" }),
        );
        let text = std::fs::read_to_string(tmp.path()).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("risk_rejected"));
    }

    #[test]
    fn audit_tail_reads_last_n_oldest_first() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let audit = EngineAudit::open(tmp.path().to_path_buf()).unwrap();
        for i in 0..10 {
            audit.append(
                "lock-harvest",
                EngineAuditKind::Intent,
                &format!("tok{}", i),
                "l",
                serde_json::json!({ "i": i }),
            );
        }
        let tail = load_audit_tail(tmp.path(), 3);
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[0].token_id, "tok7", "oldest-first within the window");
        assert_eq!(tail[2].token_id, "tok9");

        // Fewer records than requested → all of them; malformed lines skipped.
        use std::io::Write as _;
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(tmp.path())
                .unwrap(),
            "not json"
        )
        .unwrap();
        assert_eq!(load_audit_tail(tmp.path(), 100).len(), 10);
        assert!(load_audit_tail(tmp.path(), 0).is_empty());
        assert!(load_audit_tail(std::path::Path::new("/nonexistent/audit.jsonl"), 5).is_empty());
    }
}
