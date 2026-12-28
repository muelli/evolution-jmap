// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An account on a server with a certificate from a private CA connects when
//! the CA is installed on the system. `SSL_CERT_FILE` stands in for the CA
//! store of the system here, so this file holds one test only.

#[path = "../../jmap-client/tests/common/tls_front.rs"]
mod tls_front;

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jmap_backend_core::push::PushRefresh;
use jmap_backend_core::source::{ConnectTarget, connect};
use jmap_client::Credentials;
use jmap_client::transport::{HttpMethod, HttpRequest, Transport};
use jmap_mock::MockServer;

#[test]
fn an_installed_private_ca_is_trusted_on_each_connection() {
    let store = std::env::temp_dir().join(format!("jmap-system-ca-{}.pem", std::process::id()));
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        STANDARD.encode(tls_front::CA)
    );
    std::fs::write(&store, pem).expect("write the CA store");
    // SAFETY: no other thread runs yet, because this is the only test of this file.
    unsafe {
        std::env::set_var("SSL_CERT_FILE", &store);
        std::env::remove_var("SSL_CERT_DIR");
    }

    let server = MockServer::builder().start();
    let origin = tls_front::start(server.origin());
    let result = connect(
        &ConnectTarget::Origin(origin.clone()),
        true,
        Credentials::basic("user", "secret"),
    );
    let _ = std::fs::remove_file(&store);
    let client = result.expect("the account connects");

    let session = client.session();
    let account = session
        .primary_accounts
        .values()
        .next()
        .expect("an account");
    let push = PushRefresh::start(
        jmap_client::expand_url(&session.event_source_url, &["*"], false, 0),
        vec![(
            "Authorization".to_owned(),
            client.authorization_header().expect("a header"),
        )],
        account.clone(),
        vec!["Email".to_owned()],
        |_| {},
    );
    server.wait_for_event_source_subscriber(Duration::from_secs(10));
    drop(push);

    let session_url = format!("{origin}/.well-known/jmap");
    let response = jmap_backend_core::tls::transport(Duration::from_secs(10))
        .execute(HttpRequest {
            method: HttpMethod::Get,
            url: &session_url,
            headers: &[],
            body: None,
            cancel: None,
            max_response_bytes: 1 << 20,
        })
        .expect("a request without a client");
    assert!(response.status > 0);
}
