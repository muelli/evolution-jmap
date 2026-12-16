// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Helpers for the live-server tests of this crate. The module docs of
//! `live_server_discover_and_register.rs` tell why a real issuer needs an
//! origin rewrite.

use std::env;

use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};

/// Forwards each request to a real transport. In a request that names
/// `from_origin`, it changes only the origin to `to_origin` (the address that
/// this runner can reach). The other parts of the request (path, headers,
/// body) do not change. A request that does not name `from_origin` (because
/// the reachable origin is the issuer, or a redirect went to a different
/// location) passes through unchanged.
pub struct RewriteOriginTransport {
    pub inner: UreqTransport,
    pub from_origin: String,
    pub to_origin: String,
}

impl Transport for RewriteOriginTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let rewritten;
        let url = match request.url.strip_prefix(self.from_origin.as_str()) {
            Some(rest) => {
                rewritten = format!("{}{rest}", self.to_origin);
                rewritten.as_str()
            }
            None => request.url,
        };
        self.inner.execute(HttpRequest { url, ..request })
    }
}

/// The issuer identifier that the OAuth 2.0 metadata of a real deployment
/// states, and the bare host/port/secure triple that gives it again through
/// `source::origin`, as `discover_and_register` builds it. `None` if
/// `JMAP_LIVE_SERVER_URL` is not set.
///
/// A raw fetch with no validation, not `jmap_client::oauth::discover`. That
/// function enforces RFC 8414 §3.3 (the issuer of the document must be equal
/// to the issuer that it asked for), and the mismatch of the real issuer and
/// the reachable origin fails that check. This function must only learn the
/// issuer that the deployment states, not validate it.
pub fn real_issuer() -> Option<(String, String, u16, bool)> {
    let reachable_origin = env::var("JMAP_LIVE_SERVER_URL").ok()?;

    let url = format!("{reachable_origin}/.well-known/oauth-authorization-server");
    let response = UreqTransport::default()
        .execute(HttpRequest {
            method: HttpMethod::Get,
            url: &url,
            headers: &[("Accept".to_owned(), "application/json".to_owned())],
            body: None,
            cancel: None,
            max_response_bytes: 64 * 1024,
        })
        .expect("the real deployment must answer the RFC 8414 well-known request");
    // RFC 8414 Section 3 does not require every deployment to publish this
    // document; a 404 here means the deployment just does not offer OAuth
    // 2.0 discovery, not a broken response. Treat it the same as the env
    // var being unset: skip, do not fail.
    if response.status == 404 {
        return None;
    }
    assert_eq!(
        response.status, 200,
        "the real deployment's OAuth 2.0 metadata request did not return 200"
    );
    let document: serde_json::Value =
        serde_json::from_slice(&response.body).expect("the metadata document must be valid JSON");
    let issuer = document["issuer"]
        .as_str()
        .expect("the metadata document must state an issuer")
        .to_owned();

    let (scheme, rest) = issuer
        .split_once("://")
        .expect("discover() already validated the issuer is an absolute http(s) URL");
    let secure = scheme.eq_ignore_ascii_case("https");
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
            (host.to_owned(), port.parse().expect("digits only"))
        }
        _ => (rest.to_owned(), if secure { 443 } else { 80 }),
    };

    Some((issuer, host, port, secure))
}
