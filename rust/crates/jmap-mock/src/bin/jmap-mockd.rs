// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Run a standalone mock JMAP server for tests with curl or any JMAP client.

#![cfg_attr(not(test), deny(clippy::undocumented_unsafe_blocks))]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, CalendarRights};
use jmap_proto::contacts::{AddressBookRights, ContactCard};
use jmap_proto::mail::{EmailAddress, EmailHeader, Mailbox, MailboxRights};
use jmap_proto::principals::Principal;
use serde::Deserialize;
use serde_json::json;

/// Return this `client_id` from the `--oauth2` registration endpoint.
const OAUTH2_CLIENT_ID: &str = "jmap-mockd-oauth2-client";

/// `--oauth2` approves every sign-in at once with this code.
const OAUTH2_AUTHORIZATION_CODE: &str = "jmap-mockd-authorization-code";

/// Set by `handle_sigterm`, polled by `main`'s run loop.
static STOP: AtomicBool = AtomicBool::new(false);

/// Only an async-signal-safe atomic store; `main` does the real exit.
extern "C" fn handle_sigterm(_signal: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// `ci/coverage.sh` runs this binary as a test's child process and stops it
/// with `SIGTERM`, not `SIGKILL`, so a coverage build's profile writer (an
/// `atexit` hook) still runs. Returning normally from `main` reaches it;
/// the default `SIGTERM` disposition does not.
fn install_sigterm_handler() {
    // SAFETY: `handle_sigterm` only stores to an atomic, which is
    // async-signal-safe; `libc::signal` itself takes no pointer this
    // process does not already own.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_sigterm as *const () as libc::sighandler_t,
        );
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedFile {
    #[serde(default)]
    accounts: Vec<SeedAccount>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedAccount {
    id: String,
    name: String,
    #[serde(default = "default_true")]
    is_personal: bool,
    #[serde(default)]
    mailboxes: Vec<SeedMailbox>,
    #[serde(default)]
    emails: Vec<SeedEmail>,
    #[serde(default)]
    cards: Vec<ContactCard>,
    #[serde(default)]
    events: Vec<CalendarEvent>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedMailbox {
    id: String,
    name: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    is_subscribed: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedEmail {
    mailbox_id: String,
    from: SeedAddress,
    subject: String,
    text_body: String,
    received_at: String,
    /// Whether `text_body` is HTML, not plain text.
    #[serde(default)]
    body_is_html: bool,
    #[serde(default)]
    to: Vec<SeedAddress>,
    #[serde(default)]
    cc: Vec<SeedAddress>,
    #[serde(default)]
    bcc: Vec<SeedAddress>,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    headers: Vec<SeedHeader>,
    #[serde(default)]
    attachments: Vec<SeedAttachment>,
    /// Base64 of a verbatim `message/rfc822` blob, for a MIME shape the
    /// built-in builder cannot produce (for example `multipart/signed`).
    /// Overrides `text_body`/`attachments` in the raw blob a real Camel
    /// client downloads; `text_body` still fills the JMAP structured
    /// properties.
    #[serde(default)]
    raw_source_base64: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SeedAddress {
    #[serde(default)]
    name: Option<String>,
    email: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedAttachment {
    name: String,
    content_type: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct SeedHeader {
    name: String,
    value: String,
}

impl SeedAddress {
    fn to_email_address(&self) -> EmailAddress {
        EmailAddress::new(self.name.as_deref(), &self.email)
    }
}

fn default_true() -> bool {
    true
}

fn main() {
    // Before anything else: a caller that reads the startup line (every
    // `Mockd::spawn`) may send `SIGTERM` right after, with no handler race.
    install_sigterm_handler();

    let mut port: u16 = 8080;
    let mut oauth2 = false;
    let mut seed_spoofed_shared_account = false;
    let mut seed_shared_account = false;
    let mut share_later = false;
    let mut seed_path: Option<String> = None;
    let mut seed_scale: Option<jmap_mock::ScaleSeedOptions> = None;
    let mut delays: Vec<(String, std::time::Duration)> = Vec::new();
    let mut identities: Vec<(String, String)> = Vec::new();
    let mut builder = MockServer::builder();

    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--port" => {
                let value = next_argument(&mut arguments, "--port needs a number");
                port = parse_u16(value, "--port needs a number");
            }
            "--basic" => {
                let value = next_argument(&mut arguments, "--basic needs user:pass");
                let (user, password) = value
                    .split_once(':')
                    .unwrap_or_else(|| usage("--basic needs user:pass"));
                builder = builder.basic_auth(user, password);
            }
            "--bearer" => {
                let token = next_argument(&mut arguments, "--bearer needs a token");
                builder = builder.bearer_token(&token);
            }
            "--bearer-as" => {
                let value = next_argument(&mut arguments, "--bearer-as needs token:principalId");
                let (token, principal) = value
                    .split_once(':')
                    .unwrap_or_else(|| usage("--bearer-as needs token:principalId"));
                builder = builder.bearer_token_as(token, Id::new(principal));
            }
            "--without-capability" => {
                let capability = next_argument(
                    &mut arguments,
                    "--without-capability needs a capability URN",
                );
                builder = builder.without_capability(&capability);
            }
            "--no-sieve" => {
                builder = builder.no_sieve();
            }
            "--without-primary-accounts" => {
                builder = builder.without_primary_accounts();
            }
            "--calls-in-request" => {
                let value = next_argument(&mut arguments, "--calls-in-request needs a number");
                builder =
                    builder.calls_in_request(parse_u64(value, "--calls-in-request needs a number"));
            }
            "--no-calls-in-request" => {
                builder = builder.no_calls_in_request();
            }
            "--oauth2" => oauth2 = true,
            "--changes-page-size" => {
                let value = next_argument(&mut arguments, "--changes-page-size needs a number");
                builder = builder
                    .changes_page_size(parse_u64(value, "--changes-page-size needs a number"));
            }
            "--changes-never-terminates" => {
                builder = builder.changes_never_terminates();
            }
            "--stalwart-shaped-unrecognized-changes-state" => {
                builder = builder.stalwart_shaped_unrecognized_changes_state();
            }
            "--objects-in-get" => {
                let value = next_argument(&mut arguments, "--objects-in-get needs a number");
                builder =
                    builder.objects_in_get(parse_u64(value, "--objects-in-get needs a number"));
            }
            "--query-page-size" => {
                let value = next_argument(&mut arguments, "--query-page-size needs a number");
                builder =
                    builder.query_page_size(parse_u64(value, "--query-page-size needs a number"));
            }
            "--query-never-terminates" => {
                builder = builder.query_never_terminates();
            }
            "--query-hides-limit" => {
                builder = builder.query_hides_limit();
            }
            "--size-request" => {
                let value = next_argument(&mut arguments, "--size-request needs a number");
                builder = builder.size_request(parse_u64(value, "--size-request needs a number"));
            }
            "--no-size-request" => {
                builder = builder.no_size_request();
            }
            "--size-upload" => {
                let value = next_argument(&mut arguments, "--size-upload needs a number");
                builder = builder.size_upload(parse_u64(value, "--size-upload needs a number"));
            }
            "--no-size-upload" => {
                builder = builder.no_size_upload();
            }
            "--sieve-extensions" => {
                let value = next_argument(
                    &mut arguments,
                    "--sieve-extensions needs a comma-separated list",
                );
                builder = builder.sieve_extensions(parse_csv_list(&value));
            }
            "--email-get-includes-unrequested" => {
                builder = builder.email_get_includes_unrequested();
            }
            "--mailbox-get-omits-unnamed-share-with" => {
                builder = builder.mailbox_get_omits_unnamed_share_with();
            }
            "--mailbox-get-refuses-all-over-limit" => {
                builder = builder.mailbox_get_refuses_all_over_limit();
            }
            "--contact-photo-uses-file-uri" => {
                builder = builder.contact_photo_uses_file_uri();
            }
            "--contact-photo-data-uri-as-blob-id" => {
                builder = builder.contact_photo_data_uri_as_blob_id();
            }
            "--contact-create-omits-uid" => {
                builder = builder.contact_create_omits_uid();
            }
            "--calendar-event-link-uses-file-uri" => {
                builder = builder.calendar_event_link_uses_file_uri();
            }
            "--session-via-redirect" => {
                builder = builder.session_via_redirect();
            }
            "--well-known-redirect-to" => {
                let origin = next_argument(
                    &mut arguments,
                    "--well-known-redirect-to needs an origin URL",
                );
                builder = builder.well_known_redirect_to(origin);
            }
            "--advertise-origin" => {
                let origin =
                    next_argument(&mut arguments, "--advertise-origin needs an origin URL");
                builder = builder.advertise_origin(origin);
            }
            "--shared-account-name-copies-user" => {
                builder = builder.shared_account_name_copies_user();
                seed_spoofed_shared_account = true;
            }
            "--share" => {
                seed_shared_account = true;
            }
            "--share-later" => {
                seed_shared_account = true;
                share_later = true;
            }
            "--download-via-redirect-to" => {
                let origin = next_argument(
                    &mut arguments,
                    "--download-via-redirect-to needs an origin URL",
                );
                builder = builder.download_via_redirect_to(origin);
            }
            "--reject-download-accept-json" => {
                builder = builder.reject_download_accept_json();
            }
            "--terse-submission-create" => {
                builder = builder.terse_submission_create();
            }
            "--terse-contact-create" => {
                builder = builder.terse_contact_create();
            }
            "--max-contact-size" => {
                let value = next_argument(&mut arguments, "--max-contact-size needs a number");
                builder =
                    builder.max_contact_size(parse_u64(value, "--max-contact-size needs a number"));
            }
            "--new-collections-default-unsubscribed" => {
                builder = builder.new_collections_default_unsubscribed();
            }
            "--terse-calendar-event-create" => {
                builder = builder.terse_calendar_event_create();
            }
            "--without-scheduling" => {
                builder = builder.without_scheduling();
            }
            "--terse-collection-create" => {
                builder = builder.terse_collection_create();
            }
            "--id-omitting-collection-create" => {
                builder = builder.id_omitting_collection_create();
            }
            "--reject-collection-create" => {
                builder = builder.reject_collection_create();
            }
            "--max-delayed-send" => {
                let value = next_argument(&mut arguments, "--max-delayed-send needs a number");
                builder =
                    builder.max_delayed_send(parse_u64(value, "--max-delayed-send needs a number"));
            }
            "--snooze-extension" => {
                builder = builder.snooze_extension();
            }
            "--sieve-vacation-script" => {
                builder = builder.sieve_vacation_script();
            }
            "--sieve-validate-long-error" => {
                builder = builder.sieve_validate_long_error();
            }
            "--tasks" => {
                builder = builder.tasks();
            }
            "--disable-principal-query" => {
                builder = builder.disable_principal_query();
            }
            "--bearer-identity" => {
                let message = "--bearer-identity needs token:email";
                let value = next_argument(&mut arguments, message);
                let (token, email) = value.split_once(':').unwrap_or_else(|| usage(message));
                identities.push((token.to_owned(), email.to_owned()));
            }
            "--websocket" => {
                builder = builder.with_websocket();
            }
            "--websocket-idle-limit" => {
                let message = "--websocket-idle-limit needs a number of seconds";
                let seconds = parse_u64(next_argument(&mut arguments, message), message);
                builder = builder.websocket_idle_limit(std::time::Duration::from_secs(seconds));
            }
            "--delay-method" => {
                let value = next_argument(&mut arguments, "--delay-method needs METHOD:MS");
                delays.push(parse_delay(&value));
            }
            "--hostile" => {
                let scenario_name =
                    next_argument(&mut arguments, "--hostile needs a scenario name");
                let scenario: jmap_mock::HostileScenario =
                    scenario_name.parse().unwrap_or_else(|_| {
                        usage(&format!("unknown hostile scenario: {scenario_name}"))
                    });
                builder = builder.hostile(scenario);
            }
            "--seed" => {
                let path = next_argument(&mut arguments, "--seed needs a JSON file path");
                seed_path = Some(path);
            }
            "--seed-scale" => {
                if seed_scale.is_none() {
                    seed_scale = Some(jmap_mock::ScaleSeedOptions::default());
                }
            }
            "--scale-mails" => {
                let val = next_argument(&mut arguments, "--scale-mails needs a number");
                let mut opts = seed_scale.unwrap_or_default();
                opts.mails = parse_usize(val, "--scale-mails needs a number");
                seed_scale = Some(opts);
            }
            "--scale-mailboxes" => {
                let val = next_argument(&mut arguments, "--scale-mailboxes needs a number");
                let mut opts = seed_scale.unwrap_or_default();
                opts.mailboxes = parse_usize(val, "--scale-mailboxes needs a number");
                seed_scale = Some(opts);
            }
            "--scale-contacts" => {
                let val = next_argument(&mut arguments, "--scale-contacts needs a number");
                let mut opts = seed_scale.unwrap_or_default();
                opts.contacts = parse_usize(val, "--scale-contacts needs a number");
                seed_scale = Some(opts);
            }
            "--scale-events" => {
                let val = next_argument(&mut arguments, "--scale-events needs a number");
                let mut opts = seed_scale.unwrap_or_default();
                opts.events = parse_usize(val, "--scale-events needs a number");
                seed_scale = Some(opts);
            }
            "--help" | "-h" => {
                // Ignore a closed pipe, as in `jmap-mockd --help | head`.
                let _ = std::io::Write::write_all(&mut std::io::stdout(), HELP.as_bytes());
                return;
            }
            other => usage(&format!("unknown argument: {other}")),
        }
    }

    if oauth2 {
        builder = builder
            .oauth_authorization_server(|origin| {
                json!({
                    "issuer": origin,
                    "authorization_endpoint": format!("{origin}/oauth/authorize"),
                    "token_endpoint": format!("{origin}/oauth/token"),
                    "registration_endpoint": format!("{origin}/oauth/register"),
                    "response_types_supported": ["code"],
                    "grant_types_supported": ["authorization_code", "refresh_token"],
                    "code_challenge_methods_supported": ["S256"],
                })
            })
            .oauth_client_registration(|_request| (201, json!({"client_id": OAUTH2_CLIENT_ID})))
            .oauth_auto_approve(OAUTH2_AUTHORIZATION_CODE)
            .oauth_token(|fields| {
                let grant_type = fields.get("grant_type").map(String::as_str);
                if !matches!(grant_type, Some("authorization_code" | "refresh_token")) {
                    return (400, json!({"error": "unsupported_grant_type"}));
                }
                // EDS stores the token only with all four fields.
                (
                    200,
                    json!({
                        "access_token": "mock-access-token",
                        "refresh_token": "mock-refresh-token",
                        "token_type": "Bearer",
                        "expires_in": 3600,
                    }),
                )
            });
    }

    let server = builder.port(port).start();

    match (seed_path, seed_scale) {
        (Some(path), _) => seed_from_file(&server, &path).unwrap_or_else(|error| usage(&error)),
        (None, Some(scale)) => {
            let state = server.state();
            let mut state = state.lock().expect("state lock");
            let account = state
                .account_mut(&server.account_id())
                .expect("default account exists");
            account.seed_scale(&scale);
        }
        (None, None) => {
            seed_default_data(&server, seed_spoofed_shared_account, seed_shared_account);
            if share_later {
                withdraw_seeded_shares(&server);
            }
        }
    }

    for (token, email) in &identities {
        let principal = principal_with_email(&server, email)
            .unwrap_or_else(|| usage(&format!("--bearer-identity: no principal has {email}")));
        server.identify_bearer_as(token, principal);
    }

    // Arm each first hold before the startup line, so no early call passes unheld.
    let first_holds: Vec<_> = delays
        .iter()
        .map(|(method, _)| server.hold_next_method(method.clone()))
        .collect();

    println!("jmap-mockd listening on {}", server.origin());
    println!(
        "listening: {}",
        json!({
            "origin": server.origin(),
            "session": format!("{}/.well-known/jmap", server.origin()),
        })
    );
    println!("session: {}/.well-known/jmap", server.origin());
    println!("account: A1 (alice@example.com), Ctrl-C to stop");

    std::thread::scope(|scope| {
        for ((method, delay), first) in delays.iter().zip(first_holds) {
            let server = &server;
            scope.spawn(move || delay_each_call(server, method, *delay, first));
        }
        while !STOP.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    });
}

/// Returns the id of the principal of the default account with `email`.
fn principal_with_email(server: &MockServer, email: &str) -> Option<Id> {
    let state = server.state();
    let state = state.lock().expect("state lock");
    let account = state.account(&server.account_id())?;
    account
        .principals
        .iter()
        .find(|(_, principal)| principal.email.as_deref() == Some(email))
        .map(|(id, _)| id.clone())
}

/// Parses `METHOD:MS` of `--delay-method`.
fn parse_delay(value: &str) -> (String, std::time::Duration) {
    let message = "--delay-method needs METHOD:MS";
    let (method, ms) = value.rsplit_once(':').unwrap_or_else(|| usage(message));
    if method.is_empty() {
        usage(message);
    }
    let ms = parse_u64(ms.to_owned(), message);
    (method.to_owned(), std::time::Duration::from_millis(ms))
}

/// Holds each `/jmap` request that calls `method` for `delay`, starting with `first`.
///
/// The next hold is armed before the current one is released, so a call that
/// overlaps a held call also waits.
fn delay_each_call(
    server: &MockServer,
    method: &str,
    delay: std::time::Duration,
    first: jmap_mock::MethodHold,
) {
    let poll = std::time::Duration::from_millis(50);
    let mut hold = first;
    loop {
        while !hold.try_wait_until_held(poll) {
            if STOP.load(Ordering::SeqCst) {
                return;
            }
        }
        let next = server.hold_next_method(method);
        std::thread::sleep(delay);
        hold.release();
        hold = next;
    }
}

fn parse_u16(value: String, usage_message: &str) -> u16 {
    value.parse().unwrap_or_else(|_| usage(usage_message))
}

fn parse_u64(value: String, usage_message: &str) -> u64 {
    value.parse().unwrap_or_else(|_| usage(usage_message))
}

fn parse_usize(value: String, usage_message: &str) -> usize {
    value.parse().unwrap_or_else(|_| usage(usage_message))
}

fn next_argument(arguments: &mut impl Iterator<Item = String>, usage_message: &str) -> String {
    arguments.next().unwrap_or_else(|| usage(usage_message))
}

fn parse_csv_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn seed_default_data(
    server: &MockServer,
    seed_spoofed_shared_account: bool,
    seed_shared_account: bool,
) {
    let state = server.state();
    let mut state = state.lock().expect("state lock");
    if seed_spoofed_shared_account && !seed_shared_account {
        let shared = state.add_account("A2", "sharer@example.test");
        shared.is_personal = false;
    }
    if seed_shared_account {
        seed_shared_account_data(&mut state);
    }
    let account = state
        .account_mut(&server.account_id())
        .expect("default account exists");
    account.seed_identity("Alice", "alice@example.com");
    account.seed_address_book("Personal", true);
    account.seed_calendar("Personal", true);
    // A client can look up a typed address with `Principal/query`, so the
    // two mail senders are principals too.
    account.seed_principal(Principal::new("Bob").with_email("bob@example.com"));
    account.seed_principal(Principal::new("Carol").with_email("carol@example.com"));
    let inbox = account.seed_mailbox("Inbox", Some(jmap_proto::mail::role::INBOX));
    account.seed_mailbox("Sent", Some(jmap_proto::mail::role::SENT));
    account.seed_mailbox("Drafts", Some(jmap_proto::mail::role::DRAFTS));
    account.seed_email(EmailSeed::new(
        inbox.clone(),
        ("Bob", "bob@example.com"),
        "Welcome to jmap-mockd",
        "This message was seeded at startup.",
        "2026-08-01T10:00:00Z",
    ));
    account.seed_email(EmailSeed::new(
        inbox,
        ("Carol", "carol@example.com"),
        "Second message",
        "Another seeded message.",
        "2026-08-02T09:30:00Z",
    ));
}

/// `--share-later`: the shared account of `--share` shares nothing yet, and
/// the session lists it only after a share.
fn withdraw_seeded_shares(server: &MockServer) {
    let state = server.state();
    let mut state = state.lock().expect("state lock");
    let shared = state
        .account_mut(&Id::from("A2"))
        .expect("--share seeds account A2");
    shared.listed_only_when_shared = true;
    let mailboxes: Vec<Id> = shared.mailboxes.iter().map(|(id, _)| id.clone()).collect();
    for id in &mailboxes {
        shared.mailboxes.get_mut(id).expect("listed id").share_with = None;
    }
    let books: Vec<Id> = shared
        .address_books
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    for id in &books {
        shared
            .address_books
            .get_mut(id)
            .expect("listed id")
            .share_with = None;
    }
    let calendars: Vec<Id> = shared.calendars.iter().map(|(id, _)| id.clone()).collect();
    for id in &calendars {
        shared.calendars.get_mut(id).expect("listed id").share_with = None;
    }
}

fn seed_shared_account_data(state: &mut jmap_mock::ServerState) {
    let grantee_principal_id = Id::from("P-grantee");
    let owner_principal_id = Id::from("P-owner");

    if let Some(account) = state.account_mut(&Id::from("A1")) {
        account.current_user_principal_id = Some(grantee_principal_id.clone());
        let mut grantee_principal = jmap_proto::principals::Principal::new("Grantee");
        grantee_principal.email = Some("grantee@example.test".to_owned());
        account.seed_principal(grantee_principal);
    }

    let shared = state.add_account("A2", "owner@example.test");
    shared.is_personal = false;
    shared.current_user_principal_id = Some(owner_principal_id.clone());

    let mut owner_principal = jmap_proto::principals::Principal::new("Owner");
    owner_principal.email = Some("owner@example.test".to_owned());
    shared.principals.seed_with_id(
        owner_principal_id.clone(),
        owner_principal.with_id(owner_principal_id.clone()),
    );

    let read_only_mailbox_id =
        shared.seed_mailbox("Shared Read Only", Some(jmap_proto::mail::role::INBOX));
    let read_write_mailbox_id = shared.seed_mailbox("Shared Read Write", None);
    let _private_mailbox_id = shared.seed_mailbox("Private", None);
    let shared_book_id = shared.seed_address_book("Shared", false);
    let _private_book_id = shared.seed_address_book("Private", false);
    let shared_calendar_id = shared.seed_calendar("Shared", false);
    let _private_calendar_id = shared.seed_calendar("Private", false);

    if let Some(mailbox) = shared.mailboxes.get_mut(&read_only_mailbox_id) {
        mailbox.share_with = Some(BTreeMap::from([(
            grantee_principal_id.clone(),
            MailboxRights::read_only(),
        )]));
    }
    if let Some(mailbox) = shared.mailboxes.get_mut(&read_write_mailbox_id) {
        mailbox.share_with = Some(BTreeMap::from([(
            grantee_principal_id.clone(),
            MailboxRights::read_only()
                .with_may_add_items(true)
                .with_may_remove_items(true)
                .with_may_set_seen(true)
                .with_may_set_keywords(true)
                .with_may_create_child(true)
                .with_may_rename(true)
                .with_may_delete(true),
        )]));
    }
    if let Some(book) = shared.address_books.get_mut(&shared_book_id) {
        book.share_with = Some(BTreeMap::from([(
            grantee_principal_id.clone(),
            AddressBookRights::read_only(),
        )]));
    }
    if let Some(calendar) = shared.calendars.get_mut(&shared_calendar_id) {
        calendar.share_with = Some(BTreeMap::from([(
            grantee_principal_id,
            CalendarRights::read_only(),
        )]));
    }

    let mut event = CalendarEvent::default();
    event.title = Some("Shared Calendar Event".to_owned());
    event.start = Some("2026-08-01T10:00:00".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.calendar_ids = Some(BTreeMap::from([(shared_calendar_id.clone(), true)]));
    event.privacy = Some("public".to_owned());
    shared.seed_calendar_event(event);

    shared.seed_email(EmailSeed::new(
        read_only_mailbox_id.clone(),
        ("Owner", "owner@example.test"),
        "Read-only message 1",
        "Shared read-only mailbox message 1",
        "2026-08-01T09:00:00Z",
    ));
    shared.seed_email(EmailSeed::new(
        read_only_mailbox_id,
        ("Owner", "owner@example.test"),
        "Read-only message 2",
        "Shared read-only mailbox message 2",
        "2026-08-02T09:00:00Z",
    ));
    shared.seed_email(EmailSeed::new(
        read_write_mailbox_id.clone(),
        ("Owner", "owner@example.test"),
        "Read-write message 1",
        "Shared read-write mailbox message 1",
        "2026-08-03T09:00:00Z",
    ));
    shared.seed_email(
        EmailSeed::new(
            read_write_mailbox_id,
            ("Owner", "owner@example.test"),
            "Read-write message 2",
            "Shared read-write mailbox message 2",
            "2026-08-04T09:00:00Z",
        )
        .keyword(jmap_proto::mail::keyword::SEEN),
    );
}

fn seed_from_file(server: &MockServer, path: &str) -> Result<(), String> {
    let raw =
        std::fs::read(path).map_err(|error| format!("cannot read seed file {path}: {error}"))?;
    let seed: SeedFile = serde_json::from_slice(&raw)
        .map_err(|error| format!("cannot parse seed file {path}: {error}"))?;

    if seed.accounts.is_empty() {
        return Err("seed file needs at least one account".to_owned());
    }

    let state = server.state();
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.accounts.clear();

    for account_seed in seed.accounts {
        let account_id = Id::new(account_seed.id.clone());
        let account = state.add_account(account_id, account_seed.name);
        account.is_personal = account_seed.is_personal;

        let mut mailbox_ids = BTreeMap::new();
        for mailbox_seed in account_seed.mailboxes {
            let mailbox_id = Id::new(mailbox_seed.id.clone());
            let mailbox = {
                let mut mailbox = Mailbox::default();
                mailbox.id = Some(mailbox_id.clone());
                mailbox.name = mailbox_seed.name;
                mailbox.parent_id = mailbox_seed.parent_id.map(Id::new);
                mailbox.role = mailbox_seed.role;
                mailbox.sort_order = Some(0);
                mailbox.is_subscribed = Some(mailbox_seed.is_subscribed.unwrap_or(true));
                mailbox
            };
            account.mailboxes.seed_with_id(mailbox_id.clone(), mailbox);
            mailbox_ids.insert(mailbox_seed.id, mailbox_id);
        }

        for email_seed in account_seed.emails {
            let mailbox_id = mailbox_ids
                .get(&email_seed.mailbox_id)
                .cloned()
                .unwrap_or_else(|| Id::new(email_seed.mailbox_id.clone()));
            if !account.mailboxes.contains(&mailbox_id) {
                return Err(format!(
                    "seed email references unknown mailbox id {}",
                    email_seed.mailbox_id
                ));
            }

            let from_name = email_seed
                .from
                .name
                .as_deref()
                .unwrap_or(&email_seed.from.email);
            let mut seed = EmailSeed::new(
                mailbox_id,
                (from_name, &email_seed.from.email),
                &email_seed.subject,
                &email_seed.text_body,
                &email_seed.received_at,
            );
            if email_seed.body_is_html {
                seed = seed.html_body();
            }
            if !email_seed.to.is_empty() {
                seed.to = email_seed
                    .to
                    .iter()
                    .map(SeedAddress::to_email_address)
                    .collect();
            }
            seed.cc = email_seed
                .cc
                .iter()
                .map(SeedAddress::to_email_address)
                .collect();
            seed.bcc = email_seed
                .bcc
                .iter()
                .map(SeedAddress::to_email_address)
                .collect();
            seed.keywords = email_seed.keywords;
            seed.headers = email_seed
                .headers
                .into_iter()
                .map(|header| EmailHeader::new(header.name, header.value))
                .collect();
            for attachment in email_seed.attachments {
                let blob_id = account.add_blob(
                    attachment.content_type.clone(),
                    attachment.content.into_bytes(),
                );
                seed = seed.attachment(blob_id, &attachment.name, &attachment.content_type);
            }
            if let Some(encoded) = email_seed.raw_source_base64 {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map_err(|error| {
                        format!("seed email rawSourceBase64 is not base64: {error}")
                    })?;
                seed = seed.raw_source(bytes);
            }
            account.seed_email(seed);
        }

        for mut card in account_seed.cards {
            let card_id = card
                .id
                .clone()
                .unwrap_or_else(|| account.contact_cards.alloc_id());
            card.id = Some(card_id.clone());
            account.contact_cards.seed_with_id(card_id, card);
        }

        for mut event in account_seed.events {
            let event_id = event
                .id
                .clone()
                .unwrap_or_else(|| account.calendar_events.alloc_id());
            event.id = Some(event_id.clone());
            account.calendar_events.seed_with_id(event_id, event);
        }
    }

    Ok(())
}

/// The text of `--help`; `tests/mockd_help.rs` checks that it lists every option.
const HELP: &str = r#"Usage: jmap-mockd [OPTION]...

Run a JMAP server for tests on 127.0.0.1 until Ctrl-C or SIGTERM. It keeps
mail, contacts, and calendars in memory. By default, account A1 belongs to
alice@example.com and has three mailboxes, two emails, an address book, and
a calendar. Requests need no sign-in unless --basic, --bearer, or
--bearer-as is given. With --port 0, read the origin from the JSON on the
line that starts with "listening:".

These options can be given more than once: --basic, --bearer, --bearer-as,
--bearer-identity, --without-capability, --delay-method, and --hostile.

Server and sign-in:
  --port N                    Listen on port N (8080); 0 takes a free port
  --basic USER:PASS           Accept these HTTP Basic credentials
  --bearer TOKEN              Accept this bearer token
  --bearer-as TOKEN:PRINCIPAL
                              Accept TOKEN as the principal with id PRINCIPAL
  --bearer-identity TOKEN:EMAIL
                              Treat TOKEN as the principal that has EMAIL
  --oauth2                    Serve OAuth 2.0 sign-in that approves at once
  -h, --help                  Print this help and exit

Session and capabilities:
  --advertise-origin ORIGIN   Put ORIGIN, not the listener, in session URLs
  --session-via-redirect      Redirect /.well-known/jmap to /jmap/session
  --well-known-redirect-to ORIGIN
                              Redirect /.well-known/jmap to ORIGIN/jmap/session
  --download-via-redirect-to ORIGIN
                              Redirect each download to the same path on ORIGIN
  --without-capability URN    Leave the capability URN out of the session
  --without-primary-accounts  Leave primaryAccounts out of the session
  --no-sieve                  Leave the Sieve capability out of the session
  --sieve-extensions LIST     Advertise these comma-separated Sieve extensions
  --tasks                     Serve the TaskList and Task methods
  --websocket                 Serve JMAP over WebSocket on /jmap/ws (RFC 8887)
  --websocket-idle-limit SECONDS
                              Like --websocket; close a socket idle for SECONDS
  --snooze-extension          Accept Email.snoozed (Cyrus mail extension)
  --max-delayed-send SECONDS  Advertise FUTURERELEASE with this maxDelayedSend

Limits:
  --calls-in-request N        Allow at most N method calls per request (16)
  --no-calls-in-request       Allow any number of method calls per request
  --objects-in-get N          Allow at most N ids per /get call (256)
  --size-request N            Allow requests of at most N bytes (10000000)
  --no-size-request           Allow requests of any size
  --size-upload N             Allow uploads of at most N bytes (50000000)
  --no-size-upload            Allow uploads of any size
  --changes-page-size N       Return at most N ids per /changes call
  --query-page-size N         Cap email, card, and event query pages at N ids
  --max-contact-size BYTES    Refuse a card over BYTES of JSON as tooLarge

Data and seeding:
  --seed FILE                 Load the accounts from a JSON file; see README
  --seed-scale                Seed A1 with generated data for scale tests
  --scale-mails N             Like --seed-scale, with N emails (100)
  --scale-mailboxes N         Like --seed-scale, with N mailboxes (20)
  --scale-contacts N          Like --seed-scale, with N contacts (50)
  --scale-events N            Like --seed-scale, with N events (25)
  --share                     Add another user's account A2, partly shared
  --share-later               Like --share, but A2 shares nothing at first

Protocol faults:
  --delay-method METHOD:MS    Hold each call of METHOD for MS milliseconds
  --changes-never-terminates  Make paged /changes never reach the end
  --stalwart-shaped-unrecognized-changes-state
                              Refuse an unknown sinceState as invalidArguments
  --query-never-terminates    Repeat the first Email/query page forever
  --query-hides-limit         Leave limit out of a capped query page
  --reject-download-accept-json
                              Answer 406 to Accept: application/json downloads
  --shared-account-name-copies-user
                              Give shared accounts the user's account name
  --disable-principal-query   Refuse Principal/query as forbidden

Mail, contact, and calendar faults:
  --email-get-includes-unrequested
                              Add unrequested emails to Email/get responses
  --mailbox-get-omits-unnamed-share-with
                              Leave shareWith out of Mailbox/get unless named
  --mailbox-get-refuses-all-over-limit
                              Refuse to get all mailboxes over --objects-in-get
  --terse-submission-create   Leave identityId and emailId out of submissions
  --contact-photo-uses-file-uri
                              Give contact photos a local file: URI
  --contact-photo-data-uri-as-blob-id
                              Serve data: URI photos as blobId and mediaType
  --contact-create-omits-uid  Assign no uid to a new card without one
  --terse-contact-create      Return only the id of a created card
  --calendar-event-link-uses-file-uri
                              Give event links a local file: URI
  --terse-calendar-event-create
                              Return only the id of a created event
  --without-scheduling        Refuse sendSchedulingMessages as invalidArguments
  --new-collections-default-unsubscribed
                              Create address books and calendars unsubscribed
  --terse-collection-create   Leave name out of created books and calendars
  --id-omitting-collection-create
                              Leave id out of created books and calendars
  --reject-collection-create  Refuse new books and calendars as forbidden
  --sieve-vacation-script     Back VacationResponse with an active Sieve script
  --sieve-validate-long-error
                              Refuse trigger-long-error scripts with long text

Hostile modes:
  --hostile SCENARIO          Misbehave in one of these ways:
    oversized-response        Answer each API request with about 10 MB
    deep-json                 Nest the JSON of each response 10,000 deep
    numbers-out-of-range      Put negative and huge numbers in query results
    dangerous-ids             Put /, NUL, and control characters in email ids
    blob-size-mismatch        Report wrong upload sizes; download other bytes
    session-urls-other-origin
                              Put session URLs on another origin
    session-urls-file         Put file: URLs in the session
    redirect-other-origin     Redirect API requests to another origin (307)
    wrong-method-call-id      Use method call ids the request did not use
    duplicate-method-call-id  Give all responses the same method call id
    out-of-order-responses    Send the method responses in reverse order
    replayed-response         Answer each API request with the first response
    state-backwards           Make the session state go backwards
    eventsource-unknown       Push changes for unknown accounts and types
    colliding-account-object-ids
                              Add an account whose object ids clash with A1
    failing-advertised-capability
                              Fail every method of an advertised capability
    invalid-utf8-method-response
                              Put invalid UTF-8 in a method response
    invalid-utf8-eventsource  Put invalid UTF-8 in an EventSource line
    invalid-utf8              Do both invalid-utf8 scenarios above
"#;

/// Prints `error` and a pointer to `--help`, then exits with status 2.
fn usage(error: &str) -> ! {
    eprintln!("error: {error}");
    eprintln!("Run \"jmap-mockd --help\" to list the options.");
    std::process::exit(2);
}
