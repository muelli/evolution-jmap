// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Run a standalone mock JMAP server for tests with curl or any JMAP client.

#![cfg_attr(not(test), deny(clippy::undocumented_unsafe_blocks))]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine;
use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{Args, CommandFactory, FromArgMatches, Parser, ValueHint};
use jmap_mock::{EmailSeed, HostileScenario, MockServer, ScaleSeedOptions};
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

/// Run a JMAP server for tests on 127.0.0.1 until Ctrl-C or SIGTERM.
///
/// The server keeps mail, contacts, and calendars in memory. By default,
/// account A1 belongs to alice@example.com and has three mailboxes, two
/// emails, an address book, and a calendar. Requests need no sign-in unless
/// --basic, --bearer, or --bearer-as is given. With --port 0, read the origin
/// from the JSON on the line that starts with "listening:".
#[derive(Parser)]
#[command(
    name = "jmap-mockd",
    version,
    args_override_self = true,
    max_term_width = 79,
    next_line_help = true
)]
struct Cli {
    /// Print a completion script for SHELL and exit
    #[arg(long, value_name = "SHELL", exclusive = true)]
    completions: Option<clap_complete::Shell>,
    #[command(flatten)]
    sign_in: SignIn,
    #[command(flatten)]
    session: Session,
    #[command(flatten)]
    limits: Limits,
    #[command(flatten)]
    data: Data,
    #[command(flatten)]
    protocol: ProtocolFaults,
    #[command(flatten)]
    objects: ObjectFaults,
    /// Misbehave in one of these ways; repeatable
    #[arg(long, value_name = "SCENARIO", value_parser = HostileParser, help_heading = "Hostile modes")]
    hostile: Vec<HostileScenario>,
}

#[derive(Args)]
#[command(next_help_heading = "Server and sign-in")]
struct SignIn {
    /// Listen on port N; 0 takes a free port
    #[arg(long, value_name = "N", default_value_t = 8080)]
    port: u16,
    /// Accept these HTTP Basic credentials; repeatable
    #[arg(long, value_name = "USER:PASS", value_parser = colon_pair)]
    basic: Vec<(String, String)>,
    /// Accept this bearer token; repeatable
    #[arg(long, value_name = "TOKEN")]
    bearer: Vec<String>,
    /// Accept TOKEN as the principal with id PRINCIPAL; repeatable
    #[arg(long, value_name = "TOKEN:PRINCIPAL", value_parser = colon_pair)]
    bearer_as: Vec<(String, String)>,
    /// Treat TOKEN as the principal that has EMAIL; repeatable
    #[arg(long, value_name = "TOKEN:EMAIL", value_parser = colon_pair)]
    bearer_identity: Vec<(String, String)>,
    /// Serve OAuth 2.0 sign-in that approves at once
    #[arg(long)]
    oauth2: bool,
}

#[derive(Args)]
#[command(next_help_heading = "Session and capabilities")]
struct Session {
    /// Put ORIGIN, not the listener, in session URLs
    #[arg(long, value_name = "ORIGIN", value_hint = ValueHint::Url)]
    advertise_origin: Option<String>,
    /// Redirect /.well-known/jmap to /jmap/session
    #[arg(long)]
    session_via_redirect: bool,
    /// Redirect /.well-known/jmap to ORIGIN/jmap/session
    #[arg(long, value_name = "ORIGIN", value_hint = ValueHint::Url)]
    well_known_redirect_to: Option<String>,
    /// Redirect each download to the same path on ORIGIN
    #[arg(long, value_name = "ORIGIN", value_hint = ValueHint::Url)]
    download_via_redirect_to: Option<String>,
    /// Leave the capability URN out of the session; repeatable
    #[arg(long, value_name = "URN")]
    without_capability: Vec<String>,
    /// Leave primaryAccounts out of the session
    #[arg(long)]
    without_primary_accounts: bool,
    /// Leave the Sieve capability out of the session
    #[arg(long)]
    no_sieve: bool,
    /// Advertise these comma-separated Sieve extensions
    #[arg(long, value_name = "LIST")]
    sieve_extensions: Option<String>,
    /// Serve the TaskList and Task methods
    #[arg(long)]
    tasks: bool,
    /// Serve JMAP over WebSocket on /jmap/ws (RFC 8887)
    #[arg(long)]
    websocket: bool,
    /// Like --websocket; close a socket idle for SECONDS
    #[arg(long, value_name = "SECONDS", value_parser = seconds)]
    websocket_idle_limit: Option<Duration>,
    /// Accept Email.snoozed (Cyrus mail extension)
    #[arg(long)]
    snooze_extension: bool,
    /// Advertise FUTURERELEASE with this maxDelayedSend
    #[arg(long, value_name = "SECONDS")]
    max_delayed_send: Option<u64>,
}

#[derive(Args)]
#[command(next_help_heading = "Limits")]
struct Limits {
    /// Allow at most N method calls per request
    #[arg(long, value_name = "N", default_value_t = jmap_mock::DEFAULT_CALLS_IN_REQUEST)]
    calls_in_request: u64,
    /// Allow any number of method calls per request
    #[arg(long, conflicts_with = "calls_in_request")]
    no_calls_in_request: bool,
    /// Allow at most N ids per /get call
    #[arg(long, value_name = "N", default_value_t = jmap_mock::DEFAULT_OBJECTS_IN_GET)]
    objects_in_get: u64,
    /// Allow requests of at most N bytes
    #[arg(long, value_name = "N", default_value_t = jmap_mock::DEFAULT_SIZE_REQUEST)]
    size_request: u64,
    /// Allow requests of any size
    #[arg(long, conflicts_with = "size_request")]
    no_size_request: bool,
    /// Allow uploads of at most N bytes
    #[arg(long, value_name = "N", default_value_t = jmap_mock::DEFAULT_SIZE_UPLOAD)]
    size_upload: u64,
    /// Allow uploads of any size
    #[arg(long, conflicts_with = "size_upload")]
    no_size_upload: bool,
    /// Return at most N ids per /changes call
    #[arg(long, value_name = "N")]
    changes_page_size: Option<u64>,
    /// Cap email, card, and event query pages at N ids
    #[arg(long, value_name = "N")]
    query_page_size: Option<u64>,
    /// Refuse a card over BYTES of JSON as tooLarge
    #[arg(long, value_name = "BYTES")]
    max_contact_size: Option<u64>,
}

#[derive(Args)]
#[command(next_help_heading = "Data and seeding")]
struct Data {
    /// Load the accounts from a JSON file; see README
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    seed: Option<PathBuf>,
    /// Seed A1 with generated data for scale tests
    #[arg(long)]
    seed_scale: bool,
    /// Like --seed-scale, with N emails
    #[arg(long, value_name = "N", default_value_t = ScaleSeedOptions::default().mails)]
    scale_mails: usize,
    /// Like --seed-scale, with N mailboxes
    #[arg(long, value_name = "N", default_value_t = ScaleSeedOptions::default().mailboxes)]
    scale_mailboxes: usize,
    /// Like --seed-scale, with N contacts
    #[arg(long, value_name = "N", default_value_t = ScaleSeedOptions::default().contacts)]
    scale_contacts: usize,
    /// Like --seed-scale, with N events
    #[arg(long, value_name = "N", default_value_t = ScaleSeedOptions::default().events)]
    scale_events: usize,
    /// Add another user's account A2, partly shared
    #[arg(long)]
    share: bool,
    /// Like --share, but A2 shares nothing at first
    #[arg(long)]
    share_later: bool,
}

#[derive(Args)]
#[command(next_help_heading = "Protocol faults")]
struct ProtocolFaults {
    /// Hold each call of METHOD for MS milliseconds; repeatable
    #[arg(long, value_name = "METHOD:MS", value_parser = method_delay)]
    delay_method: Vec<(String, Duration)>,
    /// Make paged /changes never reach the end
    #[arg(long)]
    changes_never_terminates: bool,
    /// Refuse an unknown sinceState as invalidArguments
    #[arg(long)]
    stalwart_shaped_unrecognized_changes_state: bool,
    /// Repeat the first Email/query page forever
    #[arg(long)]
    query_never_terminates: bool,
    /// Leave limit out of a capped query page
    #[arg(long)]
    query_hides_limit: bool,
    /// Answer 406 to Accept: application/json downloads
    #[arg(long)]
    reject_download_accept_json: bool,
    /// Give shared accounts the user's account name
    #[arg(long)]
    shared_account_name_copies_user: bool,
    /// Refuse Principal/query as forbidden
    #[arg(long)]
    disable_principal_query: bool,
}

#[derive(Args)]
#[command(next_help_heading = "Mail, contact, and calendar faults")]
struct ObjectFaults {
    /// Add unrequested emails to Email/get responses
    #[arg(long)]
    email_get_includes_unrequested: bool,
    /// Leave shareWith out of Mailbox/get unless named
    #[arg(long)]
    mailbox_get_omits_unnamed_share_with: bool,
    /// Refuse to get all mailboxes over --objects-in-get
    #[arg(long)]
    mailbox_get_refuses_all_over_limit: bool,
    /// Leave identityId and emailId out of submissions
    #[arg(long)]
    terse_submission_create: bool,
    /// Refuse a mailFrom that is not the identity's address
    #[arg(long)]
    submission_checks_mail_from: bool,
    /// Refuse every submission as forbiddenMailFrom
    #[arg(long, value_name = "REPLY")]
    reject_mail_from: Option<String>,
    /// Give contact photos a local file: URI
    #[arg(long)]
    contact_photo_uses_file_uri: bool,
    /// Serve data: URI photos as blobId and mediaType
    #[arg(long)]
    contact_photo_data_uri_as_blob_id: bool,
    /// Assign no uid to a new card without one
    #[arg(long)]
    contact_create_omits_uid: bool,
    /// Return only the id of a created card
    #[arg(long)]
    terse_contact_create: bool,
    /// Give event links a local file: URI
    #[arg(long)]
    calendar_event_link_uses_file_uri: bool,
    /// Return only the id of a created event
    #[arg(long)]
    terse_calendar_event_create: bool,
    /// Refuse sendSchedulingMessages as invalidArguments
    #[arg(long)]
    without_scheduling: bool,
    /// Create address books and calendars unsubscribed
    #[arg(long)]
    new_collections_default_unsubscribed: bool,
    /// Leave name out of created books and calendars
    #[arg(long)]
    terse_collection_create: bool,
    /// Leave id out of created books and calendars
    #[arg(long)]
    id_omitting_collection_create: bool,
    /// Refuse new books and calendars as forbidden
    #[arg(long)]
    reject_collection_create: bool,
    /// Back VacationResponse with an active Sieve script
    #[arg(long)]
    sieve_vacation_script: bool,
    /// Refuse trigger-long-error scripts with long text
    #[arg(long)]
    sieve_validate_long_error: bool,
}

/// Parses each name of a scenario that `HostileScenario::from_str` takes, and
/// offers the names of `HostileScenario::as_str` to help and completion.
#[derive(Clone)]
struct HostileParser;

impl TypedValueParser for HostileParser {
    type Value = HostileScenario;

    fn parse_ref(
        &self,
        command: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<HostileScenario, clap::Error> {
        if let Some(scenario) = value.to_str().and_then(|value| value.parse().ok()) {
            return Ok(scenario);
        }
        let names = HostileScenario::ALL.iter().map(HostileScenario::as_str);
        PossibleValuesParser::new(names).parse_ref(command, arg, value)?;
        Err(command
            .clone()
            .error(ErrorKind::InvalidValue, "unknown scenario"))
    }

    fn possible_values(&self) -> Option<Box<dyn Iterator<Item = PossibleValue> + '_>> {
        Some(Box::new(HostileScenario::ALL.iter().map(|scenario| {
            PossibleValue::new(scenario.as_str()).help(hostile_description(*scenario))
        })))
    }
}

fn hostile_description(scenario: HostileScenario) -> &'static str {
    match scenario {
        HostileScenario::OversizedResponse => "Answer with about 10 MB of JSON",
        HostileScenario::DeepJson => "Nest response JSON 10,000 deep",
        HostileScenario::NumbersOutOfRange => "Put out-of-range numbers in queries",
        HostileScenario::DangerousIds => "Put /, NUL, and controls in ids",
        HostileScenario::BlobSizeMismatch => "Report wrong blob sizes and bytes",
        HostileScenario::SessionUrlsOtherOrigin => "Put session URLs on another origin",
        HostileScenario::SessionUrlsFile => "Put file: URLs in the session",
        HostileScenario::RedirectOtherOrigin => "Redirect API calls to another origin",
        HostileScenario::WrongMethodCallId => "Answer with unknown method call ids",
        HostileScenario::DuplicateMethodCallId => "Use one method call id for all",
        HostileScenario::OutOfOrderResponses => "Send method responses in reverse",
        HostileScenario::ReplayedResponse => "Replay the first response every time",
        HostileScenario::StateBackwards => "Make the session state go backwards",
        HostileScenario::EventsourceUnknown => "Push unknown accounts and types",
        HostileScenario::CollidingAccountObjectIds => "Add an account with A1's object ids",
        HostileScenario::FailingAdvertisedCapability => "Fail all methods of a capability",
        HostileScenario::InvalidUtf8MethodResponse => "Put bad UTF-8 in a method response",
        HostileScenario::InvalidUtf8EventSource => "Put bad UTF-8 in an EventSource line",
        HostileScenario::InvalidUtf8 => "Do both invalid-utf8 scenarios",
        _ => "",
    }
}

/// Calls the builder method of each flag that is set; a flag has its method's name.
macro_rules! builder_flags {
    ($builder:ident, $args:ident, [$($flag:ident),+ $(,)?]) => {
        $(
            if $args.$flag {
                $builder = $builder.$flag();
            }
        )+
    };
}

/// Calls the builder method of each value that is given; a value has its method's name.
macro_rules! builder_values {
    ($builder:ident, $args:ident, [$($value:ident),+ $(,)?]) => {
        $(
            if let Some(value) = $args.$value {
                $builder = $builder.$value(value);
            }
        )+
    };
}

fn main() {
    // Before anything else: a caller that reads the startup line (every
    // `Mockd::spawn`) may send `SIGTERM` right after, with no handler race.
    install_sigterm_handler();

    let matches = Cli::command().get_matches();
    let scale_given = [
        "scale_mails",
        "scale_mailboxes",
        "scale_contacts",
        "scale_events",
    ]
    .into_iter()
    .any(|id| matches.value_source(id) == Some(ValueSource::CommandLine));
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    if let Some(shell) = cli.completions {
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "jmap-mockd", &mut script);
        // Ignore a closed pipe, as in `jmap-mockd --completions bash | head`.
        let _ = std::io::stdout().write_all(&script);
        return;
    }
    let Cli {
        sign_in,
        session,
        limits,
        data,
        protocol,
        objects,
        hostile,
        ..
    } = cli;

    let mut builder = MockServer::builder().port(sign_in.port);
    for (user, password) in &sign_in.basic {
        builder = builder.basic_auth(user, password);
    }
    for token in &sign_in.bearer {
        builder = builder.bearer_token(token);
    }
    for (token, principal) in sign_in.bearer_as {
        builder = builder.bearer_token_as(&token, Id::new(principal));
    }

    for capability in &session.without_capability {
        builder = builder.without_capability(capability);
    }
    if session.websocket {
        builder = builder.with_websocket();
    }
    if let Some(list) = &session.sieve_extensions {
        builder = builder.sieve_extensions(parse_csv_list(list));
    }
    builder_flags!(
        builder,
        session,
        [
            no_sieve,
            without_primary_accounts,
            session_via_redirect,
            tasks,
            snooze_extension,
        ]
    );
    builder_values!(
        builder,
        session,
        [
            advertise_origin,
            well_known_redirect_to,
            download_via_redirect_to,
            websocket_idle_limit,
            max_delayed_send,
        ]
    );

    builder = if limits.no_calls_in_request {
        builder.no_calls_in_request()
    } else {
        builder.calls_in_request(limits.calls_in_request)
    };
    builder = if limits.no_size_request {
        builder.no_size_request()
    } else {
        builder.size_request(limits.size_request)
    };
    builder = if limits.no_size_upload {
        builder.no_size_upload()
    } else {
        builder.size_upload(limits.size_upload)
    };
    builder = builder.objects_in_get(limits.objects_in_get);
    builder_values!(
        builder,
        limits,
        [changes_page_size, query_page_size, max_contact_size]
    );

    builder_flags!(
        builder,
        protocol,
        [
            changes_never_terminates,
            stalwart_shaped_unrecognized_changes_state,
            query_never_terminates,
            query_hides_limit,
            reject_download_accept_json,
            shared_account_name_copies_user,
            disable_principal_query,
        ]
    );
    builder_flags!(
        builder,
        objects,
        [
            email_get_includes_unrequested,
            mailbox_get_omits_unnamed_share_with,
            mailbox_get_refuses_all_over_limit,
            terse_submission_create,
            submission_checks_mail_from,
            contact_photo_uses_file_uri,
            contact_photo_data_uri_as_blob_id,
            contact_create_omits_uid,
            terse_contact_create,
            calendar_event_link_uses_file_uri,
            terse_calendar_event_create,
            without_scheduling,
            new_collections_default_unsubscribed,
            terse_collection_create,
            id_omitting_collection_create,
            reject_collection_create,
            sieve_vacation_script,
            sieve_validate_long_error,
        ]
    );
    builder_values!(builder, objects, [reject_mail_from]);
    for scenario in hostile {
        builder = builder.hostile(scenario);
    }

    if sign_in.oauth2 {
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

    let server = builder.start();

    let scale = (data.seed_scale || scale_given).then_some(ScaleSeedOptions {
        mails: data.scale_mails,
        mailboxes: data.scale_mailboxes,
        contacts: data.scale_contacts,
        events: data.scale_events,
    });
    match (data.seed, scale) {
        (Some(path), _) => {
            seed_from_file(&server, &path).unwrap_or_else(|error| fail(ErrorKind::Io, error));
        }
        (None, Some(scale)) => {
            let state = server.state();
            let mut state = state.lock().expect("state lock");
            let account = state
                .account_mut(&server.account_id())
                .expect("default account exists");
            account.seed_scale(&scale);
        }
        (None, None) => {
            let seed_shared_account = data.share || data.share_later;
            let seed_spoofed_shared_account = protocol.shared_account_name_copies_user;
            seed_default_data(&server, seed_spoofed_shared_account, seed_shared_account);
            if data.share_later {
                withdraw_seeded_shares(&server);
            }
        }
    }

    for (token, email) in &sign_in.bearer_identity {
        let principal = principal_with_email(&server, email).unwrap_or_else(|| {
            let error = format!("--bearer-identity: no principal has {email}");
            fail(ErrorKind::ValueValidation, error)
        });
        server.identify_bearer_as(token, principal);
    }

    // Arm each first hold before the startup line, so no early call passes unheld.
    let delays = protocol.delay_method;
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

/// Returns the id of the principal with `email`, checking the default account first.
fn principal_with_email(server: &MockServer, email: &str) -> Option<Id> {
    let state = server.state();
    let state = state.lock().expect("state lock");
    let find_in = |account: &jmap_mock::AccountState| {
        account
            .principals
            .iter()
            .find(|(_, principal)| principal.email.as_deref() == Some(email))
            .map(|(id, _)| id.clone())
    };
    state
        .account(&server.account_id())
        .and_then(find_in)
        .or_else(|| state.accounts.values().find_map(find_in))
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

/// Splits `value` at its first colon.
fn colon_pair(value: &str) -> Result<(String, String), String> {
    let (first, second) = value
        .split_once(':')
        .ok_or("needs two parts with a colon between them")?;
    Ok((first.to_owned(), second.to_owned()))
}

/// Parses `METHOD:MS` of `--delay-method`.
fn method_delay(value: &str) -> Result<(String, Duration), String> {
    let (method, ms) = value
        .rsplit_once(':')
        .filter(|(method, _)| !method.is_empty())
        .ok_or("needs METHOD:MS")?;
    let ms = ms.parse().map_err(|_| "needs METHOD:MS, MS a number")?;
    Ok((method.to_owned(), Duration::from_millis(ms)))
}

fn seconds(value: &str) -> Result<Duration, std::num::ParseIntError> {
    value.parse().map(Duration::from_secs)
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

fn seed_from_file(server: &MockServer, path: &Path) -> Result<(), String> {
    let raw = std::fs::read(path)
        .map_err(|error| format!("cannot read seed file {}: {error}", path.display()))?;
    let seed: SeedFile = serde_json::from_slice(&raw)
        .map_err(|error| format!("cannot parse seed file {}: {error}", path.display()))?;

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

/// Exits with `message` as clap exits for a wrong argument.
fn fail(kind: ErrorKind, message: impl std::fmt::Display) -> ! {
    Cli::command().error(kind, message).exit()
}
