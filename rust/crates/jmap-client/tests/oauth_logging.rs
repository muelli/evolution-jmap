// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the OAuth 2.0 module (`src/oauth.rs`), which logged
//! nothing at all. Debugging a deployment's OAuth setup needed to see which
//! endpoints discovery and registration found, and what a token request got
//! back, without ever risking a code, token, verifier or secret in the log.

use jmap_blocking::oauth::{self, ClientRegistrationRequest, PkceVerifier};
use jmap_blocking::transport::UreqTransport;
use jmap_mock::MockServer;
use jmap_tracing_capture::capture;
use serde_json::json;
use tracing::Level;

type Captured = Vec<(Level, String, String)>;

fn field<'a>(captured: &'a Captured, name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(_, n, _)| n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

fn transport() -> UreqTransport {
    UreqTransport::default()
}

fn metadata(origin: &str) -> serde_json::Value {
    json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "grant_types_supported": ["authorization_code", "refresh_token"],
    })
}

#[test]
fn discovery_traces_the_request_and_the_discovered_metadata() {
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .start();

    let (result, captured) = capture(|| oauth::discover(&transport(), server.origin(), None));
    result.expect("the deployment publishes metadata");

    assert!(
        field(&captured, "url")
            .iter()
            .any(|v| v.contains(".well-known/oauth-authorization-server")),
        "expected a traced discovery request url, got {captured:?}"
    );
    assert!(
        field(&captured, "status").iter().any(|v| v == &"200"),
        "expected a traced discovery response status, got {captured:?}"
    );
    assert!(
        field(&captured, "metadata")
            .iter()
            .any(|v| v.contains("token_endpoint") && v.contains("/oauth/token")),
        "expected the traced metadata to show the discovered token endpoint, got {captured:?}"
    );
}

#[test]
fn registration_traces_the_request_and_the_client_id_but_never_the_secret() {
    let server = MockServer::builder()
        .oauth_client_registration(|_request| {
            (
                201,
                json!({"client_id": "abc123", "client_secret": "s3cret-registration"}),
            )
        })
        .start();

    let request = ClientRegistrationRequest {
        client_name: "Evolution",
        redirect_uris: &["https://client.example.org/callback"],
        scope: None,
    };
    let (result, captured) = capture(|| {
        oauth::register_client(
            &transport(),
            &format!("{}/oauth/register", server.origin()),
            &request,
            None,
        )
    });
    result.expect("the deployment registers this client");

    assert!(
        field(&captured, "client_name")
            .iter()
            .any(|v| v == &"Evolution"),
        "expected a traced registration request client_name, got {captured:?}"
    );
    assert!(
        field(&captured, "status").iter().any(|v| v == &"201"),
        "expected a traced registration response status, got {captured:?}"
    );
    assert!(
        field(&captured, "registration")
            .iter()
            .any(|v| v.contains("abc123")),
        "expected the traced registration result to show the client_id, got {captured:?}"
    );
    for (_, name, value) in &captured {
        assert!(
            !value.contains("s3cret-registration"),
            "field {name} leaked the client secret: {value}"
        );
    }
}

#[test]
fn a_token_exchange_traces_the_grant_type_status_and_expiry_but_never_the_tokens() {
    let server = MockServer::builder()
        .oauth_token(|_fields| {
            (
                200,
                json!({
                    "access_token": "s3cret-access-token",
                    "token_type": "bearer",
                    "expires_in": 3600,
                    "refresh_token": "s3cret-refresh-token",
                }),
            )
        })
        .start();
    let verifier = PkceVerifier::generate();

    let (result, captured) = capture(|| {
        oauth::exchange_code(
            &transport(),
            &format!("{}/oauth/token", server.origin()),
            "abc123",
            "s3cret-auth-code",
            "https://client.example.org/callback",
            &verifier,
            None,
        )
    });
    result.expect("the deployment redeems the code");

    assert!(
        field(&captured, "grant_type")
            .iter()
            .any(|v| v == &"authorization_code"),
        "expected a traced grant_type, got {captured:?}"
    );
    assert!(
        field(&captured, "status").iter().any(|v| v == &"200"),
        "expected a traced token response status, got {captured:?}"
    );
    assert!(
        field(&captured, "token").iter().any(|v| v.contains("3600")),
        "expected the traced token result to show expires_in, got {captured:?}"
    );
    for (_, name, value) in &captured {
        assert!(
            !value.contains("s3cret-access-token")
                && !value.contains("s3cret-refresh-token")
                && !value.contains("s3cret-auth-code")
                && !value.contains(verifier.secret()),
            "field {name} leaked a secret: {value}"
        );
    }
}

#[test]
fn a_refused_grant_still_traces_the_request_but_never_the_refresh_token() {
    let server = MockServer::builder()
        .oauth_token(|_fields| {
            (
                400,
                json!({"error": "invalid_grant", "error_description": "expired"}),
            )
        })
        .start();

    let (result, captured) = capture(|| {
        oauth::refresh_access_token(
            &transport(),
            &format!("{}/oauth/token", server.origin()),
            "abc123",
            "s3cret-dead-refresh-token",
            None,
        )
    });
    result.expect_err("the refresh token is dead");

    assert!(
        field(&captured, "grant_type")
            .iter()
            .any(|v| v == &"refresh_token"),
        "expected a traced grant_type, got {captured:?}"
    );
    assert!(
        field(&captured, "status").iter().any(|v| v == &"400"),
        "expected a traced token response status, got {captured:?}"
    );
    for (_, name, value) in &captured {
        assert!(
            !value.contains("s3cret-dead-refresh-token"),
            "field {name} leaked the refresh token: {value}"
        );
    }
}
