// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An event create that landed on the server must not report an error when only
//! the read after it fails, and a create that did not land must still fail.

use std::sync::{Arc, Mutex};

use jmap_cal_sync::{CalSync, SyncError};
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

const NEW_EVENT: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:20260808T101500Z-4711-1000-1-0@localhost\r\n\
SUMMARY:Planning\r\n\
DTSTART;TZID=Europe/Berlin:20260115T130000\r\n\
DURATION:PT90M\r\n\
BEGIN:VALARM\r\n\
UID:reminder-1\r\n\
ACTION:DISPLAY\r\n\
DESCRIPTION:Bring the plan\r\n\
TRIGGER:-PT15M\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

const UIDLESS_EVENT: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
SUMMARY:No UID Yet\r\n\
DTSTART:20260115T130000Z\r\n\
DURATION:PT30M\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

const EVENT_WITH_ATTACHMENT: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:20260808T101500Z-attach@localhost\r\n\
SUMMARY:Agenda\r\n\
DTSTART:20260115T130000Z\r\n\
DURATION:PT30M\r\n\
ATTACH;ENCODING=BASE64;VALUE=BINARY;FILENAME=notes.txt;FMTTYPE=text/plain:SGVsbG8gd29ybGQ=\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

#[derive(Default)]
struct FaultState {
    fail_get_status: Option<u16>,
    fail_set_status: Option<u16>,
    fail_downloads: bool,
    spoil_compound_get: bool,
    refuse_set: Option<&'static str>,
    omit_created_id: bool,
}

#[derive(Clone, Default)]
struct FaultHandle(Arc<Mutex<FaultState>>);

impl FaultHandle {
    fn set(&self, f: impl FnOnce(&mut FaultState)) {
        f(&mut self.0.lock().unwrap());
    }
}

struct FaultTransport {
    inner: UreqTransport,
    state: Arc<Mutex<FaultState>>,
}

impl Transport for FaultTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        {
            let state = self.state.lock().unwrap();
            if state.fail_downloads && request.url.contains("/download/") {
                return Ok(HttpResponse {
                    status: 503,
                    content_type: Some("text/plain".to_owned()),
                    body: b"download unavailable".to_vec(),
                    final_url: request.url.to_owned(),
                });
            }
        }

        let first_call = (request.method == HttpMethod::Post)
            .then_some(request.body)
            .flatten()
            .and_then(|body| serde_json::from_slice::<Value>(body).ok());

        if let Some(body) = &first_call {
            let call = &body["methodCalls"][0];
            let method = call[0].as_str().unwrap_or("");
            let state = self.state.lock().unwrap();
            if method == "CalendarEvent/get"
                && let Some(status) = state.fail_get_status
            {
                return Ok(HttpResponse {
                    status,
                    content_type: Some("text/plain".to_owned()),
                    body: b"service unavailable".to_vec(),
                    final_url: request.url.to_owned(),
                });
            }
            if method == "CalendarEvent/set" {
                if let Some(status) = state.fail_set_status {
                    return Ok(HttpResponse {
                        status,
                        content_type: Some("text/plain".to_owned()),
                        body: b"service unavailable".to_vec(),
                        final_url: request.url.to_owned(),
                    });
                }
                if let Some(error_type) = state.refuse_set {
                    let answer = json!({
                        "methodResponses": [["CalendarEvent/set", {
                            "accountId": call[1]["accountId"],
                            "newState": "1",
                            "notCreated": {
                                "new": { "type": error_type, "description": "refused" }
                            }
                        }, call[2]]],
                        "sessionState": "1",
                    });
                    return Ok(HttpResponse {
                        status: 200,
                        content_type: Some("application/json".to_owned()),
                        body: serde_json::to_vec(&answer).unwrap(),
                        final_url: request.url.to_owned(),
                    });
                }
            }
        }

        let mut response = self.inner.execute(request)?;

        let (spoil_compound_get, omit_created_id) = {
            let state = self.state.lock().unwrap();
            (state.spoil_compound_get, state.omit_created_id)
        };
        if (spoil_compound_get || omit_created_id)
            && let Ok(mut parsed) = serde_json::from_slice::<Value>(&response.body)
        {
            if let Some(responses) = parsed["methodResponses"].as_array_mut() {
                for call in responses.iter_mut() {
                    if spoil_compound_get && call[0] == "CalendarEvent/get" {
                        let call_id = call[2].clone();
                        *call = json!(["error", { "type": "serverFail" }, call_id]);
                    }
                    if omit_created_id
                        && call[0] == "CalendarEvent/set"
                        && let Some(created) = call[1]["created"]["new"].as_object_mut()
                    {
                        created.remove("id");
                    }
                }
            }
            response.body = serde_json::to_vec(&parsed).unwrap();
        }
        Ok(response)
    }
}

struct Fixture {
    server: MockServer,
    observer: Client,
    sync: CalSync,
    transport: FaultHandle,
}

impl Fixture {
    fn start(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let calendar_id = server.with_account_mut(account_id.clone(), |account| {
            account.seed_calendar("Personal", true)
        });
        let transport = FaultHandle::default();
        let client = Client::builder()
            .transport(FaultTransport {
                inner: UreqTransport::default(),
                state: Arc::clone(&transport.0),
            })
            .connect(server.origin(), Credentials::none())
            .unwrap();
        let observer = Client::connect(server.origin(), Credentials::none()).unwrap();
        Self {
            sync: CalSync::new(client, account_id, calendar_id),
            server,
            observer,
            transport,
        }
    }

    fn events(&self) -> Vec<CalendarEvent> {
        self.observer.events(&self.server.account_id()).unwrap()
    }
}

#[test]
fn a_failed_read_after_an_event_create_still_succeeds_and_returns_the_server_id() {
    let fixture = Fixture::start(
        MockServer::builder()
            .terse_calendar_event_create()
            .calls_in_request(1),
    );
    fixture.transport.set(|s| s.fail_get_status = Some(503));

    let saved = fixture
        .sync
        .save_component(NEW_EVENT, None)
        .expect("a landed event create must not fail when only the read after it fails");

    let events = fixture.events();
    assert_eq!(events.len(), 1, "server must hold exactly one event");
    assert_eq!(saved.uid, events[0].id.as_ref().unwrap().as_str());
    assert!(
        saved.icalendar.contains("SUMMARY:Planning"),
        "{}",
        saved.icalendar
    );
    assert!(
        saved.icalendar.contains("DESCRIPTION:Bring the plan"),
        "{}",
        saved.icalendar
    );

    // Once reads recover, editing the returned event updates that same event.
    fixture.transport.set(|s| s.fail_get_status = None);
    let edited = saved
        .icalendar
        .replace("SUMMARY:Planning", "SUMMARY:Review");
    let updated = fixture
        .sync
        .save_component(&edited, Some(&saved.uid))
        .expect("edit after recovered read");
    assert_eq!(updated.uid, saved.uid);
    assert!(updated.icalendar.contains("SUMMARY:Review"));
    assert_eq!(fixture.events().len(), 1);
}

#[test]
fn a_failed_read_after_a_compound_event_create_still_succeeds() {
    let fixture = Fixture::start(MockServer::builder().terse_calendar_event_create());
    fixture.transport.set(|s| {
        s.spoil_compound_get = true;
        s.fail_get_status = Some(503);
    });

    let saved = fixture
        .sync
        .save_component(NEW_EVENT, None)
        .expect("a landed compound event create must not fail when both reads fail");

    let events = fixture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(saved.uid, events[0].id.as_ref().unwrap().as_str());
    assert!(
        saved.icalendar.contains("SUMMARY:Planning"),
        "{}",
        saved.icalendar
    );
}

#[test]
fn a_failed_read_after_a_uidless_event_create_still_succeeds_without_duplicating() {
    let fixture = Fixture::start(MockServer::builder().terse_calendar_event_create());
    fixture.transport.set(|s| s.fail_get_status = Some(503));

    let saved = fixture
        .sync
        .save_component(UIDLESS_EVENT, None)
        .expect("a landed uidless event create must not fail when its read fails");

    let events = fixture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(saved.uid, events[0].id.as_ref().unwrap().as_str());
    assert!(
        saved.icalendar.contains("SUMMARY:No UID Yet"),
        "{}",
        saved.icalendar
    );
}

#[test]
fn a_failed_read_after_an_event_create_with_attachment_keeps_the_attachment() {
    let fixture = Fixture::start(
        MockServer::builder()
            .terse_calendar_event_create()
            .calls_in_request(1),
    );
    fixture.transport.set(|s| {
        s.fail_get_status = Some(503);
        s.fail_downloads = true;
    });

    let saved = fixture
        .sync
        .save_component(EVENT_WITH_ATTACHMENT, None)
        .expect("a landed event create with attachment must survive a failed read");

    let events = fixture.events();
    assert_eq!(events.len(), 1);
    assert_eq!(saved.uid, events[0].id.as_ref().unwrap().as_str());
    let unfolded = saved.icalendar.replace("\r\n ", "").replace("\n ", "");
    assert!(
        unfolded.contains("ATTACH") && unfolded.contains("SGVsbG8gd29ybGQ="),
        "fallback event must keep the uploaded attachment: {unfolded}"
    );
    assert!(
        unfolded.contains("notes.txt"),
        "fallback event must keep the attachment filename: {unfolded}"
    );
}

#[test]
fn an_event_create_that_did_not_land_still_reports_an_error() {
    // 1. Server unreachable (HTTP 503 on CalendarEvent/set).
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.fail_set_status = Some(503));
    let err = fixture.sync.save_component(NEW_EVENT, None);
    assert!(err.is_err(), "HTTP 503 on create must fail: {err:?}");
    assert!(fixture.events().is_empty());

    // 2. Server refuses the create with notCreated.
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.refuse_set = Some("forbidden"));
    let err = fixture.sync.save_component(NEW_EVENT, None);
    assert!(err.is_err(), "notCreated must fail: {err:?}");
    assert!(fixture.events().is_empty());

    // 3. Protocol error: created entry omits the server id.
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.omit_created_id = true);
    let err = fixture.sync.save_component(NEW_EVENT, None);
    assert!(
        matches!(err, Err(SyncError::Client(jmap_client::Error::Protocol(_)))),
        "created without id must fail as protocol error: {err:?}"
    );
}
