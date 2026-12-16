// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Config lookup: a real `EConfigLookup` runs `JmapConfigLookup` against the
//! OAuth 2.0 discovery endpoints of the mock (RFC 8414/7591).
//! `JmapConfigLookup` is the `EConfigLookupWorker` for the "Look Up Account
//! Details" step of the account assistant.
//!
//! No daemon scans a module here. `JmapConfigLookup` registers itself when a
//! real `EConfigLookup` is constructed in the same process (see the doc
//! comment of `jmap_config::module`). Thus
//! `tests/functional/config-lookup-client.c` loads
//! `module-jmap-configuration.so` itself. There is no `.source` keyfile,
//! because a lookup occurs before an account exists.
//!
//! `jmap-config`'s `tests/oauth2_setup.rs` tests the network part of `run()`
//! (`jmap_config::oauth2_setup::discover_and_register`) against the mock.
//! This test checks the part that other tests cannot check: a real
//! `EConfigLookup` dispatches into `run()`, and the result configures the
//! `[Collection]`/`[Authentication]`/`[Security]` extensions of a scratch
//! `ESource` the same way as the `configure_source` call of the account
//! assistant.

use std::path::Path;
use std::process::Output;

use jmap_functional::{Session, observations, required_path};
use jmap_mock::MockServer;
use serde_json::json;

/// The email address for the lookup. The test never connects to its domain:
/// `servers` (the origin of the mock) names the host and has priority over
/// the domain fallback. The unit tests of `config_lookup::probe_host` check
/// this priority.
const EMAIL_ADDRESS: &str = "vera@example.com";

/// The `client_id` that the registration endpoint of the mock returns. This
/// test does not check it: `jmap-config`'s `oauth2_setup.rs` checks that it
/// gets to `Config::client_id`. This test checks only that the result of a
/// real `EConfigLookup` contains a complete account.
const CLIENT_ID: &str = "config-lookup-functional-test-client";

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

/// Runs the client in a new session under `name`, with `servers` as the
/// optional third argument.
fn run_lookup(name: &str, email: &str, servers: Option<&str>) -> Output {
    run_client(name, email, servers.as_slice())
}

/// Runs the client in a new session under `name`, with `extra` after the
/// email address.
fn run_client(name: &str, email: &str, extra: &[&str]) -> Output {
    let client = required_path("JMAP_FUNCTIONAL_CONFIG_LOOKUP_CLIENT");
    let module = required_path("JMAP_FUNCTIONAL_CONFIG_LOOKUP_MODULE");
    let mut session = Session::new(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    let module_dir = session.stage_config_lookup_module(&module);
    let module_dir = module_dir
        .to_str()
        .expect("the session's module directory is UTF-8");
    let mut arguments = vec![module_dir, email];
    arguments.extend(extra);
    session.run(&client, &arguments)
}

#[test]
fn a_real_config_lookup_discovers_and_configures_an_oauth2_jmap_account() {
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();

    // `server.origin()` is `http://127.0.0.1:<port>`. This is the
    // `scheme://host:port` form that `config_lookup::parse_target` reads from
    // a `servers` override. Only this form can name a plaintext test server
    // on a non-default port.
    let output = run_lookup("config-lookup", EMAIL_ADDRESS, Some(server.origin()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );

    // The OAuth 2.0 result and the password result (see the next test).
    assert_eq!(
        seen.get("result-count"),
        Some(&"2"),
        "the lookup did not add exactly two results\n{report}"
    );
    assert_eq!(
        seen.get("protocol"),
        Some(&"jmap"),
        "the result named the wrong protocol\n{report}"
    );
    assert_eq!(
        seen.get("is-complete"),
        Some(&"1"),
        "the account assistant would not offer to finish setup from this \
         result\n{report}"
    );

    // The values that `e_config_lookup_result_configure_source` wrote to a
    // scratch `ESource`. The assistant makes the same call when the user
    // selects this result. It is the only way to read back the values of a
    // "simple" result (see the comment in `config-lookup-client.c`).
    assert_eq!(
        seen.get("collection-backend-name"),
        Some(&"jmap"),
        "the result did not configure a JMAP collection backend\n{report}"
    );
    assert_eq!(
        seen.get("collection-identity"),
        Some(&EMAIL_ADDRESS),
        "the result lost the identity address\n{report}"
    );
    assert_eq!(
        seen.get("authentication-host"),
        Some(&"127.0.0.1"),
        "the result did not name the mock's own host\n{report}"
    );
    let port: u16 = server
        .origin()
        .rsplit_once(':')
        .expect("the mock's origin ends in a port")
        .1
        .parse()
        .expect("the mock's port is a number");
    assert_eq!(
        seen.get("authentication-port"),
        Some(&port.to_string().as_str()),
        "the result did not name the mock's own port\n{report}"
    );
    assert_eq!(
        seen.get("authentication-user"),
        Some(&EMAIL_ADDRESS),
        "the result lost the username\n{report}"
    );
    assert_eq!(
        seen.get("authentication-method"),
        Some(&"JMAP"),
        "the result did not select this crate's own EOAuth2Service\n{report}"
    );
    assert_eq!(
        seen.get("security-method"),
        Some(&"none"),
        "the result claimed TLS against a plaintext mock\n{report}"
    );
}

#[test]
fn a_server_with_oauth2_also_offers_a_password_account_after_it() {
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();

    let output = run_lookup(
        "config-lookup-password",
        EMAIL_ADDRESS,
        Some(server.origin()),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    assert_eq!(
        seen.get("result-count"),
        Some(&"2"),
        "the lookup did not offer a password account next to OAuth 2.0\n{report}"
    );

    // The client sorts the results as the account assistant does. The
    // assistant enables only the first JMAP result by default, so OAuth 2.0
    // must come first.
    assert_eq!(
        seen.get("result-0-authentication-method"),
        Some(&"JMAP"),
        "the OAuth 2.0 result is not the first choice\n{report}"
    );
    let priority = |key: &str| -> i32 {
        seen.get(key)
            .unwrap_or_else(|| panic!("no {key}\n{report}"))
            .parse()
            .expect("the priority is a number")
    };
    assert!(
        priority("result-0-priority") < priority("result-1-priority"),
        "the password result does not rank after the OAuth 2.0 result\n{report}"
    );

    // The password result is a complete account of its own. Its method is
    // "none", the id of "Password" in the account editor, so the editor shows
    // the choice. The children copy the method from the collection.
    let port = server
        .origin()
        .rsplit_once(':')
        .expect("the mock's origin ends in a port")
        .1
        .to_owned();
    for (key, expected) in [
        ("result-1-protocol", "jmap"),
        ("result-1-is-complete", "1"),
        ("result-1-collection-backend-name", "jmap"),
        ("result-1-collection-identity", EMAIL_ADDRESS),
        ("result-1-authentication-host", "127.0.0.1"),
        ("result-1-authentication-port", port.as_str()),
        ("result-1-authentication-user", EMAIL_ADDRESS),
        ("result-1-authentication-method", "none"),
        ("result-1-security-method", "none"),
    ] {
        assert_eq!(
            seen.get(key),
            Some(&expected),
            "the password result has the wrong {key}\n{report}"
        );
    }
}

#[test]
fn the_collection_wizard_gets_a_jmap_mail_account_and_transport() {
    // The collection account wizard makes mail sources only when a result
    // asks for them through "get-source". Without them, the account has no
    // mail. Each result must ask for both and give them the backend and the
    // server of the collection, with the same method.
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();

    let output = run_lookup("config-lookup-wizard", EMAIL_ADDRESS, Some(server.origin()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    let port = server
        .origin()
        .rsplit_once(':')
        .expect("the mock's origin ends in a port")
        .1
        .to_owned();
    for (result, method) in [("result-0", "JMAP"), ("result-1", "none")] {
        for part in ["mail-account", "mail-transport"] {
            for (key, expected) in [
                ("exists", "1"),
                ("backend-name", "jmap"),
                ("authentication-host", "127.0.0.1"),
                ("authentication-port", port.as_str()),
                ("authentication-user", EMAIL_ADDRESS),
                ("authentication-method", method),
                ("security-method", "none"),
            ] {
                let key = format!("{result}-wizard-{part}-{key}");
                assert_eq!(
                    seen.get(key.as_str()),
                    Some(&expected),
                    "the wizard got the wrong {key}\n{report}"
                );
            }
        }
    }
}

#[test]
fn the_mail_account_assistant_keeps_its_own_mail_sources() {
    // In the mail account assistant, "get-source" gives the scratch sources
    // of the selected pages, here IMAP and SMTP. The JMAP result runs while
    // the assistant compares backends, so it must not change them.
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();

    let output = run_lookup(
        "config-lookup-assistant",
        EMAIL_ADDRESS,
        Some(server.origin()),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    for result in ["result-0", "result-1"] {
        for (part, backend) in [("mail-account", "imapx"), ("mail-transport", "smtp")] {
            for (key, expected) in [
                ("backend-name", backend),
                ("authentication-host", "(null)"),
                ("authentication-user", "(null)"),
            ] {
                let key = format!("{result}-assistant-{part}-{key}");
                assert_eq!(
                    seen.get(key.as_str()),
                    Some(&expected),
                    "the JMAP result changed {key} of the assistant\n{report}"
                );
            }
        }
    }
}

#[test]
fn a_caldav_result_after_the_jmap_result_keeps_the_jmap_account() {
    // A server such as Stalwart also serves CalDAV and CardDAV. Then the
    // collection account wizard turns on the CalDAV/CardDAV result next to the
    // JMAP result, and writes both into one collection source. The JMAP
    // result must keep its backend and method, or the account turns into a
    // WebDAV account that asks for a password.
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();

    let output = run_lookup("config-lookup-merge", EMAIL_ADDRESS, Some(server.origin()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    for (key, expected) in [
        ("merged-collection-backend-name", "jmap"),
        ("merged-authentication-user", EMAIL_ADDRESS),
        ("merged-authentication-method", "JMAP"),
    ] {
        assert_eq!(
            seen.get(key),
            Some(&expected),
            "the WebDAV result changed {key} of the JMAP account\n{report}"
        );
    }

    // The JMAP result holds its values only for one pass of the wizard. A
    // later save without the JMAP result gives the WebDAV values.
    for (key, expected) in [
        ("later-collection-backend-name", "webdav"),
        ("later-authentication-method", "plain/password"),
    ] {
        assert_eq!(
            seen.get(key),
            Some(&expected),
            "the JMAP result still holds {key} after its pass\n{report}"
        );
    }
}

#[test]
fn ticked_imap_and_smtp_results_keep_the_jmap_mail_of_the_collection() {
    // A server with SRV records for IMAP and submission also gives Mail
    // Receive and Mail Send results. The collection account wizard ticks them
    // by default and writes them after the JMAP result, into the same mail
    // sources. When the JMAP result is on, the mail of the account stays JMAP.
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();

    let output = run_lookup("config-lookup-mixed", EMAIL_ADDRESS, Some(server.origin()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    let port = server
        .origin()
        .rsplit_once(':')
        .expect("the mock's origin ends in a port")
        .1
        .to_owned();
    for part in ["mail-account", "mail-transport"] {
        for (key, expected) in [
            ("backend-name", "jmap"),
            ("authentication-host", "127.0.0.1"),
            ("authentication-port", port.as_str()),
            ("authentication-user", EMAIL_ADDRESS),
            ("authentication-method", "JMAP"),
            ("security-method", "none"),
        ] {
            let key = format!("mixed-{part}-{key}");
            assert_eq!(
                seen.get(key.as_str()),
                Some(&expected),
                "an IMAP or SMTP result changed {key} of the JMAP mail\n{report}"
            );
        }
    }

    // The hold covers only the save with the JMAP result. A later save
    // without it gives the IMAP and SMTP values.
    for (part, backend) in [("mail-account", "imapx"), ("mail-transport", "smtp")] {
        for (key, expected) in [
            ("backend-name", backend),
            ("authentication-host", "mail.example.com"),
        ] {
            let key = format!("later-{part}-{key}");
            assert_eq!(
                seen.get(key.as_str()),
                Some(&expected),
                "the JMAP result still holds {key} after its save\n{report}"
            );
        }
    }
}

#[test]
fn a_password_server_with_no_oauth2_metadata_offers_a_password_account() {
    let server = MockServer::builder().start();

    let output = run_lookup(
        "config-lookup-password-only",
        EMAIL_ADDRESS,
        Some(server.origin()),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    assert_eq!(
        seen.get("result-count"),
        Some(&"1"),
        "the lookup offered no account for a JMAP server with a password\n{report}"
    );
    assert_eq!(
        seen.get("worker-error-message"),
        None,
        "the lookup reported an error for a password server\n{report}"
    );
    for (key, expected) in [
        ("result-0-protocol", "jmap"),
        ("result-0-is-complete", "1"),
        ("result-0-collection-backend-name", "jmap"),
        ("result-0-authentication-user", EMAIL_ADDRESS),
        ("result-0-authentication-method", "none"),
    ] {
        assert_eq!(
            seen.get(key),
            Some(&expected),
            "the password result has the wrong {key}\n{report}"
        );
    }
}

#[test]
fn a_lookup_against_a_server_with_no_client_registration_reports_why() {
    let server = MockServer::builder()
        .oauth_authorization_server(|origin| {
            let mut document = metadata(origin);
            document
                .as_object_mut()
                .expect("the metadata is a JSON object")
                .remove("registration_endpoint");
            document
        })
        .start();

    let output = run_lookup(
        "config-lookup-no-registration",
        EMAIL_ADDRESS,
        Some(server.origin()),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    assert_eq!(
        seen.get("worker-finished-seen"),
        Some(&"1"),
        "the worker never finished\n{report}"
    );
    assert!(
        seen.get("worker-error-message")
            .is_some_and(|message| message.contains("client registration")),
        "the assistant did not get the reason for the failure\n{report}"
    );
    assert_eq!(
        seen.get("result-count"),
        Some(&"0"),
        "a failed lookup added a result\n{report}"
    );
}

#[test]
fn a_lookup_for_an_address_with_no_domain_is_silent() {
    let output = run_lookup("config-lookup-no-domain", "vera", None);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    assert_eq!(
        seen.get("worker-finished-seen"),
        Some(&"1"),
        "the worker never finished\n{report}"
    );
    assert_eq!(
        seen.get("worker-error-message"),
        None,
        "an address that matches no server showed an error\n{report}"
    );
    assert_eq!(
        seen.get("result-count"),
        Some(&"0"),
        "an address with no domain got a result\n{report}"
    );
}

#[test]
fn a_second_lookup_reads_the_collection_in_the_main_thread() {
    // A second lookup in the wizard starts from the server of the collection.
    // The wizard reads its own fields in "get-source" with no lock, so the
    // worker must not emit it from its own thread.
    let server = MockServer::builder()
        .oauth_authorization_server(metadata)
        .oauth_client_registration(|_request| (201, json!({"client_id": CLIENT_ID})))
        .start();
    let prior = server
        .origin()
        .strip_prefix("http://")
        .expect("the origin of the mock is plain HTTP");

    let output = run_client("config-lookup-prior", EMAIL_ADDRESS, &["", prior]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = format!("--- client stdout ---\n{stdout}--- client stderr ---\n{stderr}");
    let seen = observations(&stdout);

    assert!(
        output.status.success(),
        "the client failed with {}\n{report}",
        output.status
    );
    assert_eq!(
        seen.get("result-count"),
        Some(&"2"),
        "the lookup did not use the server of the collection\n{report}"
    );
    assert_ne!(
        seen.get("run-get-source-calls"),
        Some(&"0"),
        "the worker did not ask for the collection\n{report}"
    );
    assert_eq!(
        seen.get("run-get-source-off-main"),
        Some(&"0"),
        "the worker emitted \"get-source\" outside the main thread\n{report}"
    );
}
