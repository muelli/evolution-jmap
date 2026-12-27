// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the bytes of a WebSocket API request and response,
//! and of a pushed StateChange frame on the dedicated push channel.
//!
//! The HTTP transport logs the full JMAP request and response body at
//! `trace`. The WebSocket transport logged only the method names, never the
//! frame bytes, and the push channel logged no received frame at all. This
//! proves each frame reaches the log, and that a password never does.

#![cfg(feature = "websocket")]

use std::collections::BTreeMap;
use std::time::Duration;

use jmap_blocking::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::push::StateChange;
use jmap_proto::{Id, State};
use jmap_tracing_capture::capture;
use serde_json::json;
use tracing::Level;

type Captured = Vec<(Level, String, String)>;

fn frames<'a>(captured: &'a Captured, name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(_, n, _)| n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

#[test]
fn a_websocket_call_traces_the_request_and_response_frame() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");

    let (echoed, captured) = capture(|| client.echo(json!({"marker": "ws-trace-check"})));
    let echoed = echoed.expect("echo over websocket");
    assert_eq!(echoed, json!({"marker": "ws-trace-check"}));

    let frames = frames(&captured, "frame");
    assert!(
        frames
            .iter()
            .any(|f| f.contains("ws-trace-check") && f.contains("Core/echo")),
        "expected a traced WebSocket request frame with the call, got {captured:?}"
    );
    assert!(
        frames
            .iter()
            .any(|f| f.contains("ws-trace-check") && f.contains(r#""@type":"Response""#)),
        "expected a traced WebSocket response frame with the result, got {captured:?}"
    );
}

#[test]
fn a_websocket_call_with_a_password_never_traces_it() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::connect(
        server.origin(),
        Credentials::basic("agent-ws-trace", "s3cr3t-ws-password"),
    )
    .expect("connect");

    let (echoed, captured) = capture(|| client.echo(json!({"marker": "cred-check"})));
    echoed.expect("echo over websocket with basic credentials");

    for (_, name, value) in &captured {
        assert!(
            !value.contains("s3cr3t-ws-password"),
            "field {name} leaked the password: {value}"
        );
    }
}

#[test]
fn a_pushed_state_change_traces_its_raw_frame_where_it_is_received() {
    let server = MockServer::builder().with_websocket().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
    let sub = client.websocket_push(&["Mailbox"]).expect("start push");
    assert_eq!(
        sub.recv_item_timeout(Duration::from_secs(3)),
        Some(jmap_blocking::websocket::WebSocketPushItem::Connected),
        "the first connect comes before any pushed change"
    );
    server.wait_for_websocket_push_subscriber(Duration::from_secs(2));

    let pushed = StateChange::new(BTreeMap::from([(
        Id::new("acc-trace"),
        BTreeMap::from([("Mailbox".to_owned(), State::from("state-trace-1"))]),
    )]));
    server.push_state_change(&pushed);

    let (item, captured) = capture(|| sub.recv_item_timeout(Duration::from_secs(3)));
    item.expect("pushed state change arrives");

    let frames = frames(&captured, "frame");
    assert!(
        frames
            .iter()
            .any(|f| f.contains("acc-trace") && f.contains("state-trace-1")),
        "expected a traced push StateChange frame, got {captured:?}"
    );
}
