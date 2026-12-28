// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Daily-use safety tests for the default RFC 8887 WebSocket transport:
//!
//! - Dead connections without a Close frame are detected by keep-alive pings,
//!   causing reconnects and safe failover for in-flight reads.
//! - Requests are never applied twice: only provably unsent requests or
//!   read-only requests retry; `/set`, `/copy`, and `/import` in flight return
//!   an error to the caller instead.
//! - Expired or refreshed tokens on long-lived sockets reconnect with the new
//!   token without disabling WebSocket or forcing a sign-in prompt.
//! - Any failed upgrade (proxy 200/407, non-401/429 4xx, wrong or missing
//!   `Sec-WebSocket-Protocol`, a drop mid-restart), on the first attempt or
//!   after WebSocket worked in the session, falls back to HTTP until a retry
//!   with backoff works again, logging the fallback and the return once each.
//! - `maxConcurrentRequests`, `maxSizeRequest`, and response size limits hold
//!   over WebSocket too.

#![cfg(feature = "websocket")]

mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use jmap_blocking::{
    Client, Credentials, Error, TransportMode, WebSocketKeepalive, WebSocketLimits,
    WebSocketTimeouts, WebSocketTransportConfig,
};
use jmap_mock::{EmailSeed, MockServer, WebSocketUpgradeFault};
use jmap_proto::mail::{EmailImport, EmailQueryFilter, Mailbox, role};
use jmap_proto::methods::BlobCopyRequest;
use jmap_proto::push::StateChange;
use jmap_proto::request::Request;
use jmap_proto::session::{CAPABILITY_CORE, CAPABILITY_MAIL};
use jmap_proto::{Id, State};
use serde_json::json;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id as SpanId, Record};
use tracing::{Event, Level, Metadata, Subscriber};

#[derive(Debug, Clone)]
struct RecordedEvent {
    level: Level,
    fields: Vec<(String, String)>,
}

impl RecordedEvent {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn message(&self) -> Option<&str> {
        self.field("message")
    }
}

thread_local! {
    static THREAD_LOG_SINK: RefCell<Option<Arc<Mutex<Vec<RecordedEvent>>>>> = const { RefCell::new(None) };
}

struct ThreadRoutingSubscriber;

struct FieldCollector {
    fields: Vec<(String, String)>,
}

impl Visit for FieldCollector {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields
            .push((field.name().to_owned(), format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields
            .push((field.name().to_owned(), value.to_owned()));
    }
}

impl Subscriber for ThreadRoutingSubscriber {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &Attributes<'_>) -> SpanId {
        SpanId::from_u64(1)
    }

    fn record(&self, _span: &SpanId, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &SpanId, _follows: &SpanId) {}

    fn event(&self, event: &Event<'_>) {
        THREAD_LOG_SINK.with(|cell| {
            if let Some(sink) = cell.borrow().as_ref() {
                let mut collector = FieldCollector { fields: Vec::new() };
                event.record(&mut collector);
                sink.lock().unwrap().push(RecordedEvent {
                    level: *event.metadata().level(),
                    fields: collector.fields,
                });
            }
        });
    }

    fn enter(&self, _span: &SpanId) {}

    fn exit(&self, _span: &SpanId) {}
}

struct LogSinkGuard;

impl Drop for LogSinkGuard {
    fn drop(&mut self) {
        THREAD_LOG_SINK.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

fn ensure_global_log_router() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _ = tracing::subscriber::set_global_default(ThreadRoutingSubscriber);
    });
}

fn capture_logs<R>(f: impl FnOnce() -> R) -> (R, Vec<RecordedEvent>) {
    ensure_global_log_router();
    let events = Arc::new(Mutex::new(Vec::new()));
    THREAD_LOG_SINK.with(|cell| {
        *cell.borrow_mut() = Some(Arc::clone(&events));
    });
    let _guard = LogSinkGuard;
    let result = f();
    let recorded = events.lock().unwrap().clone();
    (result, recorded)
}

fn fast_ws_config() -> WebSocketTransportConfig {
    WebSocketTransportConfig {
        timeouts: WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(5),
        },
        limits: WebSocketLimits::default(),
        initial_backoff: Duration::from_millis(30),
        max_backoff: Duration::from_millis(120),
        event_source_ping_seconds: 0,
    }
}

fn fast_keepalive() -> WebSocketKeepalive {
    WebSocketKeepalive {
        ping_interval: Duration::from_millis(60),
        ping_timeout: Duration::from_millis(90),
    }
}

fn state_change(account: &str, data_type: &str, state: &str) -> StateChange {
    StateChange::new(BTreeMap::from([(
        Id::new(account),
        BTreeMap::from([(data_type.to_owned(), State::new(state))]),
    )]))
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    predicate()
}

fn seed_inbox_with_emails(server: &MockServer, count: usize) -> (Id, Vec<Id>) {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&account_id).unwrap();
    let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
    let ids = (0..count)
        .map(|n| {
            account.seed_email(EmailSeed::new(
                inbox.clone(),
                ("Alice", "alice@example.com"),
                &format!("Subject {n}"),
                "Body",
                "2026-12-02T10:00:00Z",
            ))
        })
        .collect();
    (inbox, ids)
}

#[test]
fn dead_idle_websocket_without_close_frame_is_detected_by_ping_and_reconnects() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .websocket_keepalive(fast_keepalive())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let echo1 = client.echo(json!({"step": 1})).expect("initial WS echo");
    assert_eq!(echo1, json!({"step": 1}));
    assert_eq!(server.websocket_connections(), 1);
    assert_eq!(server.api_requests(), 0);

    let mut sub = client.unified_push(&["Email"]).expect("start unified push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));

    // Blackhole the active socket silently: TCP stays ESTABLISHED with no Close frame.
    let start = Instant::now();
    server.blackhole_websocket_connections();

    assert!(
        wait_until(Duration::from_secs(2), || {
            sub.ws_reconnect_count() >= 1 && server.websocket_connections() >= 2
        }),
        "keep-alive ping timeout must detect silent dead socket and reconnect promptly (elapsed {:?})",
        start.elapsed()
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "dead socket detection must not wait for the 5 s request timeout (took {:?})",
        start.elapsed()
    );

    let http_before = server.api_requests();
    let echo2 = client
        .echo(json!({"step": 2}))
        .expect("echo after reconnect");
    assert_eq!(echo2, json!({"step": 2}));
    assert_eq!(
        server.api_requests(),
        http_before,
        "requests after reconnect must use the new WebSocket"
    );

    let pushed = state_change("A1", "Email", "901");
    server.push_state_change(&pushed);
    let got = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("push over reconnected WebSocket");
    assert_eq!(got.changed, pushed.changed);

    sub.stop();
}

#[test]
fn dead_websocket_during_in_flight_read_fails_over_and_reconnects() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .websocket_keepalive(fast_keepalive())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let _ = client.echo(json!({"warm": true})).expect("warm WS");
    assert_eq!(server.websocket_connections(), 1);
    assert_eq!(server.api_requests(), 0);

    // Blackhole the open socket before issuing an in-flight read request.
    server.blackhole_websocket_connections();
    let start = Instant::now();
    let mailboxes = client
        .mailbox_get(&account_id)
        .expect("in-flight read must fail over when dead socket times out on ping");
    assert!(mailboxes.list.is_empty());
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "in-flight read must fail over on ping timeout instead of waiting the full 5 s request timeout (took {:?})",
        start.elapsed()
    );
    assert_eq!(
        server.api_requests(),
        1,
        "in-flight read on dead socket must fail over to HTTP"
    );

    // After backoff expires, the client must reconnect over WebSocket.
    thread::sleep(Duration::from_millis(100));
    let ws_before = server.websocket_requests();
    let http_before = server.api_requests();
    let _ = client
        .mailbox_get(&account_id)
        .expect("subsequent read reconnects over WS");
    assert!(
        server.websocket_connections() >= 2,
        "client must open a fresh WebSocket after dead connection"
    );
    assert_eq!(server.websocket_requests(), ws_before + 1);
    assert_eq!(server.api_requests(), http_before);
}

#[test]
fn in_flight_mutations_set_copy_import_and_mixed_never_retry_after_send() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let (inbox_id, _) = seed_inbox_with_emails(&server, 1);

    let second_account = Id::new("A2");
    {
        let state_arc = server.state();
        let mut guard = state_arc.lock().unwrap();
        let acc2 = guard.add_account("A2", "bob@example.com");
        acc2.seed_mailbox("Inbox", Some(role::INBOX));
    }

    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let warm_ws = |c: &Client, s: &MockServer| {
        thread::sleep(Duration::from_millis(60));
        let _ = c.echo(json!({"warm": true})).expect("warm WS");
        assert_eq!(s.active_websocket_connections(), 1);
    };

    // 1. Mailbox/set create dropped after dispatch: must return Err, never retry.
    warm_ws(&client, &server);
    let http_before = server.api_requests();
    server.drop_next_websocket_after_dispatch();
    let err = client
        .mailbox_create(&account_id, &Mailbox::new("OnlyOnce"))
        .expect_err("in-flight Mailbox/set must return an error, not retry");
    assert!(
        matches!(err, Error::Transport(_)),
        "expected transport error, got {err:?}"
    );
    assert_eq!(
        server.api_requests(),
        http_before,
        "in-flight Mailbox/set must not fall back to HTTP"
    );
    {
        let state_arc = server.state();
        let guard = state_arc.lock().unwrap();
        let count = guard
            .account(&account_id)
            .unwrap()
            .mailboxes
            .iter()
            .filter(|(_, m)| m.name == "OnlyOnce")
            .count();
        assert_eq!(count, 1, "Mailbox/set must have been applied exactly once");
    }

    // 2. Email/import dropped after dispatch: must return Err, never retry.
    let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Once\r\n\r\nHello\r\n";
    let uploaded = client
        .upload_blob(&account_id, "message/rfc822", raw)
        .expect("upload blob");
    warm_ws(&client, &server);
    let http_before = server.api_requests();
    let emails_before = {
        let state_arc = server.state();
        let guard = state_arc.lock().unwrap();
        guard.account(&account_id).unwrap().emails.len()
    };
    server.drop_next_websocket_after_dispatch();
    let import = EmailImport::new(uploaded.blob_id.clone(), inbox_id.clone());
    let err = client
        .email_import(&account_id, &import)
        .expect_err("in-flight Email/import must return an error, not retry");
    assert!(
        matches!(err, Error::Transport(_)),
        "expected transport error, got {err:?}"
    );
    assert_eq!(
        server.api_requests(),
        http_before,
        "in-flight Email/import must not fall back to HTTP"
    );
    {
        let state_arc = server.state();
        let guard = state_arc.lock().unwrap();
        let emails_after = guard.account(&account_id).unwrap().emails.len();
        assert_eq!(
            emails_after,
            emails_before + 1,
            "Email/import must have been applied exactly once"
        );
    }

    // 3. Blob/copy dropped after dispatch: must return Err, never retry.
    warm_ws(&client, &server);
    let http_before = server.api_requests();
    let copy_calls_before = server
        .method_calls()
        .iter()
        .filter(|m| *m == "Blob/copy")
        .count();
    server.drop_next_websocket_after_dispatch();
    let copy_req = BlobCopyRequest::new(
        account_id.clone(),
        second_account.clone(),
        [uploaded.blob_id.clone()],
    );
    let err = client
        .blob_copy(&copy_req)
        .expect_err("in-flight Blob/copy must return an error, not retry");
    assert!(
        matches!(err, Error::Transport(_)),
        "expected transport error, got {err:?}"
    );
    assert_eq!(
        server.api_requests(),
        http_before,
        "in-flight Blob/copy must not fall back to HTTP"
    );
    let copy_calls_after = server
        .method_calls()
        .iter()
        .filter(|m| *m == "Blob/copy")
        .count();
    assert_eq!(
        copy_calls_after,
        copy_calls_before + 1,
        "Blob/copy must have been applied exactly once"
    );

    // 4. Mixed batch containing both a read (Mailbox/get) and a write (Mailbox/set):
    // must NOT retry because not every method in the request is a read.
    warm_ws(&client, &server);
    let http_before = server.api_requests();
    server.drop_next_websocket_after_dispatch();
    let mixed = Request::new([CAPABILITY_CORE, CAPABILITY_MAIL])
        .call("Mailbox/get", &json!({"accountId": account_id}), "c0")
        .unwrap()
        .call(
            "Mailbox/set",
            &json!({
                "accountId": account_id,
                "create": { "m1": { "name": "MixedOnlyOnce" } }
            }),
            "c1",
        )
        .unwrap();
    let err = client
        .api_call(&mixed)
        .expect_err("in-flight mixed read+write request must return an error, not retry");
    assert!(
        matches!(err, Error::Transport(_)),
        "expected transport error, got {err:?}"
    );
    assert_eq!(server.api_requests(), http_before);
    {
        let state_arc = server.state();
        let guard = state_arc.lock().unwrap();
        let count = guard
            .account(&account_id)
            .unwrap()
            .mailboxes
            .iter()
            .filter(|(_, m)| m.name == "MixedOnlyOnce")
            .count();
        assert_eq!(
            count, 1,
            "mixed batch Mailbox/set must have been applied exactly once"
        );
    }
}

#[test]
fn in_flight_read_methods_retry_and_provably_unsent_mutations_retry_once() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let _ = seed_inbox_with_emails(&server, 2);

    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let warm_ws = |c: &Client| {
        thread::sleep(Duration::from_millis(60));
        let _ = c.echo(json!({"warm": true})).expect("warm WS");
    };

    // In-flight reads (/get, /query, /changes) must retry over HTTP and succeed.
    warm_ws(&client);
    server.drop_next_websocket_after_dispatch();
    let mbs = client
        .mailbox_get(&account_id)
        .expect("Mailbox/get retries on post-send drop");
    assert!(!mbs.list.is_empty());

    warm_ws(&client);
    server.drop_next_websocket_after_dispatch();
    let q = client
        .email_query(&account_id, EmailQueryFilter::default(), None, Some(10), 0)
        .expect("Email/query retries on post-send drop");
    assert_eq!(q.ids.len(), 2);

    warm_ws(&client);
    server.drop_next_websocket_after_dispatch();
    let ch = client
        .all_changes(&account_id, "Mailbox", &mbs.state)
        .expect("Mailbox/changes retries on post-send drop");
    assert_eq!(ch.new_state, mbs.state);

    // Provably unsent mutation: WS upgrade refused (never sent over WS), so
    // Mailbox/set safely falls back to HTTP and applies exactly once.
    server.set_refuse_websocket_upgrade(true);
    server.drop_websocket_connections();
    assert!(wait_until(Duration::from_secs(2), || {
        server.active_websocket_connections() == 0
    }));
    let created = client
        .mailbox_create(&account_id, &Mailbox::new("UnsentSafe"))
        .expect("provably unsent Mailbox/set must succeed over HTTP");
    assert_eq!(created.name, "UnsentSafe");
    {
        let state_arc = server.state();
        let guard = state_arc.lock().unwrap();
        let count = guard
            .account(&account_id)
            .unwrap()
            .mailboxes
            .iter()
            .filter(|(_, m)| m.name == "UnsentSafe")
            .count();
        assert_eq!(count, 1);
    }
}

#[test]
fn expired_token_on_open_socket_returns_401_and_reconnects_after_refresh() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token-v1")
        .start();

    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::bearer("token-v1"))
        .expect("connect with v1");

    let echo1 = client.echo(json!({"step": 1})).expect("initial WS echo");
    assert_eq!(echo1, json!({"step": 1}));
    assert_eq!(server.websocket_connections(), 1);
    assert_eq!(server.api_requests(), 0);

    // Token expires while the long-lived WebSocket is still open.
    server.set_bearer_token("token-v2");

    let err = client
        .echo(json!({"step": 2}))
        .expect_err("expired token on open WS must return 401 for silent refresh");
    assert!(
        matches!(err, Error::Http { status: 401, .. }),
        "expected HTTP 401 so backend refreshes silently without sign-in prompt, got {err:?}"
    );
    assert_eq!(
        server.api_requests(),
        0,
        "401 on WS must not make an extra HTTP call with the expired token"
    );

    // Backend refreshes the OAuth 2.0 access token and retries.
    client.set_credentials(Credentials::bearer("token-v2"));
    let echo2 = client
        .echo(json!({"step": 2}))
        .expect("retry after token refresh must succeed on new WebSocket");
    assert_eq!(echo2, json!({"step": 2}));
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer token-v2")
    );
    assert_eq!(server.websocket_connections(), 2);
    assert_eq!(server.api_requests(), 0);
    assert_eq!(client.transport_mode(), TransportMode::WebSocket);
}

#[test]
fn expired_token_on_websocket_upgrade_returns_401_and_reconnects_after_refresh() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token-v1")
        .start();

    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::bearer("token-v1"))
        .expect("connect with v1");

    // Token expires before the WebSocket upgrade happens.
    server.set_bearer_token("token-v2");

    let err = client
        .echo(json!({"step": 1}))
        .expect_err("401 on WS upgrade must propagate as 401 for silent refresh");
    assert!(
        matches!(err, Error::Http { status: 401, .. }),
        "expected HTTP 401, got {err:?}"
    );
    assert_eq!(
        server.api_requests(),
        0,
        "401 on WS upgrade must not fall back to HTTP with the same expired token"
    );
    assert_eq!(
        server.unauthorized_responses(),
        1,
        "only one 401 should occur before caller refreshes"
    );

    // Caller silently refreshes the token; WebSocket must NOT be permanently disabled.
    client.set_credentials(Credentials::bearer("token-v2"));
    let echo = client
        .echo(json!({"step": 1}))
        .expect("retry after refresh must connect WebSocket with new token");
    assert_eq!(echo, json!({"step": 1}));
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer token-v2")
    );
    assert_eq!(server.websocket_requests(), 1);
    assert_eq!(server.api_requests(), 0);
    assert_eq!(client.transport_mode(), TransportMode::WebSocket);
}

#[test]
fn proactive_token_refresh_on_open_socket_reconnects_without_401() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token-v1")
        .start();

    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::bearer("token-v1"))
        .expect("connect with v1");

    let _ = client.echo(json!({"step": 1})).expect("initial WS echo");
    let mut sub = client.unified_push(&["Email"]).expect("start push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer token-v1")
    );

    // Server rotates token and client proactively installs the refreshed token.
    server.set_bearer_token("token-v2");
    client.set_credentials(Credentials::bearer("token-v2"));

    assert!(
        wait_until(Duration::from_secs(2), || {
            server.last_websocket_authorization().as_deref() == Some("Bearer token-v2")
                && server.websocket_push_subscribers() >= 1
        }),
        "proactive token refresh must reconnect the open WebSocket with the new token"
    );
    assert_eq!(
        server.unauthorized_responses(),
        0,
        "proactive refresh should incur zero 401 responses"
    );

    let echo2 = client
        .echo(json!({"step": 2}))
        .expect("echo over refreshed WS");
    assert_eq!(echo2, json!({"step": 2}));
    assert_eq!(server.api_requests(), 0);

    let pushed = state_change("A1", "Email", "500");
    server.push_state_change(&pushed);
    let got = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("push after proactive token refresh");
    assert_eq!(got.changed, pushed.changed);

    sub.stop();
}

/// A fault on the very first upgrade, before any WebSocket ever worked this
/// session, must still retry with backoff rather than pin HTTP forever (D1).
fn assert_first_upgrade_failure_retries_websocket(fault: WebSocketUpgradeFault) {
    let server = MockServer::builder()
        .websocket_upgrade_fault(fault.clone())
        .start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let (_, events) = capture_logs(|| {
        assert_eq!(
            client
                .echo(json!({"call": 0}))
                .expect("HTTP fallback call must succeed"),
            json!({"call": 0})
        );
        assert_eq!(
            server.websocket_requests(),
            0,
            "the first call must not use a failed WebSocket for fault {fault:?}"
        );

        // The server is fixed: WebSocket must carry requests once retried.
        server.set_websocket_upgrade_fault(None);
        assert!(
            wait_until(Duration::from_secs(2), || {
                let _ = client.echo(json!({"call": 1})).expect("HTTP or WS call");
                server.websocket_requests() > 0
            }),
            "the client must retry the upgrade and use WebSocket for fault {fault:?}"
        );
        let after = server.api_requests();
        let _ = client.echo(json!({"call": 2})).expect("echo");
        assert_eq!(
            server.api_requests(),
            after,
            "no more HTTP calls for fault {fault:?}"
        );
        assert_eq!(client.transport_mode(), TransportMode::WebSocket);
    });

    let info: Vec<&str> = events
        .iter()
        .filter(|e| e.level == Level::INFO)
        .filter_map(RecordedEvent::message)
        .collect();
    assert_eq!(
        info.iter()
            .filter(|m| m.starts_with("WebSocket upgrade failed; falling back to HTTP"))
            .count(),
        1,
        "one INFO line for the fallback for fault {fault:?}, got {info:#?}"
    );
    assert_eq!(
        info.iter()
            .filter(|m| m.starts_with("WebSocket works again"))
            .count(),
        1,
        "one INFO line for the return for fault {fault:?}, got {info:#?}"
    );

    let warns_or_errors: Vec<&RecordedEvent> = events
        .iter()
        .filter(|e| e.level == Level::WARN || e.level == Level::ERROR)
        .collect();
    assert!(
        warns_or_errors.is_empty(),
        "upgrade fallback for {fault:?} must not emit WARN or ERROR, got {warns_or_errors:#?}"
    );
}

#[test]
fn upgrade_failure_4xx_before_any_websocket_retries_websocket() {
    assert_first_upgrade_failure_retries_websocket(WebSocketUpgradeFault::HttpStatus(403));
    assert_first_upgrade_failure_retries_websocket(WebSocketUpgradeFault::HttpStatus(404));
}

#[test]
fn upgrade_failure_proxy_before_any_websocket_retries_websocket() {
    assert_first_upgrade_failure_retries_websocket(WebSocketUpgradeFault::HttpStatus(200));
    assert_first_upgrade_failure_retries_websocket(WebSocketUpgradeFault::HttpStatus(407));
}

#[test]
fn upgrade_failure_wrong_subprotocol_before_any_websocket_retries_websocket() {
    assert_first_upgrade_failure_retries_websocket(WebSocketUpgradeFault::WrongSubprotocol(Some(
        "chat".to_owned(),
    )));
    assert_first_upgrade_failure_retries_websocket(WebSocketUpgradeFault::WrongSubprotocol(None));
}

fn assert_failed_upgrade_after_websocket_worked_retries_websocket(fault: WebSocketUpgradeFault) {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let (_, events) = capture_logs(|| {
        assert_eq!(
            client.echo(json!({"call": 0})).expect("echo"),
            json!({"call": 0})
        );
        assert_eq!(
            server.websocket_requests(),
            1,
            "the first call uses WebSocket"
        );

        // The server restarts: the socket drops and the next upgrade fails.
        server.set_websocket_upgrade_fault(Some(fault.clone()));
        server.drop_websocket_connections();
        assert!(
            wait_until(Duration::from_secs(2), || {
                client.transport_mode() != TransportMode::WebSocket
            }),
            "the client must see the dropped socket"
        );
        let attempts = server.websocket_upgrade_attempts();
        assert!(
            wait_until(Duration::from_secs(2), || {
                let _ = client.echo(json!({"call": 1})).expect("HTTP call");
                server.websocket_upgrade_attempts() > attempts
            }),
            "the client must try the upgrade again after the drop"
        );
        let http_calls = server.api_requests();
        assert!(http_calls >= 1, "calls during the failure use HTTP");

        // The server is back: WebSocket must carry the requests again.
        server.set_websocket_upgrade_fault(None);
        assert!(
            wait_until(Duration::from_secs(2), || {
                let _ = client.echo(json!({"call": 2})).expect("call");
                server.websocket_requests() > 1
            }),
            "WebSocket must carry requests again after the failed upgrade {fault:?}"
        );
        let after = server.api_requests();
        let _ = client.echo(json!({"call": 3})).expect("echo");
        assert_eq!(server.api_requests(), after, "no more HTTP calls");
        assert_eq!(client.transport_mode(), TransportMode::WebSocket);
    });

    let info: Vec<&str> = events
        .iter()
        .filter(|e| e.level == Level::INFO)
        .filter_map(RecordedEvent::message)
        .collect();
    assert_eq!(
        info.iter()
            .filter(|m| m.starts_with("WebSocket upgrade failed; falling back to HTTP"))
            .count(),
        1,
        "one INFO line for the fallback, got {info:#?}"
    );
    assert_eq!(
        info.iter()
            .filter(|m| m.starts_with("WebSocket works again"))
            .count(),
        1,
        "one INFO line for the return, got {info:#?}"
    );
    let warns_or_errors: Vec<&RecordedEvent> = events
        .iter()
        .filter(|e| e.level == Level::WARN || e.level == Level::ERROR)
        .collect();
    assert!(
        warns_or_errors.is_empty(),
        "no WARN or ERROR for {fault:?}, got {warns_or_errors:#?}"
    );
}

#[test]
fn a_restart_during_the_upgrade_after_websocket_worked_retries_websocket() {
    assert_failed_upgrade_after_websocket_worked_retries_websocket(
        WebSocketUpgradeFault::CloseBeforeResponse,
    );
}

#[test]
fn a_refused_upgrade_after_websocket_worked_retries_websocket() {
    assert_failed_upgrade_after_websocket_worked_retries_websocket(
        WebSocketUpgradeFault::HttpStatus(404),
    );
}

/// Drop the socket of a session where WebSocket worked, and keep new upgrades failing.
fn take_websocket_down(server: &MockServer, client: &Client) {
    assert_eq!(
        client.echo(json!({"warm": true})).expect("echo"),
        json!({"warm": true})
    );
    server.set_websocket_upgrade_fault(Some(WebSocketUpgradeFault::CloseBeforeResponse));
    server.drop_websocket_connections();
    assert!(
        wait_until(Duration::from_secs(2), || {
            client.transport_mode() == TransportMode::HttpFallback
        }),
        "the client must see the dropped socket"
    );
}

#[test]
fn a_read_over_http_while_websocket_is_down_moves_to_the_websocket_when_it_returns() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let client = Client::builder()
        .timeout(Duration::from_secs(8))
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    let mut sub = client.unified_push(&["Mailbox"]).expect("push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    take_websocket_down(&server, &client);

    // The HTTP read gets no answer, as on a network that drops packets.
    let hold = server.hold_next_method("Mailbox/get");
    let ws_requests = server.websocket_requests();
    let start = Instant::now();
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            hold.wait_until_held(Duration::from_secs(2));
            server.set_websocket_upgrade_fault(None);
        });
        client.mailbox_get(&account_id)
    });
    let elapsed = start.elapsed();

    result.expect("the read must succeed over the WebSocket that came back");
    assert!(
        elapsed < Duration::from_secs(3),
        "the read must not wait for the HTTP timeout of 8 s (took {elapsed:?})"
    );
    assert!(
        server.websocket_requests() > ws_requests,
        "the read must go again over the new WebSocket"
    );
    sub.stop();
}

#[test]
fn a_write_over_http_while_websocket_is_down_stays_on_http_when_it_returns() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let client = Client::builder()
        .timeout(Duration::from_secs(8))
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    let mut sub = client.unified_push(&["Mailbox"]).expect("push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    take_websocket_down(&server, &client);

    // The server creates the mailbox, but its HTTP answer waits.
    let hold = server.hold_next_method_at("Mailbox/set", jmap_mock::HoldPoint::BeforeResponse);
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            hold.wait_until_held(Duration::from_secs(2));
            server.set_websocket_upgrade_fault(None);
            assert!(
                wait_until(Duration::from_secs(2), || {
                    client.transport_mode() == TransportMode::WebSocket
                }),
                "the WebSocket must come back"
            );
            // A client that sends the write again does it in this time.
            thread::sleep(Duration::from_millis(300));
            hold.release();
        });
        client.mailbox_create(&account_id, &Mailbox::new("Once"))
    });

    result.expect("the HTTP answer of the write must arrive");
    let named_once = client
        .mailbox_get(&account_id)
        .expect("mailboxes")
        .list
        .iter()
        .filter(|mailbox| mailbox.name == "Once")
        .count();
    assert_eq!(named_once, 1, "the write went again over the WebSocket");
    sub.stop();
}

#[test]
fn a_read_that_fails_while_websocket_is_down_logs_at_debug() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    let client = Client::builder()
        // Also the limit of the connect, which can be slow on a busy machine.
        .timeout(Duration::from_secs(3))
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    take_websocket_down(&server, &client);

    let _hold = server.hold_next_method("Mailbox/get");
    let (result, events) = capture_logs(|| client.mailbox_get(&account_id));

    assert!(
        matches!(result, Err(Error::Transport(_))),
        "the HTTP read must time out, got {result:?}"
    );
    let failures: Vec<&RecordedEvent> = events
        .iter()
        .filter(|e| e.message() == Some("JMAP method call failed"))
        .collect();
    assert_eq!(failures.len(), 1, "one failure line, got {events:#?}");
    assert_eq!(
        failures[0].level,
        Level::DEBUG,
        "a reconnect refreshes after a failure while WebSocket is down, so DEBUG is enough"
    );
}

#[test]
fn max_concurrent_requests_holds_over_websocket_and_updates_on_session_refresh() {
    let server = MockServer::builder()
        .with_websocket()
        .max_concurrent_requests(2)
        .websocket_request_delay(Duration::from_millis(80))
        .start();

    let client = Arc::new(
        Client::builder()
            .websocket_config(fast_ws_config())
            .connect(server.origin(), Credentials::none())
            .expect("connect"),
    );

    // Phase 1: 6 concurrent requests with maxConcurrentRequests = 2.
    let barrier = Arc::new(Barrier::new(6));
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let client = Arc::clone(&client);
            let barrier = Arc::clone(&barrier);
            common::BoundedThread::spawn("ws-daily-conc-1", move || {
                barrier.wait();
                client.echo(json!({"n": i})).expect("WS echo")
            })
        })
        .collect();
    for (i, h) in handles.into_iter().enumerate() {
        assert_eq!(h.join_timeout(Duration::from_secs(10)), json!({"n": i}));
    }
    assert_eq!(server.websocket_requests(), 6);
    assert_eq!(server.api_requests(), 0);
    let peak = server.peak_concurrent_websocket_requests();
    assert!(
        peak <= 2,
        "peak concurrent WS requests {peak} exceeded maxConcurrentRequests=2"
    );
    assert_eq!(peak, 2, "expected client to multiplex up to 2 WS requests");

    // Phase 2: server lowers maxConcurrentRequests to 1 while WS stays open.
    server.set_max_concurrent_requests(Some(1));
    server.reset_peak_concurrent_websocket_requests();
    client.refresh_session().expect("refresh session");

    let barrier2 = Arc::new(Barrier::new(4));
    let handles2: Vec<_> = (0..4)
        .map(|i| {
            let client = Arc::clone(&client);
            let barrier = Arc::clone(&barrier2);
            common::BoundedThread::spawn("ws-daily-conc-2", move || {
                barrier.wait();
                client.echo(json!({"after_refresh": i})).expect("WS echo")
            })
        })
        .collect();
    for (i, h) in handles2.into_iter().enumerate() {
        assert_eq!(
            h.join_timeout(Duration::from_secs(10)),
            json!({"after_refresh": i})
        );
    }
    assert_eq!(server.websocket_requests(), 10);
    assert_eq!(server.api_requests(), 0);
    assert_eq!(
        server.peak_concurrent_websocket_requests(),
        1,
        "already-open WebSocket must obey lowered maxConcurrentRequests=1 after refresh_session"
    );
}

#[test]
fn max_size_request_holds_over_websocket_including_ws_envelope_and_chunked_get() {
    const SMALL_LIMIT: u64 = 300;
    let server = MockServer::builder()
        .with_websocket()
        .size_request(SMALL_LIMIT)
        .start();
    let account_id = server.account_id();
    let (_, ids) = seed_inbox_with_emails(&server, 40);

    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    // 1. Obviously oversized request fails locally before sending any WS or HTTP call.
    let err = client
        .echo(json!({"pad": "x".repeat(SMALL_LIMIT as usize)}))
        .expect_err("oversized request must fail locally");
    assert!(
        matches!(
            err,
            Error::RequestTooLarge {
                limit: SMALL_LIMIT,
                ..
            }
        ),
        "expected RequestTooLarge, got {err:?}"
    );
    assert_eq!(server.websocket_requests(), 0);
    assert_eq!(server.api_requests(), 0);

    // 2. Boundary request whose HTTP Request fits (<= 300 B) while the WebSocket
    //    frame (adding @type and id) exceeds 300 B: must fail locally with
    //    RequestTooLarge rather than sending an oversized frame over WebSocket.
    let mut pad_len = 150usize;
    let boundary_req = loop {
        let req = Request::new([CAPABILITY_CORE])
            .call("Core/echo", &json!({"p": "a".repeat(pad_len)}), "c0")
            .unwrap();
        let http_len = serde_json::to_vec(&req).unwrap().len() as u64;
        if (SMALL_LIMIT - 15..=SMALL_LIMIT).contains(&http_len) {
            break req;
        }
        pad_len += 1;
        assert!(pad_len < 400, "could not construct boundary request");
    };
    let err = client
        .api_call(&boundary_req)
        .expect_err("boundary request exceeding maxSizeRequest with WS envelope must fail locally");
    assert!(
        matches!(
            err,
            Error::RequestTooLarge {
                limit: SMALL_LIMIT,
                ..
            }
        ),
        "expected RequestTooLarge for WS envelope overflow, got {err:?}"
    );
    assert_eq!(server.websocket_requests(), 0);
    assert_eq!(server.api_requests(), 0);

    // 3. Chunked Email/get must size every chunk so the full WebSocket frame fits <= 300 B.
    let emails = client
        .email_get(&account_id, &ids, Some(&["id"]))
        .expect("chunked Email/get over WebSocket must fit maxSizeRequest");
    assert_eq!(emails.len(), 40);
    assert!(
        server.websocket_requests() > 1,
        "expected multiple WebSocket requests for chunked Email/get"
    );
    assert_eq!(
        server.api_requests(),
        0,
        "chunked Email/get must stay on WebSocket without falling back to HTTP"
    );
}

#[test]
fn websocket_response_over_max_message_size_returns_response_too_large() {
    const MAX_MSG: usize = 4096;
    let server = MockServer::builder().with_websocket().start();

    let mut cfg = fast_ws_config();
    cfg.limits = WebSocketLimits {
        max_message_size: MAX_MSG,
        max_frame_size: MAX_MSG,
    };

    let client = Client::builder()
        .websocket_config(cfg)
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    // Request fits easily in maxSizeRequest (10 MiB), but the echoed response
    // exceeds MAX_MSG (4096 B).
    let err = client
        .echo(json!({"pad": "z".repeat(MAX_MSG + 512)}))
        .expect_err("oversized WS response must fail with ResponseTooLarge");
    assert!(
        matches!(err, Error::ResponseTooLarge { limit } if limit == MAX_MSG as u64),
        "expected ResponseTooLarge {{ limit: {MAX_MSG} }}, got {err:?}"
    );
    assert_eq!(
        server.api_requests(),
        0,
        "oversized WS response must not bypass the limit by retrying over HTTP"
    );
}

#[test]
fn api_call_logs_transport_per_request_for_websocket_and_http_fallback() {
    let server = MockServer::builder().with_websocket().start();

    let ws_client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect ws");

    let (echo_res, ws_events) = capture_logs(|| ws_client.echo(json!({"via": "ws"})));
    echo_res.expect("ws echo");
    assert!(
        ws_events.iter().any(|e| {
            e.level == Level::DEBUG
                && e.message() == Some("JMAP API request completed")
                && e.field("transport") == Some("websocket")
                && e.field("methods") == Some("Core/echo")
        }),
        "expected DEBUG transport=websocket log for WS echo, got {ws_events:#?}"
    );
    assert!(
        !ws_events
            .iter()
            .any(|e| e.field("transport") == Some("http")),
        "unexpected http transport log on WS call: {ws_events:#?}"
    );
    assert!(
        !ws_events
            .iter()
            .any(|e| e.level == Level::WARN || e.level == Level::ERROR),
        "unexpected WARN/ERROR on healthy WS call: {ws_events:#?}"
    );

    let http_client = Client::builder()
        .use_websocket(false)
        .connect(server.origin(), Credentials::none())
        .expect("connect http");

    let (http_res, http_events) = capture_logs(|| http_client.echo(json!({"via": "http"})));
    http_res.expect("http echo");
    assert!(
        http_events.iter().any(|e| {
            e.level == Level::DEBUG
                && e.message() == Some("JMAP API request completed")
                && e.field("transport") == Some("http")
                && e.field("methods") == Some("Core/echo")
        }),
        "expected DEBUG transport=http log for HTTP echo, got {http_events:#?}"
    );
    assert!(
        !http_events
            .iter()
            .any(|e| e.field("transport") == Some("websocket")),
        "unexpected websocket transport log on HTTP call: {http_events:#?}"
    );

    // Drop the active socket and reject reconnects transiently with 503 so the
    // read fails over to HTTP, then restore WebSocket and confirm transport
    // logging returns to websocket.
    server.set_websocket_upgrade_fault(Some(WebSocketUpgradeFault::HttpStatus(503)));
    server.drop_websocket_connections();
    thread::sleep(Duration::from_millis(50));

    let (fb_res, fb_events) = capture_logs(|| ws_client.echo(json!({"via": "fallback"})));
    fb_res.expect("fallback echo");
    assert!(
        fb_events.iter().any(|e| {
            e.level == Level::DEBUG
                && e.message() == Some("JMAP API request completed")
                && e.field("transport") == Some("http")
                && e.field("methods") == Some("Core/echo")
        }),
        "expected DEBUG transport=http log on fallback call, got {fb_events:#?}"
    );

    server.set_websocket_upgrade_fault(None);
    thread::sleep(Duration::from_millis(160));

    let (rec_res, rec_events) = capture_logs(|| ws_client.echo(json!({"via": "recovered"})));
    rec_res.expect("recovered ws echo");
    assert!(
        rec_events.iter().any(|e| {
            e.level == Level::DEBUG
                && e.message() == Some("JMAP API request completed")
                && e.field("transport") == Some("websocket")
                && e.field("methods") == Some("Core/echo")
        }),
        "expected DEBUG transport=websocket log after recovery, got {rec_events:#?}"
    );
}
