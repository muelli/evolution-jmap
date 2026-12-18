// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Structured tracing tests for `jmap-config`.
//!
//! Asserts the structured fields of `tracing` events during OAuth 2.0
//! discovery, client registration, PKCE query / token form preparation, and
//! JMAP config lookup.

use eds_sys::{e_named_parameters_free, e_named_parameters_new, e_named_parameters_set};
use evo_sys::E_CONFIG_LOOKUP_PARAM_EMAIL_ADDRESS;
use jmap_backend_core::source::OwnedSource;
use jmap_client::resolver::{Resolver, SrvTarget};
use jmap_client::transport::UreqTransport;
use jmap_config::backend::{check_complete_for, commit};
use jmap_config::config_lookup::{email_argument, probe_host};
use jmap_config::oauth2_setup::discover_and_register;
use jmap_mock::MockServer;
use jmap_tracing_capture::{capture, has};
use serde_json::json;
use tracing::Level;

const REDIRECT_URI: &str = "https://client.example.org/callback";

fn metadata(origin: &str) -> serde_json::Value {
    json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "registration_endpoint": format!("{origin}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
    })
}

fn host_and_port(server: &MockServer) -> (&str, u16) {
    let (host, port) = server
        .origin()
        .trim_start_matches("http://")
        .split_once(':')
        .expect("the mock's origin always names a port");
    (host, port.parse().expect("a numeric port"))
}

#[test]
fn discover_and_register_traces_issuer_and_client_id_on_success() {
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": "client-123"})))
        .start();
    let (host, port) = host_and_port(&server);

    let (_, captured) = capture(|| {
        let _ = discover_and_register(
            &UreqTransport::default(),
            host,
            port,
            false,
            REDIRECT_URI,
            None,
        );
    });

    assert!(
        has(&captured, Level::DEBUG, "issuer", server.origin()),
        "expected DEBUG issuer field, got {captured:?}"
    );
    assert!(
        has(&captured, Level::DEBUG, "client_id", "client-123"),
        "expected DEBUG client_id field, got {captured:?}"
    );
}

/// A server with no OAuth 2.0 metadata is a password server. The account
/// lookup of each first run asks it, so a warning there is noise.
#[test]
fn discover_and_register_does_not_warn_when_the_server_has_no_metadata() {
    let server = MockServer::builder().start();
    let (host, port) = host_and_port(&server);

    let (_, captured) = capture(|| {
        let _ = discover_and_register(
            &UreqTransport::default(),
            host,
            port,
            false,
            REDIRECT_URI,
            None,
        );
    });

    assert!(
        !captured.iter().any(|(level, _, _)| *level == Level::WARN),
        "expected no WARN event for a server with no metadata, got {captured:?}"
    );
    assert!(
        has(&captured, Level::DEBUG, "issuer", server.origin()),
        "expected a DEBUG issuer field, got {captured:?}"
    );
}

#[test]
fn discover_and_register_traces_warning_on_unsupported_grant() {
    let server = MockServer::builder()
        .oauth_authorization_server(|origin| {
            let mut doc = metadata(origin);
            doc["grant_types_supported"] = json!(["implicit"]);
            doc
        })
        .start();
    let (host, port) = host_and_port(&server);

    let (_, captured) = capture(|| {
        let _ = discover_and_register(
            &UreqTransport::default(),
            host,
            port,
            false,
            REDIRECT_URI,
            None,
        );
    });

    assert!(
        has(&captured, Level::WARN, "issuer", server.origin()),
        "expected WARN issuer field on unsupported grant, got {captured:?}"
    );
}

#[test]
fn discover_and_register_traces_warning_on_missing_registration_endpoint() {
    let server = MockServer::builder()
        .oauth_authorization_server(|origin| {
            let mut doc = metadata(origin);
            doc.as_object_mut().unwrap().remove("registration_endpoint");
            doc
        })
        .start();
    let (host, port) = host_and_port(&server);

    let (_, captured) = capture(|| {
        let _ = discover_and_register(
            &UreqTransport::default(),
            host,
            port,
            false,
            REDIRECT_URI,
            None,
        );
    });

    assert!(
        has(&captured, Level::WARN, "issuer", server.origin()),
        "expected WARN issuer field on missing registration endpoint, got {captured:?}"
    );
}

#[test]
fn commit_traces_the_collection_and_source_uids_at_entry() {
    let collection = OwnedSource::new("acc-commit-entry");
    let source = OwnedSource::new("mail-commit-entry");

    let (_, captured) = capture(|| {
        let _ = unsafe { commit(collection.as_ptr(), source.as_ptr()) };
    });

    assert!(
        has(
            &captured,
            Level::TRACE,
            "collection_uid",
            "acc-commit-entry"
        ),
        "expected collection_uid at trace on entry to commit, got {captured:?}"
    );
    assert!(
        has(&captured, Level::TRACE, "source_uid", "mail-commit-entry"),
        "expected source_uid at trace on entry to commit, got {captured:?}"
    );
}

#[test]
fn check_complete_for_traces_the_collection_and_source_uids_at_entry() {
    let collection = OwnedSource::new("acc-check-complete-entry");
    let source = OwnedSource::new("mail-check-complete-entry");

    let (_, captured) = capture(|| {
        // SAFETY: both are valid, live `ESource` instances; a NULL page skips
        // the narrow and is accepted by contract.
        let _ = unsafe {
            check_complete_for(collection.as_ptr(), source.as_ptr(), std::ptr::null_mut())
        };
    });

    assert!(
        has(
            &captured,
            Level::TRACE,
            "collection_uid",
            "acc-check-complete-entry"
        ),
        "expected collection_uid at trace on entry to check_complete_for, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "source_uid",
            "mail-check-complete-entry"
        ),
        "expected source_uid at trace on entry to check_complete_for, got {captured:?}"
    );
}

#[test]
fn run_traces_the_email_address_at_entry() {
    // SAFETY: a freshly made `ENamedParameters` is valid for every call below.
    unsafe {
        let params = e_named_parameters_new();
        e_named_parameters_set(
            params,
            E_CONFIG_LOOKUP_PARAM_EMAIL_ADDRESS.as_ptr(),
            c"user@example.com".as_ptr(),
        );

        let (_, captured) = capture(|| {
            let _ = email_argument(params);
        });

        e_named_parameters_free(params);

        assert!(
            has(&captured, Level::TRACE, "email", "user@example.com"),
            "expected email at trace on entry to run, got {captured:?}"
        );
    }
}

#[test]
fn probe_host_traces_domain_and_srv_record() {
    struct MockResolver;
    impl Resolver for MockResolver {
        fn lookup_srv(&self, _domain: &str) -> Option<SrvTarget> {
            Some(SrvTarget {
                host: "jmap.example.com".to_owned(),
                port: 8443,
            })
        }
    }

    let (_, captured) = capture(|| {
        let result = probe_host("user@example.com", None, &MockResolver);
        assert_eq!(result.as_deref(), Some("jmap.example.com:8443"));
    });

    assert!(
        has(&captured, Level::DEBUG, "domain", "example.com"),
        "expected DEBUG domain field, got {captured:?}"
    );
    assert!(
        has(&captured, Level::DEBUG, "target_host", "jmap.example.com"),
        "expected DEBUG target_host field, got {captured:?}"
    );
}

/// The `EOAuth2Service` vfuncs of this project. They exist only if EDS has no
/// `EOAuth2ServiceDynamic`. If EDS has one, `oauth2_service::register` does not
/// register the service of this project, and the vfuncs below read borrowed
/// storage that belongs to `ESourceOAuth2Client`. For the same reason,
/// `tests/oauth2_service.rs` is gated as a whole, and it names the tests that
/// cover the account in that case.
#[cfg(not(eds_oauth2_dynamic))]
mod own_oauth2_service {

    use std::sync::atomic::{AtomicUsize, Ordering};

    use eds_sys::{
        EOAuth2Services, e_oauth2_service_get_authentication_uri, e_oauth2_service_get_client_id,
        e_oauth2_service_get_client_secret, e_oauth2_service_get_redirect_uri,
        e_oauth2_service_get_refresh_uri, e_oauth2_service_prepare_authentication_uri_query,
        e_oauth2_service_prepare_get_token_form, e_oauth2_service_prepare_refresh_token_form,
        e_oauth2_services_new,
    };
    use glib_sys::{g_free, g_hash_table_destroy, g_hash_table_new_full, g_str_equal, g_str_hash};
    use gobject_sys::{
        G_TYPE_OBJECT, GValue, g_object_new_with_properties, g_value_init, g_value_set_object,
        g_value_unset,
    };
    use jmap_backend_core::subclass::register_static;
    use jmap_config::oauth2::{self, Config};
    use jmap_config::oauth2_service::Service;
    use tracing::Level;

    use super::{REDIRECT_URI, capture, has};
    use jmap_backend_core::source::OwnedSource;

    struct TestSource(OwnedSource);

    impl TestSource {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let uid = format!(
                "jmap-tracing-writes-test-{}",
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            Self(OwnedSource::new(&uid))
        }

        fn written(self, config: &Config) -> Self {
            unsafe { oauth2::apply(self.0.as_ptr(), config) };
            self
        }
    }

    fn service_in(registry: *mut EOAuth2Services) -> *mut eds_sys::EOAuth2Service {
        let gtype = register_static::<Service>();
        let name = c"extensible";

        unsafe {
            let mut value: GValue = std::mem::zeroed();
            g_value_init(&mut value, G_TYPE_OBJECT);
            g_value_set_object(&mut value, registry.cast());
            let mut names = [name.as_ptr()];
            let service = g_object_new_with_properties(gtype, 1, names.as_mut_ptr(), &value)
                .cast::<eds_sys::EOAuth2Service>();
            g_value_unset(&mut value);
            assert!(!service.is_null(), "g_object_new_with_properties failed");
            service
        }
    }

    fn test_config() -> Config {
        Config {
            client_id: Some("client-abc123".to_owned()),
            client_secret: Some("s3cret".to_owned()),
            authorization_endpoint: Some("https://jmap.example.com/authorize".to_owned()),
            token_endpoint: Some("https://jmap.example.com/token".to_owned()),
            redirect_uri: Some(REDIRECT_URI.to_owned()),
            scope: Some("urn:ietf:params:oauth:scope:mail offline_access".to_owned()),
            resource: Some("https://jmap.example.com/session".to_owned()),
        }
    }

    #[test]
    fn prepare_authentication_uri_query_and_token_form_trace_structured_fields() {
        let registry = unsafe { e_oauth2_services_new() };
        let service = service_in(registry);
        let source = TestSource::new().written(&test_config());

        unsafe {
            let query = g_hash_table_new_full(
                Some(g_str_hash),
                Some(g_str_equal),
                Some(g_free),
                Some(g_free),
            );

            let (_, captured_query) = capture(|| {
                e_oauth2_service_prepare_authentication_uri_query(
                    service,
                    source.0.as_ptr(),
                    query,
                );
            });

            assert!(
                has(&captured_query, Level::DEBUG, "has_scope", "true"),
                "expected has_scope=true in query preparation, got {captured_query:?}"
            );
            // `has_pkce`, not `pkce_challenge_method=S256` as before. The query
            // gets the challenge only if its verifier was stored, so the query
            // side reports if it sent a challenge. S256 is the only method that
            // this crate names, and the tests in `oauth2_service.rs` check the
            // `code_challenge_method` key of the query. The two sides of the
            // flow log the same field name.
            assert!(
                has(&captured_query, Level::DEBUG, "has_pkce", "true"),
                "expected has_pkce=true in query preparation, got {captured_query:?}"
            );

            let form = g_hash_table_new_full(
                Some(g_str_hash),
                Some(g_str_equal),
                Some(g_free),
                Some(g_free),
            );

            let (_, captured_form) = capture(|| {
                e_oauth2_service_prepare_get_token_form(
                    service,
                    source.0.as_ptr(),
                    c"auth-code".as_ptr(),
                    form,
                );
            });

            assert!(
                has(&captured_form, Level::DEBUG, "has_pkce", "true"),
                "expected has_pkce=true in token form preparation, got {captured_form:?}"
            );

            let refresh_form = g_hash_table_new_full(
                Some(g_str_hash),
                Some(g_str_equal),
                Some(g_free),
                Some(g_free),
            );

            let (_, captured_refresh) = capture(|| {
                e_oauth2_service_prepare_refresh_token_form(
                    service,
                    source.0.as_ptr(),
                    c"refresh-token".as_ptr(),
                    refresh_form,
                );
            });

            assert!(
                has(&captured_refresh, Level::DEBUG, "has_refresh_token", "true"),
                "expected has_refresh_token=true in refresh token form preparation, got {captured_refresh:?}"
            );
            assert!(
                captured_refresh
                    .iter()
                    .any(|(lvl, name, _)| *lvl == Level::DEBUG && name == "account_uid"),
                "expected account_uid in refresh token form preparation, got {captured_refresh:?}"
            );

            g_hash_table_destroy(query);
            g_hash_table_destroy(form);
            g_hash_table_destroy(refresh_form);
        }
    }

    #[test]
    fn getters_trace_the_account_uid_on_entry() {
        let registry = unsafe { e_oauth2_services_new() };
        let service = service_in(registry);
        let source = OwnedSource::new("oauth2-getters-entry");
        unsafe { oauth2::apply(source.as_ptr(), &test_config()) };

        let (_, captured) = capture(|| unsafe {
            e_oauth2_service_get_client_id(service, source.as_ptr());
            e_oauth2_service_get_client_secret(service, source.as_ptr());
            e_oauth2_service_get_authentication_uri(service, source.as_ptr());
            e_oauth2_service_get_refresh_uri(service, source.as_ptr());
            e_oauth2_service_get_redirect_uri(service, source.as_ptr());
        });

        for vfunc in [
            "get_client_id",
            "get_client_secret",
            "get_authentication_uri",
            "get_refresh_uri",
            "get_redirect_uri",
        ] {
            assert!(
                has(&captured, Level::TRACE, "vfunc", vfunc),
                "expected a TRACE vfunc={vfunc} entry, got {captured:?}"
            );
        }
        assert!(
            has(
                &captured,
                Level::TRACE,
                "account_uid",
                "oauth2-getters-entry"
            ),
            "expected account_uid at trace on getter entry, got {captured:?}"
        );
        assert!(
            !captured
                .iter()
                .any(|(_, _, value)| value.contains("s3cret")),
            "a client secret value must never appear in a trace, got {captured:?}"
        );
    }
}
