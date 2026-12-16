// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Push of a backend uses the WebSocket that its JMAP requests use.

use std::collections::BTreeMap;
use std::ptr;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use gobject_sys::{G_TYPE_OBJECT, GObject, g_object_new_with_properties, g_object_unref};
use jmap_backend_core::push;
use jmap_client::ws_transport::WebSocketTransportConfig;
use jmap_client::{Client, Credentials, WebSocketLimits, WebSocketTimeouts};
use jmap_mock::MockServer;
use jmap_proto::State;
use jmap_proto::push::StateChange;
use serde_json::json;

fn fast_config() -> WebSocketTransportConfig {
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

fn plain_object() -> *mut GObject {
    // SAFETY: `G_TYPE_OBJECT` is instantiable and needs no properties.
    unsafe { g_object_new_with_properties(G_TYPE_OBJECT, 0, ptr::null_mut(), ptr::null_mut()) }
        .cast()
}

fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    check()
}

fn change(server: &MockServer, kind: &str, state: &str) -> StateChange {
    StateChange::new(BTreeMap::from([(
        server.account_id(),
        BTreeMap::from([(kind.to_owned(), State::new(state))]),
    )]))
}

#[test]
fn push_and_requests_of_one_backend_share_one_websocket() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token")
        .start();
    let client = Client::builder()
        .websocket_config(fast_config())
        .connect(server.origin(), Credentials::bearer("token"))
        .expect("connect");
    client
        .echo(json!({"hello": 1}))
        .expect("echo over WebSocket");
    assert_eq!(server.websocket_connections(), 1);

    let backend = plain_object();
    let (tx, rx) = channel();
    // SAFETY: `backend` is a live `GObject` owned by this test until `g_object_unref`.
    let mut push = unsafe {
        push::start_for_with(
            backend,
            &client,
            &server.account_id(),
            &["Email"],
            move |_object, matched| {
                let _ = tx.send(matched.to_vec());
            },
        )
    }
    .expect("push starts");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(5));

    server.push_state_change(&change(&server, "Email", "s1"));
    let matched = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the push reaches the backend");
    assert_eq!(matched, vec!["Email".to_owned()]);

    client.echo(json!({"hello": 2})).expect("echo after push");
    assert_eq!(
        server.websocket_connections(),
        1,
        "push must use the WebSocket of the requests, not a second one"
    );
    assert!(push.is_websocket());

    push.stop();
    // The stop of push must not close the socket of the requests.
    client.echo(json!({"hello": 3})).expect("echo after stop");
    assert_eq!(server.websocket_connections(), 1);
    // SAFETY: releases this test's sole reference to `backend`.
    unsafe { g_object_unref(backend) };
}

#[test]
fn a_new_shared_websocket_after_a_drop_refreshes_the_gap() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token")
        .start();
    let client = Client::builder()
        .websocket_config(fast_config())
        .connect(server.origin(), Credentials::bearer("token"))
        .expect("connect");

    let backend = plain_object();
    let (tx, rx) = channel();
    // SAFETY: `backend` is a live `GObject` owned by this test until `g_object_unref`.
    let mut push = unsafe {
        push::start_for_with(
            backend,
            &client,
            &server.account_id(),
            &["Email"],
            move |_object, matched| {
                let _ = tx.send(matched.to_vec());
            },
        )
    }
    .expect("push starts");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(5));
    rx.recv_timeout(Duration::from_secs(5))
        .expect("the first connect refreshes one time");
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the first connect refreshes only one time"
    );

    server.drop_websocket_connections();
    let gap = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("a reconnect refreshes the gap");
    assert_eq!(gap, vec!["Email".to_owned()]);
    assert!(wait_until(Duration::from_secs(5), || {
        server.websocket_push_subscribers() == 1
    }));

    push.stop();
    // SAFETY: releases this test's sole reference to `backend`.
    unsafe { g_object_unref(backend) };
}

#[test]
fn a_change_before_push_is_up_gets_a_refresh_on_the_first_connect() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token")
        .start();
    let client = Client::builder()
        .websocket_config(fast_config())
        .connect(server.origin(), Credentials::bearer("token"))
        .expect("connect");
    // The backend reads its state here. Then the server changes, with no
    // push subscriber yet: no client gets this `StateChange`.
    client.echo(json!({"read": 1})).expect("first read");
    assert_eq!(server.websocket_push_subscribers(), 0);
    server.push_state_change(&change(&server, "Email", "s1"));

    let backend = plain_object();
    let (tx, rx) = channel();
    // SAFETY: `backend` is a live `GObject` owned by this test until `g_object_unref`.
    let mut push = unsafe {
        push::start_for_with(
            backend,
            &client,
            &server.account_id(),
            &["Email", "Mailbox"],
            move |_object, matched| {
                let _ = tx.send(matched.to_vec());
            },
        )
    }
    .expect("push starts");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(5));

    let first = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("push came up after a change, but no refresh ran for that change");
    assert_eq!(first, vec!["Email".to_owned(), "Mailbox".to_owned()]);

    push.stop();
    // SAFETY: releases this test's sole reference to `backend`.
    unsafe { g_object_unref(backend) };
}
