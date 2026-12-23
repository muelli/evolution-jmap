// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A server whose certificate comes from a private CA works on HTTP,
//! EventSource and WebSocket when the client trusts that CA, and only then.

#![cfg(all(feature = "transport-ureq", feature = "websocket"))]

#[path = "common/tls_front.rs"]
mod tls_front;

use std::time::Duration;

use jmap_blocking::transport::CancelFlag;
use jmap_blocking::{
    Client, Credentials, Error, EventSourceItem, EventSourceSubscription, EventSourceTimeouts,
    RootCertificates, SharedHeaders, TransportMode, WebSocketPushItem,
};
use jmap_mock::MockServer;

const WAIT: Duration = Duration::from_secs(10);

fn private_ca() -> RootCertificates {
    RootCertificates::from_der([tls_front::CA])
}

fn connect(origin: &str, roots: RootCertificates) -> Result<Client, Error> {
    Client::builder()
        .rebase_urls_to_origin(true)
        .root_certificates(roots)
        .connect(origin, Credentials::basic("user", "secret"))
}

fn assert_certificate_refused(result: Result<Client, Error>) {
    let error = result.map(|_| ()).expect_err("the certificate is refused");
    assert!(
        error.to_string().contains("UnknownIssuer"),
        "refused for another reason: {error}"
    );
}

#[test]
fn the_built_in_list_refuses_a_private_ca() {
    let server = MockServer::builder().start();
    let origin = tls_front::start(server.origin());
    assert_certificate_refused(connect(&origin, RootCertificates::default()));
}

#[test]
fn a_list_without_a_usable_certificate_refuses_each_server() {
    let server = MockServer::builder().start();
    let origin = tls_front::start(server.origin());
    let roots = RootCertificates::from_der([b"not a certificate".as_slice()]);
    assert_certificate_refused(connect(&origin, roots));
}

#[test]
fn http_trusts_the_given_ca() {
    let server = MockServer::builder().start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    assert!(client.session().api_url.starts_with(&origin));
    client.refresh_session().expect("a second request");
}

#[test]
fn the_event_source_of_a_client_trusts_the_given_ca() {
    let server = MockServer::builder().start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    let push = client.event_source(&["*"]).expect("an event source");
    assert_eq!(
        push.recv_item_timeout(WAIT),
        Some(EventSourceItem::Connected)
    );
}

#[test]
fn an_event_source_without_a_client_trusts_the_given_ca() {
    let server = MockServer::builder().start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    let url = jmap_blocking::expand_url(&client.session().event_source_url, &["*"], false, 0);
    let push = EventSourceSubscription::start_with_roots(
        url,
        SharedHeaders::new(vec![(
            "Authorization".to_owned(),
            client.authorization_header().expect("a header"),
        )]),
        CancelFlag::new(),
        EventSourceTimeouts::default(),
        private_ca(),
    );
    assert_eq!(
        push.recv_item_timeout(WAIT),
        Some(EventSourceItem::Connected)
    );
}

#[test]
fn the_websocket_trusts_the_given_ca() {
    let server = MockServer::builder().with_websocket().start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    let socket = client.connect_websocket().expect("a WebSocket");
    assert!(socket.url().starts_with("wss://"), "{}", socket.url());
    socket.close().expect("close");
}

#[test]
fn the_websocket_push_trusts_the_given_ca() {
    let server = MockServer::builder().with_websocket().start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    let push = client.websocket_push(&["Email"]).expect("a push stream");
    assert_eq!(
        push.recv_item_timeout(WAIT),
        Some(WebSocketPushItem::Connected)
    );
}

#[test]
fn the_push_fallback_to_the_event_source_trusts_the_given_ca() {
    let server = MockServer::builder()
        .with_websocket_supports_push(false)
        .start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    let _push = client.unified_push(&["Email"]).expect("a push stream");
    server.wait_for_event_source_subscriber(WAIT);
}

#[test]
fn requests_of_a_client_use_the_websocket_with_the_given_ca() {
    let server = MockServer::builder().with_websocket().start();
    let origin = tls_front::start(server.origin());
    let client = connect(&origin, private_ca()).expect("the session over https");
    let account = client.session().primary_accounts.values().next().cloned();
    client
        .mailbox_get(&account.expect("an account"))
        .expect("a request");
    assert_eq!(client.transport_mode(), TransportMode::WebSocket);
}
