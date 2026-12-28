use std::sync::{Arc, Mutex};

use poly::client::PolyClient;
use poly::engine::registry::{self, EngineConfig, Instance};
use poly::engine::{self, ledger, EnginePaths, Mode};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── helpers ───────────────────────────────────────────────────────────────────

const W1: &str = "0x1111111111111111111111111111111111111111";
const W2: &str = "0x2222222222222222222222222222222222222222";
const W3: &str = "0x3333333333333333333333333333333333333333";

/// A `follow` book on `wallets` with `extra` params, as `strategies.toml`
/// would configure it.
fn follow(wallets: &[&str], extra: &str) -> Vec<Instance> {
    let list: Vec<String> = wallets.iter().map(|w| format!("\"{w}\"")).collect();
    let text = format!(
        "[[strategy]]\nid = \"book\"\nkind = \"follow\"\n[strategy.params]\nwallets = [{}]\n{extra}",
        list.join(", ")
    );
    registry::build(&text, registry::KINDS).unwrap().1
}

/// One buy of token `tok`, `mins_ago` minutes ago, as `/v2/trades` returns it.
fn buy(mins_ago: i64, price: f64, size: f64) -> serde_json::Value {
    serde_json::json!({
        "side": "BUY",
        "token_id": "tok",
        "condition_id": "0xc",
        "size": size,
        "price": price,
        "timestamp": chrono::Utc::now().timestamp() - mins_ago * 60,
        "title": "Will it happen?",
        "event_slug": "the-event",
        "outcome": "Yes",
    })
}

/// One sale of token `tok` by a wallet, `mins_ago` minutes ago.
fn sell(mins_ago: i64, price: f64, size: f64) -> serde_json::Value {
    let mut trade = buy(mins_ago, price, size);
    trade["side"] = "SELL".into();
    trade
}

struct Harness {
    server: MockServer,
    _dir: tempfile::TempDir,
    paths: EnginePaths,
    log: Mutex<Vec<String>>,
}

impl Harness {
    /// An exchange where every token has the fixture book (best ask 0.75)
    /// and market `0xc` is open, charges a 5% taker fee and ends in
    /// `days_to_end` days.
    async fn start(days_to_end: i64) -> Self {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/book"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                std::fs::read_to_string("tests/fixtures/order_book.json").unwrap(),
            ))
            .mount(&server)
            .await;
        let end = (chrono::Utc::now() + chrono::Duration::days(days_to_end)).to_rfc3339();
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(query_param("closed", "false"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "conditionId": "0xc",
                    "question": "Will it happen?",
                    "active": true,
                    "closed": false,
                    "endDate": end,
                    "outcomes": "[\"Yes\",\"No\"]",
                    "outcomePrices": "[\"0.75\",\"0.25\"]",
                    "clobTokenIds": "[\"tok\",\"tok-no\"]",
                    "feesEnabled": true,
                    "feeSchedule": { "rate": 0.05, "exponent": 1 },
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(query_param("closed", "true"))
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

    /// What `/v2/trades` answers for `wallet` the first time it is asked;
    /// later polls get what `wallet_trades` mounts after it.
    async fn wallet_trades_once(&self, wallet: &str, trades: Vec<serde_json::Value>) {
        Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .and(query_param("user", wallet))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": trades })),
            )
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    /// Shares of `tok` the book holds.
    fn held(&self) -> f64 {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::position(&conn, "book", Mode::Paper, "tok").unwrap()
    }

    /// What `/v2/trades` answers for `wallet`.
    async fn wallet_trades(&self, wallet: &str, trades: Vec<serde_json::Value>) {
        Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .and(query_param("user", wallet))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": trades })),
            )
            .mount(&self.server)
            .await;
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

    /// Every intent of the book: (status, context).
    fn intents(&self) -> Vec<(String, serde_json::Value)> {
        let conn = ledger::open(&self.paths.db).unwrap();
        let mut stmt = conn
            .prepare("SELECT status, context FROM intents WHERE strategy = 'book' ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
            .unwrap();
        rows.map(|r| {
            let (status, context) = r.unwrap();
            (status, serde_json::from_str(&context).unwrap())
        })
        .collect()
    }

    /// What `/v2/trades` answers for market `0xc`'s tape.
    async fn tape(&self, prints: Vec<serde_json::Value>) {
        Mock::given(method("GET"))
            .and(path("/v2/trades"))
            .and(query_param("condition", "0xc"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": prints })),
            )
            .mount(&self.server)
            .await;
    }

    /// The book's open resting orders: (price, size).
    fn resting(&self) -> Vec<(f64, f64)> {
        let conn = ledger::open(&self.paths.db).unwrap();
        let open = ledger::open_resting(&conn, "book", Mode::Paper).unwrap();
        open.iter().map(|o| (o.price, o.size)).collect()
    }

    fn positions(&self) -> Vec<ledger::Position> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::positions(&conn, "book", Mode::Paper).unwrap()
    }

    async fn polls_of(&self, wallet: &str) -> usize {
        let reqs = self.server.received_requests().await.unwrap();
        reqs.iter()
            .filter(|r| r.url.path() == "/v2/trades" && r.url.query().unwrap().contains(wallet))
            .count()
    }

    fn logged(&self, needle: &str) -> bool {
        self.log.lock().unwrap().iter().any(|l| l.contains(needle))
    }
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_conviction_buy_is_copied_once_at_the_ask() {
    let h = Harness::start(30).await;
    // $150 + $150 at 0.75: a $300 signal at the wallet's price.
    h.wallet_trades(W1, vec![buy(2, 0.75, 200.0), buy(10, 0.75, 200.0)])
        .await;
    h.run(follow(&[W1], ""), 3).await;

    // Three ticks saw the same signal; it was acted on once.
    let intents = h.intents();
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].0, "filled");
    let ctx = &intents[0].1;
    assert_eq!(ctx["wallet"], W1);
    assert_eq!(ctx["wallet_usd"], 300.0);
    assert_eq!(ctx["wallet_vwap"], 0.75);
    assert_eq!(ctx["wallet_fills"], 2);

    // $5 stake at 0.75 → 6.66 shares, plus the 5% schedule's fee.
    let positions = h.positions();
    assert_eq!(positions.len(), 1);
    let cost = 6.66 * 0.75 * (1.0 + 0.05 * 0.25);
    assert!((positions[0].cost - cost).abs() < 1e-9, "{positions:?}");
    assert_eq!(positions[0].event_slug, "the-event");
    assert_eq!(positions[0].label, "Will it happen? — Yes");
}

#[tokio::test]
async fn a_restart_does_not_enter_the_same_outcome_again() {
    let h = Harness::start(30).await;
    h.wallet_trades(W1, vec![buy(2, 0.75, 400.0)]).await;
    h.run(follow(&[W1], ""), 1).await;
    // A new strategy object over the same ledger, as after a restart.
    h.run(follow(&[W1], ""), 1).await;

    assert_eq!(h.intents().len(), 1);
    assert_eq!(h.positions().len(), 1);
}

#[tokio::test]
async fn buys_below_the_size_or_outside_the_price_band_are_not_signals() {
    let h = Harness::start(30).await;
    // $150 is under the $200 minimum.
    h.wallet_trades(W1, vec![buy(2, 0.75, 200.0)]).await;
    // $650 at 0.65 is under the 0.70 floor.
    h.wallet_trades(W2, vec![buy(2, 0.65, 1000.0)]).await;
    // Large enough, but 40 minutes old.
    h.wallet_trades(W3, vec![buy(40, 0.75, 1000.0)]).await;
    h.run(follow(&[W1, W2, W3], ""), 1).await;

    assert!(h.intents().is_empty());
}

#[tokio::test]
async fn an_ask_too_far_above_the_wallets_price_is_skipped_on_the_record() {
    let h = Harness::start(30).await;
    // The wallet paid 0.70; the ask is 0.75, 5¢ above against a 3¢ limit.
    // Seen on both ticks, the skip is recorded once, with both prices.
    h.wallet_trades(W1, vec![buy(2, 0.70, 1000.0)]).await;
    h.run(follow(&[W1], ""), 2).await;
    let intents = h.intents();
    assert_eq!(intents.len(), 1);
    let (status, context) = &intents[0];
    assert_eq!(status, "rejected");
    assert_eq!(context["ask"], 0.75);
    assert_eq!(context["wallet_vwap"], 0.7);
    assert!(h.positions().is_empty());
    assert!(h.logged("ask 0.750 is 5.0¢ above the wallet's 0.700, past the 3.0¢ chase limit"));

    // With room to chase 5¢ the same signal is taken.
    let h = Harness::start(30).await;
    h.wallet_trades(W1, vec![buy(2, 0.70, 1000.0)]).await;
    h.run(follow(&[W1], "max_chase = 0.05"), 1).await;
    assert_eq!(h.intents().len(), 1);
}

#[tokio::test]
async fn with_rest_mins_a_bid_rests_at_the_wallets_price_until_the_market_trades_through_it() {
    let h = Harness::start(30).await;
    // The wallet paid 0.70 and the ask is 0.75: too far to chase, so the
    // book bids 0.70 instead. Three ticks ask for it; it is placed once.
    h.wallet_trades(W1, vec![buy(2, 0.70, 1000.0)]).await;
    h.run(follow(&[W1], "rest_mins = 60"), 3).await;
    let intents = h.intents();
    assert_eq!(intents.len(), 1, "{intents:?}");
    let (status, context) = &intents[0];
    assert_eq!(status, "resting");
    assert_eq!(
        (&context["bid"], &context["ask"]),
        (&0.7.into(), &0.75.into())
    );
    assert_eq!(h.resting(), [(0.70, 7.14)]);
    assert!(h.positions().is_empty());

    // After a restart the bid still stands, and a print below it fills it
    // at its own price, with no fee.
    h.tape(vec![serde_json::json!({
        "side": "SELL", "token_id": "tok", "condition_id": "0xc",
        "price": 0.69, "size": 50.0,
        "timestamp": chrono::Utc::now().timestamp() + 60,
    })])
    .await;
    h.run(follow(&[W1], "rest_mins = 60"), 2).await;
    assert_eq!(h.intents().len(), 1);
    assert!(h.resting().is_empty());
    let positions = h.positions();
    assert_eq!(positions.len(), 1);
    assert!(
        (positions[0].cost - 7.14 * 0.70).abs() < 1e-9,
        "{positions:?}"
    );
    assert_eq!(positions[0].event_slug, "the-event");
}

#[tokio::test]
async fn a_resting_bid_takes_an_ask_at_or_below_the_wallets_price() {
    let h = Harness::start(30).await;
    // The wallet paid 0.76; 0.75 is offered, so the bid fills there at once.
    h.wallet_trades(W1, vec![buy(2, 0.76, 1000.0)]).await;
    h.run(follow(&[W1], "rest_mins = 60"), 2).await;
    let intents = h.intents();
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert_eq!(intents[0].0, "filled");
    assert!(h.resting().is_empty());
    // $5 at the 0.76 bid → 6.57 shares, bought at 0.75 plus the taker fee.
    let cost = 6.57 * 0.75 * (1.0 + 0.05 * 0.25);
    assert!((h.positions()[0].cost - cost).abs() < 1e-9);
}

#[tokio::test]
async fn a_resting_bid_is_withdrawn_after_rest_mins() {
    let h = Harness::start(30).await;
    // The buy is seen on the first poll only.
    h.wallet_trades_once(W1, vec![buy(2, 0.70, 1000.0)]).await;
    h.wallet_trades(W1, vec![]).await;
    h.run(follow(&[W1], "rest_mins = 60"), 2).await;
    assert_eq!(h.resting().len(), 1);

    // An hour on, the bid is no longer asked for.
    let placed = (chrono::Utc::now() - chrono::Duration::minutes(61)).to_rfc3339();
    ledger::open(&h.paths.db)
        .unwrap()
        .execute("UPDATE resting SET ts = ?1", [placed])
        .unwrap();
    h.run(follow(&[W1], "rest_mins = 60"), 1).await;
    assert!(h.resting().is_empty());
    assert!(h.positions().is_empty());
    assert!(h.logged("no longer quoted"));
}

#[tokio::test]
async fn with_copy_exits_the_position_is_sold_at_the_bid_when_the_wallet_sells() {
    let h = Harness::start(30).await;
    h.wallet_trades_once(W1, vec![buy(5, 0.75, 400.0)]).await;
    // Then the wallet sells $296 of it.
    h.wallet_trades(W1, vec![sell(1, 0.74, 400.0), buy(5, 0.75, 400.0)])
        .await;
    h.run(follow(&[W1], "copy_exits = true"), 3).await;

    // One buy, one sale of the whole 6.66 shares at the 0.74 bid: later
    // ticks see the same sale and have nothing left to sell.
    let intents = h.intents();
    assert_eq!(intents.len(), 2, "{intents:?}");
    assert_eq!(
        (intents[0].0.as_str(), intents[1].0.as_str()),
        ("filled", "filled")
    );
    let ctx = &intents[1].1;
    assert_eq!((&ctx["wallet"], &ctx["bid"]), (&W1.into(), &0.74.into()));
    assert_eq!(ctx["wallet_sold_usd"], 296.0);
    assert_eq!(h.held(), 0.0);
    assert!(h.logged("SELL 6.66 @ 0.740"));

    // Sold out, the outcome is not entered again after a restart.
    h.run(follow(&[W1], "copy_exits = true"), 1).await;
    assert_eq!(h.intents().len(), 2);
}

#[tokio::test]
async fn a_small_sale_or_a_book_without_copy_exits_holds_on() {
    // $148 sold is under the $200 that counts.
    let h = Harness::start(30).await;
    h.wallet_trades(W1, vec![sell(1, 0.74, 200.0), buy(5, 0.75, 400.0)])
        .await;
    h.run(follow(&[W1], "copy_exits = true"), 2).await;
    assert_eq!(h.intents().len(), 1);
    assert_eq!(h.held(), 6.66);

    // A large sale, but the book holds to resolution.
    let h = Harness::start(30).await;
    h.wallet_trades(W1, vec![sell(1, 0.74, 400.0), buy(5, 0.75, 400.0)])
        .await;
    h.run(follow(&[W1], ""), 2).await;
    assert_eq!(h.intents().len(), 1);
    assert_eq!(h.held(), 6.66);
}

#[tokio::test]
async fn an_outcome_the_wallet_is_already_selling_is_not_entered() {
    let h = Harness::start(30).await;
    // Bought and sold again before the book first saw either.
    h.wallet_trades(W1, vec![sell(1, 0.74, 400.0), buy(5, 0.75, 400.0)])
        .await;
    h.run(follow(&[W1], "copy_exits = true"), 2).await;
    assert!(h.intents().is_empty());
}

#[tokio::test]
async fn a_resting_bid_is_withdrawn_when_the_wallet_sells() {
    let h = Harness::start(30).await;
    h.wallet_trades_once(W1, vec![buy(5, 0.70, 1000.0)]).await;
    h.wallet_trades(W1, vec![sell(1, 0.74, 400.0), buy(5, 0.70, 1000.0)])
        .await;
    h.run(follow(&[W1], "rest_mins = 60\ncopy_exits = true"), 1)
        .await;
    assert_eq!(h.resting().len(), 1);
    h.run(follow(&[W1], "rest_mins = 60\ncopy_exits = true"), 1)
        .await;
    assert!(h.resting().is_empty());
    assert!(h.positions().is_empty());
}

#[tokio::test]
async fn an_ask_that_has_left_the_price_band_is_not_taken() {
    // The wallet paid 0.90; the ask has since fallen to 0.75, below a band
    // that starts at 0.80.
    let h = Harness::start(30).await;
    h.wallet_trades(W1, vec![buy(2, 0.90, 400.0)]).await;
    h.run(follow(&[W1], "min_price = 0.80"), 2).await;
    assert!(h.intents().is_empty());

    // The wallet paid 0.72; the ask of 0.75 is above a band that ends at 0.74.
    let h = Harness::start(30).await;
    h.wallet_trades(W1, vec![buy(2, 0.72, 400.0)]).await;
    h.run(follow(&[W1], "max_price = 0.74"), 2).await;
    assert!(h.intents().is_empty());
}

#[tokio::test]
async fn the_horizon_rule_skips_markets_that_end_too_soon() {
    for (days_to_end, entered) in [(1, 0), (10, 1)] {
        let h = Harness::start(days_to_end).await;
        h.wallet_trades(W1, vec![buy(2, 0.75, 400.0)]).await;
        h.run(follow(&[W1], "min_days_to_end = 3"), 1).await;
        assert_eq!(h.intents().len(), entered, "{days_to_end} days to end");
    }
}

#[tokio::test]
async fn wallets_are_polled_in_rotation() {
    let h = Harness::start(30).await;
    for w in [W1, W2, W3] {
        h.wallet_trades(w, Vec::new()).await;
    }
    h.run(follow(&[W1, W2, W3], "wallets_per_tick = 2"), 2)
        .await;

    // Tick 1: W1, W2. Tick 2: W3, W1.
    assert_eq!(h.polls_of(W1).await, 2);
    assert_eq!(h.polls_of(W2).await, 1);
    assert_eq!(h.polls_of(W3).await, 1);
}

#[tokio::test]
async fn one_unreachable_wallet_does_not_hide_the_others() {
    let h = Harness::start(30).await;
    // W1 has no mock: its lookup is a 404.
    h.wallet_trades(W2, vec![buy(2, 0.75, 400.0)]).await;
    h.run(follow(&[W1, W2], ""), 1).await;
    assert_eq!(h.intents().len(), 1);
    assert!(!h.logged("evaluation failed"));

    // Every lookup failing is an evaluation failure the operator sees.
    let h = Harness::start(30).await;
    h.run(follow(&[W1, W2], ""), 1).await;
    assert!(h.logged("book: evaluation failed: all 2 wallet lookups failed"));
}
