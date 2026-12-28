use std::sync::{Arc, Mutex};

use poly::client::PolyClient;
use poly::engine::registry::{self, EngineConfig, Instance};
use poly::engine::{self, ledger, EnginePaths, Mode};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── helpers ───────────────────────────────────────────────────────────────────

/// A `favourites` book on league tag 1494 for `teams`, with `extra` params.
fn favourites(teams: &[&str], extra: &str) -> Vec<Instance> {
    let list: Vec<String> = teams.iter().map(|t| format!("\"{t}\"")).collect();
    let text = format!(
        "[[strategy]]\nid = \"book\"\nkind = \"favourites\"\n[strategy.params]\ntags = [\"1494\"]\nteams = [{}]\n{extra}",
        list.join(", ")
    );
    registry::build(&text, registry::KINDS).unwrap().1
}

/// A game of `home` against `away` starting in `mins` minutes, as Gamma's
/// event list returns it: both teams to win, the draw, and a side market.
fn game(slug: &str, home: &str, away: &str, mins: i64) -> serde_json::Value {
    let start = (chrono::Utc::now() + chrono::Duration::minutes(mins))
        .format("%Y-%m-%d %H:%M:%S+00")
        .to_string();
    let market = |tag: &str, question: String, kind: &str| {
        serde_json::json!({
            "conditionId": format!("0x{slug}-{tag}"),
            "question": question,
            "clobTokenIds": format!("[\"{slug}-{tag}\",\"{slug}-{tag}-no\"]"),
            "gameStartTime": start,
            "sportsMarketType": kind,
        })
    };
    serde_json::json!({
        "slug": slug,
        "markets": [
            market("home", format!("Will {home} win on 2026-12-05?"), "moneyline"),
            market("draw", format!("Will {home} vs. {away} end in a draw?"), "moneyline"),
            market("away", format!("Will {away} win on 2026-12-05?"), "moneyline"),
            market("corners", format!("{home} vs. {away}: O/U 9.5 Total Corners"), "total_corners"),
        ],
    })
}

struct Harness {
    server: MockServer,
    _dir: tempfile::TempDir,
    paths: EnginePaths,
    log: Mutex<Vec<String>>,
}

impl Harness {
    /// An exchange where every token has the fixture book (best ask 0.75)
    /// and league 1494 lists `games`.
    async fn start(games: Vec<serde_json::Value>) -> Self {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/book"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                std::fs::read_to_string("tests/fixtures/order_book.json").unwrap(),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/events/keyset"))
            .and(query_param("tag_id", "1494"))
            .and(query_param("closed", "false"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "events": games })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/markets"))
            .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let paths = EnginePaths::under(dir.path(), dir.path());
        Self {
            server,
            _dir: dir,
            paths,
            log: Mutex::new(Vec::new()),
        }
    }

    async fn run(&self, instances: Vec<Instance>, ticks: u64) {
        let uri = self.server.uri();
        let client = Arc::new(PolyClient::new_test(&uri, &uri, &uri));
        let cfg = EngineConfig {
            tick_secs: 0,
            settle_secs: 3600,
            max_total_exposure_usd: 1000.0,
            market_ws_url: None,
            host: None,
            ping_url: None,
        };
        let log = |line: &str| self.log.lock().unwrap().push(line.to_string());
        engine::run(client, cfg, instances, &self.paths, Some(ticks), &log)
            .await
            .unwrap();
    }

    /// Every intent of the book: (status, label, context).
    fn intents(&self) -> Vec<(String, String, serde_json::Value)> {
        let conn = ledger::open(&self.paths.db).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT status, label, context FROM intents WHERE strategy = 'book' ORDER BY id",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))
            .unwrap();
        rows.map(|r| {
            let (status, label, context) = r.unwrap();
            (status, label, serde_json::from_str(&context).unwrap())
        })
        .collect()
    }

    fn positions(&self) -> Vec<ledger::Position> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::positions(&conn, "book", Mode::Paper).unwrap()
    }

    async fn scans(&self) -> usize {
        let reqs = self.server.received_requests().await.unwrap();
        reqs.iter()
            .filter(|r| r.url.path() == "/events/keyset")
            .count()
    }

    fn logged(&self, needle: &str) -> bool {
        self.log.lock().unwrap().iter().any(|l| l.contains(needle))
    }
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_named_team_is_bought_once_inside_the_lead_time() {
    let h = Harness::start(vec![
        game("g1", "Hamburger SV", "FC Bayern München", 30),
        // Three hours off: not yet.
        game("g2", "FC Bayern München", "SC Paderborn", 180),
    ])
    .await;
    h.run(favourites(&["Bayern München"], ""), 3).await;

    let intents = h.intents();
    assert_eq!(intents.len(), 1, "{intents:?}");
    let (status, label, context) = &intents[0];
    assert_eq!(status, "filled");
    assert_eq!(label, "Will FC Bayern München win on 2026-12-05? — Yes");
    assert_eq!(context["team"], "FC Bayern München");
    assert_eq!(context["ask"], 0.75);
    let positions = h.positions();
    assert_eq!(positions.len(), 1);
    assert_eq!(positions[0].token_id, "g1-away");
    assert_eq!(positions[0].event_slug, "g1");
    // The leagues are read once, not on every tick.
    assert_eq!(h.scans().await, 1);

    // A restart does not buy the game again.
    h.run(favourites(&["Bayern München"], ""), 1).await;
    assert_eq!(h.intents().len(), 1);
}

#[tokio::test]
async fn games_that_started_or_set_two_named_teams_against_each_other_are_left_alone() {
    let h = Harness::start(vec![
        game("old", "FC Bayern München", "VfB Stuttgart", -5),
        game("derby", "FC Barcelona", "Real Madrid CF", 30),
        game("other", "Getafe CF", "Sevilla FC", 30),
    ])
    .await;
    h.run(
        favourites(&["Bayern München", "FC Barcelona", "Real Madrid"], ""),
        2,
    )
    .await;
    assert!(h.intents().is_empty());
}

#[tokio::test]
async fn an_ask_outside_the_band_is_skipped_on_the_record() {
    let h = Harness::start(vec![game("g1", "FC Bayern München", "FC Augsburg", 30)]).await;
    // The ask is 0.75 against a band that starts at 0.80.
    h.run(favourites(&["Bayern München"], "min_price = 0.80"), 2)
        .await;
    let intents = h.intents();
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].0, "rejected");
    assert!(h.positions().is_empty());
    assert!(h.logged("ask 0.750 is outside 0.80–0.95"));
}
