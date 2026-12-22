// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify the `EVOLUTION_JMAP_WEBSOCKET` environment switch.
//!
//! One test, one process (a fresh binary per `tests/*.rs` file) so mutating the
//! process environment cannot race with other tests.

#![cfg(feature = "websocket")]

use jmap_blocking::{Client, Credentials, TransportMode};
use jmap_mock::MockServer;
use serde_json::json;

const VAR: &str = "EVOLUTION_JMAP_WEBSOCKET";

#[test]
fn evolution_jmap_websocket_env_switch_forces_http_when_zero() {
    let server = MockServer::builder().with_websocket().start();

    // Unset: WebSocket is enabled by default.
    // SAFETY: sole test in this test binary.
    unsafe {
        std::env::remove_var(VAR);
    }
    let client_default = Client::connect(server.origin(), Credentials::none()).expect("connect");
    assert_eq!(client_default.transport_mode(), TransportMode::WebSocket);
    let echo = client_default
        .echo(json!({"mode": "default"}))
        .expect("default echo");
    assert_eq!(echo, json!({"mode": "default"}));
    assert_eq!(server.websocket_requests(), 1);
    assert_eq!(server.api_requests(), 0);
    drop(client_default);

    // Forced off with "0" (and common falsy values): forces HTTP for requests and push.
    for falsy in ["0", "false", "FALSE", "no", "off"] {
        // SAFETY: sole test in this test binary.
        unsafe {
            std::env::set_var(VAR, falsy);
        }
        let upgrades_before = server.websocket_upgrade_attempts();
        let ws_before = server.websocket_requests();
        let http_before = server.api_requests();

        let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
        assert_eq!(
            client.transport_mode(),
            TransportMode::HttpOnly,
            "EVOLUTION_JMAP_WEBSOCKET={falsy} must force HttpOnly"
        );
        let echo = client
            .echo(json!({"falsy": falsy}))
            .expect("HTTP echo when WS disabled");
        assert_eq!(echo, json!({"falsy": falsy}));
        assert_eq!(
            server.api_requests(),
            http_before + 1,
            "request must use HTTP when EVOLUTION_JMAP_WEBSOCKET={falsy}"
        );
        assert_eq!(
            server.websocket_requests(),
            ws_before,
            "request must not use WebSocket when EVOLUTION_JMAP_WEBSOCKET={falsy}"
        );
        assert_eq!(
            server.websocket_upgrade_attempts(),
            upgrades_before,
            "must not attempt WebSocket upgrade when EVOLUTION_JMAP_WEBSOCKET={falsy}"
        );
        assert!(
            client.websocket_push(&["Email"]).is_err(),
            "websocket_push must refuse when EVOLUTION_JMAP_WEBSOCKET={falsy}"
        );
        assert!(
            client.connect_websocket().is_err(),
            "connect_websocket must refuse when EVOLUTION_JMAP_WEBSOCKET={falsy}"
        );
    }

    // Re-enabled with "1": WebSocket is active again.
    // SAFETY: sole test in this test binary.
    unsafe {
        std::env::set_var(VAR, "1");
    }
    let ws_before = server.websocket_requests();
    let http_before = server.api_requests();
    let client_on = Client::connect(server.origin(), Credentials::none()).expect("connect");
    assert_eq!(client_on.transport_mode(), TransportMode::WebSocket);
    let _ = client_on
        .echo(json!({"mode": "enabled"}))
        .expect("WS echo when EVOLUTION_JMAP_WEBSOCKET=1");
    assert_eq!(server.websocket_requests(), ws_before + 1);
    assert_eq!(server.api_requests(), http_before);

    // Clean up.
    // SAFETY: sole test in this test binary.
    unsafe {
        std::env::remove_var(VAR);
    }
}
