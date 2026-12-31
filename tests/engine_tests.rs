use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use poly::client::PolyClient;
use poly::engine::registry::{EngineConfig, Instance};
use poly::engine::risk::RiskConfig;
use poly::engine::strategy::{BoxFuture, Intent, Strategy, TickContext};
use poly::engine::{self, ledger, EnginePaths, Mode};
use poly::types::{OrderType, Side};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── helpers ───────────────────────────────────────────────────────────────────

/// Emits one scripted batch of intents per tick; an `Err` batch fails that
/// evaluation.
struct Scripted {
    ticks: VecDeque<Result<Vec<Intent>, String>>,
    evaluations: Arc<AtomicUsize>,
    /// Run on the first evaluation — stands in for a front end acting while
    /// the engine runs.
    on_first: Option<Box<dyn FnOnce() + Send>>,
    /// Quotes its quotes in one market as a pair.
    pairs: bool,
    /// What it asks the guard to watch.
    watches: Vec<poly::engine::guard::Watch>,
}

impl Scripted {
    fn new(ticks: Vec<Result<Vec<Intent>, String>>) -> Self {
        Self {
            ticks: ticks.into(),
            evaluations: Arc::new(AtomicUsize::new(0)),
            on_first: None,
            pairs: false,
            watches: Vec::new(),
        }
    }

    fn in_pairs(self) -> Self {
        Self {
            pairs: true,
            ..self
        }
    }
}

impl Strategy for Scripted {
    fn evaluate<'a>(
        &'a mut self,
        _ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>> {
        Box::pin(async move {
            self.evaluations.fetch_add(1, Ordering::SeqCst);
            if let Some(f) = self.on_first.take() {
                f();
            }
            self.ticks.pop_front().unwrap_or_else(|| Ok(Vec::new()))
        })
    }

    fn quotes_in_pairs(&self) -> bool {
        self.pairs
    }

    fn watches(&self) -> Vec<poly::engine::guard::Watch> {
        self.watches.clone()
    }
}

fn intent(token: &str, outcome: &str, side: Side, size: f64, price: f64) -> Intent {
    Intent {
        token_id: token.into(),
        condition_id: "0xc".into(),
        event_slug: "ev".into(),
        outcome: outcome.into(),
        side,
        limit_price: price,
        size,
        order_type: OrderType::Fok,
        label: format!("{outcome} {side}"),
        context: serde_json::json!({ "why": "test" }),
    }
}

fn instance(id: &str, risk: RiskConfig, strategy: Scripted) -> Instance {
    Instance {
        id: id.into(),
        kind: "scripted".into(),
        risk,
        strategy: Box::new(strategy),
    }
}

/// Limits wide enough that only the book decides.
fn loose() -> RiskConfig {
    RiskConfig {
        per_order_usd: 1_000.0,
        max_total_exposure_usd: 10_000.0,
        max_market_exposure_usd: 10_000.0,
        max_event_exposure_usd: 10_000.0,
        ..Default::default()
    }
}

fn cfg() -> EngineConfig {
    EngineConfig {
        tick_secs: 0,
        settle_secs: 0,
        max_total_exposure_usd: 100_000.0,
        market_ws_url: None,
        host: None,
        ping_url: None,
    }
}

struct Harness {
    server: MockServer,
    _dir: tempfile::TempDir,
    paths: EnginePaths,
    log: Mutex<Vec<String>>,
}

impl Harness {
    /// An exchange whose every token has the fixture book (asks 150 @ 0.75,
    /// 300 @ 0.76; best bid 100 @ 0.74), a 5% taker fee, and — when
    /// `resolution` is set — a market resolved to that outcome.
    async fn start(resolution: Option<&str>) -> Self {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/book"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                std::fs::read_to_string("tests/fixtures/order_book.json").unwrap(),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(query_param("closed", "false"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"[{"conditionId":"0xc","feesEnabled":true,"feeSchedule":{"rate":0.05,"exponent":1}}]"#,
            ))
            .mount(&server)
            .await;
        let closed = match resolution {
            Some(winner) => {
                let prices = if winner == "Yes" {
                    r#"[\"1\",\"0\"]"#
                } else {
                    r#"[\"0\",\"1\"]"#
                };
                format!(
                    r#"[{{"conditionId":"0xc","question":"Q?","outcomes":"[\"Yes\",\"No\"]","outcomePrices":"{prices}"}}]"#
                )
            }
            None => "[]".to_string(),
        };
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(query_param("closed", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_string(closed))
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

    async fn run(&self, instances: Vec<Instance>, ticks: u64) -> Result<(), String> {
        self.run_with(cfg(), instances, ticks).await
    }

    async fn run_with(
        &self,
        cfg: EngineConfig,
        instances: Vec<Instance>,
        ticks: u64,
    ) -> Result<(), String> {
        let uri = self.server.uri();
        // Credentials for a throwaway key: live orders can be signed, and a
        // paper run that tried to place one would reach the mock exchange.
        let client = PolyClient::new_test_with_auth(
            &uri,
            &uri,
            &uri,
            "0x4c0883a69102937d6231471b5dbb6204fe512961708279e36e9a7e9b1b5a2d4e",
            poly::auth::ClobAuth::new(
                "test-key-uuid".into(),
                "c3VwZXJzZWNyZXRfMzJieXRlc19mb3JfdGVzdGluZyE=".into(),
                "test-passphrase".into(),
            ),
        );
        // Its cash is unreadable until a test says what the wallet holds.
        let client = Arc::new(client.with_rpc(&format!("{uri}/rpc")));
        let log = |line: &str| self.log.lock().unwrap().push(line.to_string());
        engine::run(client, cfg, instances, &self.paths, Some(ticks), &log).await
    }

    fn positions(&self, id: &str) -> Vec<ledger::Position> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::positions(&conn, id, Mode::Paper).unwrap()
    }

    fn live_positions(&self, id: &str) -> Vec<ledger::Position> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::positions(&conn, id, Mode::Live).unwrap()
    }

    /// The exchange accepts (or refuses) every order with `response`.
    async fn exchange_answers(&self, status: u16, response: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path("/order"))
            .respond_with(ResponseTemplate::new(status).set_body_json(response))
            .mount(&self.server)
            .await;
    }

    /// What the exchange reports for order `0xlive`.
    async fn order_reports(&self, status: &str, matched: f64) {
        Mock::given(method("GET"))
            .and(path("/data/order/0xlive"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": status,
                "size_matched": matched.to_string(),
                "original_size": "6",
            })))
            .mount(&self.server)
            .await;
    }

    /// What the wallet holds: for the next `first_n` reads, or from then on.
    async fn cash(&self, usd: f64, first_n: Option<u64>) {
        let mock = Mock::given(method("POST")).and(path("/rpc")).respond_with(
            move |req: &wiremock::Request| {
                let id = req.body_json::<serde_json::Value>().unwrap()["id"].clone();
                let raw = format!("0x{:064x}", (usd * 1e6).round() as u64);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "jsonrpc": "2.0", "id": id, "result": raw,
                }))
            },
        );
        match first_n {
            Some(n) => mock.up_to_n_times(n).with_priority(1),
            None => mock,
        }
        .mount(&self.server)
        .await;
    }

    async fn orders_sent(&self) -> usize {
        let reqs = self.server.received_requests().await.unwrap();
        reqs.iter().filter(|r| r.url.path() == "/order").count()
    }

    fn intents(&self, id: &str) -> Vec<(String, Option<String>)> {
        let conn = ledger::open(&self.paths.db).unwrap();
        let mut stmt = conn
            .prepare("SELECT status, reason FROM intents WHERE strategy = ?1 ORDER BY id")
            .unwrap();
        let rows = stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    }

    fn logged(&self, needle: &str) -> bool {
        self.log.lock().unwrap().iter().any(|l| l.contains(needle))
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

// ── fills ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_buy_fills_at_the_ask_and_pays_the_taker_fee() {
    let h = Harness::start(None).await;
    let s = Scripted::new(vec![Ok(vec![intent("yes", "Yes", Side::Buy, 6.0, 0.75)])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.intents("a"), vec![("filled".to_string(), None)]);
    let positions = h.positions("a");
    assert_eq!(positions.len(), 1);
    // 6 × 0.75 + 6 × 0.05 × 0.75 × 0.25
    assert!(close(positions[0].cost, 4.5 + 0.05625), "{positions:?}");
    assert!(close(positions[0].exposure, positions[0].cost));
    assert_eq!(positions[0].pnl, None);
    assert!(h.logged("a: paper BUY 6.00 @ 0.750"));
}

#[tokio::test]
async fn risk_rejections_are_recorded_with_their_reason() {
    let h = Harness::start(None).await;
    // $7.50 against the default $5 per-order cap.
    let s = Scripted::new(vec![Ok(vec![intent("yes", "Yes", Side::Buy, 10.0, 0.75)])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let intents = h.intents("a");
    assert_eq!(intents[0].0, "rejected");
    assert!(intents[0].1.as_deref().unwrap().contains("per-order cap"));
    assert!(h.positions("a").is_empty());
}

#[tokio::test]
async fn exposure_caps_count_what_is_already_held() {
    let h = Harness::start(None).await;
    // Default market cap is $10: two $4.56 buys fit, the third does not.
    let buy = || intent("yes", "Yes", Side::Buy, 6.0, 0.75);
    let s = Scripted::new(vec![Ok(vec![buy(), buy(), buy()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let statuses: Vec<String> = h.intents("a").into_iter().map(|(s, _)| s).collect();
    assert_eq!(statuses, ["filled", "filled", "rejected"]);
    assert!(h.intents("a")[2]
        .1
        .as_deref()
        .unwrap()
        .contains("market exposure"));
}

#[tokio::test]
async fn a_short_book_leaves_fok_unfilled_and_fills_ioc_in_part() {
    let h = Harness::start(None).await;
    let mut ioc = intent("yes", "Yes", Side::Buy, 200.0, 0.75);
    ioc.order_type = OrderType::Ioc;
    let s = Scripted::new(vec![Ok(vec![
        intent("yes", "Yes", Side::Buy, 200.0, 0.75),
        ioc,
    ])]);
    h.run(vec![instance("a", loose(), s)], 1).await.unwrap();

    let intents = h.intents("a");
    assert_eq!(intents[0].0, "unfilled");
    assert!(intents[0].1.as_deref().unwrap().contains("150.00 of 200"));
    assert_eq!(intents[1].0, "partial");
    assert!(close(
        h.positions("a")[0].cost,
        150.0 * 0.75 * (1.0 + 0.05 * 0.25)
    ));
}

#[tokio::test]
async fn oversized_sells_and_undersized_orders_are_refused() {
    let h = Harness::start(None).await;
    let s = Scripted::new(vec![Ok(vec![
        intent("yes", "Yes", Side::Sell, 6.0, 0.74),
        intent("yes", "Yes", Side::Buy, 4.0, 0.75),
    ])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let reasons: Vec<String> = h
        .intents("a")
        .into_iter()
        .map(|(status, reason)| format!("{status}: {}", reason.unwrap()))
        .collect();
    assert!(reasons[0].starts_with("rejected: sell of 6 exceeds the 0 shares held"));
    assert!(reasons[1].starts_with("rejected: size 4 is below the 5-share minimum"));
}

// ── resting orders ────────────────────────────────────────────────────────────

/// A GTC order: a quote that rests.
fn quote(token: &str, side: Side, size: f64, price: f64) -> Intent {
    let mut q = intent(
        token,
        if token == "no" { "No" } else { "Yes" },
        side,
        size,
        price,
    );
    q.order_type = OrderType::Gtc;
    q
}

/// A bid for 6 Yes at 0.70, under the fixture's 0.75 ask.
fn bid() -> Intent {
    quote("yes", Side::Buy, 6.0, 0.70)
}

/// A trade print a few seconds from now, so it is after any order placed
/// in the test.
fn print(token: &str, price: f64, size: f64) -> serde_json::Value {
    serde_json::json!({
        "side": "SELL",
        "token_id": token,
        "condition_id": "0xc",
        "price": price,
        "size": size,
        "timestamp": chrono::Utc::now().timestamp() + 10,
    })
}

impl Harness {
    /// What the market's trade tape shows.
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

    fn resting(&self, id: &str) -> Vec<ledger::RestingOrder> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::open_resting(&conn, id, Mode::Paper).unwrap()
    }
}

#[tokio::test]
async fn a_quote_under_the_ask_rests_and_its_cash_is_spoken_for() {
    let h = Harness::start(None).await;
    let s = Scripted::new(vec![Ok(vec![bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.intents("a"), vec![("resting".to_string(), None)]);
    assert!(h.positions("a").is_empty(), "nothing has traded");
    let open = h.resting("a");
    assert_eq!(open.len(), 1);
    assert_eq!(
        (open[0].price, open[0].size, open[0].filled),
        (0.70, 6.0, 0.0)
    );
    assert!(h.logged("a: paper resting BUY 6.00 @ 0.700"));

    let reports = engine::report(&h.paths, &[], chrono::Utc::now()).unwrap();
    assert_eq!(reports[0].resting, 1);
    assert!(close(reports[0].committed, 4.2));
}

#[tokio::test]
async fn a_quote_stays_while_it_is_repeated_and_goes_when_it_is_not() {
    let h = Harness::start(None).await;
    // Quoted for three ticks, then not.
    let s = Scripted::new(vec![
        Ok(vec![bid()]),
        Ok(vec![bid()]),
        Ok(vec![bid()]),
        Ok(Vec::new()),
    ]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 3)
        .await
        .unwrap();
    assert_eq!(h.intents("a").len(), 1, "one order, not one per tick");
    assert_eq!(h.resting("a").len(), 1);

    let s = Scripted::new(vec![Ok(Vec::new())]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();
    assert_eq!(
        h.intents("a"),
        vec![(
            "cancelled".to_string(),
            Some("no longer quoted".to_string())
        )]
    );
    assert!(h.resting("a").is_empty());
}

#[tokio::test]
async fn a_changed_price_replaces_the_quote() {
    let h = Harness::start(None).await;
    let s = Scripted::new(vec![
        Ok(vec![bid()]),
        Ok(vec![quote("yes", Side::Buy, 6.0, 0.71)]),
    ]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    let statuses: Vec<String> = h.intents("a").into_iter().map(|(s, _)| s).collect();
    assert_eq!(statuses, ["cancelled", "resting"]);
    let open = h.resting("a");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].price, 0.71);
}

#[tokio::test]
async fn a_failed_evaluation_leaves_the_quotes_alone() {
    let h = Harness::start(None).await;
    let s = Scripted::new(vec![Ok(vec![bid()]), Err("feed is down".into())]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();
    assert_eq!(h.resting("a").len(), 1);
}

#[tokio::test]
async fn a_print_through_the_quote_fills_it_at_its_price_without_a_fee() {
    let h = Harness::start(None).await;
    // 10 shares trade at 0.69, under the 0.70 bid.
    h.tape(vec![print("yes", 0.69, 10.0)]).await;
    let s = Scripted::new(vec![Ok(vec![bid()]), Err("pause".into())]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    assert_eq!(h.intents("a"), vec![("filled".to_string(), None)]);
    assert!(h.resting("a").is_empty());
    let positions = h.positions("a");
    assert!(close(positions[0].cost, 6.0 * 0.70), "{positions:?}");
    assert!(h.logged("a: resting BUY filled 6.00 @ 0.700"));
}

#[tokio::test]
async fn a_small_print_fills_part_and_a_cancel_leaves_the_intent_partial() {
    let h = Harness::start(None).await;
    // 4 shares through the bid, on the other outcome: No at 0.31 is Yes at 0.69.
    h.tape(vec![print("no", 0.31, 4.0)]).await;
    let s = Scripted::new(vec![Ok(vec![bid()]), Ok(vec![bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    // Still the one order: the same quote matches it, part-filled or not.
    assert_eq!(h.intents("a"), vec![("resting".to_string(), None)]);
    let open = h.resting("a");
    assert_eq!((open.len(), open[0].filled), (1, 4.0));
    assert!(close(h.positions("a")[0].cost, 4.0 * 0.70));

    // The print is not applied twice, and dropping the quote closes it.
    let s = Scripted::new(vec![Ok(Vec::new())]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();
    assert_eq!(h.intents("a")[0].0, "partial");
    assert!(close(h.positions("a")[0].cost, 4.0 * 0.70));
}

#[tokio::test]
async fn a_print_at_the_quotes_price_does_not_fill_it() {
    let h = Harness::start(None).await;
    h.tape(vec![print("yes", 0.70, 100.0)]).await;
    let s = Scripted::new(vec![Ok(vec![bid()]), Ok(vec![bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();
    assert_eq!(h.resting("a")[0].filled, 0.0);
    assert!(h.positions("a").is_empty());
}

#[tokio::test]
async fn a_quote_that_crosses_takes_the_book_and_rests_the_remainder() {
    let h = Harness::start(None).await;
    // 200 at 0.75 against 150 offered there.
    let s = Scripted::new(vec![Ok(vec![quote("yes", Side::Buy, 200.0, 0.75)])]);
    h.run(vec![instance("a", loose(), s)], 1).await.unwrap();

    assert_eq!(h.intents("a")[0].0, "resting");
    let open = h.resting("a");
    assert_eq!((open[0].size, open[0].filled), (200.0, 150.0));
    // The part taken pays the taker fee.
    assert!(close(
        h.positions("a")[0].cost,
        150.0 * 0.75 * (1.0 + 0.05 * 0.25)
    ));
}

#[tokio::test]
async fn switching_a_strategy_off_cancels_its_quotes() {
    let h = Harness::start(None).await;
    let s = Scripted::new(vec![Ok(vec![bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();
    engine::set_mode(&h.paths.state, "a", Mode::Off).unwrap();
    let s = Scripted::new(vec![Ok(vec![bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(
        h.intents("a"),
        vec![(
            "cancelled".to_string(),
            Some("strategy left this mode".to_string())
        )]
    );
    assert!(h.resting("a").is_empty());
}

#[tokio::test]
async fn a_resolved_market_cancels_the_quotes_resting_in_it() {
    let h = Harness::start(Some("No")).await;
    let s = Scripted::new(vec![Ok(vec![bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(
        h.intents("a"),
        vec![("cancelled".to_string(), Some("market resolved".to_string()))]
    );
}

#[tokio::test]
async fn resting_buys_count_against_the_exposure_caps() {
    let h = Harness::start(None).await;
    // $4.20 + $4.14 fit the default $10 market cap; $4.08 more does not.
    let s = Scripted::new(vec![Ok(vec![
        bid(),
        quote("yes", Side::Buy, 6.0, 0.69),
        quote("yes", Side::Buy, 6.0, 0.68),
    ])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let intents = h.intents("a");
    assert_eq!(intents[0].0, "resting");
    assert_eq!(intents[1].0, "resting");
    assert_eq!(intents[2].0, "rejected");
    assert!(intents[2].1.as_deref().unwrap().contains("market exposure"));
}

#[tokio::test]
async fn resting_sells_cannot_promise_more_than_is_held() {
    let h = Harness::start(None).await;
    // Buy 12, then offer 8 and 8 above the bid: only 4 are left for the second.
    let s = Scripted::new(vec![
        Ok(vec![intent("yes", "Yes", Side::Buy, 12.0, 0.75)]),
        Ok(vec![
            quote("yes", Side::Sell, 8.0, 0.80),
            quote("yes", Side::Sell, 8.0, 0.81),
        ]),
    ]);
    h.run(vec![instance("a", loose(), s)], 2).await.unwrap();

    let intents = h.intents("a");
    assert_eq!(intents[1].0, "resting");
    assert_eq!(intents[2].0, "rejected");
    assert!(intents[2]
        .1
        .as_deref()
        .unwrap()
        .contains("sell of 8 exceeds the 4 shares held"));
}

// ── settlement ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn settlement_pays_the_winning_leg_and_zeroes_the_loser() {
    let h = Harness::start(Some("No")).await;
    let s = Scripted::new(vec![Ok(vec![
        intent("yes", "Yes", Side::Buy, 6.0, 0.75),
        intent("no", "No", Side::Buy, 6.0, 0.75),
    ])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let positions = h.positions("a");
    let pnl = |token: &str| {
        positions
            .iter()
            .find(|p| p.token_id == token)
            .unwrap()
            .pnl
            .unwrap()
    };
    let cost = 4.5 + 0.05625;
    assert!(close(pnl("yes"), -cost), "{positions:?}");
    assert!(close(pnl("no"), 6.0 - cost));
    assert!(positions.iter().all(|p| p.exposure == 0.0));
    assert!(h.logged("settled 2 fill(s): Q? → No"));
}

#[tokio::test]
async fn a_round_trip_books_the_price_difference_whatever_the_outcome() {
    for winner in ["Yes", "No"] {
        let h = Harness::start(Some(winner)).await;
        let s = Scripted::new(vec![Ok(vec![
            intent("yes", "Yes", Side::Buy, 6.0, 0.75),
            intent("yes", "Yes", Side::Sell, 6.0, 0.74),
        ])]);
        h.run(vec![instance("a", RiskConfig::default(), s)], 1)
            .await
            .unwrap();

        let positions = h.positions("a");
        assert_eq!(positions.len(), 1);
        // Bought at 0.75, sold at 0.74, a taker fee each way.
        let fees = 6.0 * 0.05 * (0.75 * 0.25 + 0.74 * 0.26);
        assert!(
            close(positions[0].pnl.unwrap(), 6.0 * (0.74 - 0.75) - fees),
            "{winner}: {positions:?}"
        );
    }
}

// ── the runner ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_mode_change_takes_effect_on_the_next_tick() {
    let h = Harness::start(None).await;
    let mut s = Scripted::new(Vec::new());
    let evaluations = s.evaluations.clone();
    let state = h.paths.state.clone();
    s.on_first = Some(Box::new(move || {
        engine::set_mode(&state, "a", Mode::Off).unwrap()
    }));
    h.run(vec![instance("a", RiskConfig::default(), s)], 3)
        .await
        .unwrap();

    assert_eq!(evaluations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_strategy_that_is_off_is_never_evaluated() {
    let h = Harness::start(None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Off).unwrap();
    let s = Scripted::new(vec![Ok(vec![intent("yes", "Yes", Side::Buy, 6.0, 0.75)])]);
    let evaluations = s.evaluations.clone();
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    assert_eq!(evaluations.load(Ordering::SeqCst), 0);
    assert!(h.intents("a").is_empty());
}

#[tokio::test]
async fn a_second_engine_refuses_to_start() {
    let h = Harness::start(None).await;
    let _running = engine::claim(&h.paths.lock).unwrap();
    let s = Scripted::new(vec![Ok(vec![intent("yes", "Yes", Side::Buy, 6.0, 0.75)])]);
    let evaluations = s.evaluations.clone();
    let err = h
        .run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap_err();

    assert_eq!(err, "the engine is already running");
    assert_eq!(evaluations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn one_failing_strategy_does_not_stop_the_others() {
    let h = Harness::start(None).await;
    let broken = Scripted::new(vec![Err("feed is down".into())]);
    let healthy = Scripted::new(vec![Ok(vec![intent("yes", "Yes", Side::Buy, 6.0, 0.75)])]);
    h.run(
        vec![
            instance("broken", RiskConfig::default(), broken),
            instance("healthy", RiskConfig::default(), healthy),
        ],
        1,
    )
    .await
    .unwrap();

    assert!(h.logged("broken: evaluation failed: feed is down"));
    assert_eq!(h.positions("healthy").len(), 1);
}

#[tokio::test]
async fn strategies_keep_separate_books_under_one_engine_cap() {
    let h = Harness::start(None).await;
    let buy = || Ok(vec![intent("yes", "Yes", Side::Buy, 6.0, 0.75)]);
    let uri = h.server.uri();
    let client = Arc::new(PolyClient::new_test(&uri, &uri, &uri));
    // Room for one $4.56 position engine-wide.
    let tight = EngineConfig {
        max_total_exposure_usd: 6.0,
        ..cfg()
    };
    engine::run(
        client,
        tight,
        vec![
            instance("a", RiskConfig::default(), Scripted::new(vec![buy()])),
            instance("b", RiskConfig::default(), Scripted::new(vec![buy()])),
        ],
        &h.paths,
        Some(1),
        &|_| {},
    )
    .await
    .unwrap();

    assert_eq!(h.positions("a").len(), 1);
    assert!(h.positions("b").is_empty());
    assert!(h.intents("b")[0]
        .1
        .as_deref()
        .unwrap()
        .contains("engine exposure"));
}

// ── live trading ──────────────────────────────────────────────────────────────

const TOKEN: &str = "71321045679252212594626385532706912750332728571942914218458193776864606742198";

fn live_buy() -> Intent {
    intent(TOKEN, "Yes", Side::Buy, 6.0, 0.75)
}

#[tokio::test]
async fn a_paper_strategy_never_reaches_the_exchange() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    let s = Scripted::new(vec![Ok(vec![live_buy()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.orders_sent().await, 0);
    assert_eq!(h.positions("a").len(), 1);
    assert!(h.live_positions("a").is_empty());
}

#[tokio::test]
async fn a_live_strategy_places_the_order_and_books_the_matched_fill() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    h.order_reports("MATCHED", 6.0).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let s = Scripted::new(vec![Ok(vec![live_buy()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.orders_sent().await, 1);
    assert_eq!(h.intents("a"), vec![("filled".to_string(), None)]);
    // Booked at the limit, with the schedule's fee at that price.
    let live = h.live_positions("a");
    assert!(close(live[0].cost, 4.5 + 0.05625), "{live:?}");
    assert!(h.positions("a").is_empty(), "nothing on the paper books");
    assert!(h.logged("a: live BUY 6.00 @ 0.750"));
    assert_eq!(
        engine::load_modes(&h.paths.state).get("a"),
        Some(&Mode::Live)
    );
}

#[tokio::test]
async fn an_order_the_exchange_refuses_is_a_rejection_and_stays_live() {
    let h = Harness::start(None).await;
    h.exchange_answers(400, serde_json::json!({ "error": "not enough balance" }))
        .await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let s = Scripted::new(vec![Ok(vec![live_buy()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let intents = h.intents("a");
    assert_eq!(intents[0].0, "rejected");
    assert!(intents[0]
        .1
        .as_deref()
        .unwrap()
        .contains("not enough balance"));
    assert!(h.live_positions("a").is_empty());
    assert_eq!(
        engine::load_modes(&h.paths.state).get("a"),
        Some(&Mode::Live)
    );
}

#[tokio::test]
async fn an_unmatched_fok_order_is_unfilled() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    h.order_reports("CANCELED", 0.0).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let s = Scripted::new(vec![Ok(vec![live_buy()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.intents("a")[0].0, "unfilled");
    assert!(h.live_positions("a").is_empty());
}

#[tokio::test]
async fn an_order_of_unknown_fate_takes_the_strategy_off_live_without_a_retry() {
    let h = Harness::start(None).await;
    // Accepted, but without an order id: it may be on the exchange.
    h.exchange_answers(200, serde_json::json!({ "success": true }))
        .await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    // Two orders this tick and one the next: only the first may be sent.
    let s = Scripted::new(vec![Ok(vec![live_buy(), live_buy()]), Ok(vec![live_buy()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    assert_eq!(h.orders_sent().await, 1);
    assert_eq!(
        engine::load_modes(&h.paths.state).get("a"),
        Some(&Mode::Paper)
    );
    assert!(h.logged("a: taken off live trading"));
    let intents = h.intents("a");
    assert_eq!(intents[0].0, "unknown");
    assert!(intents[0]
        .1
        .as_deref()
        .unwrap()
        .contains("may have been placed"));
    // The next tick trades on paper.
    assert_eq!(intents[1].0, "filled");
    assert!(h.live_positions("a").is_empty());
    assert_eq!(h.positions("a").len(), 1);
}

#[tokio::test]
async fn stop_live_takes_only_live_strategies_to_paper() {
    let h = Harness::start(None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    engine::set_mode(&h.paths.state, "b", Mode::Off).unwrap();
    engine::set_mode(&h.paths.state, "c", Mode::Live).unwrap();

    assert_eq!(engine::stop_live(&h.paths.state).unwrap(), ["a", "c"]);
    let modes = engine::load_modes(&h.paths.state);
    assert_eq!(modes.get("a"), Some(&Mode::Paper));
    assert_eq!(modes.get("b"), Some(&Mode::Off));
    assert_eq!(modes.get("c"), Some(&Mode::Paper));
    assert!(engine::stop_live(&h.paths.state).unwrap().is_empty());
}

// ── reporting ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn report_covers_configured_and_removed_strategies() {
    let h = Harness::start(Some("Yes")).await;
    let s = Scripted::new(vec![Ok(vec![
        intent("yes", "Yes", Side::Buy, 6.0, 0.75),
        intent("yes", "Yes", Side::Buy, 10.0, 0.75),
    ])]);
    h.run(vec![instance("old", RiskConfig::default(), s)], 1)
        .await
        .unwrap();
    engine::set_mode(&h.paths.state, "new", Mode::Off).unwrap();

    let configured = vec![instance("new", loose(), Scripted::new(Vec::new()))];
    let reports = engine::report(&h.paths, &configured, chrono::Utc::now()).unwrap();
    assert_eq!(reports.len(), 2);

    assert_eq!(reports[0].id, "new");
    assert_eq!(reports[0].mode, Mode::Off);
    assert_eq!(reports[0].stats.resolved, 0);

    let old = &reports[1];
    assert_eq!((old.id.as_str(), old.kind.as_deref()), ("old", None));
    assert_eq!(old.mode, Mode::Paper);
    assert_eq!(old.intents.get("filled"), Some(&1));
    assert_eq!(old.intents.get("rejected"), Some(&1));
    assert_eq!((old.stats.resolved, old.stats.wins), (1, 1));
    assert!(close(old.stats.pnl, 6.0 - 4.5 - 0.05625));
    assert!(old.last_intent.is_some());
}

// ── live resting orders ───────────────────────────────────────────────────────

/// A live bid for 6 Yes at 0.70, under the fixture's 0.75 ask.
fn live_bid() -> Intent {
    quote(TOKEN, Side::Buy, 6.0, 0.70)
}

impl Harness {
    /// What the exchange reports for order `0xlive`, ahead of the mocks
    /// mounted with a larger `priority`; for the next `times` reads only.
    async fn order_reads(&self, status: &str, matched: f64, priority: u8, times: Option<u64>) {
        let mock = Mock::given(method("GET"))
            .and(path("/data/order/0xlive"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": status,
                "size_matched": matched.to_string(),
                "original_size": "6",
            })))
            .with_priority(priority);
        match times {
            Some(n) => mock.up_to_n_times(n).mount(&self.server).await,
            None => mock.mount(&self.server).await,
        }
    }

    /// The exchange answers every cancel with `body`.
    async fn cancels_answer(&self, body: serde_json::Value) {
        Mock::given(method("DELETE"))
            .and(path("/order"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }

    async fn requests_to(&self, verb: &str, to: &str) -> Vec<serde_json::Value> {
        let reqs = self.server.received_requests().await.unwrap();
        reqs.iter()
            .filter(|r| r.method.as_str() == verb && r.url.path() == to)
            .map(|r| serde_json::from_slice(&r.body).unwrap_or_default())
            .collect()
    }

    fn live_resting(&self, id: &str) -> Vec<ledger::RestingOrder> {
        let conn = ledger::open(&self.paths.db).unwrap();
        ledger::open_resting(&conn, id, Mode::Live).unwrap()
    }

    /// A live strategy `a` with `live_bid` resting on the exchange as
    /// `0xlive`, nothing of it matched.
    async fn quoting_live() -> Self {
        let h = Self::start(None).await;
        h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
            .await;
        h.order_reads("LIVE", 0.0, 10, None).await;
        engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
        let s = Scripted::new(vec![Ok(vec![live_bid()])]);
        h.run(vec![instance("a", RiskConfig::default(), s)], 1)
            .await
            .unwrap();
        h
    }
}

#[tokio::test]
async fn a_live_quote_rests_on_the_exchange_until_an_hour_from_now() {
    let h = Harness::quoting_live().await;

    let sent = h.requests_to("POST", "/order").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["orderType"], "GTD");
    let expiry: i64 = sent[0]["order"]["expiration"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let hour = chrono::Utc::now().timestamp() + 3600;
    assert!((hour..hour + 120).contains(&expiry), "{expiry}");
    let resting = h.live_resting("a");
    assert_eq!(resting.len(), 1);
    assert_eq!(resting[0].order_id.as_deref(), Some("0xlive"));
    assert_eq!(h.intents("a"), vec![("resting".to_string(), None)]);
    assert!(h.logged("a: live resting BUY 6.00 @ 0.700"));
    assert!(h.resting("a").is_empty(), "nothing on the paper book");
}

#[tokio::test]
async fn what_the_exchange_matched_is_booked_at_the_quotes_price_without_a_fee() {
    let h = Harness::quoting_live().await;
    // A print through the quote fills paper quotes, not live ones.
    h.tape(vec![print(TOKEN, 0.60, 100.0)]).await;
    h.order_reads("LIVE", 2.0, 5, None).await;
    let s = Scripted::new(vec![Ok(vec![live_bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let live = h.live_positions("a");
    assert!(close(live[0].cost, 2.0 * 0.70), "{live:?}");
    assert!(close(h.live_resting("a")[0].filled, 2.0));
    assert_eq!(h.requests_to("POST", "/order").await.len(), 1, "kept");

    // Filled out: the order closes, and its intent reads filled.
    h.order_reads("MATCHED", 6.0, 1, None).await;
    let s = Scripted::new(vec![Ok(vec![])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();
    let live = h.live_positions("a");
    assert!(close(live[0].cost, 6.0 * 0.70), "{live:?}");
    assert_eq!(h.intents("a"), vec![("filled".to_string(), None)]);
    assert!(h.live_resting("a").is_empty());
    assert!(h.requests_to("DELETE", "/order").await.is_empty());
}

#[tokio::test]
async fn a_quote_no_longer_asked_for_is_cancelled_on_the_exchange() {
    let h = Harness::quoting_live().await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    // Live at the tick's first look, cancelled once asked to be.
    h.order_reads("LIVE", 0.0, 1, Some(1)).await;
    h.order_reads("CANCELED", 0.0, 2, None).await;
    let s = Scripted::new(vec![Ok(vec![])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let cancels = h.requests_to("DELETE", "/order").await;
    assert_eq!(cancels, vec![serde_json::json!({ "orderID": "0xlive" })]);
    assert!(h.live_resting("a").is_empty());
    assert_eq!(
        h.intents("a"),
        vec![(
            "cancelled".to_string(),
            Some("no longer quoted".to_string())
        )]
    );
}

#[tokio::test]
async fn leaving_live_trading_cancels_the_quotes_on_the_exchange() {
    let h = Harness::quoting_live().await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    h.order_reads("LIVE", 0.0, 1, Some(1)).await;
    h.order_reads("CANCELED", 0.0, 2, None).await;
    engine::stop_live(&h.paths.state).unwrap();
    let s = Scripted::new(vec![Ok(vec![live_bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.requests_to("DELETE", "/order").await.len(), 1);
    assert!(h.live_resting("a").is_empty());
    assert_eq!(h.resting("a").len(), 1, "the quote now rests on paper");
    assert_eq!(h.requests_to("POST", "/order").await.len(), 1);
}

#[tokio::test]
async fn an_expired_quote_is_closed_and_placed_again() {
    let h = Harness::quoting_live().await;
    h.order_reads("CANCELED", 0.0, 1, Some(1)).await;
    let s = Scripted::new(vec![Ok(vec![live_bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert!(h.logged("a: Yes BUY closed on the exchange"));
    assert_eq!(h.requests_to("POST", "/order").await.len(), 2);
    assert_eq!(h.live_resting("a").len(), 1);
    let intents = h.intents("a");
    assert_eq!(
        intents[0],
        (
            "cancelled".to_string(),
            Some("closed on the exchange".to_string())
        )
    );
    assert_eq!(intents[1].0, "resting");
}

#[tokio::test]
async fn a_quote_past_its_expiry_closes_whatever_its_status_reads() {
    let h = Harness::quoting_live().await;
    let placed = (chrono::Utc::now() - chrono::Duration::minutes(63)).to_rfc3339();
    rusqlite::Connection::open(&h.paths.db)
        .unwrap()
        .execute("UPDATE resting SET ts = ?1", [placed])
        .unwrap();
    h.order_reads("EXPIRED", 0.0, 1, Some(1)).await;
    let s = Scripted::new(vec![Ok(vec![live_bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert!(h.logged("a: Yes BUY expired on the exchange"));
    assert_eq!(
        h.requests_to("POST", "/order").await.len(),
        2,
        "placed again"
    );
}

#[tokio::test]
async fn a_cancel_the_exchange_refuses_leaves_a_live_order_open() {
    let h = Harness::quoting_live().await;
    h.cancels_answer(serde_json::json!({
        "canceled": [],
        "not_canceled": { "0xlive": "matching engine busy" }
    }))
    .await;
    let s = Scripted::new(vec![Ok(vec![])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.live_resting("a").len(), 1);
    assert!(h.logged("could not cancel Yes BUY"));
    assert_eq!(h.intents("a"), vec![("resting".to_string(), None)]);
}

#[tokio::test]
async fn an_order_the_exchange_invalidated_is_closed_at_once() {
    // The exchange voided a resting order on 2026-12-16 (likely as the
    // wallet's cash fell short): its status read INVALID and a cancel
    // found no order.
    let h = Harness::quoting_live().await;
    h.order_reads("INVALID", 0.0, 1, None).await;
    h.cancels_answer(serde_json::json!({
        "canceled": [],
        "not_canceled": { "0xlive": "order can't be found - already canceled or matched" }
    }))
    .await;
    let s = Scripted::new(vec![Ok(vec![])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert!(h.live_resting("a").is_empty());
    assert!(h.logged("a: Yes BUY closed on the exchange"));
    assert!(!h.logged("could not cancel"));
}

#[tokio::test]
async fn a_live_quote_of_unknown_fate_takes_the_strategy_off_live() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "success": true }))
        .await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let mut other = live_bid();
    other.limit_price = 0.69;
    let s = Scripted::new(vec![Ok(vec![live_bid(), other])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.requests_to("POST", "/order").await.len(), 1);
    assert_eq!(
        engine::load_modes(&h.paths.state).get("a"),
        Some(&Mode::Paper)
    );
    assert!(h.logged("a: taken off live trading"));
    assert_eq!(h.intents("a")[0].0, "unknown");
}

#[tokio::test]
async fn a_ledger_from_before_live_quotes_gains_the_order_id_column() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engine.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE resting (
                id INTEGER PRIMARY KEY, intent_id INTEGER NOT NULL, ts TEXT NOT NULL,
                strategy TEXT NOT NULL, mode TEXT NOT NULL, token_id TEXT NOT NULL,
                condition_id TEXT NOT NULL, event_slug TEXT NOT NULL, outcome TEXT NOT NULL,
                side TEXT NOT NULL, price REAL NOT NULL, size REAL NOT NULL,
                filled REAL NOT NULL, label TEXT NOT NULL, tape_ts INTEGER NOT NULL,
                status TEXT NOT NULL, closed_at TEXT);
             INSERT INTO resting VALUES (1, 1, '2026-12-01T00:00:00+00:00', 'a', 'paper', 't',
                '0xc', 'ev', 'Yes', 'BUY', 0.7, 6, 0, 'Yes BUY', 0, 'open', NULL);",
        )
        .unwrap();
    }
    let conn = ledger::open(&db).unwrap();
    let open = ledger::open_resting(&conn, "a", Mode::Paper).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].order_id, None);
    // Opening again finds the column there.
    drop(conn);
    ledger::open(&db).unwrap();
}

#[tokio::test]
async fn a_ledger_from_before_accrual_rates_takes_both_old_and_new_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("engine.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE accruals (
            strategy TEXT NOT NULL, mode TEXT NOT NULL, condition_id TEXT NOT NULL,
            day TEXT NOT NULL, usd REAL NOT NULL, note TEXT NOT NULL,
            PRIMARY KEY (strategy, mode, condition_id, day));",
    )
    .unwrap();
    // The engine of a version before goes on writing while a newer TUI reads.
    let old_engine = || {
        conn.execute(
            "INSERT INTO accruals (strategy, mode, condition_id, day, usd, note)
             VALUES ('a', 'live', '0xc', '2026-12-17', 0.5, 'old')
             ON CONFLICT (strategy, mode, condition_id, day)
             DO UPDATE SET usd = usd + excluded.usd, note = excluded.note",
            [],
        )
        .unwrap()
    };
    old_engine();
    let new = ledger::open(&db).unwrap();
    let now: chrono::DateTime<chrono::Utc> = "2026-12-17T06:00:00Z".parse().unwrap();
    let minute_ago = Some(now - chrono::Duration::minutes(1));
    let accrual = poly::engine::strategy::Accrual {
        condition_id: "0xc".into(),
        usd: 0.001,
        note: "new".into(),
    };
    ledger::record_accruals(&new, "a", Mode::Live, &[accrual], minute_ago, now).unwrap();
    old_engine();

    let row = new.query_row("SELECT usd, note, per_day FROM accruals", [], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    });
    let (usd, note, per_day): (f64, String, f64) = row.unwrap();
    assert!(close(usd, 1.001) && close(per_day, 1.44), "{usd} {per_day}");
    assert_eq!(note, "old");
    // Opening again finds the columns there.
    ledger::open(&db).unwrap();
}

/// Says twice what it is at, and accrues a cent, on every tick.
struct Earner;

impl Strategy for Earner {
    fn evaluate<'a>(
        &'a mut self,
        _ctx: &'a TickContext,
    ) -> BoxFuture<'a, Result<Vec<Intent>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn accruals(&mut self) -> Vec<poly::engine::strategy::Accrual> {
        vec![poly::engine::strategy::Accrual {
            condition_id: "0xc".into(),
            usd: 0.01,
            note: "a share".into(),
        }]
    }

    fn notes(&mut self) -> Vec<String> {
        vec!["looking".into(), "no market qualifies".into()]
    }
}

#[tokio::test]
async fn a_run_leaves_its_last_note_and_what_it_earns_a_day_in_the_ledger() {
    let h = Harness::start(None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let mut earner = instance("a", RiskConfig::default(), Scripted::new(Vec::new()));
    earner.strategy = Box::new(Earner);
    let failing = Scripted::new(vec![Err("book down".into()), Err("book down".into())]);
    let a_second_apart = EngineConfig {
        tick_secs: 1,
        ..cfg()
    };
    let instances = vec![earner, instance("b", RiskConfig::default(), failing)];
    h.run_with(a_second_apart, instances, 2).await.unwrap();

    let conn = ledger::open(&h.paths.db).unwrap();
    let note = |id: &str| ledger::last_note(&conn, id).unwrap().unwrap().1;
    assert_eq!(note("a"), "no market qualifies");
    assert_eq!(note("b"), "evaluation failed: book down");
    let per_day: f64 = conn
        .query_row("SELECT per_day FROM accruals", [], |r| r.get(0))
        .unwrap();
    // A cent in the second, more on a slow machine, between the ticks.
    let secs = 864.0 / per_day;
    assert!((1.0..30.0).contains(&secs), "{per_day}");

    // Only a strategy that earns live is reported as one.
    let idle = || instance("a", RiskConfig::default(), Scripted::new(Vec::new()));
    let earning = || {
        let reports = engine::report(&h.paths, &[idle()], chrono::Utc::now()).unwrap();
        reports[0].live_rewards.clone()
    };
    let note = earning().unwrap().note.unwrap();
    assert_eq!(note.text, "no market qualifies");
    engine::set_mode(&h.paths.state, "a", Mode::Paper).unwrap();
    assert_eq!(earning(), None);
}

#[tokio::test]
async fn the_tape_under_a_live_quote_is_counted_not_booked() {
    let h = Harness::quoting_live().await;
    h.tape(vec![print(TOKEN, 0.60, 4.0), print(TOKEN, 0.65, 100.0)])
        .await;
    let s = Scripted::new(vec![Ok(vec![live_bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    let order = &h.live_resting("a")[0];
    // Up to the order's size, once: the second tick reads the same prints.
    assert!(close(order.tape_filled, 6.0), "{order:?}");
    assert!(close(order.filled, 0.0));
    assert!(
        h.live_positions("a").is_empty(),
        "the exchange matched nothing"
    );
    assert!(h.positions("a").is_empty(), "nothing booked on paper");
    assert!(h.resting("a").is_empty());
    assert_eq!(h.requests_to("POST", "/order").await.len(), 1);
}

#[tokio::test]
async fn the_report_sets_live_fills_against_the_tapes_on_the_same_quotes() {
    let h = Harness::quoting_live().await;
    h.tape(vec![print(TOKEN, 0.60, 100.0)]).await;
    h.order_reads("LIVE", 2.0, 5, None).await;
    let s = Scripted::new(vec![Ok(vec![live_bid()])]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    let report = engine::report(&h.paths, &[], chrono::Utc::now())
        .unwrap()
        .remove(0);
    let same = report.same_quotes.expect("a live book");
    assert_eq!(same.quotes, 1);
    assert!(close(same.live_shares, 2.0) && close(same.tape_shares, 6.0));
}

#[tokio::test]
async fn the_days_live_estimates_name_their_market() {
    let h = Harness::quoting_live().await;
    let conn = ledger::open(&h.paths.db).unwrap();
    conn.execute("UPDATE intents SET label = 'Will it rain? — Yes'", [])
        .unwrap();
    let now = chrono::Utc::now();
    let accrual = |usd| poly::engine::strategy::Accrual {
        condition_id: "0xc".into(),
        usd,
        note: "estimate".into(),
    };
    ledger::record_accruals(&conn, "a", Mode::Live, &[accrual(1.25)], None, now).unwrap();
    ledger::record_accruals(&conn, "a", Mode::Paper, &[accrual(9.0)], None, now).unwrap();

    let day = now.format("%Y-%m-%d").to_string();
    let estimated = ledger::live_estimates_on(&conn, &day).unwrap();
    assert_eq!(estimated.len(), 1, "paper estimates are not payouts' match");
    assert_eq!(estimated[0].question, "Will it rain?");
    assert!(close(estimated[0].usd, 1.25));
    assert!(ledger::live_estimates_on(&conn, "2020-01-01")
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_live_only_strategy_reports_its_last_intent() {
    let h = Harness::quoting_live().await;
    let report = engine::report(&h.paths, &[], chrono::Utc::now())
        .unwrap()
        .remove(0);

    assert!(
        report.last_intent.is_some(),
        "the live quote is its last intent"
    );
}

#[tokio::test]
async fn a_pair_that_does_not_fit_together_rests_neither_leg() {
    let h = Harness::start(None).await;
    // $5.60 and $12.40 each fit under $15; together they don't.
    let risk = RiskConfig {
        per_order_usd: 20.0,
        max_total_exposure_usd: 15.0,
        max_market_exposure_usd: 15.0,
        max_event_exposure_usd: 15.0,
        ..RiskConfig::default()
    };
    let pair = vec![
        quote("yes", Side::Buy, 20.0, 0.28),
        quote("no", Side::Buy, 20.0, 0.62),
    ];
    let s = Scripted::new(vec![Ok(pair)]).in_pairs();
    h.run(vec![instance("a", risk, s)], 1).await.unwrap();

    assert!(h.resting("a").is_empty(), "no lone leg rests");
    let intents = h.intents("a");
    assert_eq!(intents.len(), 2);
    assert!(
        intents.iter().all(|(status, _)| status == "rejected"),
        "{intents:?}"
    );
}

#[tokio::test]
async fn a_leg_the_exchange_refuses_takes_its_pair_off_the_exchange() {
    let h = Harness::start(None).await;
    // The first leg is accepted; the second is refused.
    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "orderID": "0xlive" })),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&h.server)
        .await;
    h.exchange_answers(
        400,
        serde_json::json!({ "error": "not enough balance / allowance" }),
    )
    .await;
    h.order_reads("LIVE", 0.0, 1, None).await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    // Two legs in one market; the fixture knows a single token.
    let mut low = live_bid();
    low.limit_price = 0.20;
    let pair = vec![live_bid(), low];
    // Asked for again on the next tick: the market is left alone a while.
    let s = Scripted::new(vec![Ok(pair.clone()), Ok(pair)]).in_pairs();
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    assert_eq!(
        h.requests_to("POST", "/order").await.len(),
        2,
        "not tried again"
    );
    assert_eq!(
        h.requests_to("DELETE", "/order").await.len(),
        1,
        "the lone leg is cancelled"
    );
    assert!(h.live_resting("a").is_empty());
}

/// A pair of live bids in `market`, $4.20 and $1.20.
fn live_pair(market: &str) -> Vec<Intent> {
    let mut high = live_bid();
    high.condition_id = market.into();
    let mut low = high.clone();
    low.limit_price = 0.20;
    vec![high, low]
}

#[tokio::test]
async fn a_pair_the_cash_does_not_cover_waits_for_it_without_an_order() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    h.order_reads("LIVE", 0.0, 1, None).await;
    // Enough for either leg, not for both; the cash is back a tick later.
    h.cash(5.0, Some(1)).await;
    h.cash(5.4, None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let pair = live_pair("0xc");
    let s = Scripted::new(vec![Ok(pair.clone()), Ok(pair)]).in_pairs();
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    let intents = h.intents("a");
    let refused = "not enough cash: the quote needs $5.40, the wallet holds $5.00";
    assert_eq!(intents.len(), 4, "{intents:?}");
    for (status, reason) in &intents[..2] {
        assert_eq!(
            (status.as_str(), reason.as_deref()),
            ("rejected", Some(refused))
        );
    }
    assert!(intents[2..].iter().all(|(status, _)| status == "resting"));
    assert_eq!(h.orders_sent().await, 2, "none on the first tick");
}

#[tokio::test]
async fn the_cash_has_to_cover_the_leg_already_resting_too() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    h.order_reads("LIVE", 0.0, 1, None).await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    // A fill elsewhere takes cash between the two ticks.
    h.cash(10.0, Some(1)).await;
    h.cash(5.0, None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let pair = live_pair("0xc");
    let mut moved = pair.clone();
    moved[1].limit_price = 0.21;
    let s = Scripted::new(vec![Ok(pair), Ok(moved)]).in_pairs();
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    let sent = h.requests_to("POST", "/order").await.len();
    assert_eq!(sent, 2, "the moved leg is not sent");
    assert!(
        h.live_resting("a").is_empty(),
        "nor is the other left alone"
    );
}

#[tokio::test]
async fn a_market_short_of_cash_is_quoted_again_at_the_next_tick() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    h.order_reads("LIVE", 0.0, 1, None).await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    // Short on the second tick only, while one leg rests.
    h.cash(10.0, Some(1)).await;
    h.cash(5.0, Some(1)).await;
    h.cash(10.0, None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let pair = live_pair("0xc");
    let mut moved = pair.clone();
    moved[1].limit_price = 0.21;
    let s = Scripted::new(vec![Ok(pair), Ok(moved.clone()), Ok(moved)]).in_pairs();
    h.run(vec![instance("a", RiskConfig::default(), s)], 3)
        .await
        .unwrap();

    assert_eq!(h.live_resting("a").len(), 2, "{:?}", h.intents("a"));
}

#[tokio::test]
async fn a_paper_pair_does_not_ask_what_the_wallet_holds() {
    let h = Harness::start(None).await;
    h.cash(1.0, None).await;
    let pair = vec![
        quote("yes", Side::Buy, 6.0, 0.70),
        quote("no", Side::Buy, 6.0, 0.20),
    ];
    let s = Scripted::new(vec![Ok(pair)]).in_pairs();
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.resting("a").len(), 2);
}

#[tokio::test]
async fn each_market_s_pair_may_count_on_the_same_cash() {
    let h = Harness::start(None).await;
    h.exchange_answers(200, serde_json::json!({ "orderID": "0xlive" }))
        .await;
    h.order_reads("LIVE", 0.0, 1, None).await;
    h.cash(6.0, None).await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let both = [live_pair("0xc"), live_pair("0xd")].concat();
    let s = Scripted::new(vec![Ok(both)]).in_pairs();
    h.run(vec![instance("a", loose(), s)], 1).await.unwrap();

    assert_eq!(h.orders_sent().await, 4, "{:?}", h.intents("a"));
}

#[tokio::test]
async fn a_sell_in_a_pair_goes_on_when_the_buy_does_not_fit() {
    let h = Harness::start(None).await;
    // Hold 12 ($9); a $10 market cap has no room for a $4.20 bid,
    // but offering the 12 back adds no risk.
    let s = Scripted::new(vec![
        Ok(vec![intent("yes", "Yes", Side::Buy, 12.0, 0.75)]),
        Ok(vec![
            quote("yes", Side::Buy, 6.0, 0.70),
            quote("yes", Side::Sell, 12.0, 0.80),
        ]),
    ])
    .in_pairs();
    let risk = RiskConfig {
        per_order_usd: 20.0,
        ..RiskConfig::default()
    };
    h.run(vec![instance("a", risk, s)], 2).await.unwrap();

    let resting = h.resting("a");
    assert_eq!(resting.len(), 1, "{:?}", h.intents("a"));
    assert_eq!(resting[0].side, Side::Sell);
    let intents = h.intents("a");
    assert!(intents.iter().any(|(status, reason)| status == "rejected"
        && reason.as_deref().unwrap().contains("market exposure")));
}

#[tokio::test]
async fn a_refused_sell_is_not_sent_again_on_the_next_tick() {
    let h = Harness::start(None).await;
    h.exchange_answers(
        400,
        serde_json::json!({ "error": "not enough balance / allowance" }),
    )
    .await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    {
        // 12 shares the ledger thinks are held.
        let conn = ledger::open(&h.paths.db).unwrap();
        let buy = intent(TOKEN, "Yes", Side::Buy, 12.0, 0.75);
        let iid = ledger::record_intent(
            &conn,
            "a",
            Mode::Live,
            &buy,
            chrono::Utc::now(),
            ledger::IntentStatus::Filled,
            None,
        )
        .unwrap();
        ledger::record_fill(
            &conn,
            iid,
            "a",
            Mode::Live,
            &buy,
            chrono::Utc::now(),
            0.75,
            12.0,
            0.0,
        )
        .unwrap();
    }
    // The other side of the quote is a bid: it stays off while its sell
    // can't go on.
    let pair = vec![quote(TOKEN, Side::Sell, 12.0, 0.80), live_bid()];
    let s = Scripted::new(vec![Ok(pair.clone()), Ok(pair)]).in_pairs();
    h.run(vec![instance("a", loose(), s)], 2).await.unwrap();

    assert_eq!(
        h.requests_to("POST", "/order").await.len(),
        1,
        "only the sell, once"
    );
}

#[tokio::test]
async fn a_lone_buy_whose_cancel_failed_is_cancelled_on_the_next_tick() {
    let h = Harness::start(None).await;
    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "orderID": "0xlive" })),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&h.server)
        .await;
    h.exchange_answers(
        400,
        serde_json::json!({ "error": "not enough balance / allowance" }),
    )
    .await;
    h.order_reads("LIVE", 0.0, 1, None).await;
    // The first cancel fails; the next one goes through.
    Mock::given(method("DELETE"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&h.server)
        .await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    engine::set_mode(&h.paths.state, "a", Mode::Live).unwrap();
    let mut low = live_bid();
    low.limit_price = 0.20;
    let pair = vec![live_bid(), low];
    let s = Scripted::new(vec![Ok(pair.clone()), Ok(pair)]).in_pairs();
    h.run(vec![instance("a", RiskConfig::default(), s)], 2)
        .await
        .unwrap();

    assert_eq!(
        h.requests_to("DELETE", "/order").await.len(),
        2,
        "tried again"
    );
    assert!(h.live_resting("a").is_empty());
}

/// A market feed on a local port: it takes the subscription, then sends
/// `frames` one by one, a little apart.
async fn feed(frames: Vec<serde_json::Value>) -> String {
    use futures_util::{SinkExt, StreamExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let _subscribe = ws.next().await;
        for frame in frames {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let text = frame.to_string();
            if ws
                .send(tokio_tungstenite::tungstenite::Message::Text(text.into()))
                .await
                .is_err()
            {
                return;
            }
        }
        // Stay connected until the test ends.
        while ws.next().await.is_some() {}
    });
    url
}

#[tokio::test]
async fn the_guard_takes_a_bid_off_when_a_trade_runs_at_it() {
    let h = Harness::start(None).await;
    // A trade at 0.60, more than halfway from 0.75 down to the 0.70 bid.
    let url = feed(vec![serde_json::json!({
        "event_type": "last_trade_price", "asset_id": "yes", "market": "0xc",
        "price": "0.60", "size": "50", "side": "SELL", "timestamp": "1",
    })])
    .await;
    let bid = bid();
    let mut s = Scripted::new(vec![Ok(vec![bid.clone()]), Ok(vec![bid])]).in_pairs();
    s.watches = vec![poly::engine::guard::Watch {
        condition_id: "0xc".into(),
        first: "yes".into(),
        second: "no".into(),
        anchor: 0.75,
        bid: 0.70,
        ask: 0.80,
    }];
    // Half-minute ticks: the second one runs because the guard tripped.
    let cfg = EngineConfig {
        tick_secs: 30,
        market_ws_url: Some(url),
        ..cfg()
    };
    let run = h.run_with(cfg, vec![instance("a", loose(), s)], 2);
    tokio::time::timeout(std::time::Duration::from_secs(15), run)
        .await
        .expect("the guard woke the engine")
        .unwrap();

    assert!(h.resting("a").is_empty(), "the bid stays off");
    let intents = h.intents("a");
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert!(
        intents[0]
            .1
            .as_deref()
            .unwrap()
            .starts_with("guard: a trade at 0.600"),
        "{intents:?}"
    );
}

#[test]
fn a_position_sold_out_is_closed_at_what_its_sells_brought_before_its_market_resolves() {
    let dir = tempfile::tempdir().unwrap();
    let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
    let now = chrono::Utc::now();
    let fill = |i: &Intent, price: f64, size: f64| {
        let id = ledger::record_intent(
            &conn,
            "s",
            Mode::Live,
            i,
            now,
            ledger::IntentStatus::Filled,
            None,
        )
        .unwrap();
        ledger::record_fill(&conn, id, "s", Mode::Live, i, now, price, size, 0.0).unwrap();
    };
    // Bought 20 at 0.58, sold all but rounding dust at 0.38: closed, -4.00.
    fill(&intent("t1", "Yes", Side::Buy, 20.0, 0.58), 0.58, 20.0);
    fill(&intent("t1", "Yes", Side::Sell, 19.996, 0.38), 0.38, 19.996);
    // Bought 20, sold 10: still held.
    fill(&intent("t2", "No", Side::Buy, 20.0, 0.40), 0.40, 20.0);
    fill(&intent("t2", "No", Side::Sell, 10.0, 0.45), 0.45, 10.0);

    let positions = ledger::positions(&conn, "s", Mode::Live).unwrap();
    let pnl = |t: &str| positions.iter().find(|p| p.token_id == t).unwrap().pnl;
    assert!(close(pnl("t1").unwrap(), 0.38 * 19.996 - 0.58 * 20.0));
    assert_eq!(pnl("t2"), None);
    let st = engine::stats::compute(&positions, now);
    assert_eq!((st.resolved, st.open), (1, 1));
}

// ── loss stops ────────────────────────────────────────────────────────────────

/// `hour` o'clock UTC on `day` December 2026.
fn dec(day: u32, hour: u32) -> chrono::DateTime<chrono::Utc> {
    use chrono::TimeZone;
    chrono::Utc
        .with_ymd_and_hms(2026, 12, day, hour, 0, 0)
        .unwrap()
}

/// Books `size` shares of `token` traded at `price`, in a market of its own.
fn trade(
    conn: &rusqlite::Connection,
    (id, mode): (&str, Mode),
    (token, side, size, price): (&str, Side, f64, f64),
    at: chrono::DateTime<chrono::Utc>,
) {
    let mut i = intent(token, "Yes", side, size, price);
    i.condition_id = token.into();
    let filled = ledger::IntentStatus::Filled;
    let intent_id = ledger::record_intent(conn, id, mode, &i, at, filled, None).unwrap();
    ledger::record_fill(conn, intent_id, id, mode, &i, at, price, size, 0.0).unwrap();
}

/// A strategy's trades in a ledger, at the times a test gives them.
struct Trades {
    conn: rusqlite::Connection,
    _dir: tempfile::TempDir,
}

impl Trades {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let conn = ledger::open(&dir.path().join("engine.db")).unwrap();
        Self { conn, _dir: dir }
    }

    fn buy(&self, token: &str, size: f64, price: f64, at: chrono::DateTime<chrono::Utc>) {
        let order = (token, Side::Buy, size, price);
        trade(&self.conn, ("s", Mode::Live), order, at);
    }

    fn sell(&self, token: &str, size: f64, price: f64, at: chrono::DateTime<chrono::Utc>) {
        let order = (token, Side::Sell, size, price);
        trade(&self.conn, ("s", Mode::Live), order, at);
    }

    /// 20 shares bought at 50¢ and sold again for `pnl` dollars.
    fn round_trip(&self, token: &str, pnl: f64, at: chrono::DateTime<chrono::Utc>) {
        self.buy(token, 20.0, 0.50, at);
        self.sell(token, 20.0, 0.50 + pnl / 20.0, at);
    }

    /// Rewards estimated for `market`.
    fn earn(&self, market: &str, usd: f64, at: chrono::DateTime<chrono::Utc>) {
        let accrual = poly::engine::strategy::Accrual {
            condition_id: market.into(),
            usd,
            note: String::new(),
        };
        ledger::record_accruals(&self.conn, "s", Mode::Live, &[accrual], None, at).unwrap();
    }

    /// What the daily loss limit sees late on `day`.
    fn realized_on(&self, day: u32) -> f64 {
        let state = ledger::portfolio_state(&self.conn, "s", Mode::Live, "", "", 40, dec(day, 23));
        state.unwrap().realized_today
    }

    /// What the kill switch sees when it looks at the last two positions.
    fn mean_of_last_two(&self) -> Option<f64> {
        let state = ledger::portfolio_state(&self.conn, "s", Mode::Live, "", "", 2, dec(28, 0));
        state.unwrap().trailing_ev
    }
}

#[test]
fn a_loss_on_a_sale_counts_on_the_day_of_the_sale_and_only_then() {
    let t = Trades::new();
    t.buy("a", 20.0, 0.50, dec(14, 22));
    t.sell("a", 20.0, 0.30, dec(15, 9));
    let by_day = || [14, 15, 16, 20].map(|day| (t.realized_on(day) * 100.0).round() / 100.0);
    assert_eq!(by_day(), [0.0, -4.0, 0.0, 0.0]);
    // Its market resolves days later: the loss is not taken again.
    ledger::settle(&t.conn, "a", "No", dec(20, 12)).unwrap();
    assert_eq!(by_day(), [0.0, -4.0, 0.0, 0.0]);
}

#[test]
fn shares_left_after_a_sale_count_when_their_market_resolves() {
    let t = Trades::new();
    t.buy("a", 20.0, 0.50, dec(14, 22));
    t.sell("a", 10.0, 0.30, dec(15, 9));
    ledger::settle(&t.conn, "a", "No", dec(16, 3)).unwrap();
    assert!(close(t.realized_on(15), -2.0), "{}", t.realized_on(15));
    assert!(close(t.realized_on(16), -5.0), "{}", t.realized_on(16));
}

#[test]
fn the_kill_switch_judges_a_position_once_its_shares_are_sold() {
    let t = Trades::new();
    t.round_trip("a", -4.0, dec(14, 9));
    t.buy("b", 20.0, 0.50, dec(15, 9));
    t.sell("b", 10.0, 0.40, dec(15, 10));
    assert_eq!(t.mean_of_last_two(), None, "b is still half held");
    t.sell("b", 10.0, 0.40, dec(15, 11));
    // Neither market has resolved.
    assert!(close(t.mean_of_last_two().unwrap(), -3.0));
}

#[test]
fn a_position_is_closed_when_its_sale_only_left_what_rounding_does() {
    let t = Trades::new();
    t.round_trip("a", -4.0, dec(14, 9));
    // A real exit: 20 bid for, offered as 19.99 and matched as 19.98.
    t.buy("b", 19.999999, 0.30, dec(15, 9));
    t.sell("b", 19.98, 0.27, dec(16, 6));
    let lost = 0.27 * 19.98 - 0.30 * 19.999999;
    assert!(close(t.realized_on(16), lost), "{}", t.realized_on(16));
    let mean = t
        .mean_of_last_two()
        .expect("nothing left that could be sold");
    assert!(close(mean, (lost - 4.0) / 2.0), "{mean}");
}

#[test]
fn a_position_sold_out_keeps_its_place_when_its_market_resolves() {
    let t = Trades::new();
    t.round_trip("a", -4.0, dec(14, 9));
    t.round_trip("b", -2.0, dec(15, 9));
    t.round_trip("c", 1.0, dec(16, 9));
    assert!(close(t.mean_of_last_two().unwrap(), -0.5));
    ledger::settle(&t.conn, "a", "No", dec(17, 9)).unwrap();
    let mean = t.mean_of_last_two().unwrap();
    assert!(close(mean, -0.5), "{mean}: a closed first");
}

#[test]
fn the_kill_switch_sets_the_rewards_paid_meanwhile_against_the_fills() {
    let t = Trades::new();
    t.round_trip("a", -4.0, dec(14, 9));
    t.round_trip("b", -2.0, dec(15, 9));
    // Before the first of them closed; then a day that reached $1 over two
    // markets, and one that did not and was never paid.
    t.earn("m", 5.0, dec(13, 12));
    t.earn("m", 0.7, dec(14, 12));
    t.earn("n", 0.8, dec(14, 12));
    t.earn("m", 0.9, dec(15, 12));
    let mean = t.mean_of_last_two().unwrap();
    assert!(close(mean, (-6.0 + 1.5) / 2.0), "{mean}");
}

impl Harness {
    /// `id` sells 20 shares elsewhere, right now, for `usd` less than they cost.
    fn lose(&self, id: &str, mode: Mode, usd: f64) {
        let conn = ledger::open(&self.paths.db).unwrap();
        let now = chrono::Utc::now();
        let sold = 0.90 - usd / 20.0;
        trade(&conn, (id, mode), ("lost", Side::Buy, 20.0, 0.90), now);
        trade(&conn, (id, mode), ("lost", Side::Sell, 20.0, sold), now);
    }
}

#[tokio::test]
async fn a_tripped_loss_stop_takes_buys_off_the_book_and_leaves_sells() {
    let h = Harness::start(None).await;
    // Holds 12 shares, offers them back and bids for 6 more.
    let quotes = || Ok(vec![bid(), quote("yes", Side::Sell, 12.0, 0.80)]);
    let s = Scripted::new(vec![
        Ok(vec![intent("yes", "Yes", Side::Buy, 12.0, 0.75)]),
        quotes(),
    ]);
    h.run(vec![instance("a", loose(), s)], 2).await.unwrap();
    assert_eq!(h.resting("a").len(), 2, "{:?}", h.intents("a"));

    // Past the default $10 a day. The strategy keeps asking for both.
    h.lose("a", Mode::Paper, 11.0);
    let s = Scripted::new(vec![quotes(), quotes()]);
    h.run(vec![instance("a", loose(), s)], 2).await.unwrap();
    let left = h.resting("a");
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].side, Side::Sell);
    let with = |status: &str| -> Vec<Option<String>> {
        let of_status = h.intents("a").into_iter().filter(|(s, _)| s == status);
        of_status.map(|(_, reason)| reason).collect()
    };
    let hit = Some("daily loss limit hit ($11.00 lost today)".to_string());
    assert_eq!(with("cancelled"), std::slice::from_ref(&hit));
    assert_eq!(with("rejected"), [hit], "on record once, not every tick");
}

#[tokio::test]
async fn a_loss_stop_cancels_live_buys_even_when_the_evaluation_fails() {
    let h = Harness::quoting_live().await;
    h.cancels_answer(serde_json::json!({ "canceled": ["0xlive"], "not_canceled": {} }))
        .await;
    h.order_reads("LIVE", 0.0, 1, Some(1)).await;
    h.order_reads("CANCELED", 0.0, 2, None).await;
    h.lose("a", Mode::Live, 11.0);
    let s = Scripted::new(vec![Err("gamma is down".into())]);
    h.run(vec![instance("a", RiskConfig::default(), s)], 1)
        .await
        .unwrap();

    assert_eq!(h.requests_to("DELETE", "/order").await.len(), 1);
    assert!(h.live_resting("a").is_empty());
}

// ── the ping after each round ─────────────────────────────────────────────────

/// `cfg()` with the harness's server as the service that waits for the ping.
fn pinging(h: &Harness) -> EngineConfig {
    EngineConfig {
        ping_url: Some(format!("{}/ping", h.server.uri())),
        ..cfg()
    }
}

#[tokio::test]
async fn rounds_in_quick_succession_ping_once() {
    let h = Harness::start(None).await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&h.server)
        .await;
    h.run_with(pinging(&h), Vec::new(), 4).await.unwrap();
    assert!(h.log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_ping_is_logged_and_the_engine_runs_on() {
    let h = Harness::start(None).await;
    Mock::given(method("GET"))
        .and(path("/ping"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    h.run_with(pinging(&h), Vec::new(), 2).await.unwrap();
    assert_eq!(
        *h.log.lock().unwrap(),
        ["ping_url: HTTP status server error (500 Internal Server Error)"]
    );
}
