// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integration tests for the RFC 8887 `/jmap/ws` endpoint in `jmap-mock`.

use std::collections::BTreeMap;
use std::time::Duration;

use jmap_client::{Client, Credentials, WebSocketPushTimeouts};
use jmap_mock::MockServer;
use jmap_proto::push::StateChange;
use jmap_proto::request::Invocation;
use jmap_proto::session::{CAPABILITY_CORE, CAPABILITY_MAIL, CAPABILITY_WEBSOCKET};
use jmap_proto::{Id, State};
use serde_json::json;

#[test]
fn mock_websocket_advertises_capability_and_serves_requests() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("secret-token")
        .start();

    let client = Client::connect(server.origin(), Credentials::bearer("secret-token"))
        .expect("connect to mock");
    let session = client.session();
    let cap = session
        .capabilities
        .get(CAPABILITY_WEBSOCKET)
        .expect("session advertises websocket capability");
    assert_eq!(cap.get("supportsPush"), Some(&json!(true)));
    assert!(
        cap.get("url")
            .and_then(|v| v.as_str())
            .is_some_and(|u| u.starts_with("ws://127.0.0.1:") && u.ends_with("/jmap/ws")),
        "unexpected ws url: {cap:?}"
    );

    let ws = client.connect_websocket().expect("connect websocket");
    let responses = ws
        .call(
            [CAPABILITY_CORE, CAPABILITY_MAIL],
            [Invocation::new(
                "Mailbox/get",
                &json!({"accountId": server.account_id()}),
                "c0",
            )
            .expect("invocation")],
        )
        .expect("Mailbox/get over websocket");
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0].name, "Mailbox/get");
    assert_eq!(server.websocket_requests(), 1);
    assert_eq!(server.api_requests(), 0);
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer secret-token")
    );
}

#[test]
fn mock_websocket_rejects_unauthorized_and_refused_upgrades() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("good-token")
        .start();

    let client = Client::connect(server.origin(), Credentials::bearer("good-token"))
        .expect("connect with good token");

    server.set_bearer_token("rotated-token");
    assert!(
        client.connect_websocket().is_err(),
        "stale token must be rejected on upgrade"
    );
    assert!(server.unauthorized_responses() >= 1);

    client.set_credentials(Credentials::bearer("rotated-token"));
    server.set_refuse_websocket_upgrade(true);
    assert!(
        client.connect_websocket().is_err(),
        "refuse_websocket_upgrade must reject handshake"
    );

    server.set_refuse_websocket_upgrade(false);
    let ws = client
        .connect_websocket()
        .expect("handshake succeeds after refusal clears and token updates");
    assert_eq!(
        server.last_websocket_authorization().as_deref(),
        Some("Bearer rotated-token")
    );
    drop(ws);
}

#[test]
fn mock_websocket_push_delivers_and_replays_after_drop() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");

    let timeouts = WebSocketPushTimeouts {
        connect: Duration::from_secs(2),
        ping_interval: Duration::from_secs(30),
        ping_timeout: Duration::from_secs(5),
        initial_backoff: Duration::from_millis(30),
        max_backoff: Duration::from_millis(100),
    };
    let mut sub = client
        .websocket_push_with_timeouts(&["Email"], timeouts)
        .expect("start ws push");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));

    let change1 = StateChange::new(BTreeMap::from([(
        Id::new("A1"),
        BTreeMap::from([("Email".to_owned(), State::new("10"))]),
    )]));
    server.push_state_change(&change1);
    let got1 = sub
        .recv_timeout(Duration::from_secs(2))
        .expect("first pushed state change");
    assert_eq!(got1.changed, change1.changed);
    let saved_ps = sub.push_state().expect("server sent pushState");

    // Force-drop the socket, push a second change while offline, and confirm
    // reconnect replays it using the saved pushState.
    server.drop_websocket_connections();
    let change2 = StateChange::new(BTreeMap::from([(
        Id::new("A1"),
        BTreeMap::from([("Email".to_owned(), State::new("11"))]),
    )]));
    server.push_state_change(&change2);

    let got2 = sub
        .recv_timeout(Duration::from_secs(3))
        .expect("replayed state change after reconnect");
    assert_eq!(got2.changed, change2.changed);
    let states = server.received_websocket_push_states();
    assert!(
        states
            .iter()
            .any(|s| s.as_deref() == Some(saved_ps.as_str())),
        "expected reconnect WebSocketPushEnable to carry saved pushState {saved_ps}, saw {states:?}"
    );
    sub.stop();
}
