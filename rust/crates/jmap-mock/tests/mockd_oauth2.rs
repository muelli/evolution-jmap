// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify `--oauth2` discovery and registration on standalone `jmap-mockd`.
//! Use raw `TcpStream` I/O for CLI-only behavior without extra HTTP dependencies.

mod common;

use common::Mockd;

#[test]
fn without_the_flag_the_metadata_endpoint_is_not_published() {
    let mockd = Mockd::spawn(&[]);

    let (status, _, _) = mockd.request("GET", "/.well-known/oauth-authorization-server", b"");

    assert!(status.contains("404"), "{status}");
}

#[test]
fn the_oauth2_flag_publishes_a_matching_metadata_document() {
    let mockd = Mockd::spawn(&["--oauth2"]);

    let (status, _, body) = mockd.request("GET", "/.well-known/oauth-authorization-server", b"");

    assert!(status.contains("200"), "{status}");
    let document: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
    assert_eq!(document["issuer"], mockd.origin);
    assert_eq!(
        document["registration_endpoint"],
        format!("{}/oauth/register", mockd.origin)
    );
    assert_eq!(document["grant_types_supported"][0], "authorization_code");
}

#[test]
fn the_oauth2_flag_also_answers_client_registration() {
    let mockd = Mockd::spawn(&["--oauth2"]);

    let (status, _, body) = mockd.request("POST", "/oauth/register", br#"{"client_name":"test"}"#);

    assert!(status.contains("201"), "{status}");
    let response: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
    assert!(
        response["client_id"].is_string(),
        "expected a client_id, got {response}"
    );
}

#[test]
fn the_oauth2_flag_approves_an_authorization_request_at_once() {
    let mockd = Mockd::spawn(&["--oauth2"]);

    let (status, headers, _) = mockd.request(
        "GET",
        "/oauth/authorize?response_type=code&client_id=c\
         &redirect_uri=http%3A%2F%2F127.0.0.1%3A9%2Fdone%3Fa%3Db&state=s%2B1",
        b"",
    );

    assert!(status.contains("302"), "{status}");
    let location = headers
        .iter()
        .find_map(|header| header.strip_prefix("Location: "))
        .expect("a Location header");
    assert_eq!(
        location,
        "http://127.0.0.1:9/done?a=b&code=jmap-mockd-authorization-code&state=s%2B1"
    );
}

#[test]
fn the_oauth2_flag_answers_the_redirect_target_on_the_mock() {
    let mockd = Mockd::spawn(&["--oauth2"]);

    let (status, _, _) = mockd.request("GET", "/oauth/callback?code=x&state=y", b"");

    assert!(status.contains("200"), "{status}");
}

#[test]
fn without_the_flag_an_authorization_request_is_not_approved() {
    let mockd = Mockd::spawn(&[]);

    let (status, _, _) = mockd.request("GET", "/oauth/authorize?redirect_uri=x&state=y", b"");

    assert!(!status.contains("302"), "{status}");
}

#[test]
fn the_oauth2_flag_gives_a_refresh_token_with_the_access_token() {
    let mockd = Mockd::spawn(&["--oauth2"]);

    let (status, _, body) = mockd.request(
        "POST",
        "/oauth/token",
        b"grant_type=authorization_code&code=jmap-mockd-authorization-code",
    );

    assert!(status.contains("200"), "{status}");
    let response: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
    // EDS stores no token without all four (e_oauth2_service_receive_and_store_token_sync).
    for field in ["access_token", "refresh_token", "expires_in", "token_type"] {
        assert!(!response[field].is_null(), "no {field} in {response}");
    }
}

#[test]
fn the_oauth2_flag_answers_a_refresh_grant() {
    let mockd = Mockd::spawn(&["--oauth2"]);

    let (status, _, body) = mockd.request(
        "POST",
        "/oauth/token",
        b"grant_type=refresh_token&refresh_token=mock-refresh-token",
    );

    assert!(status.contains("200"), "{status}");
    let response: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
    assert_eq!(response["access_token"], "mock-access-token");
}
