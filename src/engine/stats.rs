//! A strategy's track record, and the verdict that decides how freely it may
//! be promoted to live trading.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::engine::ledger::Position;

/// A trail shorter than this proves nothing yet.
pub const MIN_RESOLVED: usize = 30;
pub const MIN_DAYS: f64 = 14.0;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Fewer than [`MIN_RESOLVED`] closed positions or under [`MIN_DAYS`].
    TooShort,
    /// Long enough, and it lost money or broke even.
    Negative,
    /// Long enough and profitable, but not yet distinguishable from luck.
    Promising,
    /// Profitable with an event-clustered t of at least 2.
    Proven,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::TooShort => "too short",
            Verdict::Negative => "negative",
            Verdict::Promising => "promising",
            Verdict::Proven => "proven",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stats {
    /// Positions closed: their market resolved or their shares were sold.
    pub resolved: usize,
    pub open: usize,
    pub wins: usize,
    /// Days since the first fill.
    pub days_active: f64,
    /// Cash paid for the closed positions, fees included.
    pub staked: f64,
    /// Net PnL of the closed positions, after fees.
    pub pnl: f64,
    /// Mean return per dollar over the closed positions.
    pub return_per_usd: Option<f64>,
    /// t-statistic of that mean, clustered by event: positions in one event
    /// resolve together and count as one piece of evidence.
    pub t: Option<f64>,
    /// Cash tied up in open positions.
    pub exposure: f64,
    pub verdict: Verdict,
}

impl Stats {
    /// Why this trail does not yet justify live trading: one line per failed
    /// criterion, with its numbers. Empty when the trail is long enough and
    /// profitable.
    pub fn trail_problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.resolved < MIN_RESOLVED {
            problems.push(format!(
                "Only {} closed position{} ({MIN_RESOLVED} needed)",
                self.resolved,
                if self.resolved == 1 { "" } else { "s" }
            ));
        }
        if self.days_active < MIN_DAYS {
            problems.push(format!(
                "Only {:.0} day{} of history ({MIN_DAYS:.0} needed)",
                self.days_active.floor(),
                if self.days_active.floor() == 1.0 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        if self.resolved > 0 && self.pnl <= 0.0 {
            problems.push(format!("Net P&L is {:+.2} USD", self.pnl));
        }
        problems
    }
}

/// Mean and event-clustered t of per-position returns. `None` for the t when
/// fewer than two events have resolved or the returns do not vary (identical
/// returns leave only rounding noise as their spread, and a t over that
/// would be astronomically large for no reason).
fn clustered(returns: &[(f64, &str)]) -> (Option<f64>, Option<f64>) {
    let n = returns.len() as f64;
    if returns.is_empty() {
        return (None, None);
    }
    let mean = returns.iter().map(|(r, _)| r).sum::<f64>() / n;
    let mut by_event: HashMap<&str, f64> = HashMap::new();
    for (r, event) in returns {
        *by_event.entry(event).or_default() += r - mean;
    }
    let g = by_event.len() as f64;
    if g < 2.0 {
        return (Some(mean), None);
    }
    let var = by_event.values().map(|v| v * v).sum::<f64>() / (n * n) * (g / (g - 1.0));
    let t = (var.sqrt() > 1e-9).then(|| mean / var.sqrt());
    (Some(mean), t)
}

pub fn compute(positions: &[Position], now: DateTime<Utc>) -> Stats {
    let mut returns: Vec<(f64, &str)> = Vec::new();
    let (mut wins, mut open) = (0, 0);
    let (mut staked, mut pnl, mut exposure) = (0.0, 0.0, 0.0);
    for p in positions {
        match p.pnl {
            Some(v) => {
                staked += p.cost;
                pnl += v;
                if v > 0.0 {
                    wins += 1;
                }
                if p.cost > 0.0 {
                    returns.push((v / p.cost, p.event_slug.as_str()));
                }
            }
            None => {
                open += 1;
                exposure += p.exposure;
            }
        }
    }
    let resolved = positions.len() - open;
    let days_active = positions
        .iter()
        .filter_map(|p| DateTime::parse_from_rfc3339(&p.opened_at).ok())
        .min()
        .map(|first| (now - first.with_timezone(&Utc)).num_seconds() as f64 / 86_400.0)
        .unwrap_or(0.0);
    let (return_per_usd, t) = clustered(&returns);
    let verdict = if resolved < MIN_RESOLVED || days_active < MIN_DAYS {
        Verdict::TooShort
    } else if pnl <= 0.0 {
        Verdict::Negative
    } else if t.is_some_and(|t| t >= 2.0) {
        Verdict::Proven
    } else {
        Verdict::Promising
    };
    Stats {
        resolved,
        open,
        wins,
        days_active,
        staked,
        pnl,
        return_per_usd,
        t,
        exposure,
        verdict,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    /// `n` resolved $5 positions opened `days` ago, one event each, the
    /// first `wins` paying +$1 and the rest losing `loss`.
    fn trail(n: usize, days: i64, wins: usize, loss: f64) -> Vec<Position> {
        let opened = (now() - chrono::Duration::days(days)).to_rfc3339();
        (0..n)
            .map(|i| Position {
                token_id: format!("tok{i}"),
                event_slug: format!("ev{i}"),
                label: String::new(),
                cost: 5.0,
                exposure: 0.0,
                opened_at: opened.clone(),
                pnl: Some(if i < wins { 1.0 } else { -loss }),
                closed_at: None,
            })
            .collect()
    }

    #[test]
    fn an_empty_trail_is_too_short() {
        let s = compute(&[], now());
        assert_eq!(s.verdict, Verdict::TooShort);
        assert_eq!((s.resolved, s.return_per_usd, s.t), (0, None, None));
    }

    #[test]
    fn length_boundaries() {
        assert_eq!(
            compute(&trail(29, 30, 29, 0.0), now()).verdict,
            Verdict::TooShort
        );
        assert_ne!(
            compute(&trail(30, 30, 30, 0.0), now()).verdict,
            Verdict::TooShort
        );
        assert_eq!(
            compute(&trail(30, 13, 30, 0.0), now()).verdict,
            Verdict::TooShort
        );
        assert_ne!(
            compute(&trail(30, 14, 30, 0.0), now()).verdict,
            Verdict::TooShort
        );
    }

    #[test]
    fn break_even_counts_as_negative() {
        // 25 wins of +$1 against 5 losses of −$5.
        let s = compute(&trail(30, 30, 25, 5.0), now());
        assert!(s.pnl.abs() < 1e-9);
        assert_eq!(s.verdict, Verdict::Negative);
        assert_eq!(
            compute(&trail(30, 30, 24, 5.0), now()).verdict,
            Verdict::Negative
        );
    }

    #[test]
    fn profit_is_promising_until_t_reaches_two() {
        // 26 wins, 4 total losses: +$6 on $150, t ≈ 0.6.
        let weak = compute(&trail(30, 30, 26, 5.0), now());
        assert_eq!(weak.verdict, Verdict::Promising);
        assert!(weak.t.unwrap() < 2.0);
        // 29 wins, one small loss: clearly positive.
        let strong = compute(&trail(30, 30, 29, 1.0), now());
        assert_eq!(strong.verdict, Verdict::Proven);
        assert!(strong.t.unwrap() >= 2.0);
        assert!((strong.return_per_usd.unwrap() - (29.0 * 0.2 - 0.2) / 30.0).abs() < 1e-12);
    }

    #[test]
    fn trail_problems_name_each_failed_criterion() {
        assert!(compute(&trail(30, 30, 29, 1.0), now())
            .trail_problems()
            .is_empty());
        assert_eq!(
            compute(&trail(12, 6, 12, 0.0), now()).trail_problems(),
            [
                "Only 12 closed positions (30 needed)",
                "Only 6 days of history (14 needed)"
            ]
        );
        assert_eq!(
            compute(&trail(30, 30, 24, 5.0), now()).trail_problems(),
            ["Net P&L is -6.00 USD"]
        );
        // Nothing resolved yet: short, but not yet a loss.
        assert_eq!(
            compute(&[], now()).trail_problems(),
            [
                "Only 0 closed positions (30 needed)",
                "Only 0 days of history (14 needed)"
            ]
        );
    }

    #[test]
    fn identical_returns_have_no_t() {
        // 30 wins of exactly +20%: nothing to estimate a spread from.
        let s = compute(&trail(30, 30, 30, 0.0), now());
        assert_eq!(s.t, None);
        assert_eq!(s.verdict, Verdict::Promising);
    }

    #[test]
    fn positions_in_one_event_are_one_piece_of_evidence() {
        let mut same_event = trail(30, 30, 29, 1.0);
        for p in &mut same_event {
            p.event_slug = "one".into();
        }
        let s = compute(&same_event, now());
        assert_eq!(s.t, None);
        assert_eq!(s.verdict, Verdict::Promising);
    }

    #[test]
    fn open_positions_count_exposure_not_results() {
        let mut positions = trail(2, 3, 2, 0.0);
        positions[1].pnl = None;
        positions[1].exposure = 4.2;
        let s = compute(&positions, now());
        assert_eq!((s.resolved, s.open, s.wins), (1, 1, 1));
        assert_eq!(s.exposure, 4.2);
        assert_eq!(s.staked, 5.0);
        assert!((s.days_active - 3.0).abs() < 1e-9);
    }
}
