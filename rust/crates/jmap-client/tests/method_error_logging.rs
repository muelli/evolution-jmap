// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify tracing levels emitted by `jmap_blocking::Client` for method call
//! failures.
//!
//! Cancellations and method errors that callers handle as normal control flow
//! log at DEBUG so the caller decides whether the outcome warrants a warning.
//! Unhandled method and transport errors keep WARN.

use std::sync::{Arc, Mutex};

use jmap_blocking::transport::{
    CancelFlag, HttpMethod, HttpRequest, HttpResponse, Transport, TransportError,
};
use jmap_blocking::{Client, Credentials, CrossAccountEmailTransfer, Error};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::error::method;
use jmap_proto::principals::PrincipalQueryFilter;
use jmap_proto::session::{
    CAPABILITY_CALENDARS, CAPABILITY_CONTACTS, CAPABILITY_CORE, CAPABILITY_MAIL,
    CAPABILITY_PRINCIPALS, CAPABILITY_PRINCIPALS_AVAILABILITY,
};
use jmap_proto::{Id, State};
use serde_json::{Value, json};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id as SpanId, Record};
use tracing::{Event, Level, Metadata, Subscriber};

#[derive(Debug, Clone)]
struct RecordedEvent {
    level: Level,
    fields: Vec<(String, String)>,
}

impl RecordedEvent {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

struct CapturingSubscriber {
    events: Arc<Mutex<Vec<RecordedEvent>>>,
}

struct FieldCollector {
    fields: Vec<(String, String)>,
}

impl Visit for FieldCollector {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.fields
            .push((field.name().to_owned(), format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields
            .push((field.name().to_owned(), value.to_owned()));
    }
}

impl Subscriber for CapturingSubscriber {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &Attributes<'_>) -> SpanId {
        SpanId::from_u64(1)
    }

    fn record(&self, _span: &SpanId, _values: &Record<'_>) {}

    fn record_follows_from(&self, _span: &SpanId, _follows: &SpanId) {}

    fn event(&self, event: &Event<'_>) {
        let mut collector = FieldCollector { fields: Vec::new() };
        event.record(&mut collector);
        self.events.lock().unwrap().push(RecordedEvent {
            level: *event.metadata().level(),
            fields: collector.fields,
        });
    }

    fn enter(&self, _span: &SpanId) {}

    fn exit(&self, _span: &SpanId) {}
}

fn capture_events<T>(f: impl FnOnce() -> T) -> (T, Vec<RecordedEvent>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscriber = CapturingSubscriber {
        events: events.clone(),
    };
    let outcome = tracing::subscriber::with_default(subscriber, f);
    let recorded = events.lock().unwrap().clone();
    (outcome, recorded)
}

fn assert_no_warn_or_error(events: &[RecordedEvent], context: &str) {
    let bad: Vec<&RecordedEvent> = events
        .iter()
        .filter(|e| e.level == Level::WARN || e.level == Level::ERROR)
        .collect();
    assert!(
        bad.is_empty(),
        "{context}: expected no WARN or ERROR events, got {bad:#?}"
    );
}

fn assert_has_event_at(
    events: &[RecordedEvent],
    level: Level,
    method_name: &str,
    error_substring: &str,
) {
    let matched = events.iter().any(|e| {
        e.level == level
            && e.field("method") == Some(method_name)
            && e.field("error")
                .is_some_and(|err| err.contains(error_substring))
    });
    assert!(
        matched,
        "expected {level} event with method={method_name:?} and error containing \
         {error_substring:?}, got {events:#?}"
    );
}

/// Transport that serves a minimal session document and answers every API POST
/// either with a configured method error invocation or with a transport error.
struct StubTransport {
    outcome: StubApiOutcome,
}

enum StubApiOutcome {
    MethodError {
        error_type: String,
        description: Option<String>,
    },
    TransportFailure(String),
}

impl StubTransport {
    fn method_error(error_type: impl Into<String>, description: Option<&str>) -> Self {
        Self {
            outcome: StubApiOutcome::MethodError {
                error_type: error_type.into(),
                description: description.map(str::to_owned),
            },
        }
    }

    fn transport_failure(message: impl Into<String>) -> Self {
        Self {
            outcome: StubApiOutcome::TransportFailure(message.into()),
        }
    }
}

fn session_json() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "capabilities": {
            CAPABILITY_CORE: {
                "maxSizeUpload": 50_000_000,
                "maxConcurrentUpload": 4,
                "maxSizeRequest": 10_000_000,
                "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16,
                "maxObjectsInGet": 500,
                "maxObjectsInSet": 500,
                "collationAlgorithms": []
            },
            CAPABILITY_MAIL: {},
            CAPABILITY_CONTACTS: {},
            CAPABILITY_CALENDARS: {},
            CAPABILITY_PRINCIPALS: {},
            CAPABILITY_PRINCIPALS_AVAILABILITY: {}
        },
        "accounts": {
            "acc-1": {
                "name": "alice@example.com",
                "isPersonal": true,
                "isReadOnly": false,
                "accountCapabilities": {
                    CAPABILITY_CORE: {},
                    CAPABILITY_MAIL: {},
                    CAPABILITY_CONTACTS: {},
                    CAPABILITY_CALENDARS: {},
                    CAPABILITY_PRINCIPALS: {},
                    CAPABILITY_PRINCIPALS_AVAILABILITY: {}
                }
            },
            "shared-1": {
                "name": "bob@example.com",
                "isPersonal": false,
                "isReadOnly": true,
                "accountCapabilities": {
                    CAPABILITY_CORE: {},
                    CAPABILITY_MAIL: {},
                    CAPABILITY_CONTACTS: {},
                    CAPABILITY_CALENDARS: {}
                }
            }
        },
        "primaryAccounts": {
            CAPABILITY_MAIL: "acc-1",
            CAPABILITY_CONTACTS: "acc-1",
            CAPABILITY_CALENDARS: "acc-1",
            CAPABILITY_PRINCIPALS: "acc-1"
        },
        "username": "alice@example.com",
        "apiUrl": "https://jmap.example.test/jmap/",
        "downloadUrl": "https://jmap.example.test/download/{accountId}/{blobId}/{name}",
        "uploadUrl": "https://jmap.example.test/upload/{accountId}/",
        "eventSourceUrl": "https://jmap.example.test/eventsource/",
        "state": "1"
    }))
    .unwrap()
}

impl Transport for StubTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if request.method == HttpMethod::Get {
            return Ok(HttpResponse {
                status: 200,
                content_type: Some("application/json".to_owned()),
                body: session_json(),
                final_url: request.url.to_owned(),
            });
        }

        match &self.outcome {
            StubApiOutcome::TransportFailure(msg) => Err(TransportError::Failed(msg.clone())),
            StubApiOutcome::MethodError {
                error_type,
                description,
            } => {
                let parsed: Value = serde_json::from_slice(request.body.unwrap_or(b"{}")).unwrap();
                let call_id = parsed["methodCalls"][0][2]
                    .as_str()
                    .unwrap_or("c0")
                    .to_owned();
                let mut err_obj = json!({ "type": error_type });
                if let Some(desc) = description {
                    err_obj["description"] = json!(desc);
                }
                let response_body = serde_json::to_vec(&json!({
                    "sessionState": "1",
                    "methodResponses": [
                        ["error", err_obj, call_id]
                    ]
                }))
                .unwrap();
                Ok(HttpResponse {
                    status: 200,
                    content_type: Some("application/json".to_owned()),
                    body: response_body,
                    final_url: request.url.to_owned(),
                })
            }
        }
    }
}

fn stub_client(transport: StubTransport) -> Client {
    Client::builder()
        .transport(transport)
        .connect("https://jmap.example.test", Credentials::none())
        .expect("stub session should connect")
}

#[test]
fn cancelled_method_call_logs_at_debug_not_warn() {
    let server = MockServer::builder().start();
    let cancel = CancelFlag::new();
    let client = Client::builder()
        .cancel_flag(cancel.clone())
        .connect(server.origin(), Credentials::none())
        .expect("mock server should connect");

    cancel.cancel();

    let (result, events) = capture_events(|| client.address_books(&server.account_id()));
    assert!(
        matches!(result, Err(Error::Cancelled)),
        "expected Error::Cancelled, got {result:?}"
    );
    assert_no_warn_or_error(&events, "cancelled AddressBook/get");
    assert_has_event_at(
        &events,
        Level::DEBUG,
        "AddressBook/get",
        "operation cancelled",
    );
}

#[test]
fn account_not_supported_by_method_logs_at_debug_not_warn() {
    let shared_id = Id::new("shared-1");

    let client = stub_client(StubTransport::method_error(
        method::ACCOUNT_NOT_SUPPORTED_BY_METHOD,
        Some("Account does not support AddressBook/get"),
    ));
    let (book_result, book_events) = capture_events(|| client.address_books(&shared_id));
    assert!(
        matches!(
            &book_result,
            Err(Error::Method(err)) if err.error_type == method::ACCOUNT_NOT_SUPPORTED_BY_METHOD
        ),
        "expected accountNotSupportedByMethod, got {book_result:?}"
    );
    assert_no_warn_or_error(&book_events, "shared account AddressBook/get");
    assert_has_event_at(
        &book_events,
        Level::DEBUG,
        "AddressBook/get",
        method::ACCOUNT_NOT_SUPPORTED_BY_METHOD,
    );

    let client = stub_client(StubTransport::method_error(
        method::ACCOUNT_NOT_SUPPORTED_BY_METHOD,
        Some("Account does not support Calendar/get"),
    ));
    let (cal_result, cal_events) = capture_events(|| client.calendars(&shared_id));
    assert!(
        matches!(
            &cal_result,
            Err(Error::Method(err)) if err.error_type == method::ACCOUNT_NOT_SUPPORTED_BY_METHOD
        ),
        "expected accountNotSupportedByMethod, got {cal_result:?}"
    );
    assert_no_warn_or_error(&cal_events, "shared account Calendar/get");
    assert_has_event_at(
        &cal_events,
        Level::DEBUG,
        "Calendar/get",
        method::ACCOUNT_NOT_SUPPORTED_BY_METHOD,
    );
}

#[test]
fn other_caller_handled_method_errors_log_at_debug_not_warn() {
    let account_id = Id::new("acc-1");
    let cases = [
        (
            method::CANNOT_CALCULATE_CHANGES,
            Some("State is too old"),
            "Mailbox/changes",
        ),
        (
            method::INVALID_ARGUMENTS,
            Some("Unrecognized state token"),
            "Mailbox/changes",
        ),
        (
            method::STATE_MISMATCH,
            Some("ifInState mismatch"),
            "Email/set",
        ),
        (
            method::FROM_STATE_MISMATCH,
            Some("ifFromInState mismatch"),
            "Email/copy",
        ),
        (
            method::ACCOUNT_NOT_FOUND,
            Some("Shared account revoked"),
            "Mailbox/get",
        ),
        (
            method::FROM_ACCOUNT_NOT_SUPPORTED_BY_METHOD,
            Some("Source account cannot copy"),
            "Blob/copy",
        ),
    ];

    for (error_type, description, method_name) in cases {
        let client = stub_client(StubTransport::method_error(error_type, description));
        let (result, events) = capture_events(|| {
            client.single_call(
                &[CAPABILITY_CORE],
                method_name,
                &json!({ "accountId": account_id }),
            )
        });
        assert!(
            matches!(&result, Err(Error::Method(err)) if err.error_type == error_type),
            "{method_name}: expected {error_type}, got {result:?}"
        );
        assert_no_warn_or_error(&events, &format!("{method_name} {error_type}"));
        assert_has_event_at(&events, Level::DEBUG, method_name, error_type);
    }
}

#[test]
fn stalwart_unrecognized_changes_state_logs_at_debug_not_warn() {
    let server = MockServer::builder()
        .stalwart_shaped_unrecognized_changes_state()
        .start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();

    let (result, events) =
        capture_events(|| client.changes(&server.account_id(), "Mailbox", &State::new("stale")));
    assert!(
        result.as_ref().is_err_and(Error::needs_full_resync),
        "expected needs_full_resync error, got {result:?}"
    );
    assert_no_warn_or_error(&events, "stalwart invalidArguments state");
    assert_has_event_at(
        &events,
        Level::DEBUG,
        "Mailbox/changes",
        method::INVALID_ARGUMENTS,
    );
}

#[test]
fn method_specific_handled_errors_log_at_debug_not_warn() {
    let account_id = Id::new("acc-1");

    // ParticipantIdentity/get unknownMethod is handled inside Client::participant_identities.
    let client = stub_client(StubTransport::method_error(
        method::UNKNOWN_METHOD,
        Some("ParticipantIdentity/get not implemented"),
    ));
    let (identities, events) = capture_events(|| client.participant_identities(&account_id));
    assert!(
        identities.as_ref().is_ok_and(Vec::is_empty),
        "expected empty participant identities on unknownMethod, got {identities:?}"
    );
    assert_no_warn_or_error(&events, "ParticipantIdentity/get unknownMethod");
    assert_has_event_at(
        &events,
        Level::DEBUG,
        "ParticipantIdentity/get",
        method::UNKNOWN_METHOD,
    );

    // Principal/getAvailability notFound means no free-busy data for that principal.
    let client = stub_client(StubTransport::method_error(
        "notFound",
        Some("Principal availability not shared"),
    ));
    let (availability, events) = capture_events(|| {
        client.get_availability(
            &account_id,
            &Id::new("p-bob"),
            "2026-12-02T00:00:00Z",
            "2026-12-03T00:00:00Z",
            false,
        )
    });
    assert!(
        matches!(&availability, Err(Error::Method(err)) if err.error_type == "notFound"),
        "expected notFound method error, got {availability:?}"
    );
    assert_no_warn_or_error(&events, "Principal/getAvailability notFound");
    assert_has_event_at(
        &events,
        Level::DEBUG,
        "Principal/getAvailability",
        "notFound",
    );

    // Principal/query forbidden (directory queries disabled) is handled by callers.
    let server = MockServer::builder().disable_principal_query().start();
    let mock_client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let (query_result, events) = capture_events(|| {
        mock_client.principal_query(
            &server.account_id(),
            PrincipalQueryFilter::default().text("bob"),
        )
    });
    assert!(
        matches!(&query_result, Err(Error::Method(err)) if err.error_type == method::FORBIDDEN),
        "expected forbidden from disabled Principal/query, got {query_result:?}"
    );
    assert_no_warn_or_error(&events, "Principal/query forbidden");
    assert_has_event_at(&events, Level::DEBUG, "Principal/query", method::FORBIDDEN);

    // Principal/query unknownMethod is also handled by callers.
    let client = stub_client(StubTransport::method_error(
        method::UNKNOWN_METHOD,
        Some("Principal/query unsupported"),
    ));
    let (query_result, events) = capture_events(|| {
        client.principal_query(&account_id, PrincipalQueryFilter::default().text("bob"))
    });
    assert!(
        matches!(&query_result, Err(Error::Method(err)) if err.error_type == method::UNKNOWN_METHOD),
        "expected unknownMethod from Principal/query, got {query_result:?}"
    );
    assert_no_warn_or_error(&events, "Principal/query unknownMethod");
    assert_has_event_at(
        &events,
        Level::DEBUG,
        "Principal/query",
        method::UNKNOWN_METHOD,
    );
}

#[test]
fn transfer_blob_copy_refusal_fallback_logs_at_debug_not_warn() {
    let server = MockServer::builder()
        .refuse_blob_copy(method::FORBIDDEN)
        .start();
    let dest_account = Id::new("dest-acc");
    let source_account = server.account_id();
    let (email_id, source_inbox, dest_inbox) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let acc = state.account_mut(&source_account).unwrap();
        let inbox = acc.seed_mailbox("Inbox", Some("inbox"));
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Hi\r\n\r\nHello\r\n";
        let id = acc.seed_email(
            EmailSeed::new(
                inbox.clone(),
                ("Alice", "alice@example.com"),
                "Hi",
                "Hello",
                "2026-12-02T09:00:00Z",
            )
            .raw_source(raw.to_vec()),
        );

        let dest = state.add_account(dest_account.clone(), "dest@example.com");
        dest.is_personal = false;
        let dest_inbox = dest.seed_mailbox("Inbox", Some("inbox"));
        (id, inbox, dest_inbox)
    };

    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let (result, events) = capture_events(|| {
        client.transfer_email_between_accounts(&CrossAccountEmailTransfer {
            from_account_id: source_account,
            to_account_id: dest_account,
            email_id,
            from_mailbox_id: Some(source_inbox),
            to_mailbox_id: dest_inbox,
            keywords: None,
            received_at: None,
            delete_original: false,
        })
    });
    assert!(
        result.is_ok(),
        "transfer should succeed via download/upload fallback, got {result:?}"
    );
    assert_no_warn_or_error(&events, "Blob/copy refusal with fallback");
    assert_has_event_at(&events, Level::DEBUG, "Blob/copy", method::FORBIDDEN);
}

#[test]
fn unhandled_method_and_transport_errors_keep_warn() {
    let account_id = Id::new("acc-1");

    // General unknownMethod keeps WARN.
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let (result, events) =
        capture_events(|| client.single_call(&[CAPABILITY_CORE], "Nonexistent/thing", &json!({})));
    assert!(matches!(
        &result,
        Err(Error::Method(err)) if err.error_type == method::UNKNOWN_METHOD
    ));
    assert_has_event_at(
        &events,
        Level::WARN,
        "Nonexistent/thing",
        method::UNKNOWN_METHOD,
    );

    // serverFail keeps WARN.
    let failing_client = stub_client(StubTransport::method_error(
        method::SERVER_FAIL,
        Some("Backend unavailable"),
    ));
    let (result, events) = capture_events(|| failing_client.address_books(&account_id));
    assert!(matches!(
        &result,
        Err(Error::Method(err)) if err.error_type == method::SERVER_FAIL
    ));
    assert_has_event_at(&events, Level::WARN, "AddressBook/get", method::SERVER_FAIL);

    // General invalidArguments (unrelated to changes state) keeps WARN.
    let client = stub_client(StubTransport::method_error(
        method::INVALID_ARGUMENTS,
        Some("Missing required parameter foo"),
    ));
    let (result, events) = capture_events(|| {
        client.single_call(
            &[CAPABILITY_CORE],
            "Mailbox/get",
            &json!({ "accountId": account_id }),
        )
    });
    assert!(matches!(
        &result,
        Err(Error::Method(err)) if err.error_type == method::INVALID_ARGUMENTS
    ));
    assert_has_event_at(
        &events,
        Level::WARN,
        "Mailbox/get",
        method::INVALID_ARGUMENTS,
    );

    // General forbidden keeps WARN.
    let client = stub_client(StubTransport::method_error(
        method::FORBIDDEN,
        Some("Access denied"),
    ));
    let (result, events) = capture_events(|| {
        client.single_call(
            &[CAPABILITY_CORE],
            "Mailbox/get",
            &json!({ "accountId": account_id }),
        )
    });
    assert!(matches!(
        &result,
        Err(Error::Method(err)) if err.error_type == method::FORBIDDEN
    ));
    assert_has_event_at(&events, Level::WARN, "Mailbox/get", method::FORBIDDEN);

    // Transport failure keeps WARN.
    let client = stub_client(StubTransport::transport_failure("connection reset"));
    let (result, events) = capture_events(|| client.echo(json!({})));
    assert!(matches!(&result, Err(Error::Transport(_))));
    assert_has_event_at(&events, Level::WARN, "Core/echo", "connection reset");
}
