// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Push of a backend uses the WebSocket that its JMAP requests use.

use std::collections::BTreeMap;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use gobject_sys::{G_TYPE_OBJECT, GObject, g_object_new_with_properties, g_object_unref};
use jmap_backend_core::push::{self, PushRefresh};
use jmap_client::ws_transport::{TransportMode, WebSocketTransportConfig};
use jmap_client::{Client, Credentials, Error, WebSocketLimits, WebSocketTimeouts};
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

/// Runs a refresh as the backends do: a read, and after a 401 a new token and
/// the read again. Counts the calls.
fn refresh_with_new_token(client: &Client, refreshes: &AtomicUsize) {
    refreshes.fetch_add(1, Ordering::SeqCst);
    if let Err(Error::Http { status: 401, .. }) = client.echo(json!({"read": 1})) {
        client.set_credentials(Credentials::bearer("new"));
        client.echo(json!({"read": 2})).expect("read again");
    }
}

fn push_subscribers(server: &MockServer) -> usize {
    let state = server.state();
    let event_source = state
        .lock()
        .expect("mock state")
        .event_source
        .subscriber_count();
    server.websocket_push_subscribers() + event_source
}

#[test]
fn push_on_the_shared_socket_works_again_after_the_token_expired_while_idle() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("old")
        .start();
    let client = Client::builder()
        .websocket_config(fast_config())
        .connect(server.origin(), Credentials::bearer("old"))
        .expect("connect");
    let client = Arc::new(client);
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut push = PushRefresh::start_for_client(&client, &server.account_id(), &["Email"], {
        let (client, refreshes) = (Arc::clone(&client), Arc::clone(&refreshes));
        move |_types: &[String]| refresh_with_new_token(&client, &refreshes)
    })
    .expect("push starts");
    server.wait_for_websocket_push_subscriber(Duration::from_secs(5));
    assert!(wait_until(Duration::from_secs(5), || {
        refreshes.load(Ordering::SeqCst) == 1
    }));

    // The token expires, then the server or the network ends the idle connection.
    server.set_bearer_token("new");
    server.drop_websocket_connections();

    assert!(
        wait_until(Duration::from_secs(5), || {
            client.authorization_header().as_deref() == Some("Bearer new")
        }),
        "a refused push starts no refresh"
    );
    assert!(
        wait_until(Duration::from_secs(5), || push_subscribers(&server) > 0),
        "push is not up again"
    );
    push.stop();
}

#[test]
fn push_on_an_event_source_works_again_after_the_token_expired() {
    let server = MockServer::builder().bearer_token("old").start();
    let client = Client::connect(server.origin(), Credentials::bearer("old")).expect("connect");
    let client = Arc::new(client);
    server.set_bearer_token("new");
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut push = PushRefresh::start_for_client(&client, &server.account_id(), &["Email"], {
        let (client, refreshes) = (Arc::clone(&client), Arc::clone(&refreshes));
        move |_types: &[String]| refresh_with_new_token(&client, &refreshes)
    })
    .expect("push starts");

    assert!(
        wait_until(Duration::from_secs(5), || {
            client.authorization_header().as_deref() == Some("Bearer new")
        }),
        "a refused push starts no refresh"
    );
    push.set_headers(push::authorization_headers(&client));
    assert!(
        wait_until(Duration::from_secs(10), || push_subscribers(&server) > 0),
        "push is not up again"
    );
    push.stop();
}

#[test]
fn a_refused_push_starts_one_refresh_for_each_token() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("old")
        .start();
    let client = Client::builder()
        .websocket_config(fast_config())
        .connect(server.origin(), Credentials::bearer("old"))
        .expect("connect");
    server.set_bearer_token("new");
    let (tx, rx) = channel();
    let mut push = PushRefresh::start_for_client(
        &client,
        &server.account_id(),
        &["Email"],
        move |types: &[String]| {
            let _ = tx.send(types.to_vec());
        },
    )
    .expect("push starts");

    let types = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("a refused push starts a refresh");
    assert_eq!(types, vec!["Email".to_owned()]);
    let refused = server.unauthorized_responses();
    assert!(wait_until(Duration::from_secs(5), || {
        server.unauthorized_responses() > refused + 5
    }));
    // Longer than the shortest time between two refreshes of the pump.
    assert!(
        rx.recv_timeout(Duration::from_secs(11)).is_err(),
        "the same token must not start a second refresh"
    );
    push.stop();
}

#[test]
fn a_fallback_event_source_works_again_after_the_token_expired() {
    let server = MockServer::builder()
        .refuse_websocket_upgrade(true)
        .bearer_token("old")
        .start();
    let client = Client::builder()
        .websocket_config(fast_config())
        .connect(server.origin(), Credentials::bearer("old"))
        .expect("connect");
    let client = Arc::new(client);
    server.set_bearer_token("new");
    let refreshes = Arc::new(AtomicUsize::new(0));
    let mut push = PushRefresh::start_for_client(&client, &server.account_id(), &["Email"], {
        let (client, refreshes) = (Arc::clone(&client), Arc::clone(&refreshes));
        move |_types: &[String]| refresh_with_new_token(&client, &refreshes)
    })
    .expect("push starts");

    assert!(
        wait_until(Duration::from_secs(10), || push_subscribers(&server) > 0),
        "push is not up again"
    );
    assert_eq!(client.transport_mode(), TransportMode::HttpFallback);
    push.stop();
}
