//! `poly collect` passes against a mocked Gamma API.
//!
//! Every test points `XDG_DATA_HOME` at a fresh temp directory, so the
//! database and `snapshot_meta.json` it touches are never the real ones.
//! Tests are serialized via a Mutex because XDG_DATA_HOME is process-global.

use std::sync::Arc;

use poly::client::PolyClient;
use poly::collect::{collect_once, SNAPSHOT_INTERVAL_SECS};
use poly::persist::{self, SnapshotMeta};
use wiremock::matchers::{method, path, query_param};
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

/// Gamma with two active markets (two outcomes each) and one resolved market.
async fn gamma() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("closed", "false"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(
                std::fs::read_to_string("tests/fixtures/markets_page.json").unwrap(),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/markets"))
        .and(query_param("closed", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"[{"conditionId":"0xres1","question":"Resolved?","slug":"resolved",
                 "endDate":"2026-11-01T00:00:00Z","outcomes":"[\"Yes\",\"No\"]",
                 "outcomePrices":"[\"1\",\"0\"]","clobTokenIds":"[\"111\",\"222\"]"}]"#,
        ))
        .mount(&server)
        .await;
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
    assert!(meta.started_at.is_none());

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

    // Another process started this hour's pass a minute ago and is still at it.
    persist::save_snapshot_meta(&SnapshotMeta {
        last_snapshot_at: minutes_ago(120),
        last_snapshot_count: 7,
        started_at: minutes_ago(1),
    });
    let skipped = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap();
    assert!(skipped.is_none());
    assert!(!persist::db_path().exists());

    // A claim left behind by an interrupted pass stops counting.
    persist::save_snapshot_meta(&SnapshotMeta {
        last_snapshot_at: minutes_ago(120),
        last_snapshot_count: 7,
        started_at: minutes_ago(20),
    });
    let pass = collect_once(client(&server), persist::db_path(), SNAPSHOT_INTERVAL_SECS)
        .await
        .unwrap();
    assert_eq!(pass.map(|p| p.markets), Some(2));
}

#[tokio::test]
async fn failed_pass_writes_nothing_and_stays_due() {
    let (_guard, _dir) = temp_data_dir().await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/markets"))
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
    assert!(meta.started_at.is_none());
    assert!(meta.due(SNAPSHOT_INTERVAL_SECS));
}
