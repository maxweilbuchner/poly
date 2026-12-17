use poly::client::PolyClient;
use wiremock::matchers::{
    header_exists, header_regex, method, path, query_param, query_param_is_missing,
};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── helpers ───────────────────────────────────────────────────────────────────

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("tests/fixtures/{}", name))
        .unwrap_or_else(|_| panic!("fixture {} not found", name))
}

fn client(gamma: &str, clob: &str, data: &str) -> PolyClient {
    PolyClient::new_test(gamma, clob, data)
}

// ── get_markets_page ──────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_markets_page_parses_response() {
    let server = MockServer::start().await;

    // A trimmed live response: the `{markets, next_cursor}` envelope of
    // `/markets/keyset`, not the bare array `/markets` returns.
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("closed", "false"))
        .and(query_param("order", "volume24hr"))
        .and(query_param("ascending", "false"))
        .and(query_param("limit", "10"))
        .and(query_param_is_missing("after_cursor"))
        .and(query_param_is_missing("offset"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(fixture("markets_keyset_page.json")),
        )
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (markets, next) = c.get_markets_page(None, 10).await.unwrap();

    assert_eq!(markets.len(), 2);
    assert_eq!(
        markets[0].condition_id,
        "0x723822eb2b143cee54c0bd7c1efba322b21f0051984c266df8879c394f1011c0"
    );
    assert!(markets[0].question.starts_with("Will there be no change"));
    assert!((markets[0].volume - 6_212_331.99).abs() < 1.0);
    assert_eq!(markets[0].outcomes.len(), 2);
    assert!((markets[0].outcomes[0].price - 0.0425).abs() < 1e-9);
    assert!(next.is_some_and(|c| c.starts_with("i6qunLrRd1YNANLAQ88l")));
}

/// A keyset page of the markets `ids`, carrying `next_cursor` when given.
fn keyset_page(ids: &[&str], next_cursor: Option<&str>) -> String {
    let markets: Vec<String> = ids
        .iter()
        .map(|id| {
            format!(
                r#"{{"conditionId":"{id}","question":"{id}?","active":true,
                    "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.5\",\"0.5\"]",
                    "clobTokenIds":"[\"1\",\"2\"]"}}"#
            )
        })
        .collect();
    let cursor = next_cursor
        .map(|c| format!(r#","next_cursor":"{c}""#))
        .unwrap_or_default();
    format!(r#"{{"markets":[{}]{}}}"#, markets.join(","), cursor)
}

fn ok_page(ids: &[&str], next_cursor: Option<&str>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_string(keyset_page(ids, next_cursor))
}

/// Mounts one keyset page: the first when `after` is `None`, else the page
/// requested with that cursor.
async fn mount_keyset_page(server: &MockServer, after: Option<&str>, response: ResponseTemplate) {
    let mock = Mock::given(method("GET")).and(path("/markets/keyset"));
    match after {
        Some(cursor) => mock.and(query_param("after_cursor", cursor)),
        None => mock.and(query_param_is_missing("after_cursor")),
    }
    .respond_with(response)
    .mount(server)
    .await;
}

#[tokio::test]
async fn test_get_markets_page_sends_the_cursor_and_reports_the_end() {
    let server = MockServer::start().await;
    mount_keyset_page(&server, None, ok_page(&["0xa"], Some("c1"))).await;
    // The last page has no `next_cursor` at all.
    mount_keyset_page(&server, Some("c1"), ok_page(&["0xb"], None)).await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (first, next) = c.get_markets_page(None, 100).await.unwrap();
    assert_eq!(first[0].condition_id, "0xa");
    assert_eq!(next.as_deref(), Some("c1"));

    let (second, next) = c.get_markets_page(next.as_deref(), 100).await.unwrap();
    assert_eq!(second[0].condition_id, "0xb");
    assert_eq!(next, None);
}

#[tokio::test]
async fn test_get_resolved_markets_page_follows_the_keyset_cursor() {
    let server = MockServer::start().await;
    let page = |id: &str, cursor: &str| {
        ResponseTemplate::new(200).set_body_string(format!(
            r#"{{"markets":[{{"conditionId":"{id}","question":"Q","slug":"s",
                "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"1\",\"0\"]"}}]{cursor}}}"#
        ))
    };
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("closed", "true"))
        .and(query_param("order", "closedTime"))
        .and(query_param_is_missing("after_cursor"))
        .respond_with(page("0xr1", r#","next_cursor":"r2""#))
        .mount(&server)
        .await;
    mount_keyset_page(&server, Some("r2"), page("0xr2", "")).await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (first, next) = c.get_resolved_markets_page(None, 100).await.unwrap();
    assert_eq!(first[0].condition_id, "0xr1");
    assert_eq!(first[0].resolution, "Yes");
    let (second, next) = c
        .get_resolved_markets_page(next.as_deref(), 100)
        .await
        .unwrap();
    assert_eq!(second[0].condition_id, "0xr2");
    assert_eq!(next, None);
}

// ── spawn_load_markets (the TUI list pager) ───────────────────────────────────

/// Runs the list load to its end and returns the events it sent.
async fn load_markets(server: &MockServer, max: usize) -> Vec<poly::tui::AppEvent> {
    let c = std::sync::Arc::new(client(&server.uri(), &server.uri(), &server.uri()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    poly::tui::tasks::spawn_load_markets(c, tx, max);
    let mut events = Vec::new();
    while let Some(e) = rx.recv().await {
        events.push(e);
    }
    events
}

type Batch = (Vec<String>, bool);

/// `(condition ids, is_final)` of each list event, and the error if one came.
fn list_events(events: Vec<poly::tui::AppEvent>) -> (Vec<Batch>, Option<String>) {
    use poly::tui::AppEvent;
    let ids = |ms: Vec<poly::types::Market>| ms.into_iter().map(|m| m.condition_id).collect();
    let mut batches = Vec::new();
    let mut error = None;
    for (i, e) in events.into_iter().enumerate() {
        match e {
            AppEvent::MarketsLoaded(ms, fin) => {
                assert_eq!(i, 0, "only the first page replaces the list");
                batches.push((ids(ms), fin));
            }
            AppEvent::MarketsAppended(ms, fin) => {
                assert!(i > 0, "the first page must replace the list");
                batches.push((ids(ms), fin));
            }
            AppEvent::Error(e) => error = Some(e.to_string()),
            _ => panic!("unexpected event"),
        }
    }
    (batches, error)
}

fn batch(ids: &[&str], is_final: bool) -> Batch {
    (ids.iter().map(|s| s.to_string()).collect(), is_final)
}

#[tokio::test]
async fn test_list_load_follows_the_cursor_to_the_last_page() {
    let server = MockServer::start().await;
    mount_keyset_page(&server, None, ok_page(&["0xa", "0xb"], Some("c1"))).await;
    mount_keyset_page(&server, Some("c1"), ok_page(&["0xc", "0xd"], Some("c2"))).await;
    mount_keyset_page(&server, Some("c2"), ok_page(&["0xe"], None)).await;

    let (batches, error) = list_events(load_markets(&server, 2500).await);
    assert_eq!(
        batches,
        [
            batch(&["0xa", "0xb"], false),
            batch(&["0xc", "0xd"], false),
            batch(&["0xe"], true),
        ]
    );
    assert_eq!(error, None);
    // One request per page: nothing is asked for after the cursor-less page.
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

#[tokio::test]
async fn test_list_load_stops_at_max() {
    let server = MockServer::start().await;
    mount_keyset_page(&server, None, ok_page(&["0xa", "0xb"], Some("c1"))).await;
    // The second request asks only for the one market still missing.
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("after_cursor", "c1"))
        .and(query_param("limit", "1"))
        .respond_with(ok_page(&["0xc"], Some("c2")))
        .mount(&server)
        .await;

    let (batches, error) = list_events(load_markets(&server, 3).await);
    assert_eq!(
        batches,
        [batch(&["0xa", "0xb"], false), batch(&["0xc"], true)]
    );
    assert_eq!(error, None);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn test_list_load_keeps_loaded_pages_and_reports_a_failed_one() {
    let server = MockServer::start().await;
    mount_keyset_page(&server, None, ok_page(&["0xa"], Some("c1"))).await;
    mount_keyset_page(
        &server,
        Some("c1"),
        ResponseTemplate::new(422).set_body_string(r#"{"error":"invalid cursor"}"#),
    )
    .await;

    // The first page stays on screen, loading ends, and the error is shown —
    // the list is not passed off as complete.
    let (batches, error) = list_events(load_markets(&server, 2500).await);
    assert_eq!(batches, [batch(&["0xa"], false), batch(&[], true)]);
    assert!(error.is_some_and(|e| e.contains("invalid cursor")));
}

#[tokio::test]
async fn test_list_load_reports_a_failed_first_page() {
    let server = MockServer::start().await;
    mount_keyset_page(&server, None, ResponseTemplate::new(500)).await;

    let (batches, error) = list_events(load_markets(&server, 2500).await);
    assert!(batches.is_empty());
    assert!(error.is_some());
}

#[tokio::test]
async fn test_get_markets_page_reads_top_of_book_and_24h_stats() {
    let server = MockServer::start().await;

    // Gamma sends these as numbers on some markets and strings on others;
    // the second market has none of them.
    let body = r#"{"markets":[
        {"conditionId":"0xa","question":"Quoted?","active":true,
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.075\",\"0.925\"]","clobTokenIds":"[\"1\",\"2\"]",
         "bestBid":0.07,"bestAsk":"0.08","oneDayPriceChange":-0.15,"volume24hr":1027533.93},
        {"conditionId":"0xb","question":"Bare?","active":true,
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.5\",\"0.5\"]","clobTokenIds":"[\"3\",\"4\"]"}
    ]}"#;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (markets, _) = c.get_markets_page(None, 100).await.unwrap();

    let quoted = &markets[0];
    assert_eq!(quoted.quote(0), Some((0.07, 0.08)));
    let (no_bid, no_ask) = quoted.quote(1).unwrap();
    assert!((no_bid - 0.92).abs() < 1e-9 && (no_ask - 0.93).abs() < 1e-9);
    assert_eq!(quoted.day_change_for(0), Some(-0.15));
    assert_eq!(quoted.day_change_for(1), Some(0.15));
    assert!((quoted.volume_24h - 1_027_533.93).abs() < 0.01);

    let bare = &markets[1];
    assert_eq!(bare.quote(0), None);
    assert_eq!(bare.day_change_for(0), None);
    assert_eq!(bare.volume_24h, 0.0);
}

#[tokio::test]
async fn test_get_markets_page_reads_parent_event_and_group_title() {
    let server = MockServer::start().await;

    // Gamma sends the event id as a string; a number must not break the page.
    // The third market has no event at all.
    let body = r#"{"markets":[
        {"conditionId":"0xa","question":"No change in Fed rates?","active":true,"negRisk":true,
         "groupItemTitle":"No change",
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.9\",\"0.1\"]","clobTokenIds":"[\"1\",\"2\"]",
         "events":[{"id":"770450","slug":"fed-decision-in-december","title":"Fed Decision in December?"}]},
        {"conditionId":"0xb","question":"Fed hikes 25 bps?","active":true,"negRisk":true,
         "groupItemTitle":"25 bps increase",
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.1\",\"0.9\"]","clobTokenIds":"[\"3\",\"4\"]",
         "events":[{"id":770450,"slug":"fed-decision-in-december","title":"Fed Decision in December?"}]},
        {"conditionId":"0xc","question":"Alone?","active":true,"events":null,
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.5\",\"0.5\"]","clobTokenIds":"[\"5\",\"6\"]"}
    ]}"#;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (markets, _) = c.get_markets_page(None, 100).await.unwrap();

    assert_eq!(markets.len(), 3);
    for m in &markets[..2] {
        assert_eq!(m.event_id, "770450");
        assert_eq!(m.event_slug, "fed-decision-in-december");
        assert_eq!(m.event_title, "Fed Decision in December?");
        assert!(m.neg_risk);
    }
    assert_eq!(markets[0].group_item_title, "No change");
    assert_eq!(markets[1].group_item_title, "25 bps increase");
    assert_eq!(markets[2].event_id, "");
    assert_eq!(markets[2].event_title, "");
    assert_eq!(markets[2].group_item_title, "");
}

#[tokio::test]
async fn test_get_event_markets_returns_open_markets_tagged_with_the_event() {
    let server = MockServer::start().await;

    // Markets nested in an event carry no `events` of their own.
    let body = r#"[{"id":"770450","slug":"fed-decision-in-december","title":"Fed Decision in December?",
        "markets":[
        {"conditionId":"0xa","question":"No change in Fed rates?","active":true,"closed":false,
         "groupItemTitle":"No change",
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.9\",\"0.1\"]","clobTokenIds":"[\"1\",\"2\"]"},
        {"conditionId":"0xb","question":"Fed cuts 50 bps?","active":true,"closed":true,
         "groupItemTitle":"50 bps decrease",
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0\",\"1\"]","clobTokenIds":"[\"3\",\"4\"]"}
        ]}]"#;
    Mock::given(method("GET"))
        .and(path("/events"))
        .and(query_param("slug", "fed-decision-in-december"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let markets = c
        .get_event_markets("fed-decision-in-december")
        .await
        .unwrap();

    assert_eq!(markets.len(), 1, "closed markets are left out");
    assert_eq!(markets[0].condition_id, "0xa");
    assert_eq!(markets[0].event_id, "770450");
    assert_eq!(markets[0].event_slug, "fed-decision-in-december");
    assert_eq!(markets[0].event_title, "Fed Decision in December?");
    assert_eq!(markets[0].group_item_title, "No change");
}

#[tokio::test]
async fn test_get_markets_page_takes_protocol_v2_ids_from_position_ids() {
    let server = MockServer::start().await;

    // A v2 market's trading ids are its `positionIds`, even when Gamma also
    // sends `clobTokenIds`.
    let body = r#"{"markets":[
        {"conditionId":"0xv1","question":"Old protocol?","version":"v1","active":true,
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.5\",\"0.5\"]","clobTokenIds":"[\"1\",\"2\"]",
         "positionIds":["9","9"]},
        {"conditionId":"0xv2","question":"New protocol?","version":"v2","active":true,
         "outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.5\",\"0.5\"]","clobTokenIds":"[\"8\",\"8\"]",
         "positionIds":["3","4"]}
    ]}"#;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (markets, _) = c.get_markets_page(None, 100).await.unwrap();

    let tokens: Vec<Vec<&str>> = markets
        .iter()
        .map(|m| m.outcomes.iter().map(|o| o.token_id.as_str()).collect())
        .collect();
    assert_eq!(tokens, vec![vec!["1", "2"], vec!["3", "4"]]);
}

const V2_MARKET: &str = r#"[{"conditionId":"0xv2","question":"New protocol?","version":"v2",
    "active":true,"outcomes":"[\"Yes\",\"No\"]","outcomePrices":"[\"0.5\",\"0.5\"]",
    "positionIds":["3","4"]}]"#;

#[tokio::test]
async fn test_single_market_lookups_find_protocol_v2_markets() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets"))
        .respond_with(ResponseTemplate::new(200).set_body_string(V2_MARKET))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let by_id = c.get_market_by_id("0xv2").await.unwrap().unwrap();
    assert_eq!(by_id.outcomes[0].token_id, "3");
    let by_token = c.get_market_by_token_id("3").await.unwrap().unwrap();
    assert_eq!(by_token.condition_id, "0xv2");
}

#[tokio::test]
async fn test_get_markets_page_skips_empty_condition_id() {
    let server = MockServer::start().await;

    // One valid market, one with empty conditionId (should be filtered by gamma_to_market)
    let body = r#"{"markets":[
        {"conditionId":"0xvalid","question":"Valid","marketSlug":"valid","active":true,"closed":false},
        {"conditionId":"","question":"","marketSlug":"","active":false,"closed":false}
    ]}"#;

    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let (markets, _) = c.get_markets_page(None, 10).await.unwrap();

    // The empty market should be filtered out by gamma_to_market
    assert_eq!(markets.len(), 1);
    assert_eq!(markets[0].condition_id, "0xvalid");
}

// ── get_order_book ────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_order_book_parses_bids_asks() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/book"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fixture("order_book.json")))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let book = c.get_order_book("111111").await.unwrap();

    assert_eq!(book.bids.len(), 3);
    assert_eq!(book.asks.len(), 3);

    // Bids sorted highest first
    assert!(book.bids[0].price >= book.bids[1].price);
    assert!((book.bids[0].price - 0.74).abs() < 0.001);

    // Asks sorted lowest first
    assert!(book.asks[0].price <= book.asks[1].price);
    assert!((book.asks[0].price - 0.75).abs() < 0.001);
}

#[tokio::test]
async fn test_get_tick_size_reads_number_or_string_and_rejects_junk() {
    for (body, want) in [
        (r#"{"minimum_tick_size":0.001}"#, Some(0.001)),
        (r#"{"minimum_tick_size":"0.0025"}"#, Some(0.0025)),
        (r#"{"minimum_tick_size":0}"#, None),
        (r#"{"error":"market not found"}"#, None),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tick-size"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let c = client(&server.uri(), &server.uri(), &server.uri());
        assert_eq!(c.get_tick_size("111111").await, want, "{body}");
    }
}

#[tokio::test]
async fn test_get_order_book_empty() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/book"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"bids":[],"asks":[]}"#))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let book = c.get_order_book("999").await.unwrap();

    assert!(book.bids.is_empty());
    assert!(book.asks.is_empty());
}

// ── error detection ───────────────────────────────────────────────────────────

/// Compression is a Cargo feature of reqwest: without it the client works the
/// same and downloads several times as much.
#[tokio::test]
async fn test_requests_ask_for_gzip() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/book"))
        .and(header_regex("accept-encoding", "gzip"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "bids": [], "asks": [] })),
        )
        .expect(1)
        .mount(&server)
        .await;

    let client = PolyClient::new_test(&server.uri(), &server.uri(), &server.uri());
    client.get_order_book("tok1").await.unwrap();
}

#[tokio::test]
async fn test_api_401_returns_api_error() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/book"))
        .respond_with(ResponseTemplate::new(401).set_body_string(r#"{"error":"Unauthorized"}"#))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let err = c.get_order_book("111111").await.unwrap_err();

    match err {
        poly::error::AppError::Api { status, message } => {
            assert_eq!(status, 401);
            assert_eq!(message, "Unauthorized");
        }
        other => panic!("expected Api error, got {:?}", other),
    }
}

#[tokio::test]
async fn test_api_403_returns_api_error() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(ResponseTemplate::new(403).set_body_string(r#"{"message":"Forbidden"}"#))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let err = c.get_markets_page(None, 5).await.unwrap_err();

    match err {
        poly::error::AppError::Api { status, message } => {
            assert_eq!(status, 403);
            assert_eq!(message, "Forbidden");
        }
        other => panic!("expected Api error, got {:?}", other),
    }
}

// ── get_trades ────────────────────────────────────────────────────────────────

/// `data_v2_trades.json` is a live `/v2/trades?condition=…&limit=4` response
/// (2026-11-10) with the wallet and profile fields blanked.
#[tokio::test]
async fn test_get_trades_parses_the_live_shape() {
    let server = MockServer::start().await;
    let cid = "0x723822eb2b143cee54c0bd7c1efba322b21f0051984c266df8879c394f1011c0";

    Mock::given(method("GET"))
        .and(path("/v2/trades"))
        .and(query_param("condition", cid))
        .and(query_param("limit", "4"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fixture("data_v2_trades.json")))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let trades = c.get_trades(cid, 4).await.unwrap();

    assert_eq!(trades.len(), 4);
    // Newest first, as served.
    assert!(trades.windows(2).all(|w| w[0].timestamp >= w[1].timestamp));
    let first = &trades[0];
    assert_eq!(
        first.token_id,
        "42865728742506860386768556888821101266630139112044622335353850919229585308601"
    );
    assert_eq!(first.timestamp, 1794329473);
    assert!((first.price - 0.041).abs() < 1e-9);
    assert!((first.size - 963.414635).abs() < 1e-9);
    assert_eq!(first.side, Some(poly::types::Side::Buy));
}

#[tokio::test]
async fn test_get_trades_drops_rows_of_other_markets() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v2/trades"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fixture("data_v2_trades.json")))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    assert!(c.get_trades("0xother", 4).await.unwrap().is_empty());
}

// ── get_price_history ─────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_price_history_parses_points() {
    let server = MockServer::start().await;

    let body = r#"{"data":[{"timestamp":1700000000,"price":0.60,"resolution_seconds":3600},
        {"timestamp":1700003600,"price":0.65,"resolution_seconds":3600},
        {"timestamp":1700007200,"price":0.70,"resolution_seconds":0}],
        "pagination":{"limit":10000,"has_more":false,"next_cursor":null}}"#;

    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .and(query_param("token_id", "123"))
        .and(query_param("interval", "1d"))
        .and(query_param("bucket_seconds", "3600"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let points = c.get_price_history("123", "1d", 60).await.unwrap();

    assert_eq!(points.len(), 3);
    assert_eq!(points[0].0, 1700000000);
    assert!((points[0].1 - 0.60).abs() < 0.001);
    assert!((points[2].1 - 0.70).abs() < 0.001);
}

#[tokio::test]
async fn test_get_price_history_follows_cursor() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"data":[{"timestamp":1,"price":0.1}],"pagination":{"next_cursor":"abc"}}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .and(query_param("cursor", "abc"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"data":[{"timestamp":2,"price":0.2}],"pagination":{"next_cursor":null}}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let points = c.get_price_history("123", "1w", 60).await.unwrap();

    assert_eq!(points, vec![(1, 0.1), (2, 0.2)]);
}

#[tokio::test]
async fn test_get_price_history_empty() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"data":[],"pagination":{"next_cursor":null}}"#),
        )
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let points = c.get_price_history("123", "1d", 60).await.unwrap();

    assert!(points.is_empty());
}

#[tokio::test]
async fn test_get_calibration_price_queries_as_of_target() {
    let server = MockServer::start().await;

    // end 1_700_100_000, 24h before → as_of 1_700_013_600.
    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .and(query_param("token_id", "123"))
        .and(query_param("as_of", "1700013600"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"data":[{"timestamp":1700013000,"price":0.42}],"pagination":{"next_cursor":null}}"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let price = c
        .get_calibration_price("123", 1_700_100_000, 24)
        .await
        .unwrap();

    assert_eq!(price, Some(0.42));
}

#[tokio::test]
async fn test_get_calibration_price_empty_history_is_none_but_server_error_is_err() {
    let server = MockServer::start().await;

    // No history: a definite "nothing to fetch".
    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .and(query_param("token_id", "empty"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"data":[],"pagination":{"next_cursor":null}}"#),
        )
        .mount(&server)
        .await;
    // A server error says nothing about the market and must not read as "no price".
    Mock::given(method("GET"))
        .and(path("/v2/prices-history"))
        .and(query_param("token_id", "down"))
        .respond_with(ResponseTemplate::new(500).insert_header("retry-after", "0"))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    assert_eq!(
        c.get_calibration_price("empty", 1_700_100_000, 3)
            .await
            .unwrap(),
        None
    );
    assert!(c
        .get_calibration_price("down", 1_700_100_000, 3)
        .await
        .is_err());
}

// ── get_market_resolution ─────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_market_resolution_queries_closed_markets_by_condition_id() {
    let server = MockServer::start().await;

    // `/markets/{condition_id}` is rejected by Gamma ("id is invalid"); the
    // lookup must filter the list endpoint, and only `closed=true` returns
    // resolved markets.
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("condition_ids", "0xres1"))
        .and(query_param("closed", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"[{"conditionId":"0xres1","question":"Resolved?","slug":"resolved",
                "closed":true,"outcomes":"[\"Yes\",\"No\"]",
                "outcomePrices":"[\"0\",\"1\"]","clobTokenIds":"[\"111\",\"222\"]"}]"#,
        ))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let res = c.get_market_resolution("0xres1").await.unwrap().unwrap();

    assert_eq!(res.condition_id, "0xres1");
    assert_eq!(res.resolution, "No");
    assert_eq!(res.clob_token_id.as_deref(), Some("111"));
}

#[tokio::test]
async fn test_get_market_resolution_none_when_not_closed() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("condition_ids", "0xopen"))
        .respond_with(ResponseTemplate::new(200).set_body_string("[]"))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    assert!(c.get_market_resolution("0xopen").await.unwrap().is_none());
}

// ── fee calculation ───────────────────────────────────────────────────────────

#[test]
fn test_fee_calculation_peaks_at_50_pct() {
    // Fee should be highest at p=0.50
    let fee_50 = PolyClient::calculate_fee(100.0, 0.50, 100);
    let fee_70 = PolyClient::calculate_fee(100.0, 0.70, 100);
    let fee_30 = PolyClient::calculate_fee(100.0, 0.30, 100);

    assert!(fee_50 > fee_70);
    assert!(fee_50 > fee_30);
}

#[test]
fn test_fee_calculation_symmetric() {
    // p and 1-p should give same fee
    let fee_a = PolyClient::calculate_fee(100.0, 0.25, 100);
    let fee_b = PolyClient::calculate_fee(100.0, 0.75, 100);
    assert!((fee_a - fee_b).abs() < 0.000001);
}

#[test]
fn test_fee_calculation_zero_size() {
    let fee = PolyClient::calculate_fee(0.0, 0.50, 100);
    assert_eq!(fee, 0.0);
}

// ── place_order ───────────────────────────────────────────────────────────────

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine;
use poly::auth::ClobAuth;
use poly::error::AppError;
use poly::types::{Exchange, OrderType, PlaceOrderParams, Side};

// Deterministic test key — not associated with any real funds.
const TEST_PRIVKEY: &str = "0x4c0883a69102937d6231471b5dbb6204fe512961708279e36e9a7e9b1b5a2d4e";
const TEST_TOKEN_ID: &str =
    "71321045679252212594626385532706912750332728571942914218458193776864606742198";

fn authed_client(server: &MockServer) -> PolyClient {
    let uri = server.uri();
    PolyClient::new_test_with_auth(
        &uri,
        &uri,
        &uri,
        TEST_PRIVKEY,
        ClobAuth::new(
            "test-key-uuid".into(),
            URL_SAFE.encode(b"supersecret_32bytes_for_testing!"),
            "test-passphrase".into(),
        ),
    )
}

fn order_params(price: f64, size: f64, side: Side, order_type: OrderType) -> PlaceOrderParams {
    PlaceOrderParams {
        token_id: TEST_TOKEN_ID.to_string(),
        price,
        size,
        side,
        order_type,
        expiry: None,
        exchange: Exchange::Ctf,
    }
}

async fn sent_order_body(server: &MockServer) -> serde_json::Value {
    let reqs = server.received_requests().await.expect("requests recorded");
    assert_eq!(reqs.len(), 1, "expected exactly one POST /order");
    serde_json::from_slice(&reqs[0].body).expect("valid JSON body")
}

#[tokio::test]
async fn test_place_order_happy_path_returns_order_id() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true,
            "orderID": "0xdeadbeef"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    let id = c
        .place_order(&order_params(0.65, 10.0, Side::Buy, OrderType::Gtc))
        .await
        .unwrap();
    assert_eq!(id, "0xdeadbeef");

    // 10 shares @ 0.65 buy: maker = cost = 6.5 pUSD, taker = size = 10 shares.
    let body = sent_order_body(&server).await;
    let order = &body["order"];
    assert_eq!(order["makerAmount"], "6500000");
    assert_eq!(order["takerAmount"], "10000000");
    assert_eq!(order["side"], "BUY");
    assert_eq!(body["owner"], "test-key-uuid");
    assert_eq!(body["orderType"], "GTC");
}

#[tokio::test]
async fn test_place_order_signs_protocol_v2_orders_for_exchange_v3() {
    use alloy::primitives::{Address, Signature, B256, U256};
    use poly::client::{order_eip712_digest, OrderSigningInputs};
    use std::str::FromStr;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(placed_ok())
        .mount(&server)
        .await;

    let params = PlaceOrderParams {
        exchange: Exchange::V3,
        ..order_params(0.65, 10.0, Side::Buy, OrderType::Gtc)
    };
    authed_client(&server).place_order(&params).await.unwrap();

    // The sent signature recovers the signer only over the ExchangeV3 digest.
    let order = &sent_order_body(&server).await["order"];
    let addr = |k: &str| Address::from_str(order[k].as_str().unwrap()).unwrap();
    let num = |k: &str| order[k].as_str().unwrap().parse::<u64>().unwrap();
    let inputs = |exchange| OrderSigningInputs {
        salt: U256::from(order["salt"].as_u64().unwrap()),
        maker: addr("maker"),
        signer: addr("signer"),
        token_id: U256::from_str_radix(TEST_TOKEN_ID, 10).unwrap(),
        maker_amount: num("makerAmount"),
        taker_amount: num("takerAmount"),
        side_u8: 0,
        signature_type: order["signatureType"].as_u64().unwrap() as u8,
        timestamp_ms: num("timestamp"),
        metadata: [0u8; 32],
        builder: [0u8; 32],
        exchange,
    };
    let sig = Signature::from_str(order["signature"].as_str().unwrap()).unwrap();
    let recovered = |exchange| {
        sig.recover_address_from_prehash(&B256::from(order_eip712_digest(&inputs(exchange))))
            .unwrap()
    };
    assert_eq!(recovered(Exchange::V3), addr("signer"));
    assert_ne!(recovered(Exchange::Ctf), addr("signer"));
}

#[tokio::test]
async fn test_place_order_sell_swaps_maker_and_taker_amounts() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true,
            "orderID": "0xsell"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    c.place_order(&order_params(0.65, 10.0, Side::Sell, OrderType::Gtc))
        .await
        .unwrap();

    // Sell: maker = shares given up, taker = pUSD received.
    let body = sent_order_body(&server).await;
    let order = &body["order"];
    assert_eq!(order["makerAmount"], "10000000");
    assert_eq!(order["takerAmount"], "6500000");
    assert_eq!(order["side"], "SELL");
}

#[tokio::test]
async fn test_place_order_fok_buy_rounds_cost_to_2dp() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true,
            "orderID": "0xfok"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    // 7 shares @ 0.123 = 0.861 pUSD. FOK market buy rounds cost to 2dp → 0.86.
    c.place_order(&order_params(0.123, 7.0, Side::Buy, OrderType::Fok))
        .await
        .unwrap();

    let body = sent_order_body(&server).await;
    assert_eq!(body["order"]["makerAmount"], "860000");
    assert_eq!(body["order"]["takerAmount"], "7000000");
    assert_eq!(body["orderType"], "FOK");
}

#[tokio::test]
async fn test_place_order_ioc_is_sent_as_fak() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true,
            "orderID": "0xfak"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    // 6.02 shares @ 0.83 = 4.9966 pUSD; a market buy's cost rounds to 2dp → 5.00.
    c.place_order(&order_params(0.83, 6.02, Side::Buy, OrderType::Ioc))
        .await
        .unwrap();

    let body = sent_order_body(&server).await;
    assert_eq!(body["orderType"], "FAK");
    assert_eq!(body["order"]["makerAmount"], "5000000");
    assert_eq!(body["order"]["takerAmount"], "6020000");
}

#[tokio::test]
async fn test_place_order_gtc_buy_keeps_cost_at_4dp() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true,
            "orderID": "0xgtc"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    // Same numbers as the FOK test, but a GTC limit buy keeps 4dp → 0.861.
    c.place_order(&order_params(0.123, 7.0, Side::Buy, OrderType::Gtc))
        .await
        .unwrap();

    let body = sent_order_body(&server).await;
    assert_eq!(body["order"]["makerAmount"], "861000");
    assert_eq!(body["order"]["takerAmount"], "7000000");
}

#[tokio::test]
async fn test_place_order_sub_cent_price_keeps_exact_cost() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true,
            "orderID": "0xtick"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    // 0.0025 tick: 10.37 × 0.9975 = 10.344075. Rounding the cost to 4dp
    // (10.3441) would imply a price off the tick.
    c.place_order(&order_params(0.9975, 10.37, Side::Buy, OrderType::Gtc))
        .await
        .unwrap();

    let body = sent_order_body(&server).await;
    assert_eq!(body["order"]["makerAmount"], "10344075");
    assert_eq!(body["order"]["takerAmount"], "10370000");
}

#[tokio::test]
async fn test_place_order_rejects_price_beyond_4_decimals() {
    let server = MockServer::start().await;
    let c = authed_client(&server);
    let err = c
        .place_order(&order_params(0.12345, 10.0, Side::Buy, OrderType::Gtc))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("4 decimals"), "{err}");
}

#[tokio::test]
async fn test_place_order_success_false_is_api_error() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": false,
            "errorMsg": "not enough balance / allowance"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    let err = c
        .place_order(&order_params(0.65, 10.0, Side::Buy, OrderType::Gtc))
        .await
        .unwrap_err();
    match err {
        AppError::Api { status, message } => {
            assert_eq!(status, 200);
            assert!(message.contains("not enough balance"), "got: {message}");
        }
        other => panic!("expected Api error, got: {other:?}"),
    }
}

#[tokio::test]
async fn test_place_order_missing_order_id_is_other_not_api() {
    let server = MockServer::start().await;

    // HTTP 200 without success:false — the order most likely landed, but we
    // can't track it. Must be AppError::Other (fate unknown): Api errors read
    // as definitely-failed, and a retry on one risks a double order.
    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "success": true
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    let err = c
        .place_order(&order_params(0.65, 10.0, Side::Buy, OrderType::Gtc))
        .await
        .unwrap_err();
    match err {
        AppError::Other(e) => assert!(e.to_string().contains("orderID"), "got: {e}"),
        other => panic!("expected Other error, got: {other:?}"),
    }
}

#[tokio::test]
async fn test_place_order_http_error_is_api_error() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": "invalid order"
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    let err = c
        .place_order(&order_params(0.65, 10.0, Side::Buy, OrderType::Gtc))
        .await
        .unwrap_err();
    match err {
        AppError::Api { status, .. } => assert_eq!(status, 400),
        other => panic!("expected Api error, got: {other:?}"),
    }
}

// ── positions (Data API v2) ───────────────────────────────────────────────────

const WALLET: &str = "0x1111111111111111111111111111111111111111";

fn v2_position(token: &str, cond: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut row = serde_json::json!({
        "token_id": token,
        "condition_id": cond,
        "title": format!("Market {cond}"),
        "outcome": "Yes",
        "current_size": 5.0,
        "total_size": 99.0,
        "avg_price": 0.4,
        "current_price": 0.5,
        "realized_pnl": 1.25,
        "unrealized_pnl": 0.5,
        "end_date": "2099-01-01",
        "negative_risk": false,
        "redeemable": false
    });
    row.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    row
}

fn v2_token(
    token: &str,
    module: &str,
    closed: bool,
    final_price: Option<f64>,
) -> serde_json::Value {
    serde_json::json!({
        "token_id": token,
        "module": module,
        "closed": closed,
        "resolved": final_price.is_some(),
        "final_price": final_price
    })
}

async fn mount_positions_pages(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/v2/positions"))
        .and(query_param("user", WALLET))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                v2_position("1", "0xopen", serde_json::json!({})),
                v2_position("2", "0xwon", serde_json::json!({"redeemable": true})),
                v2_position("3", "0xlost", serde_json::json!({"redeemable": true})),
            ],
            "pagination": {"limit": 1000, "has_more": true, "next_cursor": "c2"}
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/positions"))
        .and(query_param("user", WALLET))
        .and(query_param("cursor", "c2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                v2_position("4", "0xnegrisk", serde_json::json!({"redeemable": true, "negative_risk": true})),
                v2_position("5", "0xv2", serde_json::json!({"redeemable": true, "end_date": "1970-01-01"})),
            ],
            "pagination": {"limit": 1000, "has_more": false, "next_cursor": null}
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn test_get_positions_v2_paginates_and_maps_resolution() {
    let server = MockServer::start().await;
    mount_positions_pages(&server).await;
    Mock::given(method("GET"))
        .and(path("/v2/tokens"))
        .and(query_param("token_id", "1,2,3,4,5"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                v2_token("1", "v1_ctf", false, None),
                v2_token("2", "v1_ctf", true, Some(1.0)),
                v2_token("3", "v1_ctf", true, Some(0.0)),
                v2_token("4", "v1_ctf", true, Some(1.0)),
                v2_token("5", "binary", true, Some(1.0)),
            ]
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let ps = c.get_positions_for_address(WALLET).await.unwrap();
    let ids: Vec<&str> = ps.iter().map(|p| p.token_id.as_str()).collect();
    assert_eq!(ids, ["1", "2", "3", "4", "5"], "both pages, in order");

    let open = &ps[0];
    assert_eq!(open.market_id, "0xopen");
    assert_eq!(
        open.size, 5.0,
        "size is current_size, not lifetime total_size"
    );
    assert_eq!(open.avg_price, 0.4);
    assert_eq!(open.current_price, 0.5);
    assert_eq!(open.realized_pnl, 1.25);
    assert_eq!(open.unrealized_pnl, 0.5);
    assert_eq!(open.end_date.as_deref(), Some("2099-01-01"));
    assert!(!open.market_closed);
    assert_eq!(open.won, None);
    assert!(!open.redeemable);

    let won = &ps[1];
    assert!(won.market_closed);
    assert_eq!(won.won, Some(true));
    assert!(won.redeemable, "resolved CTF winner is redeemable");

    let lost = &ps[2];
    assert_eq!(lost.won, Some(false));
    assert!(
        !lost.redeemable,
        "a held loser is not offered for redemption"
    );

    let neg = &ps[3];
    assert!(neg.neg_risk);
    assert_eq!(neg.won, Some(true));
    assert!(!neg.redeemable, "neg-risk redemption is not supported");

    let v2 = &ps[4];
    assert_eq!(v2.won, Some(true));
    assert!(
        !v2.redeemable,
        "Protocol V2 positions can't go through CTF redeem"
    );
    assert_eq!(v2.end_date, None, "1970-01-01 is the no-date sentinel");
    assert!(v2.protocol_v2, "a non-v1_ctf module marks a V2 holding");
    assert!(
        ps[..4].iter().all(|p| !p.protocol_v2),
        "v1_ctf tokens stay V1"
    );
}

#[tokio::test]
async fn test_get_positions_v2_tokens_failure_keeps_positions() {
    let server = MockServer::start().await;
    mount_positions_pages(&server).await;
    Mock::given(method("GET"))
        .and(path("/v2/tokens"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let ps = c.get_positions_for_address(WALLET).await.unwrap();
    assert_eq!(ps.len(), 5);
    assert!(ps
        .iter()
        .all(|p| !p.market_closed && p.won.is_none() && !p.redeemable && !p.protocol_v2));
}

#[tokio::test]
async fn test_get_positions_v2_null_data_is_empty() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/positions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": null,
            "pagination": {"next_cursor": null}
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    assert!(c
        .get_positions_for_address(WALLET)
        .await
        .unwrap()
        .is_empty());
}

// ── trade history (Data API v2) ───────────────────────────────────────────────

// `trades_page.json` is a live `/v2/trades?user=…&taker_only=false` response
// from 2026-11-10, with the wallet and profile fields replaced and the third
// row's side flipped to SELL so both sides are covered.
#[tokio::test]
async fn test_get_fills_maps_v2_trades() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/trades"))
        .and(query_param("user", WALLET))
        .and(query_param("limit", "3"))
        .and(query_param("taker_only", "false"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fixture("trades_page.json")))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let fills = c.get_fills_for_address(WALLET, 3).await.unwrap();
    assert_eq!(fills.len(), 3, "newest first, as served");

    let buy = &fills[0];
    assert_eq!(buy.timestamp, 1794327802);
    assert_eq!(
        buy.market,
        "Game Handicap: GEN (-1.5) vs Bilibili Gaming (+1.5)"
    );
    assert_eq!(buy.outcome, "Gen.G");
    assert_eq!(buy.side, Side::Buy);
    assert!((buy.price - 0.42).abs() < 1e-6);
    assert!((buy.size - 517.24138).abs() < 1e-9);
    // What a strategy needs to trade the same outcome.
    assert_eq!(
        buy.token_id,
        "98451741212126613864550285351613662055779226928166302238227418580630876973049"
    );
    assert_eq!(
        buy.condition_id,
        "0xae9826277177e60ff95ac6c149da01956a9d341650c1cfede6a9e5efb8704dba"
    );
    assert_eq!(buy.event_slug, "lol-blg-gen-2026-11-14");

    assert_eq!(fills[2].side, Side::Sell);
    assert_eq!(fills[2].outcome, "FURIA");
}

#[tokio::test]
async fn test_closed_realized_pnl_sums_every_page() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v2/positions"))
        .and(query_param("user", WALLET))
        .and(query_param("status", "CLOSED"))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                v2_position("1", "0xa", serde_json::json!({"current_size": 0.0, "realized_pnl": 12.5})),
                v2_position("2", "0xb", serde_json::json!({"current_size": 0.0, "realized_pnl": -4.0})),
            ],
            "pagination": {"limit": 1000, "has_more": true, "next_cursor": "c2"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/positions"))
        .and(query_param("user", WALLET))
        .and(query_param("status", "CLOSED"))
        .and(query_param("cursor", "c2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                v2_position("3", "0xc", serde_json::json!({"current_size": 0.0, "realized_pnl": "1.5"})),
            ],
            "pagination": {"limit": 1000, "has_more": false, "next_cursor": null}
        })))
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let realized = c.get_closed_realized_pnl_for_address(WALLET).await.unwrap();
    assert_eq!(realized, Some(10.0));
}

// ── replace_order (amend: cancel, then place) ─────────────────────────────────

const OLD_ORDER: &str = "0xold";

/// A CLOB answering `DELETE /order` with `cancel` and `POST /order` with `place`.
async fn replace_server(cancel: ResponseTemplate, place: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/order"))
        .respond_with(cancel)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/order"))
        .respond_with(place)
        .mount(&server)
        .await;
    server
}

fn cancelled_ok() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(serde_json::json!({"canceled": [OLD_ORDER], "not_canceled": {}}))
}

fn placed_ok() -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_json(serde_json::json!({"success": true, "orderID": "0xnew"}))
}

fn replacement() -> PlaceOrderParams {
    order_params(0.63, 60.0, Side::Buy, OrderType::Gtc)
}

/// The methods of the requests the server saw, in order.
async fn request_methods(server: &MockServer) -> Vec<String> {
    let reqs = server.received_requests().await.expect("requests recorded");
    reqs.iter().map(|r| r.method.to_string()).collect()
}

#[tokio::test]
async fn test_cancel_order_fails_when_the_exchange_lists_it_as_not_cancelled() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path("/order"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "canceled": [],
            "not_canceled": {"0xgone": "order already filled"}
        })))
        .mount(&server)
        .await;
    let c = authed_client(&server);

    let err = c.cancel_order("0xgone").await.unwrap_err();
    assert!(err.to_string().contains("already filled"), "{err}");
    // An order the response does not refuse is a cancel, whatever else it lists.
    c.cancel_order("0xother").await.unwrap();
}

#[tokio::test]
async fn test_replace_order_cancels_then_places() {
    let server = replace_server(cancelled_ok(), placed_ok()).await;
    let c = authed_client(&server);
    let id = c.replace_order(OLD_ORDER, &replacement()).await.unwrap();
    assert_eq!(id, "0xnew");
    assert_eq!(request_methods(&server).await, ["DELETE", "POST"]);
    let reqs = server.received_requests().await.unwrap();
    let cancel: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(cancel["orderID"], OLD_ORDER);
    let placed: serde_json::Value = serde_json::from_slice(&reqs[1].body).unwrap();
    assert_eq!(placed["order"]["takerAmount"], "60000000");
}

#[tokio::test]
async fn test_replace_order_places_nothing_when_the_cancel_fails() {
    let refused = ResponseTemplate::new(400).set_body_json(serde_json::json!({"error": "nope"}));
    let server = replace_server(refused, placed_ok()).await;
    let c = authed_client(&server);
    let err = c
        .replace_order(OLD_ORDER, &replacement())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            poly::client::ReplaceError::Cancel(AppError::Api { status: 400, .. })
        ),
        "{err:?}"
    );
    assert_eq!(request_methods(&server).await, ["DELETE"]);
}

#[tokio::test]
async fn test_replace_order_places_nothing_when_the_order_was_not_cancelled() {
    // HTTP 200, but the exchange did not cancel it — it filled meanwhile —
    // or did not say that it had.
    let already_matched =
        serde_json::json!({"canceled": [], "not_canceled": {OLD_ORDER: "order already matched"}});
    for body in [
        already_matched.clone(),
        serde_json::json!({"canceled": ["0xanother"], "not_canceled": {}}),
        serde_json::json!({}),
    ] {
        let unconfirmed = ResponseTemplate::new(200).set_body_json(body.clone());
        let server = replace_server(unconfirmed, placed_ok()).await;
        let c = authed_client(&server);
        let err = c
            .replace_order(OLD_ORDER, &replacement())
            .await
            .unwrap_err();
        let poly::client::ReplaceError::Cancel(err) = err else {
            panic!("{body}: expected a cancel failure, got {err:?}");
        };
        if body == already_matched {
            assert_eq!(
                err.to_string(),
                "order not cancelled: order already matched"
            );
        }
        assert_eq!(request_methods(&server).await, ["DELETE"], "{body}");
    }
}

#[tokio::test]
async fn test_replace_order_reports_a_failed_placement_after_the_cancel() {
    let rejected = ResponseTemplate::new(400)
        .set_body_json(serde_json::json!({"error": "not enough balance"}));
    let server = replace_server(cancelled_ok(), rejected).await;
    let c = authed_client(&server);
    let err = c
        .replace_order(OLD_ORDER, &replacement())
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            poly::client::ReplaceError::Place(AppError::Api { status: 400, .. })
        ),
        "{err:?}"
    );
    assert_eq!(request_methods(&server).await, ["DELETE", "POST"]);
}

// ── get_taker_fee_rate ────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_taker_fee_rate_reads_the_fee_schedule() {
    let cases = [
        // The schedule's rate, not the 1000 the base-fee fields carry.
        (
            r#"[{"takerBaseFee":1000,"feesEnabled":true,"feeSchedule":{"rate":0.05,"exponent":1}}]"#,
            Some(0.05),
        ),
        (
            r#"[{"feesEnabled":true,"feeSchedule":{"rate":"0.07"}}]"#,
            Some(0.07),
        ),
        (
            r#"[{"feesEnabled":false,"feeSchedule":{"rate":0.05}}]"#,
            Some(0.0),
        ),
        (r#"[{"conditionId":"0xc"}]"#, Some(0.0)),
        ("[]", None),
    ];
    for (body, expected) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(query_param("condition_ids", "0xc"))
            .and(query_param("closed", "false"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let c = client(&server.uri(), &server.uri(), &server.uri());
        assert_eq!(
            c.get_taker_fee_rate("0xc").await.unwrap(),
            expected,
            "{body}"
        );
    }
}

// ── get_fee_rate ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_fee_rate_is_the_schedule_rate_in_bps() {
    let cases = [
        // 5%, whatever the base-fee fields say.
        (
            r#"[{"takerBaseFee":1000,"feesEnabled":true,"feeSchedule":{"rate":0.05,"exponent":1}}]"#,
            Some(500),
        ),
        (
            r#"[{"feesEnabled":false,"feeSchedule":{"rate":0.05}}]"#,
            Some(0),
        ),
        ("[]", None),
    ];
    for (body, expected) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/markets"))
            .and(query_param("clob_token_ids", "77"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        // The CLOB's base fee is not the rate and must not be read.
        Mock::given(method("GET"))
            .and(path("/fee-rate"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "base_fee": 1000 })),
            )
            .mount(&server)
            .await;
        let c = client(&server.uri(), &server.uri(), &server.uri());
        assert_eq!(c.get_fee_rate("77").await, expected, "{body}");
    }
}

// ── get_reward_rate ───────────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_reward_rate_sums_the_pools_of_one_market() {
    let cases = [
        (
            r#"{"data":[{"condition_id":"0xc","rewards_config":[{"rate_per_day":100},{"rate_per_day":2.5}]}]}"#,
            102.5,
        ),
        (
            r#"{"data":[{"condition_id":"0xc","rewards_config":[]}]}"#,
            0.0,
        ),
        (r#"{"data":[],"next_cursor":"LTE="}"#, 0.0),
    ];
    for (body, expected) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rewards/markets/0xc"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let c = client(&server.uri(), &server.uri(), &server.uri());
        assert_eq!(c.get_reward_rate("0xc").await.unwrap(), expected, "{body}");
    }
}

// ── get_reward_earnings ───────────────────────────────────────────────────────

#[tokio::test]
async fn test_get_reward_earnings_lists_the_markets_that_paid_most_first() {
    let server = MockServer::start().await;
    // One row per market and asset, trimmed from a live `/rewards/user`
    // response (2026-12-11).
    let row = |id: &str, earned: f64| {
        serde_json::json!({
            "date": "2026-11-11T00:00:00Z",
            "condition_id": id,
            "asset_address": "0x2791Bca1f2de4661ED88A30C99A7a9449Aa84174",
            "maker_address": "0xa14A6148d09814c9C7549CEDDD8d6cB4b2dfb750",
            "earnings": earned,
            "asset_rate": 0.999724,
        })
    };
    Mock::given(method("GET"))
        .and(path("/rewards/user"))
        .and(query_param("date", "2026-11-11"))
        .and(query_param("signature_type", "0"))
        .and(query_param("next_cursor", "MTAw"))
        .and(header_exists("POLY_SIGNATURE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [row("c", 4.0), row("c", 0.5), row("d", 0.0)],
            "next_cursor": "LTE=",
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/rewards/user"))
        .and(query_param("date", "2026-11-11"))
        .and(query_param("signature_type", "0"))
        .and(header_exists("POLY_SIGNATURE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [row("b", 1.25)],
            "next_cursor": "MTAw",
        })))
        .mount(&server)
        .await;

    let earned = authed_client(&server)
        .get_reward_earnings("2026-11-11")
        .await
        .unwrap();

    let got: Vec<(&str, f64)> = earned
        .iter()
        .map(|e| (e.condition_id.as_str(), e.usd))
        .collect();
    // Two assets of one market add up; a market that paid nothing is left out.
    assert_eq!(got, [("c", 4.5), ("b", 1.25)]);
}

#[tokio::test]
async fn test_get_questions_asks_for_closed_markets_only_when_open_ones_miss() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("closed", "false"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "conditionId": "a", "question": "Open?" },
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("closed", "true"))
        .and(query_param("condition_ids", "b"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "conditionId": "b", "question": "Closed?" },
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let c = client(&server.uri(), &server.uri(), &server.uri());
    let ids = ["a", "b", "z"].map(String::from);
    let questions = c.get_questions(&ids).await.unwrap();

    assert_eq!(questions.len(), 2);
    assert_eq!(questions["a"], "Open?");
    assert_eq!(questions["b"], "Closed?");
}

#[tokio::test]
async fn test_get_reward_earnings_needs_credentials() {
    let server = MockServer::start().await;
    let c = client(&server.uri(), &server.uri(), &server.uri());
    assert!(c.get_reward_earnings("2026-11-11").await.is_err());
}

#[tokio::test]
async fn test_open_orders_read_the_numeric_created_at_the_clob_sends() {
    let server = MockServer::start().await;
    // Trimmed from a live `/data/orders?status=live` response (2026-12-09).
    let order = serde_json::json!({
        "asset_id": TEST_TOKEN_ID,
        "created_at": 1796826305,
        "expiration": "1796826603",
        "id": "0xabc",
        "market": "0xdbe9",
        "order_type": "GTD",
        "original_size": "5",
        "outcome": "Yes",
        "price": "0.2",
        "side": "BUY",
        "size_matched": "0",
        "status": "LIVE"
    });
    Mock::given(method("GET"))
        .and(path("/data/orders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 1, "data": [order], "limit": 5000, "next_cursor": "LTE="
        })))
        .mount(&server)
        .await;

    let c = authed_client(&server);
    for orders in [
        c.get_open_orders().await.unwrap(),
        c.get_order_history(20).await.unwrap(),
    ] {
        assert_eq!(orders.len(), 1, "the order is listed");
        assert_eq!(orders[0].id, "0xabc");
        assert_eq!(orders[0].created_at, "2026-12-09T14:25:05+00:00");
    }
}

#[tokio::test]
async fn rewards_paid_are_summed_by_the_day_they_were_earned_on() {
    let server = MockServer::start().await;
    // Paid just after midnight UTC for the day before, now and then in two
    // batches.
    let row = |at: &str, usd: serde_json::Value| {
        let at: chrono::DateTime<chrono::Utc> = at.parse().unwrap();
        serde_json::json!({ "type": "REWARD", "usdc_size": usd, "timestamp": at.timestamp() })
    };
    Mock::given(method("GET"))
        .and(path("/v2/activity"))
        .and(query_param("type", "REWARD"))
        .and(query_param_is_missing("cursor"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                row("2026-12-17T00:15:42Z", 0.25.into()),
                row("2026-12-17T00:00:05Z", 1.04.into()),
            ],
            "pagination": { "next_cursor": "p2" }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v2/activity"))
        .and(query_param("cursor", "p2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [row("2026-12-12T00:00:07Z", "1.2071".into())],
            "pagination": { "next_cursor": null }
        })))
        .mount(&server)
        .await;
    let paid = authed_client(&server).get_rewards_paid().await.unwrap();
    let day = |d: &str| d.parse::<chrono::NaiveDate>().unwrap();
    assert_eq!(
        paid,
        [(day("2026-12-11"), 1.2071), (day("2026-12-16"), 1.29)].into()
    );
}
