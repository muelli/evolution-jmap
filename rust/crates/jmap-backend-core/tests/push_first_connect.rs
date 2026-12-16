// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A change before the push stream is up gets one refresh on the first
//! connect, for EventSource, for a second WebSocket that carries only push,
//! and for the EventSource fallback of the shared WebSocket.

use std::collections::BTreeMap;
use std::ptr;
use std::sync::mpsc::channel;
use std::time::Duration;

use gobject_sys::{G_TYPE_OBJECT, GObject, g_object_new_with_properties, g_object_unref};
use jmap_backend_core::push;
use jmap_client::transport::UreqTransport;
use jmap_client::ws_transport::WebSocketTransportConfig;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::State;
use jmap_proto::push::StateChange;
use serde_json::json;

fn plain_object() -> *mut GObject {
    // SAFETY: `G_TYPE_OBJECT` is instantiable and needs no properties.
    unsafe { g_object_new_with_properties(G_TYPE_OBJECT, 0, ptr::null_mut(), ptr::null_mut()) }
        .cast()
}

fn change(server: &MockServer, kind: &str, state: &str) -> StateChange {
    StateChange::new(BTreeMap::from([(
        server.account_id(),
        BTreeMap::from([(kind.to_owned(), State::new(state))]),
    )]))
}

/// Reads with `client`, changes the server with no subscriber, starts push,
/// and expects one refresh for all types.
fn expect_a_refresh_on_the_first_connect(server: &MockServer, client: &Client, websocket: bool) {
    // The backend reads its state here. Then the server changes, with no
    // push subscriber yet: no client gets this `StateChange`.
    client.echo(json!({"read": 1})).expect("first read");
    server.push_state_change(&change(server, "Email", "s1"));

    let backend = plain_object();
    let (tx, rx) = channel();
    // SAFETY: `backend` is a live `GObject` owned by this test until `g_object_unref`.
    let mut push = unsafe {
        push::start_for_with(
            backend,
            client,
            &server.account_id(),
            &["Email", "Mailbox"],
            move |_object, matched| {
                let _ = tx.send(matched.to_vec());
            },
        )
    }
    .expect("push starts");
    assert_eq!(push.is_websocket(), websocket);

    let first = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("push came up after a change, but no refresh ran for that change");
    assert_eq!(first, vec!["Email".to_owned(), "Mailbox".to_owned()]);
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the first connect must give one refresh only"
    );

    push.stop();
    // SAFETY: releases this test's sole reference to `backend`.
    unsafe { g_object_unref(backend) };
}

#[test]
fn a_change_before_the_eventsource_stream_is_up_gets_a_refresh_on_the_first_connect() {
    let server = MockServer::builder().bearer_token("token").start();
    let client = Client::builder()
        .connect(server.origin(), Credentials::bearer("token"))
        .expect("connect");
    expect_a_refresh_on_the_first_connect(&server, &client, false);
}

#[test]
fn a_change_before_the_second_push_socket_is_up_gets_a_refresh_on_the_first_connect() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token")
        .start();
    // A client with its own transport sends its requests over HTTP, so push
    // gets its own socket.
    let client = Client::builder()
        .transport(UreqTransport::default())
        .connect(server.origin(), Credentials::bearer("token"))
        .expect("connect");
    expect_a_refresh_on_the_first_connect(&server, &client, true);
    assert_eq!(server.websocket_requests(), 0);
}

#[test]
fn a_change_before_the_fallback_eventsource_is_up_gets_a_refresh_on_its_connect() {
    // The server offers WebSocket push but refuses the upgrade, so the push
    // of the shared socket uses its EventSource fallback.
    let server = MockServer::builder()
        .refuse_websocket_upgrade(true)
        .bearer_token("token")
        .start();
    let client = Client::builder()
        .websocket_config(WebSocketTransportConfig {
            initial_backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(30),
            event_source_ping_seconds: 0,
            ..WebSocketTransportConfig::default()
        })
        .connect(server.origin(), Credentials::bearer("token"))
        .expect("connect");
    expect_a_refresh_on_the_first_connect(&server, &client, true);
    assert_eq!(server.websocket_requests(), 0);
}
