// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A full OAuth 2.0 sign-in through the OAuth 2.0 service of this crate
//! against a real Stalwart, not `jmap-mockd`.
//!
//! The test does each step of the EDS credentials prompter. It registers a
//! client, builds the authorization query through the EDS wrapper, and signs
//! in. Then it gives the redirect to `extract_authorization_code` and redeems
//! the code with the token form of this crate. The access token must open the
//! JMAP session.
//!
//! The login page of Stalwart is a browser app. It sends the query to
//! `/api/auth/client` for a check, then the password and the consent to
//! `/api/auth`. This test sends the same JSON requests. Thus it reaches the
//! checks of the server that a browser reaches. Stalwart 1.2.1 refuses a
//! query with no `state` at the first request.
//!
//! ## Running it
//!
//! ```console
//! $ export JMAP_LIVE_SERVER_URL=http://<stalwart-ip>:8080
//! $ export JMAP_LIVE_SERVER_WRITE_USER=<user> JMAP_LIVE_SERVER_WRITE_PASSWORD=<password>
//! $ cargo test -p jmap-config --test live_server_oauth2_sign_in -- --ignored
//! ```
//!
//! Skipped, not failed, when a variable is unset or the server publishes no
//! RFC 8414 metadata.
#![cfg(not(eds_oauth2_dynamic))]

mod live_common;

use std::env;
use std::ffi::{CStr, CString, c_char};

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, EOAuth2Service, e_oauth2_service_extract_authorization_code,
    e_oauth2_service_get_authentication_uri, e_oauth2_service_prepare_authentication_uri_query,
    e_oauth2_service_prepare_get_token_form, e_oauth2_services_new,
    e_source_authentication_set_method, e_source_get_extension,
};
use glib_sys::{
    GFALSE, GHashTable, GHashTableIter, g_free, g_hash_table_destroy, g_hash_table_iter_init,
    g_hash_table_iter_next, g_hash_table_new_full, g_str_equal, g_str_hash,
};
use gobject_sys::{
    G_TYPE_OBJECT, GValue, g_object_new_with_properties, g_value_init, g_value_set_object,
    g_value_unset,
};
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_client::transport::{HttpMethod, HttpRequest, Transport, UreqTransport};
use jmap_config::config_lookup::REDIRECT_URI;
use jmap_config::oauth2;
use jmap_config::oauth2_service::{NAME, Service};
use jmap_config::oauth2_setup::discover_and_register;
use live_common::{RewriteOriginTransport, real_issuer};

/// A live instance of [`Service`] in the process-wide registry, as
/// `tests/oauth2_service.rs` builds it.
fn service() -> *mut EOAuth2Service {
    let gtype = register_static::<Service>();
    // SAFETY: a zeroed GValue that holds the live registry until the
    // constructor reads it. The unset releases only the ref of this call.
    unsafe {
        let registry = e_oauth2_services_new();
        let mut value: GValue = std::mem::zeroed();
        g_value_init(&mut value, G_TYPE_OBJECT);
        g_value_set_object(&mut value, registry.cast());
        let mut names = [c"extensible".as_ptr()];
        let service = g_object_new_with_properties(gtype, 1, names.as_mut_ptr(), &value)
            .cast::<EOAuth2Service>();
        g_value_unset(&mut value);
        assert!(!service.is_null(), "g_object_new_with_properties failed");
        service
    }
}

fn string_table() -> *mut GHashTable {
    // SAFETY: the table shape that the EDS `prepare_*` callers build.
    unsafe {
        g_hash_table_new_full(
            Some(g_str_hash),
            Some(g_str_equal),
            Some(g_free),
            Some(g_free),
        )
    }
}

/// Percent-encodes all bytes except the RFC 3986 unreserved characters.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Encodes a table as `application/x-www-form-urlencoded`, then destroys it.
fn encode_and_destroy(table: *mut GHashTable) -> String {
    let mut pairs = Vec::new();
    // SAFETY: a live table with string keys and values. The iterator lives on
    // the stack and the table does not change while the loop runs.
    unsafe {
        let mut iter: GHashTableIter = std::mem::zeroed();
        g_hash_table_iter_init(&mut iter, table);
        let mut key = std::ptr::null_mut();
        let mut value = std::ptr::null_mut();
        while g_hash_table_iter_next(&mut iter, &mut key, &mut value) != GFALSE {
            let key = CStr::from_ptr(key.cast::<c_char>()).to_string_lossy();
            let value = CStr::from_ptr(value.cast::<c_char>()).to_string_lossy();
            pairs.push(format!("{}={}", encode(&key), encode(&value)));
        }
        g_hash_table_destroy(table);
    }
    pairs.join("&")
}

/// Sends `body` as JSON or a form, and returns the JSON answer.
fn send(
    transport: &dyn Transport,
    method: HttpMethod,
    url: &str,
    content_type: &str,
    body: Option<&[u8]>,
    authorization: Option<&str>,
) -> serde_json::Value {
    let mut headers = vec![
        ("Accept".to_owned(), "application/json".to_owned()),
        ("Content-Type".to_owned(), content_type.to_owned()),
    ];
    if let Some(authorization) = authorization {
        headers.push(("Authorization".to_owned(), authorization.to_owned()));
    }
    let response = transport
        .execute(HttpRequest {
            method,
            url,
            headers: &headers,
            body,
            cancel: None,
            max_response_bytes: 1024 * 1024,
        })
        .unwrap_or_else(|error| panic!("{url}: {error:?}"));
    let text = String::from_utf8_lossy(&response.body).into_owned();
    assert_eq!(response.status, 200, "{url} answered {text}");
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("{url} answered no JSON: {text}"))
}

fn post_json(transport: &dyn Transport, url: &str, body: &serde_json::Value) -> serde_json::Value {
    let body = body.to_string();
    send(
        transport,
        HttpMethod::Post,
        url,
        "application/json",
        Some(body.as_bytes()),
        None,
    )
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_oauth2_sign_in_on_the_real_server_gives_a_token_that_opens_the_session() {
    let (Some((issuer, host, port, secure)), Ok(user), Ok(password)) = (
        real_issuer(),
        env::var("JMAP_LIVE_SERVER_WRITE_USER"),
        env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD"),
    ) else {
        eprintln!(
            "JMAP_LIVE_SERVER_URL, _WRITE_USER or _WRITE_PASSWORD not set, or no RFC 8414 \
             metadata; skipping the live-server test"
        );
        return;
    };
    let reachable = env::var("JMAP_LIVE_SERVER_URL").unwrap();
    let transport = RewriteOriginTransport {
        inner: UreqTransport::default(),
        from_origin: issuer.clone(),
        to_origin: reachable.clone(),
    };

    let mut config = discover_and_register(&transport, &host, port, secure, REDIRECT_URI, None)
        .expect("discovery and registration on the real server");
    // The resource probe follows a redirect on the reachable origin. A user
    // reaches the server by the issuer name, so the resource has that origin.
    // Stalwart refuses a resource on another origin with `invalid_target`.
    config.resource = config
        .resource
        .map(|resource| resource.replacen(&reachable, &issuer, 1));
    let source = OwnedSource::new("jmap-live-oauth2-sign-in");
    let service = service();
    // SAFETY: a live source, an extension name that EDS can always create,
    // and a live implementer of the interface.
    let (endpoint, query) = unsafe {
        oauth2::apply(source.as_ptr(), &config);
        let auth =
            e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
        e_source_authentication_set_method(auth.cast(), NAME.as_ptr());
        let query = string_table();
        e_oauth2_service_prepare_authentication_uri_query(service, source.as_ptr(), query);
        let endpoint = e_oauth2_service_get_authentication_uri(service, source.as_ptr());
        assert!(!endpoint.is_null(), "no authorization endpoint");
        let endpoint = CStr::from_ptr(endpoint).to_str().unwrap().to_owned();
        (endpoint, encode_and_destroy(query))
    };
    assert!(
        endpoint.starts_with(&issuer),
        "{endpoint} is not on {issuer}"
    );

    // The first request of the login page checks the query. A refused query
    // gives an `error` and the redirect that carries it.
    let check = send(
        &transport,
        HttpMethod::Get,
        &format!("{reachable}/api/auth/client?{query}"),
        "application/json",
        None,
        None,
    );
    assert!(
        check.get("error").is_none(),
        "the server refuses the authorization query: {check}"
    );

    let login = post_json(
        &transport,
        &format!("{reachable}/api/auth"),
        &serde_json::json!({
            "type": "authCode", "accountName": user, "accountSecret": password, "query": query,
        }),
    );
    let answer = if login["type"] == "consentRequired" {
        post_json(
            &transport,
            &format!("{reachable}/api/auth"),
            &serde_json::json!({
                "type": "authConsent", "token": login["token"], "query": query, "consent": true,
            }),
        )
    } else {
        login
    };
    // The login page follows `location` for both answers.
    assert!(
        answer["type"] == "redirect" || answer["type"] == "authenticated",
        "the sign-in failed: {answer}"
    );
    let location = answer["location"].as_str().unwrap();
    assert!(
        location.starts_with(REDIRECT_URI),
        "the server redirects to {location}"
    );

    let page_uri = CString::new(location).unwrap();
    let mut code: *mut c_char = std::ptr::null_mut();
    // SAFETY: a live implementer and source, NUL-terminated strings, and an out
    // pointer that receives a `g_free` allocation or stays NULL.
    let code = unsafe {
        let recognised = e_oauth2_service_extract_authorization_code(
            service,
            source.as_ptr(),
            c"title".as_ptr(),
            page_uri.as_ptr(),
            std::ptr::null(),
            &mut code,
        );
        assert_ne!(
            recognised, GFALSE,
            "the redirect is not recognised: {location}"
        );
        assert!(!code.is_null(), "the redirect gives no code: {location}");
        let value = CStr::from_ptr(code).to_owned();
        g_free(code.cast());
        value
    };

    // SAFETY: a live implementer and source, a NUL-terminated code and a live
    // table.
    let form = unsafe {
        let form = string_table();
        e_oauth2_service_prepare_get_token_form(service, source.as_ptr(), code.as_ptr(), form);
        encode_and_destroy(form)
    };
    let token = send(
        &transport,
        HttpMethod::Post,
        config.token_endpoint.as_deref().unwrap(),
        "application/x-www-form-urlencoded",
        Some(form.as_bytes()),
        None,
    );
    let access_token = token["access_token"]
        .as_str()
        .unwrap_or_else(|| panic!("the token answer has no access token: {token}"));

    let session = send(
        &transport,
        HttpMethod::Get,
        &format!("{reachable}/jmap/session"),
        "application/json",
        None,
        Some(&format!("Bearer {access_token}")),
    );
    assert_eq!(session["username"], user.as_str(), "{session}");
}
