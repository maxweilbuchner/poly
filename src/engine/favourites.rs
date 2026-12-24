//! `favourites` — buys chosen teams to win shortly before their games.
//!
//! The strategy reads the open games of the leagues in `tags` and, inside
//! `lead_mins` of a game's start, buys the Yes of "Will <team> win on
//! <date>?" once at the ask for each team in `teams`, if the ask is inside
//! `[min_price, max_price]`, and holds to resolution. A game between two
//! of the teams is left alone.
//!
//! It has no fair-value model: it does not know whether the price is a good
//! one, only that the team is one of those named.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::engine::strategy::{BoxFuture, Intent, Strategy, TickContext, Upcoming};
use crate::types::{MatchMarket, OrderType, Side};

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Params {
    /// Gamma tag ids of the leagues to read (Bundesliga is "1494").
    tags: Vec<String>,
    /// Teams to buy, as Polymarket names them in "Will <team> win on …?".
    /// Matched anywhere in the name, ignoring case.
    teams: Vec<String>,
    /// The ask must be inside this band.
    min_price: f64,
    max_price: f64,
    /// How long before the start of a game it is bought.
    lead_mins: i64,
    /// Minutes between readings of the leagues' games.
    scan_mins: i64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            tags: Vec::new(),
            teams: Vec::new(),
            min_price: 0.50,
            max_price: 0.95,
            lead_mins: 60,
            scan_mins: 30,
        }
    }
}

impl Params {
    fn validate(&self) -> Result<(), String> {
        if self.tags.is_empty() {
            return Err("params.tags is empty".into());
        }
        if let Some(t) = self.tags.iter().find(|t| t.parse::<u64>().is_err()) {
            return Err(format!("params.tags: '{t}' is not a Gamma tag id"));
        }
        if self.teams.is_empty() || self.teams.iter().any(|t| t.trim().is_empty()) {
            return Err("params.teams is empty, or has an empty name".into());
        }
        let band = 0.0 < self.min_price && self.min_price <= self.max_price && self.max_price < 1.0;
        if !band {
            return Err("params.min_price and max_price must satisfy 0 < min ≤ max < 1".into());
        }
        if self.lead_mins < 1 || self.scan_mins < 1 {
            return Err("params.lead_mins and scan_mins must be at least 1".into());
        }
        Ok(())
    }
}

/// The team a market is about: `Some` for "Will <team> win on <date>?",
/// `None` for the draw and anything else.
fn team(question: &str) -> Option<&str> {
    let rest = question.strip_prefix("Will ")?;
    rest.find(" win on ").map(|end| &rest[..end])
}

/// The markets to buy among `markets`: those of a named team, unless both
/// sides of the game are named.
fn picks(markets: Vec<MatchMarket>, teams: &[String]) -> Vec<MatchMarket> {
    let named = |m: &MatchMarket| {
        team(&m.question).is_some_and(|name| {
            let name = name.to_lowercase();
            teams.iter().any(|t| name.contains(&t.to_lowercase()))
        })
    };
    let chosen: Vec<&MatchMarket> = markets.iter().filter(|m| named(m)).collect();
    chosen
        .iter()
        .filter(|m| {
            chosen
                .iter()
                .filter(|o| o.event_slug == m.event_slug)
                .count()
                == 1
        })
        .map(|m| (*m).clone())
        .collect()
}

struct Favourites {
    params: Params,
    /// The named teams' games still to come, as of `scanned`.
    games: Vec<MatchMarket>,
    scanned: Option<DateTime<Utc>>,
    /// Tokens an order was asked for, or ruled out, in this run. With the
    /// ledger's `entered` set it makes one attempt per game.
    attempted: HashSet<String>,
    /// Games passed over since the engine last asked.
    pending: Vec<(Intent, String)>,
}

pub fn construct(params: &toml::Value) -> Result<Box<dyn Strategy>, String> {
    let params: Params = params
        .clone()
        .try_into()
        .map_err(|e| format!("params: {e}"))?;
    params.validate()?;
    Ok(Box::new(Favourites {
        params,
        games: Vec::new(),
        scanned: None,
        attempted: HashSet::new(),
        pending: Vec::new(),
    }))
}

impl Favourites {
    /// Reads the leagues again when the last reading is `scan_mins` old.
    /// A league that can't be read keeps the next tick trying.
    async fn scan(&mut self, ctx: &TickContext) -> Result<(), String> {
        let fresh = self
            .scanned
            .is_some_and(|at| (ctx.now - at).num_minutes() < self.params.scan_mins);
        if fresh {
            return Ok(());
        }
        let mut markets = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for tag in &self.params.tags {
            match ctx.client.get_match_markets(tag).await {
                Ok(found) => markets.extend(found),
                Err(e) => failed.push(format!("tag {tag}: {e}")),
            }
        }
        if failed.len() == self.params.tags.len() {
            return Err(format!("no league could be read, first: {}", failed[0]));
        }
        for f in &failed {
            tracing::warn!("favourites: {f}");
        }
        self.games = picks(markets, &self.params.teams);
        if failed.is_empty() {
            self.scanned = Some(ctx.now);
        }
        Ok(())
    }

    /// Why an ask is not bought: it is outside `[min_price, max_price]`.
    fn outside_band(&self, ask: f64) -> Option<String> {
        (ask < self.params.min_price - 1e-9 || ask > self.params.max_price + 1e-9).then(|| {
            format!(
                "ask {ask:.3} is outside {:.2}–{:.2}",
                self.params.min_price, self.params.max_price
            )
        })
    }

    fn order(&self, ctx: &TickContext, g: &MatchMarket, ask: f64) -> Intent {
        Intent {
            token_id: g.token_id.clone(),
            condition_id: g.condition_id.clone(),
            event_slug: g.event_slug.clone(),
            outcome: "Yes".into(),
            side: Side::Buy,
            limit_price: ask,
            size: (ctx.stake_usd / ask * 100.0).floor() / 100.0,
            order_type: OrderType::Ioc,
            label: format!("{} — Yes", g.question),
            context: serde_json::json!({
                "team": team(&g.question),
                "kickoff": g.kickoff,
                "game": g.game,
                "ask": ask,
            }),
        }
    }
}

impl Strategy for Favourites {
    fn evaluate<'a>(
        &'a mut self,
        ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>> {
        Box::pin(async move {
            self.scan(ctx).await?;
            let now = ctx.now.timestamp();
            let lead = self.params.lead_mins * 60;
            let due: Vec<MatchMarket> = self
                .games
                .iter()
                .filter(|g| now < g.kickoff && g.kickoff - now <= lead)
                .filter(|g| {
                    !ctx.entered.contains(&g.token_id) && !self.attempted.contains(&g.token_id)
                })
                .cloned()
                .collect();
            let mut intents = Vec::new();
            for g in due {
                // Without a book or an ask the game is looked at again.
                let Ok(book) = ctx.client.get_order_book(&g.token_id).await else {
                    continue;
                };
                let Some(ask) = book.asks.first().map(|l| l.price) else {
                    continue;
                };
                self.attempted.insert(g.token_id.clone());
                let intent = self.order(ctx, &g, ask);
                match self.outside_band(ask) {
                    Some(reason) => self.pending.push((intent, reason)),
                    None => intents.push(intent),
                }
            }
            Ok(intents)
        })
    }

    fn rejections(&mut self) -> Vec<(Intent, String)> {
        std::mem::take(&mut self.pending)
    }

    fn upcoming(&self, now: DateTime<Utc>) -> Vec<Upcoming> {
        let lead = self.params.lead_mins * 60;
        let mut next: Vec<Upcoming> = self
            .games
            .iter()
            .filter(|g| g.kickoff > now.timestamp() && !self.attempted.contains(&g.token_id))
            .map(|g| Upcoming {
                start: g.kickoff,
                acts_at: g.kickoff - lead,
                game: g.game.clone(),
                pick: team(&g.question).unwrap_or(&g.question).to_string(),
                price: g.ask,
                skip: g.ask.and_then(|ask| self.outside_band(ask)),
            })
            .collect();
        next.sort_by_key(|u| u.start);
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn market(event: &str, question: &str) -> MatchMarket {
        MatchMarket {
            condition_id: format!("0x{question}"),
            question: question.into(),
            event_slug: event.into(),
            token_id: question.into(),
            kickoff: 0,
            game: event.into(),
            ask: None,
        }
    }

    fn picked(teams: &[&str]) -> Vec<String> {
        let markets = vec![
            market("a", "Will Hamburger SV win on 2026-11-28?"),
            market(
                "a",
                "Will Hamburger SV vs. FC Bayern München end in a draw?",
            ),
            market("a", "Will FC Bayern München win on 2026-11-28?"),
            market("b", "Will FC Barcelona win on 2026-12-02?"),
            market("b", "Will Real Madrid CF win on 2026-12-02?"),
            market("c", "Will RCD Espanyol de Barcelona win on 2026-12-05?"),
            market("c", "Will Getafe CF win on 2026-12-05?"),
        ];
        let teams: Vec<String> = teams.iter().map(|t| t.to_string()).collect();
        picks(markets, &teams)
            .into_iter()
            .map(|m| team(&m.question).unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_named_team_is_picked_but_never_the_draw_or_its_opponent() {
        assert_eq!(picked(&["bayern münchen"]), ["FC Bayern München"]);
        assert_eq!(team("Will A vs. B end in a draw?"), None);
    }

    #[test]
    fn bets_are_reported_with_the_price_at_kick_off_only() {
        use crate::engine::{ledger, Mode};
        let dir = tempfile::tempdir().unwrap();
        let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
        let bought: DateTime<Utc> = "2026-12-21T18:00:00Z".parse().unwrap();
        // Bought an hour before kick-off, and 44 minutes before.
        for (n, team, lead) in [(1, "FC Porto", 3600), (2, "Benfica", 2640)] {
            let intent = Intent {
                token_id: team.into(),
                condition_id: team.into(),
                event_slug: team.into(),
                outcome: "Yes".into(),
                side: Side::Buy,
                limit_price: 0.8,
                size: 10.0,
                order_type: OrderType::Ioc,
                label: format!("Will {team} win on 2026-12-21? — Yes"),
                context: serde_json::json!({
                    "team": team, "kickoff": bought.timestamp() + lead, "game": "A vs. B",
                }),
            };
            let filled = ledger::IntentStatus::Filled;
            let id = ledger::record_intent(&conn, "s", Mode::Paper, &intent, bought, filled, None)
                .unwrap();
            ledger::record_fill(
                &conn,
                id,
                "s",
                Mode::Paper,
                &intent,
                bought,
                0.8,
                10.0,
                0.08,
            )
            .unwrap();
            ledger::record_markout(&conn, n, 3600, Some(0.82)).unwrap();
        }
        let games = ledger::games(&conn, "s").unwrap();
        // By kick-off, not by purchase.
        assert_eq!(games[0].team, "Benfica");
        assert_eq!(games[0].at_kickoff, None, "read during the game");
        assert_eq!(games[1].at_kickoff, Some(0.82));
        assert_eq!(games[1].game.as_deref(), Some("A vs. B"));
        assert_eq!(games[1].pnl, None);
        assert!((games[1].cost - 8.08).abs() < 1e-9);
        assert!(ledger::games(&conn, "other").unwrap().is_empty());
    }

    #[test]
    fn a_game_between_two_named_teams_is_left_alone() {
        assert!(picked(&["FC Barcelona", "Real Madrid"]).is_empty());
        // A name is matched anywhere, so a loose one picks up its namesakes:
        // "Barcelona" names both sides of game b and Espanyol in game c.
        assert_eq!(
            picked(&["Barcelona"]),
            ["FC Barcelona", "RCD Espanyol de Barcelona"]
        );
        assert_eq!(picked(&["FC Barcelona"]), ["FC Barcelona"]);
    }

    #[test]
    fn upcoming_lists_games_still_to_come_soonest_first_with_any_skip() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let game = |token: &str, kickoff: i64, ask: f64| MatchMarket {
            condition_id: token.into(),
            question: format!("Will {token} win on 2026-12-13?"),
            event_slug: token.into(),
            token_id: token.into(),
            kickoff,
            game: format!("{token} vs. Someone"),
            ask: Some(ask),
        };
        let mut f = Favourites {
            params: Params::default(),
            games: vec![
                game("Late", 1_090_000, 0.97),
                game("Soon", 1_003_600, 0.70),
                game("Played", 999_000, 0.70),
                game("Tried", 1_050_000, 0.70),
            ],
            scanned: None,
            attempted: HashSet::from(["Tried".to_string()]),
            pending: Vec::new(),
        };
        let next = f.upcoming(now);
        let picks: Vec<&str> = next.iter().map(|u| u.pick.as_str()).collect();
        assert_eq!(picks, ["Soon", "Late"]);
        assert_eq!(next[0].acts_at, 1_000_000);
        assert_eq!(next[0].skip, None);
        assert_eq!(
            next[1].skip.as_deref(),
            Some("ask 0.970 is outside 0.50–0.95")
        );
        f.games.clear();
        assert!(f.upcoming(now).is_empty());
    }

    fn params(toml_text: &str) -> Result<(), String> {
        construct(&toml_text.parse::<toml::Value>().unwrap()).map(|_| ())
    }

    #[test]
    fn params_are_validated_with_the_field_named() {
        let ok = "tags = [\"1494\"]\nteams = [\"Bayern\"]";
        assert_eq!(params(ok), Ok(()));
        assert_eq!(
            params("teams = [\"Bayern\"]").unwrap_err(),
            "params.tags is empty"
        );
        assert!(params("tags = [\"bundesliga\"]\nteams = [\"Bayern\"]")
            .unwrap_err()
            .contains("'bundesliga' is not a Gamma tag id"));
        assert!(params("tags = [\"1494\"]").unwrap_err().contains("teams"));
        assert!(params(&format!("{ok}\nmin_price = 0.9\nmax_price = 0.8"))
            .unwrap_err()
            .contains("min_price"));
        assert!(params(&format!("{ok}\nlead_mins = 0"))
            .unwrap_err()
            .contains("lead_mins"));
    }
}
