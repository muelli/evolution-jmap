// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `source::connect` uses the RFC 8887 WebSocket transport by default, and
//! `EVOLUTION_JMAP_WEBSOCKET=off` turns it off. This binary has one test,
//! because the test changes the process environment.

use jmap_backend_core::source::{ConnectTarget, connect};
use jmap_client::Credentials;
use jmap_mock::MockServer;
use serde_json::json;

const VARIABLE: &str = "EVOLUTION_JMAP_WEBSOCKET";

#[test]
fn connect_sends_calls_over_the_websocket_unless_the_variable_turns_it_off() {
    let server = MockServer::builder()
        .with_websocket()
        .bearer_token("token")
        .start();
    let target = ConnectTarget::Origin(server.origin().to_owned());

    // SAFETY: the only test of this binary, so no other thread reads the
    // environment.
    unsafe { std::env::remove_var(VARIABLE) };
    let client = connect(&target, false, Credentials::bearer("token")).expect("connect");
    client.echo(json!({"call": 1})).expect("echo");
    let over_websocket = server.websocket_requests();
    assert!(over_websocket > 0, "the default must use the WebSocket");

    // SAFETY: as above.
    unsafe { std::env::set_var(VARIABLE, "off") };
    let client = connect(&target, false, Credentials::bearer("token")).expect("connect");
    client.echo(json!({"call": 2})).expect("echo");
    assert_eq!(
        server.websocket_requests(),
        over_websocket,
        "\"off\" must send each call over HTTP"
    );
    // SAFETY: as above.
    unsafe { std::env::remove_var(VARIABLE) };
}
