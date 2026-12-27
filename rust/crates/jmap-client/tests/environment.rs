// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The library reads no environment variable. The caller sets URL rebasing and
//! the WebSocket transport on the builder.
//!
//! This file has one test, so no other test in the process reads the
//! environment while this one changes it.

#![cfg(feature = "websocket")]

use jmap_blocking::{Client, ClientBuilder, Credentials, TransportMode};
use jmap_mock::MockServer;
use serde_json::json;

#[test]
fn builder_settings_do_not_come_from_the_environment() {
    // SAFETY: this is the only test in this binary.
    unsafe {
        std::env::set_var("JMAP_LIVE_SERVER_REBASE_URLS", "1");
        std::env::set_var("EVOLUTION_JMAP_WEBSOCKET", "0");
    }
    assert!(format!("{:?}", ClientBuilder::default()).contains("rebase_urls_to_origin: false"));

    let server = MockServer::builder().with_websocket().start();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
    assert_eq!(client.transport_mode(), TransportMode::WebSocket);
    client
        .echo(json!({"mode": "default"}))
        .expect("echo over WebSocket");
    assert_eq!(server.websocket_requests(), 1);
    assert_eq!(server.api_requests(), 0);
    drop(client);

    let upgrades = server.websocket_upgrade_attempts();
    let client = Client::builder()
        .use_websocket(false)
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    assert_eq!(client.transport_mode(), TransportMode::HttpOnly);
    client
        .echo(json!({"mode": "http"}))
        .expect("echo over HTTP");
    assert_eq!(server.api_requests(), 1);
    assert_eq!(server.websocket_requests(), 1);
    assert_eq!(server.websocket_upgrade_attempts(), upgrades);
    assert!(client.websocket_push(&["Email"]).is_err());
    assert!(client.connect_websocket().is_err());
}
