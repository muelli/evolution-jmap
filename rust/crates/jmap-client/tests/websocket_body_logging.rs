// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the bytes of a WebSocket API request and response.
//!
//! The HTTP transport logs the full JMAP request and response body at
//! `trace`. The WebSocket transport logged only the method names, never the
//! frame bytes. This proves both frames reach the log, and that a password
//! never does.

#![cfg(feature = "websocket")]

use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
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
