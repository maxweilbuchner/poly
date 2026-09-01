//! Alerting — the two weather-bot events a human must not miss.
//!
//! An armed bot places real orders and can stop placing them on its own (the
//! trailing-EV kill switch). Both are silent in the audit log until someone
//! reads it, so both raise an alert: the terminal bell plus a status-bar flash,
//! and optionally a JSON POST to `POLY_ALERT_WEBHOOK`.
//!
//! Two rules keep alerts trustworthy:
//!
//! 1. **Transitions, not states.** The classifier re-fires a live signal every
//!    poll while the bracket stays triggered, and the kill switch stays tripped
//!    until the expectancy recovers. Alerting on the state would ring the bell
//!    every ten seconds; [`Transitions`] alerts on the edge into the state, and
//!    re-arms when it is left.
//! 2. **Alerting never affects trading.** The webhook is fire-and-forget on its
//!    own task with a short timeout; a failure is a debug note and nothing else.

use std::collections::HashSet;
use std::io::Write as _;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

/// Webhook budget. Long enough for a normal Slack/Discord hook, short enough
/// that a black-holed endpoint can never pile up tasks.
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(5);

/// Dedup key for the kill switch; there is only ever one.
pub const KILL_SWITCH_KEY: &str = "kill_switch";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    /// A signal cleared every live gate — a real order is about to be placed.
    LiveSignal,
    /// The trailing-EV kill switch went from armed to tripped.
    KillSwitchTripped,
}

impl AlertKind {
    /// Webhook `event` field.
    pub fn event_name(&self) -> &'static str {
        match self {
            AlertKind::LiveSignal => "live_signal",
            AlertKind::KillSwitchTripped => "kill_switch_tripped",
        }
    }

    /// Whether the status bar should style this as an error. A tripped kill
    /// switch means the bot stopped trading — that reads as a problem; a live
    /// signal is the bot working as intended.
    pub fn is_error(&self) -> bool {
        matches!(self, AlertKind::KillSwitchTripped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub kind: AlertKind,
    /// Which market — a bracket label, or empty for account-wide alerts.
    pub market: String,
    /// Why, in one line.
    pub detail: String,
}

impl Alert {
    /// One-line status-bar text.
    pub fn message(&self) -> String {
        let head = match self.kind {
            AlertKind::LiveSignal => "LIVE BUY",
            AlertKind::KillSwitchTripped => "KILL SWITCH TRIPPED",
        };
        if self.market.is_empty() {
            format!("{}: {}", head, self.detail)
        } else {
            format!("{} {}: {}", head, self.market, self.detail)
        }
    }
}

/// Edge detector over a set of currently-alerting keys.
///
/// `enter` returns `true` only on the transition *into* a key's state; `exit`
/// re-arms it, so a condition that goes away and comes back alerts again while
/// one that simply persists stays quiet.
#[derive(Debug, Default)]
pub struct Transitions(HashSet<String>);

impl Transitions {
    pub fn enter(&mut self, key: &str) -> bool {
        self.0.insert(key.to_string())
    }

    pub fn exit(&mut self, key: &str) {
        self.0.remove(key);
    }
}

/// Fires alerts: bell, TUI flash, and the optional webhook.
pub struct Alerter {
    /// `None` in headless use — the bell and webhook still fire.
    tx: Option<UnboundedSender<Alert>>,
    webhook: Option<String>,
    http: reqwest::Client,
    fired: Mutex<Transitions>,
}

impl Alerter {
    /// Build an alerter. The webhook URL comes from `config` (the single audit
    /// point for env reads); absent → no webhook, everything else unchanged.
    pub fn new(tx: Option<UnboundedSender<Alert>>) -> Self {
        Self {
            tx,
            webhook: crate::config::alert_webhook(),
            http: reqwest::Client::builder()
                .timeout(WEBHOOK_TIMEOUT)
                .build()
                .unwrap_or_default(),
            fired: Mutex::new(Transitions::default()),
        }
    }

    /// Raise `alert` if `key` is not already alerting. No-op otherwise.
    pub fn fire(&self, key: &str, alert: Alert) {
        {
            let mut fired = match self.fired.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if !fired.enter(key) {
                return;
            }
        }

        // Bell first: it is the one channel that works even if the TUI is
        // repainting or the terminal is in the background.
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(b"\x07");
        let _ = stdout.flush();

        if let Some(tx) = &self.tx {
            let _ = tx.send(alert.clone());
        }
        self.post(&alert);
    }

    /// `key`'s condition no longer holds — the next entry alerts again.
    pub fn clear(&self, key: &str) {
        let mut fired = match self.fired.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        fired.exit(key);
    }

    /// Fire-and-forget POST. Never awaited by a caller, never surfaced beyond
    /// a debug note — an alerting outage must not touch trading or the UI.
    fn post(&self, alert: &Alert) {
        let Some(url) = self.webhook.clone() else {
            return;
        };
        let http = self.http.clone();
        let body = webhook_payload(alert);
        tokio::spawn(async move {
            match http.post(&url).json(&body).send().await {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => tracing::debug!(status = %r.status(), "alert webhook rejected"),
                Err(e) => tracing::debug!("alert webhook failed: {}", e),
            }
        });
    }
}

/// The documented wire format.
pub fn webhook_payload(alert: &Alert) -> serde_json::Value {
    serde_json::json!({
        "event": alert.kind.event_name(),
        "market": alert.market,
        "detail": alert.detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transitions_fire_on_the_edge_and_rearm_after_exit() {
        let mut t = Transitions::default();
        assert!(t.enter("tok"), "first entry alerts");
        assert!(!t.enter("tok"), "still in the state — stays quiet");
        assert!(!t.enter("tok"));
        assert!(t.enter("other"), "keys are independent");

        t.exit("tok");
        assert!(t.enter("tok"), "condition returned — alerts again");
        // Exiting a key that never fired is a no-op, not a panic.
        t.exit("never-seen");
    }

    #[test]
    fn messages_and_payloads_name_the_event() {
        let live = Alert {
            kind: AlertKind::LiveSignal,
            market: "Madrid H 34°C".into(),
            detail: "5.00 @ 0.980".into(),
        };
        assert_eq!(live.message(), "LIVE BUY Madrid H 34°C: 5.00 @ 0.980");
        assert!(!live.kind.is_error());
        assert_eq!(webhook_payload(&live)["event"], "live_signal");
        assert_eq!(webhook_payload(&live)["market"], "Madrid H 34°C");

        let kill = Alert {
            kind: AlertKind::KillSwitchTripped,
            market: String::new(),
            detail: "trailing EV $-0.0120 < $0.0000".into(),
        };
        assert_eq!(
            kill.message(),
            "KILL SWITCH TRIPPED: trailing EV $-0.0120 < $0.0000"
        );
        assert!(kill.kind.is_error());
        assert_eq!(webhook_payload(&kill)["event"], "kill_switch_tripped");
        assert_eq!(webhook_payload(&kill)["market"], "");
    }

    /// The alerter forwards to the TUI channel exactly once per transition and
    /// keeps working with no channel and no webhook configured.
    #[tokio::test]
    async fn alerter_forwards_once_per_transition() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let a = Alerter {
            tx: Some(tx),
            webhook: None,
            http: reqwest::Client::new(),
            fired: Mutex::new(Transitions::default()),
        };
        let alert = Alert {
            kind: AlertKind::LiveSignal,
            market: "m".into(),
            detail: "d".into(),
        };
        a.fire("k", alert.clone());
        a.fire("k", alert.clone());
        assert_eq!(rx.recv().await, Some(alert.clone()));
        assert!(rx.try_recv().is_err(), "second fire was deduped");

        a.clear("k");
        a.fire("k", alert.clone());
        assert_eq!(rx.recv().await, Some(alert));
    }

    /// The webhook POSTs the documented payload, and a rejecting endpoint is
    /// swallowed — alerting must never propagate a failure into trading.
    #[tokio::test]
    async fn webhook_posts_the_payload_and_swallows_failures() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let alert = Alert {
            kind: AlertKind::KillSwitchTripped,
            market: String::new(),
            detail: "trailing EV below floor".into(),
        };
        Mock::given(method("POST"))
            .and(path("/hook"))
            .and(body_json(webhook_payload(&alert)))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let a = Alerter {
            tx: None,
            webhook: Some(format!("{}/hook", server.uri())),
            http: reqwest::Client::new(),
            fired: Mutex::new(Transitions::default()),
        };
        // `fire` returns immediately; the POST runs on its own task.
        a.fire(KILL_SWITCH_KEY, alert);
        for _ in 0..100 {
            if server
                .received_requests()
                .await
                .is_some_and(|r| !r.is_empty())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        server.verify().await;
    }
}
