//! Integration tests for the TUI WebSocket spawners.
//!
//! These tests exercise the WS code paths against a local in-process WS server
//! (built on `tokio_tungstenite::accept_async`) so we can verify protocol
//! framing, event emission, and HTTP fallback without touching the real
//! Polymarket endpoints.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use poly::auth::ClobAuth;
use poly::client::PolyClient;
use poly::tui::tasks::{
    spawn_ws_list_prices_at_url, spawn_ws_order_book_at_url, spawn_ws_user_channel_at_url,
};
use poly::tui::AppEvent;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ── helpers ───────────────────────────────────────────────────────────────────

/// Bind an ephemeral local TCP listener and return (listener, ws://… URL).
async fn bind_ws_server() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("ws://{}/", addr);
    (listener, url)
}

/// Wait for a single AppEvent matching the predicate, with a 5 s timeout.
async fn next_matching<F: Fn(&AppEvent) -> bool>(
    rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    pred: F,
) -> AppEvent {
    let timeout = tokio::time::sleep(Duration::from_secs(5));
    tokio::pin!(timeout);
    loop {
        tokio::select! {
            _ = &mut timeout => panic!("timed out waiting for matching AppEvent"),
            ev = rx.recv() => {
                let ev = ev.expect("channel closed before matching event");
                if pred(&ev) {
                    return ev;
                }
            }
        }
    }
}

fn dummy_client() -> Arc<PolyClient> {
    // Tests that drive only the WS path don't actually use the client.
    Arc::new(PolyClient::new_test(
        "http://127.0.0.1:1",
        "http://127.0.0.1:1",
        "http://127.0.0.1:1",
    ))
}

// ── ws_order_book ────────────────────────────────────────────────────────────

#[tokio::test]
async fn ws_order_book_sends_subscribe_with_token_ids() {
    let (listener, url) = bind_ws_server().await;

    let (tx, _rx) = mpsc::unbounded_channel::<AppEvent>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    spawn_ws_order_book_at_url(
        dummy_client(),
        tx,
        vec![
            ("Yes".into(), "111111".into()),
            ("No".into(), "222222".into()),
        ],
        cancel_rx,
        url,
    );

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("no subscribe within timeout")
        .expect("ws stream ended")
        .expect("ws read error");

    let text = match msg {
        Message::Text(t) => t,
        other => panic!("expected text frame, got {:?}", other),
    };
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["type"], "market");
    let ids = parsed["assets_ids"].as_array().unwrap();
    let id_strs: Vec<&str> = ids.iter().map(|v| v.as_str().unwrap()).collect();
    assert!(id_strs.contains(&"111111"));
    assert!(id_strs.contains(&"222222"));
}

#[tokio::test]
async fn ws_order_book_emits_event_on_book_frame() {
    let (listener, url) = bind_ws_server().await;

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    spawn_ws_order_book_at_url(
        dummy_client(),
        tx,
        vec![("Yes".into(), "111111".into())],
        cancel_rx,
        url,
    );

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

    // Drain the subscribe frame.
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;

    // Send a synthetic book snapshot for token 111111.
    let book_frame = serde_json::json!({
        "type": "book",
        "asset_id": "111111",
        "bids": [
            { "price": "0.74", "size": "100.0" },
            { "price": "0.73", "size": "200.0" }
        ],
        "asks": [
            { "price": "0.75", "size": "150.0" },
            { "price": "0.76", "size": "300.0" }
        ]
    })
    .to_string();
    ws.send(Message::Text(book_frame.into())).await.unwrap();

    let ev = next_matching(&mut rx, |e| matches!(e, AppEvent::OrderBookUpdated(_))).await;
    let books = match ev {
        AppEvent::OrderBookUpdated(b) => b,
        _ => unreachable!(),
    };
    assert_eq!(books.len(), 1);
    let (label, book) = &books[0];
    assert_eq!(label, "Yes");
    assert_eq!(book.token_id, "111111");
    assert_eq!(book.bids.len(), 2);
    assert_eq!(book.asks.len(), 2);
    // Bids sorted descending, asks ascending.
    assert!(book.bids[0].price > book.bids[1].price);
    assert!(book.asks[0].price < book.asks[1].price);
    assert!((book.bids[0].price - 0.74).abs() < 1e-6);
    assert!((book.asks[0].price - 0.75).abs() < 1e-6);
}

/// Frames in the shape the live market channel sends (captured 2026-11-10):
/// the type is `event_type`, the initial books come as one array, deltas as
/// `price_change`, and fills as `last_trade_price` with a millisecond stamp.
#[tokio::test]
async fn ws_order_book_follows_live_frames_and_reports_trades() {
    let (listener, url) = bind_ws_server().await;

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    spawn_ws_order_book_at_url(
        dummy_client(),
        tx,
        vec![("Yes".into(), "111111".into())],
        cancel_rx,
        url,
    );

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;

    let snapshot = serde_json::json!([{
        "market": "0xabc",
        "asset_id": "111111",
        "timestamp": "1794328721029",
        "hash": "f0941543d10eaf4c503bf72e75121c757f9c965d",
        "bids": [{ "price": "0.041", "size": "100" }, { "price": "0.042", "size": "200" }],
        "asks": [{ "price": "0.046", "size": "300" }, { "price": "0.045", "size": "400" }],
        "tick_size": "0.001",
        "event_type": "book",
        "last_trade_price": "0.045"
    }]);
    ws.send(Message::Text(snapshot.to_string().into()))
        .await
        .unwrap();
    let books = |ev| match ev {
        AppEvent::OrderBookUpdated(b) => b,
        _ => unreachable!(),
    };
    let first = books(next_matching(&mut rx, |e| matches!(e, AppEvent::OrderBookUpdated(_))).await);
    assert!((first[0].1.bids[0].price - 0.042).abs() < 1e-9);
    assert!((first[0].1.asks[0].price - 0.045).abs() < 1e-9);

    // A new best bid, a resized ask and a cancelled bid; the other token's
    // half of the message is not ours.
    let change = |asset: &str, price: &str, size: &str, side: &str| {
        serde_json::json!({
            "asset_id": asset, "price": price, "size": size, "side": side,
            "hash": "7b331084962fed9ca31bbacdba06e5b8beb0d8cb",
            "best_bid": "0.043", "best_ask": "0.045"
        })
    };
    let delta = serde_json::json!({
        "market": "0xabc",
        "price_changes": [
            change("111111", "0.043", "50", "BUY"),
            change("111111", "0.045", "150.5", "SELL"),
            change("111111", "0.041", "0", "BUY"),
            change("222222", "0.957", "50", "SELL"),
        ],
        "timestamp": "1794328736862",
        "event_type": "price_change"
    });
    ws.send(Message::Text(delta.to_string().into()))
        .await
        .unwrap();
    let next = books(next_matching(&mut rx, |e| matches!(e, AppEvent::OrderBookUpdated(_))).await);
    let levels = |l: &[poly::types::PriceLevel]| -> Vec<(f64, f64)> {
        l.iter().map(|l| (l.price, l.size)).collect()
    };
    assert_eq!(levels(&next[0].1.bids), [(0.043, 50.0), (0.042, 200.0)]);
    assert_eq!(levels(&next[0].1.asks), [(0.045, 150.5), (0.046, 300.0)]);

    let fill = serde_json::json!({
        "market": "0xabc",
        "asset_id": "111111",
        "price": "0.959",
        "size": "402.45",
        "fee_rate_bps": "0",
        "side": "BUY",
        "timestamp": "1794328793550",
        "event_type": "last_trade_price",
        "transaction_hash": "0x01"
    });
    ws.send(Message::Text(fill.to_string().into()))
        .await
        .unwrap();
    match next_matching(&mut rx, |e| matches!(e, AppEvent::TradeReceived(..))).await {
        AppEvent::TradeReceived(condition_id, trade) => {
            assert_eq!(condition_id, "0xabc");
            assert_eq!(
                trade,
                poly::types::Trade {
                    token_id: "111111".into(),
                    timestamp: 1794328793,
                    price: 0.959,
                    size: 402.45,
                    side: Some(poly::types::Side::Buy),
                }
            );
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn ws_order_book_falls_back_to_http_on_connect_failure() {
    // WireMock serves the order-book HTTP endpoint that the fallback loop hits.
    let http = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/book"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{
                "asset_id":"111111",
                "bids":[{"price":"0.55","size":"50"}],
                "asks":[{"price":"0.57","size":"60"}]
            }"#,
        ))
        .mount(&http)
        .await;

    let client = Arc::new(PolyClient::new_test(&http.uri(), &http.uri(), &http.uri()));

    // Point WS at a port nothing is listening on → connect_async returns
    // ECONNREFUSED immediately on loopback → fallback loop kicks in.
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener); // close it; OS will refuse immediately
    let dead_url = format!("ws://{}/", dead_addr);

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    spawn_ws_order_book_at_url(
        client,
        tx,
        vec![("Yes".into(), "111111".into())],
        cancel_rx,
        dead_url,
    );

    // Fallback loop sleeps 10 s between iterations. Wait up to 15 s for the
    // first HTTP poll to land.
    let timeout = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(timeout);
    loop {
        tokio::select! {
            _ = &mut timeout => panic!("HTTP fallback never delivered an OrderBookUpdated"),
            ev = rx.recv() => {
                if let Some(AppEvent::OrderBookUpdated(books)) = ev {
                    assert_eq!(books.len(), 1);
                    assert_eq!(books[0].1.token_id, "111111");
                    assert_eq!(books[0].1.bids.len(), 1);
                    assert!((books[0].1.bids[0].price - 0.55).abs() < 1e-6);
                    return;
                }
            }
        }
    }
}

// ── ws_user_channel ──────────────────────────────────────────────────────────

#[tokio::test]
async fn ws_user_channel_sends_auth_then_emits_connected() {
    let (listener, url) = bind_ws_server().await;

    let auth = ClobAuth::new("api-key".into(), "secret".into(), "passphrase".into());

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    spawn_ws_user_channel_at_url(auth, tx, cancel_rx, url);

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("no auth within timeout")
        .expect("ws stream ended")
        .expect("ws read error");

    let text = match msg {
        Message::Text(t) => t,
        other => panic!("expected text frame, got {:?}", other),
    };
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["type"], "user");
    assert_eq!(parsed["auth"]["apiKey"], "api-key");
    assert_eq!(parsed["auth"]["secret"], "secret");
    assert_eq!(parsed["auth"]["passphrase"], "passphrase");

    let ev = next_matching(&mut rx, |e| matches!(e, AppEvent::UserWsConnected)).await;
    assert!(matches!(ev, AppEvent::UserWsConnected));

    // Send a synthetic order update and verify it propagates.
    let frame = serde_json::json!({
        "id": "order-abc",
        "status": "MATCHED"
    })
    .to_string();
    ws.send(Message::Text(frame.into())).await.unwrap();

    let ev = next_matching(&mut rx, |e| matches!(e, AppEvent::UserOrderUpdate(_, _))).await;
    match ev {
        AppEvent::UserOrderUpdate(id, status) => {
            assert_eq!(id, "order-abc");
            assert_eq!(status, "MATCHED");
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn ws_user_channel_emits_disconnected_on_close() {
    let (listener, url) = bind_ws_server().await;

    let auth = ClobAuth::new("k".into(), "s".into(), "p".into());

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    spawn_ws_user_channel_at_url(auth, tx, cancel_rx, url);

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

    // Wait for the auth frame, confirm Connected fires, then drop the stream
    // to force EOF on the client side (the user-WS code doesn't reciprocate
    // a Close frame on its own, so a graceful close would hang).
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
    let _connected = next_matching(&mut rx, |e| matches!(e, AppEvent::UserWsConnected)).await;
    drop(ws);
    let _disconnected = next_matching(&mut rx, |e| matches!(e, AppEvent::UserWsDisconnected)).await;
}

// ── ws_list_prices ───────────────────────────────────────────────────────────

type ServerWs = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

fn list_market(id: &str) -> poly::types::Market {
    let outcome = |name: &str| poly::types::Outcome {
        name: name.into(),
        token_id: format!("{id}-{}", name.to_lowercase()),
        price: 0.50,
        bid: 0.0,
        ask: 0.0,
        bid_depth: 0.0,
        ask_depth: 0.0,
    };
    poly::types::Market {
        condition_id: id.into(),
        question: id.into(),
        description: None,
        slug: id.into(),
        group_slug: String::new(),
        event_id: String::new(),
        event_slug: String::new(),
        event_title: String::new(),
        group_item_title: String::new(),
        status: poly::types::MarketStatus::Active,
        end_date: None,
        volume: 0.0,
        liquidity: 0.0,
        outcomes: vec![outcome("Yes"), outcome("No")],
        category: None,
        tags: vec![],
        neg_risk: false,
        best_bid: Some(0.49),
        best_ask: Some(0.51),
        day_change: None,
        volume_24h: 0.0,
    }
}

/// An `App` holding markets `a` and `b`, with no starred markets or positions.
fn list_app() -> poly::tui::App {
    let mut app = poly::tui::App::new();
    app.watchlist.clear();
    app.markets = vec![list_market("a"), list_market("b")];
    app.rebuild_filter();
    app
}

/// Next JSON text frame from the client, skipping `PING` keepalives.
async fn next_json(ws: &mut ServerWs) -> serde_json::Value {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("no frame within timeout")
            .expect("ws stream ended")
            .expect("ws read error");
        if let Message::Text(t) = msg {
            if let Ok(v) = serde_json::from_str(&t) {
                return v;
            }
        }
    }
}

/// Start the list feed against a local server. Returns the accepted socket,
/// the opening subscribe frame, the event receiver, and the asset-set and
/// cancel senders (dropping either stops the task).
async fn list_feed(
    assets: &[&str],
) -> (
    ServerWs,
    serde_json::Value,
    mpsc::UnboundedReceiver<AppEvent>,
    watch::Sender<Vec<String>>,
    watch::Sender<bool>,
) {
    let (listener, url) = bind_ws_server().await;
    let (tx, rx) = mpsc::unbounded_channel::<AppEvent>();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let (assets_tx, assets_rx) =
        watch::channel(assets.iter().map(|s| s.to_string()).collect::<Vec<_>>());

    spawn_ws_list_prices_at_url(tx, assets_rx, cancel_rx, url);

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    let subscribe = next_json(&mut ws).await;
    (ws, subscribe, rx, assets_tx, cancel_tx)
}

async fn next_quotes(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> poly::tui::ListQuotes {
    match next_matching(rx, |e| matches!(e, AppEvent::ListQuotes(_))).await {
        AppEvent::ListQuotes(q) => q,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn ws_list_prices_top_of_book_update_changes_the_right_market() {
    let (mut ws, subscribe, mut rx, _assets_tx, _cancel_tx) = list_feed(&["a-yes", "b-yes"]).await;
    assert_eq!(subscribe["type"], "market");
    assert_eq!(subscribe["custom_feature_enabled"], true);
    assert_eq!(
        subscribe["assets_ids"],
        serde_json::json!(["a-yes", "b-yes"])
    );
    next_matching(&mut rx, |e| matches!(e, AppEvent::ListWsConnected)).await;

    // Shape as observed on the live feed (2026-11-10).
    let frame = serde_json::json!({
        "market": "0xb",
        "asset_id": "b-yes",
        "best_bid": "0.71",
        "best_ask": "0.73",
        "spread": "0.02",
        "timestamp": "1794328671801",
        "event_type": "best_bid_ask"
    })
    .to_string();
    ws.send(Message::Text(frame.into())).await.unwrap();

    let mut app = list_app();
    app.apply_list_quotes(&next_quotes(&mut rx).await);

    let (a, b) = (&app.markets[0], &app.markets[1]);
    assert_eq!((b.best_bid, b.best_ask), (Some(0.71), Some(0.73)));
    assert!((b.outcomes[0].price - 0.72).abs() < 1e-9);
    assert!((b.outcomes[1].price - 0.28).abs() < 1e-9);
    assert_eq!((a.best_bid, a.best_ask), (Some(0.49), Some(0.51)));
    assert!((a.outcomes[0].price - 0.50).abs() < 1e-9);
}

#[tokio::test]
async fn ws_list_prices_complements_a_second_outcome_token() {
    let (mut ws, _subscribe, mut rx, _assets_tx, _cancel_tx) = list_feed(&["a-no"]).await;

    // A `price_change` carrying only the No token: bid 0.24 / ask 0.26 on No
    // is bid 0.74 / ask 0.76 on Yes.
    let frame = serde_json::json!({
        "market": "0xa",
        "price_changes": [{
            "asset_id": "a-no",
            "price": "0.24",
            "size": "348",
            "side": "BUY",
            "hash": "0e59",
            "best_bid": "0.24",
            "best_ask": "0.26"
        }],
        "timestamp": "1794328671582",
        "event_type": "price_change"
    })
    .to_string();
    ws.send(Message::Text(frame.into())).await.unwrap();

    let mut app = list_app();
    app.positions = vec![poly::types::Position {
        market_id: "a".into(),
        market_question: "a".into(),
        outcome: "No".into(),
        token_id: "a-no".into(),
        size: 10.0,
        avg_price: 0.20,
        current_price: 0.50,
        realized_pnl: 0.0,
        unrealized_pnl: 3.0,
        end_date: None,
        neg_risk: false,
        market_closed: false,
        won: None,
        redeemable: false,
        protocol_v2: false,
    }];
    app.apply_list_quotes(&next_quotes(&mut rx).await);

    let a = &app.markets[0];
    assert!((a.best_bid.unwrap() - 0.74).abs() < 1e-9);
    assert!((a.best_ask.unwrap() - 0.76).abs() < 1e-9);
    assert!((a.outcomes[0].price - 0.75).abs() < 1e-9);
    assert!((a.outcomes[1].price - 0.25).abs() < 1e-9);
    // The held No position is priced off its own token, uncomplemented.
    assert!((app.positions[0].current_price - 0.25).abs() < 1e-9);
    assert!((app.positions[0].unrealized_pnl - 0.5).abs() < 1e-9);
    // Market `b` saw no quote.
    assert_eq!(app.markets[1].best_bid, Some(0.49));
}

#[tokio::test]
async fn ws_list_prices_book_snapshot_sets_top_of_book() {
    let (mut ws, _subscribe, mut rx, _assets_tx, _cancel_tx) = list_feed(&["a-yes"]).await;

    // The feed lists bids ascending and asks descending — best level last.
    let frame = serde_json::json!([{
        "market": "0xa",
        "asset_id": "a-yes",
        "bids": [{ "price": "0.58", "size": "10" }, { "price": "0.59", "size": "20" }],
        "asks": [{ "price": "0.62", "size": "10" }, { "price": "0.61", "size": "20" }],
        "event_type": "book"
    }])
    .to_string();
    ws.send(Message::Text(frame.into())).await.unwrap();

    let mut app = list_app();
    app.apply_list_quotes(&next_quotes(&mut rx).await);
    let a = &app.markets[0];
    assert_eq!((a.best_bid, a.best_ask), (Some(0.59), Some(0.61)));
}

#[tokio::test]
async fn ws_list_prices_resubscribes_on_the_open_connection_when_the_set_changes() {
    let (mut ws, _subscribe, _rx, assets_tx, _cancel_tx) = list_feed(&["a-yes", "b-yes"]).await;

    assets_tx
        .send(vec!["b-yes".to_string(), "c-yes".to_string()])
        .unwrap();

    // Same socket, no reconnect: drop what left the set, add what joined it.
    let unsubscribe = next_json(&mut ws).await;
    assert_eq!(unsubscribe["operation"], "unsubscribe");
    assert_eq!(unsubscribe["assets_ids"], serde_json::json!(["a-yes"]));
    let subscribe = next_json(&mut ws).await;
    assert_eq!(subscribe["operation"], "subscribe");
    assert_eq!(subscribe["assets_ids"], serde_json::json!(["c-yes"]));
}

#[tokio::test]
async fn ws_list_prices_reports_disconnect() {
    let (ws, _subscribe, mut rx, _assets_tx, _cancel_tx) = list_feed(&["a-yes"]).await;
    next_matching(&mut rx, |e| matches!(e, AppEvent::ListWsConnected)).await;
    drop(ws);
    next_matching(&mut rx, |e| matches!(e, AppEvent::ListWsDisconnected)).await;
}

#[test]
fn list_feed_covers_rows_near_the_selection_starred_markets_and_open_positions() {
    let mut app = poly::tui::App::new();
    app.watchlist.clear();
    app.markets = (0..300).map(|i| list_market(&format!("m{i:03}"))).collect();
    app.rebuild_filter();
    app.market_list_state.select(Some(0));
    app.watchlist.insert("m250".into());
    let position = |token: &str, closed: bool| poly::types::Position {
        market_id: "x".into(),
        market_question: "x".into(),
        outcome: "No".into(),
        token_id: token.into(),
        size: 10.0,
        avg_price: 0.20,
        current_price: 0.50,
        realized_pnl: 0.0,
        unrealized_pnl: 3.0,
        end_date: None,
        neg_risk: false,
        market_closed: closed,
        won: None,
        redeemable: false,
        protocol_v2: false,
    };
    app.positions = vec![position("held-no", false), position("settled-no", true)];

    let assets = app.list_feed_assets();
    let has = |id: &str| assets.iter().any(|a| a == id);
    assert!(
        has("m000-yes") && has("m050-yes"),
        "rows near the selection"
    );
    assert!(!has("m051-yes"), "rows far from the selection are left out");
    assert!(
        !has("m000-no"),
        "one token per market: the other is its complement"
    );
    assert!(has("m250-yes"), "starred market off screen");
    assert!(has("held-no") && !has("settled-no"), "open positions only");

    // Scrolling moves the window.
    app.market_list_state.select(Some(200));
    let assets = app.list_feed_assets();
    assert!(assets.iter().any(|a| a == "m150-yes") && !assets.iter().any(|a| a == "m000-yes"));
    assert!(assets.len() <= poly::tui::LIST_FEED_MAX_ASSETS);
}
