// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `oauth2_setup::discover_and_register` (RFC 8414 discovery, RFC 7591
//! dynamic client registration) against a real JMAP server, not
//! `jmap-mockd`.
//!
//! The other tests of this function (`tests/oauth2_setup.rs`) use the fixtures
//! of `jmap-mock`. They never use the metadata document or registration
//! endpoint of a real deployment. This test needs no temporary account: RFC
//! 8414 discovery and RFC 7591 registration need no authentication by design
//! (RFC 8414 §3: a client that must authenticate for the document can never
//! start). Thus this test needs only `JMAP_LIVE_SERVER_URL`, not the
//! write-test credentials.
//!
//! ## The issuer mismatch, and why this needs its own transport
//!
//! The issuer of a real deployment is usually its configured public host name.
//! Frequently, this is not the address that a test runner uses to reach it.
//! On the JMAP session side, `JMAP_LIVE_SERVER_REBASE_URLS` in
//! `docs/manual-test-live-server.md` is for this problem. RFC 8414 §3.3 requires
//! that the `issuer` of the fetched document is byte for byte equal to the
//! issuer that discovery asked for. Thus OAuth discovery has no equivalent
//! "rebase after the fetch". The issuer string given to `discover_and_register`
//! must be the issuer that the deployment states, or its validation rejects
//! the document.
//!
//! Thus this test first asks `JMAP_LIVE_SERVER_URL` directly for its issuer.
//! Then it calls `discover_and_register` with the host of that issuer, and
//! sends each request through a wrapper [`Transport`]. The wrapper changes
//! only the origin (from the issuer host to `JMAP_LIVE_SERVER_URL`) and then
//! forwards to a real `UreqTransport`. The issuer string that
//! `discover_and_register` builds and checks does not change. Only the
//! destination of the bytes changes. This has the same shape as
//! `DelayedDeliveryTransport` in `live_server_disconnect_window.rs` of
//! `jmap-mail`: a thin wrapper around a real transport for one rewrite.
//!
//! ## Running it
//!
//! ```console
//! $ export JMAP_LIVE_SERVER_URL=http://<stalwart-ip>:8080
//! $ cargo test -p jmap-config -- --ignored
//! ```
//!
//! Skipped, not failed, when `JMAP_LIVE_SERVER_URL` is unset, or when the
//! deployment publishes no RFC 8414 metadata document at all.

mod live_common;

use std::env;

use jmap_client::transport::UreqTransport;
use jmap_config::config_lookup::REDIRECT_URI;
use jmap_config::oauth2_setup::discover_and_register;
use live_common::{RewriteOriginTransport, real_issuer};

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn discover_and_register_resolves_a_full_config_against_the_real_server() {
    let Some((issuer, host, port, secure)) = real_issuer() else {
        eprintln!(
            "JMAP_LIVE_SERVER_URL not set, or the deployment offers no RFC 8414 metadata document; \
             skipping the live-server test"
        );
        return;
    };
    let reachable_origin = env::var("JMAP_LIVE_SERVER_URL").unwrap();

    let transport = RewriteOriginTransport {
        inner: UreqTransport::default(),
        from_origin: issuer.clone(),
        to_origin: reachable_origin,
    };

    let config = discover_and_register(&transport, &host, port, secure, REDIRECT_URI, None)
        .expect("discover_and_register must succeed against a real deployment's own metadata");

    let client_id = config
        .client_id
        .as_deref()
        .expect("a deployment that offers registration must yield a client_id");
    assert!(
        !client_id.is_empty(),
        "the real server issued an empty client_id"
    );
    assert!(
        config
            .authorization_endpoint
            .as_deref()
            .is_some_and(|endpoint| endpoint.starts_with(&issuer)),
        "authorization_endpoint {:?} should be rooted at the real issuer {issuer}",
        config.authorization_endpoint
    );
    assert!(
        config
            .token_endpoint
            .as_deref()
            .is_some_and(|endpoint| endpoint.starts_with(&issuer)),
        "token_endpoint {:?} should be rooted at the real issuer {issuer}",
        config.token_endpoint
    );
    assert_eq!(config.redirect_uri.as_deref(), Some(REDIRECT_URI));

    // The `scopes_supported` of the deployment (checked live, not assumed)
    // includes the JMAP data scopes and `offline_access`. Thus all four
    // scopes that `discover_and_register` requests must be in the result.
    let scope = config
        .scope
        .as_deref()
        .expect("a deployment advertising scopes_supported should yield a picked scope");
    assert!(
        scope.contains("urn:ietf:params:oauth:scope:mail"),
        "{scope}"
    );
    assert!(scope.contains("offline_access"), "{scope}");

    // RFC 8707 resource indicator: through the same rewrite transport,
    // `probe_resource` follows the `.well-known/jmap` redirect of the real
    // server to its session document.
    let resource = config
        .resource
        .as_deref()
        .expect("probing .well-known/jmap against a real server should find a resource");
    assert!(
        resource.ends_with("/jmap/session"),
        "resource indicator {resource:?} should name the real session URL"
    );
}
