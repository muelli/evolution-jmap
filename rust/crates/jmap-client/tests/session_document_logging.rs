// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the JMAP session document (RFC 8620 §2).
//!
//! `refresh_session` logged only the HTTP request line, never the session
//! document itself: accounts, capabilities and endpoint URLs. This was the
//! missing piece when debugging a shared address book that needed
//! `EVOLUTION_JMAP_WEBSOCKET=0` to see what the server advertised. This
//! proves the document reaches the log on connect and on a later refresh,
//! and that a password never does.

use jmap_blocking::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_tracing_capture::capture;
use tracing::Level;

type Captured = Vec<(Level, String, String)>;

fn field<'a>(captured: &'a Captured, name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(_, n, _)| n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

#[test]
fn connecting_traces_the_session_document() {
    let server = MockServer::builder().start();

    let (client, captured) = capture(|| Client::connect(server.origin(), Credentials::none()));
    let client = client.expect("mock server should accept an anonymous connection");

    let sessions = field(&captured, "session");
    assert!(
        sessions
            .iter()
            .any(|s| s.contains(&client.session().username) && s.contains("capabilities")),
        "expected a traced session document with the username and capabilities, got {captured:?}"
    );
}

#[test]
fn refreshing_the_session_traces_it_again() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");

    let (result, captured) = capture(|| client.refresh_session());
    result.expect("refresh should succeed");

    assert!(
        !field(&captured, "session").is_empty(),
        "expected a traced session document on refresh, got {captured:?}"
    );
}

#[test]
fn a_session_fetch_with_a_password_never_traces_it() {
    let server = MockServer::builder().start();

    let (client, captured) = capture(|| {
        Client::connect(
            server.origin(),
            Credentials::basic("agent-session-trace", "s3cr3t-session-password"),
        )
    });
    client.expect("mock server should accept basic credentials");

    for (_, name, value) in &captured {
        assert!(
            !value.contains("s3cr3t-session-password"),
            "field {name} leaked the password: {value}"
        );
    }
}
