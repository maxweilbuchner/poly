//! `poly collect` passes against a mocked Gamma API.
//!
//! Every test points `XDG_DATA_HOME` at a fresh temp directory, so the
//! database and `snapshot_meta.json` it touches are never the real ones.
//! Tests are serialized via a Mutex because XDG_DATA_HOME is process-global.

use std::sync::Arc;

use poly::client::PolyClient;
use poly::collect::{collect_once, SNAPSHOT_INTERVAL_SECS};
use poly::persist::{self, SnapshotMeta};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Points `XDG_DATA_HOME` at a fresh temp directory for the guard's lifetime.
async fn temp_data_dir() -> (tokio::sync::MutexGuard<'static, ()>, tempfile::TempDir) {
    let guard = ENV_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("XDG_DATA_HOME", dir.path()) };
    assert!(persist::db_path().starts_with(dir.path()));
    (guard, dir)
}

/// The two active markets (two outcomes each) of `markets_page.json` as the
/// only keyset page.
fn active_page() -> ResponseTemplate {
    let markets = std::fs::read_to_string("tests/fixtures/markets_page.json").unwrap();
    ResponseTemplate::new(200).set_body_string(format!(r#"{{"markets":{markets}}}"#))
}

/// A one-market keyset page; `volume_24h` of 0 is a market nobody traded today.
fn one_market_page(id: &str, volume_24h: f64, next_cursor: Option<&str>) -> ResponseTemplate {
    let cursor = next_cursor
        .map(|c| format!(r#","next_cursor":"{c}""#))
        .unwrap_or_default();
    ResponseTemplate::new(200).set_body_string(format!(
        r#"{{"markets":[{{"conditionId":"{id}","question":"{id}?","slug":"{id}","active":true,
             "volume24hr":{volume_24h},"outcomes":"[\"Yes\",\"No\"]",
             "outcomePrices":"[\"0.5\",\"0.5\"]","clobTokenIds":"[\"5\",\"6\"]"}}]{cursor}}}"#
    ))
}

async fn mount_resolved(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("closed", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"markets":[{"conditionId":"0xres1","question":"Resolved?","slug":"resolved",
                 "endDate":"2026-11-01T00:00:00Z","outcomes":"[\"Yes\",\"No\"]",
                 "outcomePrices":"[\"1\",\"0\"]","clobTokenIds":"[\"111\",\"222\"]"}]}"#,
        ))
        .mount(server)
        .await;
}

/// Gamma with two active markets (two outcomes each) and one resolved market.
async fn gamma() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("closed", "false"))
        .respond_with(active_page())
        .mount(&server)
        .await;
    mount_resolved(&server).await;
    server
}

fn client(server: &MockServer) -> Arc<PolyClient> {
    Arc::new(PolyClient::new_test(
        &server.uri(),
        &server.uri(),
        &server.uri(),
    ))
}

fn count(table: &str) -> i64 {
    let conn = poly::db::open(&persist::db_path()).unwrap();
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn minutes_ago(mins: i64) -> Option<String> {
    Some((chrono::Utc::now() - chrono::Duration::minutes(mins)).to_rfc3339())
}

#[tokio::test]
async fn once_writes_a_snapshot_and_the_next_pass_is_skipped() {
    let (_guard, _dir) = temp_data_dir().await;
    let server = gamma().await;

    let pass = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap()
        .expect("nothing collected yet, so a pass is due");
    assert_eq!(pass.markets, 2);
    assert_eq!(pass.new_resolved_ids, ["0xres1"]);
    assert!(pass.resolution_error.is_none());
    assert_eq!(count("snapshots"), 4);
    assert_eq!(count("resolutions"), 1);

    // The meta the TUI reads for "Last pull" and for its own schedule.
    let meta = persist::load_snapshot_meta();
    assert!(meta.last_snapshot_at.is_some());
    assert_eq!(meta.last_snapshot_count, 2);

    // A second pass right away — the TUI's or another collector's — is skipped.
    let again = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap();
    assert!(again.is_none());
    assert_eq!(count("snapshots"), 4);
    assert!(persist::claim_snapshot(Some(SNAPSHOT_INTERVAL_SECS)).is_err());
}

#[tokio::test]
async fn pass_running_elsewhere_is_not_doubled() {
    let (_guard, _dir) = temp_data_dir().await;
    let server = gamma().await;

    // Another pass (the TUI's, or a manual pull) is running this hour's pass.
    persist::save_snapshot_meta(&SnapshotMeta {
        last_snapshot_at: minutes_ago(120),
        last_snapshot_count: 7,
    });
    let running = persist::claim_snapshot(None).expect("nothing holds it");
    let skipped = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap();
    assert!(skipped.is_none());
    assert!(!persist::db_path().exists());

    // Released — by an ending, failing or cancelled pass — the next one
    // starts at once.
    drop(running);
    let pass = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap();
    assert_eq!(pass.map(|p| p.markets), Some(2));
}

#[tokio::test]
async fn simultaneous_claims_have_one_winner() {
    let (_guard, _dir) = temp_data_dir().await;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let claims: Vec<_> = (0..8)
        .map(|_| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                persist::claim_snapshot(Some(SNAPSHOT_INTERVAL_SECS)).ok()
            })
        })
        .collect();
    // Joined before counting: a claim dropped early would let a late thread win.
    let claims: Vec<_> = claims.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(claims.iter().flatten().count(), 1);
}

#[tokio::test]
async fn cancelled_pass_releases_its_claim_and_writes_nothing() {
    let (_guard, _dir) = temp_data_dir().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(active_page().set_delay(std::time::Duration::from_secs(30)))
        .mount(&server)
        .await;

    // Ctrl+C on `poly collect` and quitting the TUI drop the running pass.
    let pass = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS);
    let cut = tokio::time::timeout(std::time::Duration::from_millis(300), pass).await;
    assert!(cut.is_err(), "the pass was still fetching");

    assert!(persist::claim_snapshot(Some(SNAPSHOT_INTERVAL_SECS)).is_ok());
    assert_eq!(count("snapshots"), 0);
}

/// Holds a claim until killed; run by `killed_holder_does_not_block_the_next_pass`.
#[test]
#[ignore = "child process of killed_holder_does_not_block_the_next_pass"]
fn claim_holder_child() {
    let _claim = persist::claim_snapshot(None).expect("claim");
    println!("claimed");
    std::thread::sleep(std::time::Duration::from_secs(60));
}

#[tokio::test]
async fn killed_holder_does_not_block_the_next_pass() {
    use std::io::BufRead;
    let (_guard, dir) = temp_data_dir().await;

    // Another process claims, as a running `poly collect` would…
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["claim_holder_child", "--exact", "--ignored", "--nocapture"])
        .env("XDG_DATA_HOME", dir.path())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let claimed = stdout.lines().map_while(Result::ok).any(|l| l == "claimed");
    assert!(claimed, "the child never claimed");
    assert!(persist::claim_snapshot(None).is_err());

    // …and is killed outright, leaving its lock file behind.
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(dir.path().join("poly/snapshot.lock").exists());
    assert!(persist::claim_snapshot(Some(SNAPSHOT_INTERVAL_SECS)).is_ok());
}

#[tokio::test]
async fn failed_pass_writes_nothing_and_stays_due() {
    let (_guard, _dir) = temp_data_dir().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;

    let err = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .err()
        .expect("a failed fetch fails the pass");
    assert!(err.contains("Fetch error"), "{err}");
    assert_eq!(count("snapshots"), 0);

    let meta = persist::load_snapshot_meta();
    assert!(meta.last_snapshot_at.is_none());
    assert!(meta.due(SNAPSHOT_INTERVAL_SECS));
    assert!(persist::claim_snapshot(Some(SNAPSHOT_INTERVAL_SECS)).is_ok());
}

/// Gamma whose first keyset page is `first` (cursor `page2`); `second`
/// answers the request that carries that cursor.
async fn two_page_gamma(first: ResponseTemplate, second: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("closed", "false"))
        .and(query_param_is_missing("after_cursor"))
        .respond_with(first)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/markets/keyset"))
        .and(query_param("closed", "false"))
        .and(query_param("after_cursor", "page2"))
        .respond_with(second)
        .mount(&server)
        .await;
    mount_resolved(&server).await;
    server
}

/// Requests for a page after the first one.
async fn later_page_requests(server: &MockServer) -> usize {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .filter(|r| {
            r.url
                .query()
                .is_some_and(|q| q.contains("after_cursor=page2"))
        })
        .count()
}

#[tokio::test]
async fn pass_follows_the_cursor_until_a_page_has_none() {
    let (_guard, _dir) = temp_data_dir().await;
    let server = two_page_gamma(
        one_market_page("0xpage1", 900.0, Some("page2")),
        one_market_page("0xpage2", 12.5, None),
    )
    .await;

    let pass = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap()
        .expect("a pass is due");
    assert_eq!(pass.markets, 2);
    assert_eq!(count("snapshots"), 4);
    assert_eq!(later_page_requests(&server).await, 1);
}

#[tokio::test]
async fn pass_stops_at_the_first_page_that_reaches_untraded_markets() {
    let (_guard, _dir) = temp_data_dir().await;
    // Busiest first: once a page ends on a market with no 24h volume, every
    // later page is untraded too and is not fetched.
    let server = two_page_gamma(
        one_market_page("0xquiet", 0.0, Some("page2")),
        one_market_page("0xnever", 0.0, None),
    )
    .await;

    let pass = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap()
        .expect("a pass is due");
    assert_eq!(pass.markets, 1);
    assert_eq!(later_page_requests(&server).await, 0);
}

#[tokio::test]
async fn pass_that_fails_on_a_later_page_writes_nothing() {
    let (_guard, _dir) = temp_data_dir().await;
    // The 422 the offset API used to end on is an error like any other now.
    let server = two_page_gamma(
        one_market_page("0xpage1", 900.0, Some("page2")),
        ResponseTemplate::new(422).set_body_string(r#"{"error":"invalid cursor"}"#),
    )
    .await;

    let err = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .err()
        .expect("a page that fails mid-way fails the pass");
    assert!(err.contains("invalid cursor"), "{err}");
    assert_eq!(count("snapshots"), 0);
    assert!(persist::load_snapshot_meta().due(SNAPSHOT_INTERVAL_SECS));
}
