use std::sync::Arc;

use poly::client::PolyClient;
use poly::engine::registry::{self, EngineConfig, Instance};
use poly::engine::stats::Verdict;
use poly::engine::{self, ledger, EnginePaths, Mode};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── helpers ───────────────────────────────────────────────────────────────────

/// A `rewards` book with `params`, as `strategies.toml` would give them,
/// and limits that fit 20-share quotes under a `per_order` cap in USD.
fn rewards(params: &str, per_order: u32) -> Vec<Instance> {
    let text = format!(
        "[[strategy]]\nid = \"book\"\nkind = \"rewards\"\n[strategy.params]\n{params}\n\
         [strategy.risk]\nper_order_usd = {per_order}\nmax_market_exposure_usd = 60\n\
         max_event_exposure_usd = 60\nmax_total_exposure_usd = 1000\n"
    );
    registry::build(&text, registry::KINDS).unwrap().1
}

/// A reward-list row: market `id` (tokens `<id>-yes` / `<id>-no`) of
/// `event`, paying `rate` a day for 20-share orders within 4.5¢.
fn market(id: &str, event: &str, rate: f64) -> serde_json::Value {
    serde_json::json!({
        "condition_id": id,
        "question": format!("Question {id}?"),
        "event_slug": event,
        "end_date": "2099-06-01 00:00:00+00",
        "rewards_min_size": 20,
        "rewards_max_spread": 4.5,
        "rewards_config": [{ "rate_per_day": rate }],
        "tokens": [
            { "token_id": format!("{id}-yes"), "outcome": "Yes" },
            { "token_id": format!("{id}-no"), "outcome": "No" },
        ],
    })
}

/// A trade print on `token`, `secs_ago` seconds before now.
fn print(id: &str, token: &str, price: f64, secs_ago: i64) -> serde_json::Value {
    serde_json::json!({
        "side": "BUY",
        "token_id": token,
        "condition_id": id,
        "price": price,
        "size": 50.0,
        "timestamp": chrono::Utc::now().timestamp() - secs_ago,
    })
}

struct Harness {
    server: MockServer,
    _dir: tempfile::TempDir,
    paths: EnginePaths,
}

impl Harness {
    async fn start(list: Vec<serde_json::Value>) -> Self {
        let server = MockServer::start().await;
        // Asked alone, each market has the pool the list gives it.
        for row in &list {
            let id = row["condition_id"].as_str().unwrap();
            Mock::given(method("GET"))
                .and(path(format!("/rewards/markets/{id}")))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "data": [row], "next_cursor": "LTE=" })),
                )
                .with_priority(10)
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/rewards/markets/multi"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": list, "next_cursor": "LTE=" })),
            )
            .mount(&server)
            .await;
        // Every market ends with its event unless a test says otherwise.
        Mock::given(method("GET"))
            .and(path("/markets"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!([{ "endDate": "2099-06-01T00:00:00Z" }])),
            )
            .with_priority(10)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let paths = EnginePaths::under(dir.path(), dir.path());
        Self {
            server,
            _dir: dir,
            paths,
        }
    }

    /// The book of market `id`'s first outcome: one bid and one ask of 80.
    async fn book(&self, id: &str, bid: f64, ask: f64) {
        Mock::given(method("GET"))
            .and(path("/book"))
            .and(query_param("token_id", format!("{id}-yes")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "bids": [{ "price": bid.to_string(), "size": "80" }],
                "asks": [{ "price": ask.to_string(), "size": "80" }],
            })))
            .mount(&self.server)
            .await;
    }

    /// Market `id`'s trade tape. With `first_n`, only its first `first_n`
    /// answers — later requests get the tape mounted after it.
    async fn tape(&self, id: &str, prints: Vec<serde_json::Value>, first_n: Option<u64>) {
        let mock = Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .and(query_param("condition", id))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": prints })),
            );
        match first_n {
            Some(n) => mock.up_to_n_times(n).mount(&self.server).await,
            None => mock.mount(&self.server).await,
        }
    }

    /// A wide book and a print at 0.50 an hour ago: nobody quoting, and a
    /// fair value to quote around.
    async fn quiet(&self, id: &str) {
        self.book(id, 0.33, 0.67).await;
        self.tape(id, vec![print(id, &format!("{id}-yes"), 0.50, 3600)], None)
            .await;
    }

    async fn run(&self, instances: Vec<Instance>, ticks: u64, tick_secs: u64) {
        let uri = self.server.uri();
        let client = Arc::new(PolyClient::new_test(&uri, &uri, &uri));
        let cfg = EngineConfig {
            tick_secs,
            settle_secs: 3600,
            max_total_exposure_usd: 10_000.0,
            market_ws_url: None,
            host: None,
            ping_url: None,
        };
        engine::run(client, cfg, instances, &self.paths, Some(ticks), &|_| {})
            .await
            .unwrap();
    }

    /// Open quotes as (token, price), in the order they were placed.
    fn quotes(&self) -> Vec<(String, f64)> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::open_resting(&conn, "book", Mode::Paper)
            .unwrap()
            .into_iter()
            .map(|o| (o.token_id, o.price))
            .collect()
    }

    fn statuses(&self) -> Vec<String> {
        let conn = ledger::open(&self.paths.db).unwrap();
        let mut stmt = conn
            .prepare("SELECT status FROM intents ORDER BY id")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    fn report(&self) -> engine::StrategyReport {
        engine::report(&self.paths, &[], chrono::Utc::now())
            .unwrap()
            .remove(0)
    }
}

fn yes_and_no(id: &str, yes: f64, no: f64) -> Vec<(String, f64)> {
    vec![(format!("{id}-yes"), yes), (format!("{id}-no"), no)]
}

// ── selection and quoting ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_market_ending_long_before_its_event_is_not_quoted() {
    let h = Harness::start(vec![market("m1", "e1", 100.0), market("m2", "e2", 50.0)]).await;
    h.quiet("m1").await;
    h.quiet("m2").await;
    // The list gives m1 its event's end, in 2099; m1 itself ends tomorrow.
    let tomorrow = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("condition_ids", "m1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{ "endDate": tomorrow }])),
        )
        .with_priority(1)
        .mount(&h.server)
        .await;
    h.run(rewards("max_markets = 1\nmin_days_to_end = 30", 50), 1, 0)
        .await;

    assert_eq!(h.quotes(), yes_and_no("m2", 0.47, 0.47));
}

#[tokio::test]
async fn a_market_under_a_skipped_tag_is_not_quoted() {
    let h = Harness::start(vec![market("m1", "e1", 100.0), market("m2", "e2", 50.0)]).await;
    h.quiet("m1").await;
    h.quiet("m2").await;
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("condition_ids", "m1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "endDate": "2099-06-01T00:00:00Z",
                "tags": [{ "label": "Costco" }, { "label": "Finance" }],
            }])),
        )
        .with_priority(1)
        .mount(&h.server)
        .await;
    h.run(
        rewards("max_markets = 1\nskip_tags = [\"finance\"]", 50),
        1,
        0,
    )
    .await;

    assert_eq!(h.quotes(), yes_and_no("m2", 0.47, 0.47));
}

#[tokio::test]
async fn a_one_market_book_looks_past_the_contested_markets_at_the_top() {
    let mut list: Vec<_> = (0..20)
        .map(|i| market(&format!("c{i}"), &format!("ec{i}"), 200.0 - i as f64))
        .collect();
    list.push(market("m1", "e1", 50.0));
    let h = Harness::start(list).await;
    for i in 0..20 {
        let id = format!("c{i}");
        // Someone quotes 80 shares a cent from the last trade.
        h.book(&id, 0.49, 0.67).await;
        h.tape(
            &id,
            vec![print(&id, &format!("{id}-yes"), 0.50, 3600)],
            None,
        )
        .await;
    }
    h.quiet("m1").await;
    h.run(rewards("max_markets = 1", 50), 1, 0).await;

    assert_eq!(h.quotes(), yes_and_no("m1", 0.47, 0.47));
}

#[tokio::test]
async fn after_a_restart_its_own_live_quotes_are_no_competitor() {
    let h = Harness::start(vec![market("m1", "e1", 100.0), market("m2", "e2", 50.0)]).await;
    h.quiet("m1").await;
    h.quiet("m2").await;
    h.run(rewards("max_markets = 1", 50), 1, 0).await;
    assert_eq!(h.quotes(), yes_and_no("m1", 0.47, 0.47));

    // The last run left those quotes on the exchange, where the book shows
    // them: a bid of 0.47 and, for the buy of No, an ask of 0.53.
    let conn = ledger::open(&h.paths.db).unwrap();
    conn.execute_batch(
        "UPDATE resting SET mode = 'live', order_id = 'o' || id; UPDATE intents SET mode = 'live';",
    )
    .unwrap();
    engine::set_mode(&h.paths.state, "book", Mode::Live).unwrap();
    Mock::given(method("GET"))
        .and(path("/book"))
        .and(query_param("token_id", "m1-yes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "bids": [{ "price": "0.47", "size": "20" }, { "price": "0.33", "size": "80" }],
            "asks": [{ "price": "0.53", "size": "20" }, { "price": "0.67", "size": "80" }],
        })))
        .with_priority(1)
        .mount(&h.server)
        .await;
    h.run(rewards("max_markets = 1", 50), 1, 0).await;

    // It keeps m1: nothing new is placed, in m2 or anywhere.
    assert_eq!(h.statuses(), ["resting", "resting"]);
}

#[tokio::test]
async fn an_unquoted_reward_market_gets_a_quote_on_each_side() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.quiet("m1").await;
    h.run(rewards("", 50), 2, 0).await;

    // 0.8 × 4.5¢ out from 0.50, moved in to the 1¢ tick: bid 0.47, ask 0.53,
    // the ask being a buy of No at 0.47.
    assert_eq!(h.quotes(), yes_and_no("m1", 0.47, 0.47));
    // Two ticks, one pair of orders.
    assert_eq!(h.statuses(), ["resting", "resting"]);
    let report = h.report();
    assert_eq!(report.resting, 2);
    assert!((report.committed - 2.0 * 20.0 * 0.47).abs() < 1e-9);
}

#[tokio::test]
async fn a_market_someone_already_quotes_is_left_alone() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    // 0.49 / 0.51 for 80: inside the max spread on both sides.
    h.book("m1", 0.49, 0.51).await;
    h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], None)
        .await;
    h.run(rewards("", 50), 1, 0).await;
    assert!(h.statuses().is_empty());
}

#[tokio::test]
async fn a_market_without_a_recent_trade_has_no_fair_value_to_quote_around() {
    let h = Harness::start(vec![market("old", "e1", 100.0), market("none", "e2", 90.0)]).await;
    h.book("old", 0.33, 0.67).await;
    // Thirty days old against a seven-day limit.
    h.tape(
        "old",
        vec![print("old", "old-yes", 0.50, 30 * 86_400)],
        None,
    )
    .await;
    h.book("none", 0.33, 0.67).await;
    h.tape("none", Vec::new(), None).await;
    h.run(rewards("", 50), 1, 0).await;
    assert!(h.statuses().is_empty());
}

#[tokio::test]
async fn the_list_is_filtered_before_any_market_is_looked_at() {
    let mut big = market("big", "e1", 100.0);
    big["rewards_min_size"] = 200.into();
    let mut soon = market("soon", "e2", 90.0);
    soon["end_date"] = (chrono::Utc::now() + chrono::Duration::days(1))
        .format("%Y-%m-%d %H:%M:%S+00")
        .to_string()
        .into();
    let h = Harness::start(vec![big, soon, market("poor", "e3", 0.5)]).await;
    for id in ["big", "soon", "poor"] {
        h.quiet(id).await;
    }
    h.run(rewards("", 50), 1, 0).await;

    assert!(h.statuses().is_empty());
    let reqs = h.server.received_requests().await.unwrap();
    assert!(
        reqs.iter().all(|r| r.url.path() != "/book"),
        "no book was read for a market the list already rules out"
    );
}

#[tokio::test]
async fn a_price_near_either_end_is_not_quoted() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.book("m1", 0.80, 0.99).await;
    h.tape("m1", vec![print("m1", "m1-yes", 0.95, 3600)], None)
        .await;
    h.run(rewards("", 50), 1, 0).await;
    assert!(h.statuses().is_empty());
}

#[tokio::test]
async fn one_market_per_event_and_no_more_than_max_markets() {
    let h = Harness::start(vec![
        market("a1", "ea", 100.0),
        market("a2", "ea", 90.0),
        market("b1", "eb", 80.0),
        market("c1", "ec", 70.0),
    ])
    .await;
    for id in ["a1", "a2", "b1", "c1"] {
        h.quiet(id).await;
    }
    h.run(rewards("max_markets = 2", 50), 1, 0).await;

    // The largest pool of event `ea`, then the next event; `c1` is one too many.
    let tokens: Vec<String> = h.quotes().into_iter().map(|(t, _)| t).collect();
    assert_eq!(tokens, ["a1-yes", "a1-no", "b1-yes", "b1-no"]);
}

// ── living with the quotes ────────────────────────────────────────────────────

#[tokio::test]
async fn markets_without_an_event_are_not_one_event_to_the_limits() {
    let h = Harness::start(vec![market("m1", "", 100.0), market("m2", "", 90.0)]).await;
    h.quiet("m1").await;
    h.quiet("m2").await;
    // The event cap fits one market's two $9.40 quotes, not two markets'.
    let mut book = rewards("", 50);
    book[0].risk.max_event_exposure_usd = 20.0;
    h.run(book, 1, 0).await;

    assert_eq!(h.statuses(), ["resting"; 4]);
}

#[tokio::test]
async fn a_fill_ends_the_market_and_the_position_is_held() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.book("m1", 0.33, 0.67).await;
    // The first engine run sees a print at 0.50 …
    h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], Some(1))
        .await;
    // … the second one a later print at 0.40, through the 0.47 bid.
    h.tape("m1", vec![print("m1", "m1-yes", 0.40, -10)], None)
        .await;
    h.run(rewards("", 50), 1, 0).await;
    assert_eq!(h.quotes().len(), 2);

    h.run(rewards("", 50), 2, 0).await;
    // The Yes bid filled; the No quote was pulled and nothing was requoted.
    assert_eq!(h.statuses(), ["filled", "cancelled"]);
    assert!(h.quotes().is_empty());
    let conn = ledger::open(&h.paths.db).unwrap();
    let positions = ledger::positions(&conn, "book", Mode::Paper).unwrap();
    assert_eq!(positions.len(), 1);
    assert!((positions[0].cost - 20.0 * 0.47).abs() < 1e-9);
    assert_eq!(positions[0].pnl, None, "held to resolution");
}

#[tokio::test]
async fn recycling_offers_a_fill_back_and_keeps_quoting_the_market() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.book("m1", 0.33, 0.67).await;
    h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], Some(1))
        .await;
    // Through the 0.47 Yes bid; the anchor moves to 0.40.
    h.tape("m1", vec![print("m1", "m1-yes", 0.40, -10)], None)
        .await;
    h.run(rewards("recycle_fills = true", 50), 1, 0).await;
    // A new run — a restart — finds the shares and quotes around them.
    h.run(rewards("recycle_fills = true", 50), 2, 0).await;

    let conn = ledger::open(&h.paths.db).unwrap();
    let mut quotes: Vec<_> = ledger::open_resting(&conn, "book", Mode::Paper)
        .unwrap()
        .into_iter()
        .map(|o| (o.token_id, o.side, o.price, o.size))
        .collect();
    quotes.sort_by(|a, b| a.2.total_cmp(&b.2));
    // Around 0.40: the ask is the 20 Yes held, offered at their 0.47 cost
    // rather than down at the price — no buy of No, and no buy of Yes
    // below it to add to them.
    assert_eq!(
        quotes,
        vec![("m1-yes".to_string(), poly::types::Side::Sell, 0.47, 20.0)]
    );
}

#[tokio::test]
async fn a_contested_market_is_kept_while_its_share_is_worth_enough() {
    for (min_income, quoted) in [(4.0, true), (5.0, false)] {
        let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
        // Someone quotes 80 at 0.49 / 0.51: our 0.47 / 0.53 scores 2.22 a
        // side to their 48.4 — 4.4% of $100, $4.39 a day.
        h.book("m1", 0.49, 0.51).await;
        h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], None)
            .await;
        h.run(
            rewards(&format!("min_income_per_day = {min_income}"), 50),
            2,
            0,
        )
        .await;
        assert_eq!(h.quotes().len() == 2, quoted, "min {min_income}");
    }
}

#[tokio::test]
async fn a_print_at_a_quote_s_own_price_fills_it_unless_told_otherwise() {
    for (params, fills) in [
        // The pessimistic reading is the default for this strategy.
        ("", true),
        ("fill_at_touch = false", false),
    ] {
        let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
        h.book("m1", 0.33, 0.67).await;
        h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], Some(1))
            .await;
        // A later print at 0.47, the Yes bid itself.
        h.tape("m1", vec![print("m1", "m1-yes", 0.47, -10)], None)
            .await;
        h.run(rewards(params, 50), 1, 0).await;
        h.run(rewards(params, 50), 1, 0).await;

        let filled = h.statuses().iter().any(|s| s == "filled");
        assert_eq!(filled, fills, "{params:?}");
    }
}

#[tokio::test]
async fn a_fill_keeps_the_strategy_out_of_the_rest_of_the_event() {
    let h = Harness::start(vec![market("m1", "e1", 100.0), market("m2", "e1", 90.0)]).await;
    h.quiet("m2").await;
    // As above: `m1` is quoted, then a print goes through its Yes bid.
    h.book("m1", 0.33, 0.67).await;
    h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], Some(1))
        .await;
    h.tape("m1", vec![print("m1", "m1-yes", 0.40, -10)], None)
        .await;
    h.run(rewards("", 50), 1, 0).await;

    // A new run chooses again, with a position in `e1`.
    h.run(rewards("", 50), 2, 0).await;
    assert_eq!(h.statuses(), ["filled", "cancelled"]);
    assert!(h.quotes().is_empty());
}

#[tokio::test]
async fn the_quotes_follow_the_last_trade_only_once_it_has_moved_far_enough() {
    // The tape is read once on the first tick — the market is quoted from
    // what it was chosen on — so later ticks see the moved price.
    for (moved_to, expected, orders) in [
        // 1¢ is inside half the quoting distance (1.8¢): the quotes stay.
        (0.51, yes_and_no("m1", 0.47, 0.47), 2),
        // 3¢ is not: requoted around 0.53 → bid 0.50, ask 0.56.
        (0.53, yes_and_no("m1", 0.50, 0.44), 4),
    ] {
        let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
        h.book("m1", 0.33, 0.67).await;
        h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], Some(1))
            .await;
        // Older than the quotes, so it moves the anchor without filling them.
        h.tape("m1", vec![print("m1", "m1-yes", moved_to, 60)], None)
            .await;
        h.run(rewards("", 50), 2, 0).await;

        assert_eq!(h.quotes(), expected, "moved to {moved_to}");
        assert_eq!(h.statuses().len(), orders, "moved to {moved_to}");
    }
}

#[tokio::test]
async fn a_competitor_arriving_ends_the_quotes() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.tape("m1", vec![print("m1", "m1-yes", 0.50, 3600)], None)
        .await;
    // The book is read three times on the first tick, wide — choosing the
    // market, then placing each quote; then someone quotes.
    Mock::given(method("GET"))
        .and(path("/book"))
        .and(query_param("token_id", "m1-yes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "bids": [{ "price": "0.33", "size": "80" }],
            "asks": [{ "price": "0.67", "size": "80" }],
        })))
        .up_to_n_times(3)
        .mount(&h.server)
        .await;
    h.book("m1", 0.49, 0.51).await;
    h.run(rewards("", 50), 3, 0).await;

    assert_eq!(h.statuses(), ["cancelled", "cancelled"]);
    assert!(h.quotes().is_empty());
}

#[tokio::test]
async fn a_live_book_quotes_on_the_exchange_not_on_paper() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.quiet("m1").await;
    engine::set_mode(&h.paths.state, "book", Mode::Live).unwrap();
    // Without credentials the exchange can't be reached: the quotes are
    // refused, and nothing falls back to the paper book.
    h.run(rewards("", 50), 1, 0).await;

    assert_eq!(h.statuses(), ["rejected", "rejected"]);
    assert!(h.quotes().is_empty());
    assert_eq!(
        engine::load_modes(&h.paths.state).get("book"),
        Some(&Mode::Live)
    );
}

#[tokio::test]
async fn a_refused_quote_is_recorded_once_while_the_reason_stands() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.quiet("m1").await;
    // $9.40 quotes against a $5 per-order cap: refused on every tick.
    h.run(rewards("", 5), 3, 0).await;

    assert_eq!(h.statuses(), ["rejected", "rejected"]);
    assert!(h.quotes().is_empty());
}

#[tokio::test]
async fn a_pair_that_does_not_fit_is_not_placed() {
    let h = Harness::start(vec![market("m1", "e1", 100.0)]).await;
    h.quiet("m1").await;
    // The strategy's cap fits one $9.40 quote, not two: neither goes on,
    // and the refusal is recorded once over three ticks.
    let mut book = rewards("", 50);
    book[0].risk.max_total_exposure_usd = 10.0;
    h.run(book, 3, 0).await;

    assert!(h.quotes().is_empty());
    assert_eq!(h.statuses(), ["rejected", "rejected"]);
}

// ── estimated rewards ─────────────────────────────────────────────────────────

#[tokio::test]
async fn resting_quotes_accrue_an_estimate_that_stays_out_of_the_record() {
    let h = Harness::start(vec![market("m1", "e1", 1440.0)]).await;
    h.quiet("m1").await;
    // One-second ticks: the quotes rest through two of them.
    h.run(rewards("", 50), 3, 1).await;

    let report = h.report();
    // $1 a minute for the whole pool, over two seconds or more. (The exact
    // amount for a given time is a unit test of the strategy.)
    assert!(report.accrued > 0.02, "{}", report.accrued);
    // Not a trade: the record and its verdict know nothing of it.
    assert_eq!(report.stats.pnl, 0.0);
    assert_eq!(report.stats.resolved + report.stats.open, 0);
    assert_eq!(report.stats.verdict, Verdict::TooShort);

    let conn = ledger::open(&h.paths.db).unwrap();
    let (rows, note): (i64, String) = conn
        .query_row("SELECT COUNT(*), MIN(note) FROM accruals", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(rows, 1, "one row per market and day");
    assert_eq!(note, "estimate: 100% of a $1440/day pool");
}

#[tokio::test]
async fn quotes_that_risk_refused_accrue_nothing() {
    let h = Harness::start(vec![market("m1", "e1", 1440.0)]).await;
    h.quiet("m1").await;
    // $9.40 a quote against a $5 per-order cap.
    h.run(rewards("", 5), 3, 1).await;

    assert!(h.quotes().is_empty());
    assert_eq!(h.report().accrued, 0.0);
}

// ── the reward list ───────────────────────────────────────────────────────────

#[tokio::test]
async fn the_reward_list_is_paged_until_a_page_has_no_pool() {
    let server = MockServer::start().await;
    let mut no_pool = market("dead", "e9", 0.0);
    no_pool["rewards_config"] = serde_json::json!([]);
    Mock::given(method("GET"))
        .and(path("/rewards/markets/multi"))
        .and(query_param("order_by", "rate_per_day"))
        .and(query_param("position", "DESC"))
        .and(query_param_is_missing("next_cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [market("m1", "e1", 100.0), no_pool.clone()],
            "next_cursor": "Mg==",
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rewards/markets/multi"))
        .and(query_param("next_cursor", "Mg=="))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [no_pool],
            "next_cursor": "Mw==",
        })))
        .mount(&server)
        .await;
    let client = PolyClient::new_test(&server.uri(), &server.uri(), &server.uri());
    let markets = client.get_reward_markets().await.unwrap();

    assert_eq!(markets.len(), 1);
    let m = &markets[0];
    assert_eq!(m.condition_id, "m1");
    assert_eq!((m.min_size, m.rate_per_day), (20.0, 100.0));
    assert!((m.max_spread - 0.045).abs() < 1e-12, "cents become price");
    assert_eq!(m.end_date.as_deref(), Some("2099-06-01T00:00:00+00:00"));
    assert_eq!(m.tokens[1], ("m1-no".to_string(), "No".to_string()));
    // The second page had no pool: the third was never asked for.
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}
