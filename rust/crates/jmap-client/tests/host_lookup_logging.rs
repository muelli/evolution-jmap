// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the RFC 8620 §2.2 SRV lookup (`resolver.rs`) and the
//! TCP host resolution (`host_lookup.rs`). Both logged nothing: a user who
//! reports "cannot reach the server" leaves no trace of which SRV target
//! or which resolved address the client actually tried.

#![cfg(feature = "websocket")]

use std::time::Duration;

use jmap_blocking::{ClientBuilder, Credentials};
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

struct FoundResolver;
impl jmap_blocking::resolver::Resolver for FoundResolver {
    fn lookup_srv(&self, _domain: &str) -> Option<jmap_blocking::resolver::SrvTarget> {
        Some(jmap_blocking::resolver::SrvTarget {
            host: "srv-trace-check.invalid".to_owned(),
            port: 9999,
        })
    }
}

struct NoneResolver;
impl jmap_blocking::resolver::Resolver for NoneResolver {
    fn lookup_srv(&self, _domain: &str) -> Option<jmap_blocking::resolver::SrvTarget> {
        None
    }
}

#[test]
fn connect_domain_traces_a_found_srv_target_and_the_resulting_origin() {
    let (_, captured) = capture(|| {
        ClientBuilder::default()
            .connect_timeout(Duration::from_millis(500))
            .resolver(FoundResolver)
            .connect_domain("trace-check.invalid", Credentials::none())
    });

    let srv = field(&captured, "srv");
    assert!(
        srv.iter()
            .any(|v| v.contains("srv-trace-check.invalid") && v.contains("9999")),
        "expected the traced SRV lookup to show the found target, got {captured:?}"
    );
    let origin = field(&captured, "origin");
    assert!(
        origin
            .iter()
            .any(|v| v.contains("srv-trace-check.invalid:9999")),
        "expected the traced origin to use the SRV target, got {captured:?}"
    );
}

#[test]
fn connect_domain_traces_no_srv_target_and_the_fallback_to_the_bare_domain() {
    let (_, captured) = capture(|| {
        ClientBuilder::default()
            .connect_timeout(Duration::from_millis(500))
            .resolver(NoneResolver)
            .connect_domain("no-srv-trace-check.invalid", Credentials::none())
    });

    let domain = field(&captured, "domain");
    assert!(
        domain
            .iter()
            .any(|v| v.contains("no-srv-trace-check.invalid")),
        "expected the traced SRV lookup to show the queried domain, got {captured:?}"
    );
    let srv = field(&captured, "srv");
    assert!(
        srv.iter().any(|v| v.contains("None")),
        "expected the traced SRV lookup to show no target found, got {captured:?}"
    );
    let origin = field(&captured, "origin");
    assert!(
        origin
            .iter()
            .any(|v| v == &"https://no-srv-trace-check.invalid"),
        "expected the traced origin to fall back to the bare domain, got {captured:?}"
    );
}

#[test]
fn a_websocket_connect_traces_the_dial_target_and_its_resolved_address() {
    let server = MockServer::builder().with_websocket().start();
    let client =
        jmap_blocking::Client::connect(server.origin(), Credentials::none()).expect("connect");

    // The first call upgrades to a WebSocket connection on this thread, which
    // resolves the dial target before it opens the TCP socket.
    let (echoed, captured) =
        capture(|| client.echo(serde_json::json!({"marker": "host-lookup-trace-check"})));
    echoed.expect("echo over websocket");

    let dial = field(&captured, "dial");
    assert!(
        dial.iter().any(|v| v.contains("127.0.0.1")),
        "expected the traced host resolution to show the dial target, got {captured:?}"
    );
    let addrs = field(&captured, "addrs");
    assert!(
        addrs.iter().any(|v| v.contains("127.0.0.1")),
        "expected the traced host resolution to show the chosen address, got {captured:?}"
    );
}
