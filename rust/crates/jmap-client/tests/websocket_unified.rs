// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integration tests for unified RFC 8887 WebSocket request and push transport
//! with HTTP and EventSource fallback, exponential backoff reconnection,
//! `pushState` preservation, and token refresh propagation.

#![cfg(feature = "websocket")]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use jmap_blocking::{
    Client, Credentials, TransportMode, UnifiedPushItem, UnifiedPushSubscription, WebSocketLimits,
    WebSocketTimeouts, WebSocketTransportConfig,
};
use jmap_mock::MockServer;
use jmap_proto::push::StateChange;
use jmap_proto::{Id, State};
use serde_json::json;

fn fast_ws_config() -> WebSocketTransportConfig {
    WebSocketTransportConfig {
        timeouts: WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(2),
        },
        limits: WebSocketLimits::default(),
        initial_backoff: Duration::from_millis(30),
        max_backoff: Duration::from_millis(120),
        event_source_ping_seconds: 0,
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
        std::thread::sleep(Duration::from_millis(10));
    }
    predicate()
}

#[test]
fn client_uses_websocket_automatically_when_session_advertises_it() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");

    let mailboxes = client
        .mailbox_get(&server.account_id())
        .expect("Mailbox/get");
    assert!(mailboxes.list.is_empty());
    assert_eq!(
        server.websocket_requests(),
        1,
        "requests must use WebSocket when session advertises urn:ietf:params:jmap:websocket"
    );
    assert_eq!(
        server.api_requests(),
        0,
        "HTTP /jmap must not be used while WebSocket is healthy"
    );
    assert_eq!(client.transport_mode(), TransportMode::WebSocket);
}

#[test]
fn requests_and_push_share_one_websocket_connection() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    // Issue a request first, then subscribe to push, then issue more requests:
    // both paths must stay on one WebSocket connection.
    let echo1 = client.echo(json!({"step": 1})).expect("first echo");
    assert_eq!(echo1, json!({"step": 1}));
    assert_eq!(server.active_websocket_connections(), 1);

    let mut sub = client.unified_push(&["Email"]).expect("start unified push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    assert_eq!(
        server.active_websocket_connections(),
        1,
        "requests and push must share one single WebSocket connection"
    );
    assert_eq!(sub.mode(), TransportMode::WebSocket);

    let echo2 = client.echo(json!({"step": 2})).expect("second echo");
    assert_eq!(echo2, json!({"step": 2}));
    assert_eq!(server.websocket_requests(), 2);
    assert_eq!(server.api_requests(), 0);
    assert_eq!(server.active_websocket_connections(), 1);

    let pushed = state_change("A1", "Email", "42");
    server.push_state_change(&pushed);
    let received = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("push over shared socket");
    assert_eq!(received.changed, pushed.changed);
    assert!(
        sub.push_state().is_some(),
        "pushState must be captured on WebSocket StateChange"
    );
    assert_eq!(server.active_websocket_connections(), 1);

    sub.stop();
}

#[test]
fn the_fallback_eventsource_reports_its_connect_before_its_first_change() {
    let server = MockServer::builder().refuse_websocket_upgrade(true).start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    let mut sub = client.unified_push(&["Email"]).expect("start unified push");

    server.wait_for_event_source_subscriber(Duration::from_secs(2));
    let change = state_change("A1", "Email", "100");
    server.push_state_change(&change);

    let mut items = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match sub.recv_item_timeout(Duration::from_millis(100)) {
            Some(UnifiedPushItem::State(_)) => {
                items.push("state");
                break;
            }
            Some(UnifiedPushItem::FallbackConnected) => items.push("connected"),
            Some(UnifiedPushItem::ModeChanged { mode, .. }) => {
                assert_eq!(mode, TransportMode::HttpFallback);
                items.push("mode");
            }
            Some(other) => panic!("unexpected push item {other:?}"),
            None => {}
        }
    }
    assert_eq!(
        items,
        ["mode", "connected", "state"],
        "the fallback stream must report its connect before its first change"
    );
    sub.stop();
}

#[test]
fn connect_failure_falls_back_to_http_and_eventsource_then_recovers_with_backoff() {
    let server = MockServer::builder().refuse_websocket_upgrade(true).start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let mut sub = client.unified_push(&["Email"]).expect("start unified push");

    // Requests must transparently fall back to HTTP.
    let echo = client
        .echo(json!({"fallback": true}))
        .expect("HTTP fallback echo");
    assert_eq!(echo, json!({"fallback": true}));
    assert_eq!(server.api_requests(), 1);
    assert_eq!(server.websocket_requests(), 0);
    assert_eq!(client.transport_mode(), TransportMode::HttpFallback);

    // Push must transparently fall back to EventSource.
    server.wait_for_event_source_subscriber(Duration::from_secs(2));
    let es_change = state_change("A1", "Email", "100");
    server.push_state_change(&es_change);
    let got_es = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("EventSource fallback must deliver StateChange");
    assert_eq!(got_es.changed, es_change.changed);

    // Re-enable WebSocket upgrades: backoff retry must reconnect and switch
    // both requests and push back to WebSocket.
    server.set_refuse_websocket_upgrade(false);
    server.wait_for_websocket_push_subscriber(Duration::from_secs(3));
    assert!(
        wait_until(Duration::from_secs(2), || {
            sub.mode() == TransportMode::WebSocket
        }),
        "transport must switch back to WebSocket after recovery"
    );

    let http_before = server.api_requests();
    let echo_ws = client
        .echo(json!({"recovered": true}))
        .expect("recovered WebSocket echo");
    assert_eq!(echo_ws, json!({"recovered": true}));
    assert_eq!(
        server.api_requests(),
        http_before,
        "requests after recovery must not use HTTP"
    );
    assert_eq!(server.websocket_requests(), 1);

    let ws_change = state_change("A1", "Email", "101");
    server.push_state_change(&ws_change);
    let got_ws = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("push over recovered WebSocket");
    assert_eq!(got_ws.changed, ws_change.changed);
    assert!(sub.push_state().is_some());

    sub.stop();
}

#[test]
fn dropped_socket_falls_back_preserves_push_state_and_reconnects() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let mut sub = client.unified_push(&["Email"]).expect("start unified push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));

    let change1 = state_change("A1", "Email", "200");
    server.push_state_change(&change1);
    let got1 = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("first WS StateChange");
    assert_eq!(got1.changed, change1.changed);
    let saved_ps = sub
        .push_state()
        .expect("pushState saved from first WS event");

    // Simulate an outage: refuse reconnects briefly and drop the active socket.
    server.set_refuse_websocket_upgrade(true);
    server.drop_websocket_connections();

    assert!(
        wait_until(Duration::from_secs(2), || {
            client.transport_mode() == TransportMode::HttpFallback
        }),
        "drop must transition transport to HttpFallback"
    );

    // During the outage, API requests succeed over HTTP and EventSource takes
    // over push without wiping the saved WebSocket pushState.
    let echo_during_drop = client
        .echo(json!({"during_drop": 1}))
        .expect("HTTP fallback request during outage");
    assert_eq!(echo_during_drop, json!({"during_drop": 1}));
    assert!(server.api_requests() >= 1);

    server.wait_for_event_source_subscriber(Duration::from_secs(2));
    let change2 = state_change("A1", "Email", "201");
    server.push_state_change(&change2);
    let got2 = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("EventSource delivers push during WS drop");
    assert_eq!(got2.changed, change2.changed);
    assert_eq!(
        sub.push_state().as_deref(),
        Some(saved_ps.as_str()),
        "EventSource fallback must never clear the saved WebSocket pushState"
    );

    // Allow WebSocket to reconnect and verify it sends the preserved pushState.
    server.set_refuse_websocket_upgrade(false);
    assert!(
        wait_until(Duration::from_secs(3), || {
            sub.ws_reconnect_count() >= 1 && server.websocket_push_subscribers() >= 1
        }),
        "WebSocket must reconnect after outage clears"
    );

    let seen_states = server.received_websocket_push_states();
    assert!(
        seen_states
            .iter()
            .any(|s| s.as_deref() == Some(saved_ps.as_str())),
        "reconnected WebSocket must send preserved pushState {saved_ps}, server saw {seen_states:?}"
    );

    let http_before = server.api_requests();
    let echo_after = client
        .echo(json!({"after_reconnect": 1}))
        .expect("request after reconnect");
    assert_eq!(echo_after, json!({"after_reconnect": 1}));
    assert_eq!(server.api_requests(), http_before);
    assert!(server.websocket_requests() >= 1);

    sub.stop();
}

#[test]
fn token_refresh_reaches_websocket_and_wakes_backoff() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token-v1")
        .start();

    // Use a long backoff so reconnection can only happen promptly because
    // set_credentials wakes the WebSocket supervisor immediately.
    let slow_backoff = WebSocketTransportConfig {
        timeouts: WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(2),
        },
        limits: WebSocketLimits::default(),
        initial_backoff: Duration::from_secs(10),
        max_backoff: Duration::from_secs(30),
        event_source_ping_seconds: 0,
    };

    let client = Client::builder()
        .websocket_config(slow_backoff)
        .connect(server.origin(), Credentials::bearer("token-v1"))
        .expect("connect with v1 token");

    let mut sub = client.unified_push(&["Email"]).expect("start unified push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer token-v1")
    );

    // Rotate token on the server and drop the socket. The client's stale token
    // gets rejected with 401 and enters the long 10 s backoff.
    server.set_bearer_token("token-v2");
    server.drop_websocket_connections();
    assert!(
        wait_until(Duration::from_secs(2), || {
            server.active_websocket_connections() == 0
                && client.transport_mode() == TransportMode::HttpFallback
        }),
        "dropped socket with expired token must enter fallback"
    );

    // Refresh credentials on Client: WebSocket must reconnect well before the
    // 10 s backoff expires, carrying the new Bearer token.
    let refresh_start = Instant::now();
    client.set_credentials(Credentials::bearer("token-v2"));
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    assert!(
        refresh_start.elapsed() < Duration::from_secs(3),
        "token refresh must wake backoff promptly, took {:?}",
        refresh_start.elapsed()
    );
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer token-v2")
    );

    let http_before = server.api_requests();
    let echo = client
        .echo(json!({"refreshed": true}))
        .expect("request over refreshed WebSocket");
    assert_eq!(echo, json!({"refreshed": true}));
    assert_eq!(server.api_requests(), http_before);
    assert!(server.websocket_requests() >= 1);

    let pushed = state_change("A1", "Email", "300");
    server.push_state_change(&pushed);
    let got = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("push over refreshed WebSocket");
    assert_eq!(got.changed, pushed.changed);

    sub.stop();
}

#[test]
fn http_only_server_reports_http_only_mode() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
    assert_eq!(client.transport_mode(), TransportMode::HttpOnly);

    let echo = client.echo(json!({"http": true})).expect("HTTP echo");
    assert_eq!(echo, json!({"http": true}));
    assert_eq!(server.api_requests(), 1);
    assert_eq!(server.websocket_requests(), 0);
}

#[test]
fn websocket_without_push_support_uses_websocket_for_requests_and_eventsource_for_push() {
    let server = MockServer::builder()
        .with_websocket_supports_push(false)
        .start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    // Requests still go over WebSocket when supportsPush is false.
    let echo1 = client.echo(json!({"ws": 1})).expect("first ws echo");
    assert_eq!(echo1, json!({"ws": 1}));
    assert_eq!(server.websocket_requests(), 1);
    assert_eq!(server.api_requests(), 0);
    assert_eq!(client.transport_mode(), TransportMode::WebSocket);

    // Push must fall back to EventSource rather than going silent.
    let mut sub = client
        .unified_push(&["Email"])
        .expect("start unified push with supportsPush=false");
    server.wait_for_event_source_subscriber(Duration::from_secs(2));
    assert_eq!(
        server.websocket_push_subscribers(),
        0,
        "must not send WebSocketPushEnable when supportsPush is false"
    );

    let pushed = state_change("A1", "Email", "77");
    server.push_state_change(&pushed);
    let got = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("EventSource must deliver StateChange when WebSocket supportsPush is false");
    assert_eq!(got.changed, pushed.changed);

    // Subsequent requests keep using WebSocket.
    let echo2 = client.echo(json!({"ws": 2})).expect("second ws echo");
    assert_eq!(echo2, json!({"ws": 2}));
    assert_eq!(server.websocket_requests(), 2);
    assert_eq!(server.api_requests(), 0);

    sub.stop();
}

#[test]
fn unified_push_drop_connection_and_cancel_flag_work_for_backend_supervisors() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    let mut sub = client.unified_push(&["Email"]).expect("start unified push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));

    let first = state_change("A1", "Email", "10");
    server.push_state_change(&first);
    let got1 = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("initial push");
    assert_eq!(got1.changed, first.changed);
    let saved_ps = sub.push_state().expect("pushState captured");

    let cancel = sub.cancel_flag();
    assert!(!cancel.is_cancelled());

    let dropper = sub.connection_dropper();
    dropper();

    assert!(
        wait_until(Duration::from_secs(3), || {
            sub.ws_reconnect_count() >= 1 && server.websocket_push_subscribers() >= 1
        }),
        "connection_dropper must trigger a WebSocket reconnect"
    );
    let seen_states = server.received_websocket_push_states();
    assert!(
        seen_states
            .iter()
            .any(|s| s.as_deref() == Some(saved_ps.as_str())),
        "reconnect after drop_connection must send saved pushState {saved_ps}, saw {seen_states:?}"
    );

    sub.stop();
    assert!(cancel.is_cancelled());
}

#[test]
fn a_new_socket_for_a_new_token_is_reported_as_a_reconnect() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token-v1")
        .start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::bearer("token-v1"))
        .expect("connect");
    let sub = client.unified_push(&["Email"]).expect("start unified push");
    let next = || sub.recv_item_timeout(Duration::from_secs(5));
    let mode = |reconnects| UnifiedPushItem::ModeChanged {
        mode: TransportMode::WebSocket,
        push_state: None,
        ws_reconnects: reconnects,
    };
    assert_eq!(next(), Some(mode(0)));

    server.set_bearer_token("token-v2");
    client.set_credentials(Credentials::bearer("token-v2"));
    assert_eq!(next(), Some(mode(1)));
}

#[test]
fn the_canceller_wakes_the_receiver() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    let mut sub = client.unified_push(&["Email"]).expect("start unified push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(5));

    let cancel = sub.canceller();
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            cancel();
        });
        assert_eq!(sub.recv_timeout(Duration::from_secs(10)), None);
    });
    assert!(sub.cancel_flag().is_cancelled());
    sub.stop();
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "a thread slept through the cancel: {:?}",
        start.elapsed()
    );
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn live_websocket_vs_http_request_latency() {
    use jmap_proto::mail::Mailbox;
    use jmap_proto::session::CAPABILITY_MAIL;

    let Ok(url) = std::env::var("JMAP_LIVE_SERVER_URL") else {
        eprintln!("JMAP_LIVE_SERVER_URL not set; skipping live WebSocket latency check");
        return;
    };
    let (Ok(user), Ok(password)) = (
        std::env::var("JMAP_LIVE_SERVER_WRITE_USER"),
        std::env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD"),
    ) else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping");
        return;
    };

    let rebase = std::env::var("JMAP_LIVE_SERVER_REBASE_URLS").is_ok_and(|value| value != "0");
    let ws_client = Client::builder()
        .rebase_urls_to_origin(rebase)
        .use_websocket(true)
        .connect(&url, Credentials::basic(&user, &password))
        .expect("connect ws client");
    let http_client = Client::builder()
        .rebase_urls_to_origin(rebase)
        .use_websocket(false)
        .connect(&url, Credentials::basic(&user, &password))
        .expect("connect http client");

    assert_eq!(ws_client.transport_mode(), TransportMode::WebSocket);
    assert_eq!(http_client.transport_mode(), TransportMode::HttpOnly);

    // Warm up one call on each transport before timing.
    let _ = ws_client.echo(json!({"warmup": "ws"})).expect("ws warmup");
    let _ = http_client
        .echo(json!({"warmup": "http"}))
        .expect("http warmup");

    let iterations = 20usize;
    let mut ws_latencies = Vec::with_capacity(iterations);
    let ws_total_start = Instant::now();
    for i in 0..iterations {
        let t0 = Instant::now();
        let out = ws_client.echo(json!({"i": i})).expect("ws echo");
        assert_eq!(out, json!({"i": i}));
        ws_latencies.push(t0.elapsed());
    }
    let ws_total = ws_total_start.elapsed();

    let mut http_latencies = Vec::with_capacity(iterations);
    let http_total_start = Instant::now();
    for i in 0..iterations {
        let t0 = Instant::now();
        let out = http_client.echo(json!({"i": i})).expect("http echo");
        assert_eq!(out, json!({"i": i}));
        http_latencies.push(t0.elapsed());
    }
    let http_total = http_total_start.elapsed();

    ws_latencies.sort();
    http_latencies.sort();
    let ws_min = ws_latencies[0];
    let ws_median = ws_latencies[iterations / 2];
    let ws_p95 = ws_latencies[(iterations * 95) / 100];
    let http_min = http_latencies[0];
    let http_median = http_latencies[iterations / 2];
    let http_p95 = http_latencies[(iterations * 95) / 100];

    eprintln!(
        "LIVE LATENCY ({iterations} Core/echo): WebSocket total={ws_total:?} min={ws_min:?} median={ws_median:?} p95={ws_p95:?} | HTTP total={http_total:?} min={http_min:?} median={http_median:?} p95={http_p95:?}",
    );

    let account = ws_client
        .primary_account(CAPABILITY_MAIL)
        .expect("primary mail account");

    // Measure Mailbox/get latency over both transports.
    let mut ws_mb_latencies = Vec::with_capacity(iterations);
    let ws_mb_total_start = Instant::now();
    for _ in 0..iterations {
        let t0 = Instant::now();
        let _ = ws_client.mailbox_get(&account).expect("ws Mailbox/get");
        ws_mb_latencies.push(t0.elapsed());
    }
    let ws_mb_total = ws_mb_total_start.elapsed();

    let mut http_mb_latencies = Vec::with_capacity(iterations);
    let http_mb_total_start = Instant::now();
    for _ in 0..iterations {
        let t0 = Instant::now();
        let _ = http_client.mailbox_get(&account).expect("http Mailbox/get");
        http_mb_latencies.push(t0.elapsed());
    }
    let http_mb_total = http_mb_total_start.elapsed();

    ws_mb_latencies.sort();
    http_mb_latencies.sort();
    eprintln!(
        "LIVE LATENCY ({iterations} Mailbox/get): WebSocket total={ws_mb_total:?} min={:?} median={:?} p95={:?} | HTTP total={http_mb_total:?} min={:?} median={:?} p95={:?}",
        ws_mb_latencies[0],
        ws_mb_latencies[iterations / 2],
        ws_mb_latencies[(iterations * 95) / 100],
        http_mb_latencies[0],
        http_mb_latencies[iterations / 2],
        http_mb_latencies[(iterations * 95) / 100],
    );

    // Also verify unified push + request over the same WebSocket connection on
    // live Stalwart, including drop and reconnect recovery.
    let mut sub = ws_client
        .unified_push(&["Mailbox"])
        .expect("start unified push on live server");
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let created = ws_client
        .mailbox_create(&account, &Mailbox::new(format!("agent-ws-live-{suffix}")))
        .expect("create temporary mailbox over WebSocket");
    let mb_id = created.id.expect("created mailbox id");

    let pushed = sub
        .recv_timeout(Duration::from_secs(5))
        .expect("live WebSocket push StateChange for Mailbox/set");
    eprintln!(
        "LIVE PUSH: received StateChange {:?}, pushState={:?}",
        pushed.changed,
        sub.push_state()
    );

    // Drop the live WebSocket and confirm unified transport reconnects and
    // still delivers push and requests cleanly.
    sub.drop_connection();
    assert!(
        wait_until(Duration::from_secs(5), || sub.ws_reconnect_count() >= 1),
        "live unified WebSocket must reconnect after drop_connection"
    );
    ws_client
        .mailbox_destroy(&account, &mb_id)
        .expect("destroy temporary mailbox after WebSocket reconnect");
    let pushed_after = sub
        .recv_timeout(Duration::from_secs(5))
        .expect("live WebSocket push StateChange after reconnect");
    eprintln!(
        "LIVE PUSH AFTER RECONNECT (reconnects={}): received StateChange {:?}",
        sub.ws_reconnect_count(),
        pushed_after.changed,
    );

    sub.stop();
}

/// The number of [`UnifiedPushItem::Unauthorized`] during `time`.
fn refusals(sub: &UnifiedPushSubscription, time: Duration) -> usize {
    let deadline = Instant::now() + time;
    let mut refusals = 0;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if sub.recv_item_timeout(left) == Some(UnifiedPushItem::Unauthorized) {
            refusals += 1;
        }
    }
    refusals
}

#[test]
fn refused_credentials_are_reported_one_time_for_each_credential() {
    // The first server also refuses the fallback stream, the second has none.
    for event_source in [true, false] {
        let mut builder = MockServer::builder().with_websocket().bearer_token("a");
        if !event_source {
            builder = builder.without_event_source();
        }
        let server = builder.start();
        let client = Client::builder()
            .websocket_config(fast_ws_config())
            .connect(server.origin(), Credentials::bearer("a"))
            .expect("connect");
        let mut sub = client.unified_push(&["Email"]).expect("start unified push");
        server.wait_for_websocket_push_subscriber(Duration::from_secs(5));
        assert_eq!(refusals(&sub, Duration::from_millis(200)), 0);

        server.set_bearer_token("b");
        server.drop_websocket_connections();
        assert_eq!(refusals(&sub, Duration::from_secs(2)), 1, "{event_source}");

        client.set_credentials(Credentials::bearer("still wrong"));
        assert_eq!(refusals(&sub, Duration::from_secs(2)), 1, "{event_source}");

        client.set_credentials(Credentials::bearer("b"));
        server.wait_for_websocket_push_subscriber(Duration::from_secs(5));
        assert_eq!(refusals(&sub, Duration::from_millis(200)), 0);

        // The same credential worked again, so its next refusal is news.
        for _ in 0..2 {
            server.set_bearer_token("c");
            server.drop_websocket_connections();
            assert_eq!(refusals(&sub, Duration::from_secs(2)), 1, "{event_source}");
            server.set_bearer_token("b");
            server.wait_for_websocket_push_subscriber(Duration::from_secs(5));
            assert_eq!(refusals(&sub, Duration::from_millis(200)), 0);
        }
        sub.stop();
    }
}

/// A caller can start a new subscription before it drops the old one.
#[test]
fn a_new_subscription_stays_after_the_old_one_stops() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::builder()
        .websocket_config(fast_ws_config())
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    let mut old = client.unified_push(&["Mailbox"]).expect("the first push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
    let new = client.unified_push(&["Email"]).expect("the second push");
    old.stop();

    // The server can handle the new `WebSocketPushEnable` after the first change.
    let mut received = None;
    for state in 1..=20 {
        server.push_state_change(&state_change("A1", "Email", &state.to_string()));
        received = new.recv_timeout(Duration::from_millis(100));
        if received.is_some() {
            break;
        }
    }

    assert!(received.is_some(), "the new subscription gets no change");
}
