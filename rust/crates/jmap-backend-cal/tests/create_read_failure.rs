// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Online event creates through `ECalMetaBackend` when the read after create
//! fails, or when a concurrent refresh races with a failing load.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::live::LiveCalBackend;
use eds_sys::{
    ECalBackendSync, e_cal_backend_sync_create_objects, e_util_free_nullable_object_slist,
};
use glib_sys::{
    GError, GSList, g_error_free, g_free, g_slist_free, g_slist_free_full, g_slist_prepend,
};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_cal_sync::CalSync;
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer, MockServerBuilder};
use jmap_proto::calendars::CalendarEvent;
use serde_json::Value;

const WAIT: Duration = Duration::from_secs(10);
const LUNCH: &str = "BEGIN:VEVENT\r\n\
UID:local-create-read-1\r\n\
DTSTAMP:20261101T080000Z\r\n\
DTSTART:20261228T100000Z\r\n\
DTEND:20261228T110000Z\r\n\
SUMMARY:Lunch\r\n\
END:VEVENT\r\n";

#[derive(Default)]
struct FaultState {
    fail_get_status: Option<u16>,
    fail_set_status: Option<u16>,
    drop_next_create_response: bool,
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
        let first_call = (request.method == HttpMethod::Post)
            .then_some(request.body)
            .flatten()
            .and_then(|body| serde_json::from_slice::<Value>(body).ok());

        if let Some(body) = &first_call {
            let method = body["methodCalls"][0][0].as_str().unwrap_or("");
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
            if method == "CalendarEvent/set"
                && let Some(status) = state.fail_set_status
            {
                return Ok(HttpResponse {
                    status,
                    content_type: Some("text/plain".to_owned()),
                    body: b"service unavailable".to_vec(),
                    final_url: request.url.to_owned(),
                });
            }
        }

        let is_create = first_call.is_some_and(|body| {
            body["methodCalls"][0][0] == "CalendarEvent/set"
                && body["methodCalls"][0][1]["create"].is_object()
        });
        let response = self.inner.execute(request)?;
        let mut state = self.state.lock().unwrap();
        if is_create && std::mem::take(&mut state.drop_next_create_response) {
            return Err(TransportError::Failed("reset after the create".to_owned()));
        }
        Ok(response)
    }
}

struct Fixture {
    server: MockServer,
    observer: Client,
    backend: LiveCalBackend,
    transport: FaultHandle,
}

impl Fixture {
    fn start(builder: MockServerBuilder) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let calendar = server.with_account_mut(account_id.clone(), |account| {
            account.seed_calendar("Personal", true)
        });
        let backend = LiveCalBackend::new(&server, &calendar);
        backend.refresh();
        let transport = FaultHandle::default();
        let client = Client::builder()
            .transport(FaultTransport {
                inner: UreqTransport::default(),
                state: Arc::clone(&transport.0),
            })
            .connect(server.origin(), Credentials::none())
            .expect("connected");
        let sync = CalSync::new(client, account_id, calendar);
        // SAFETY: a live instance of `JmapCalBackend`.
        unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
        let observer = Client::connect(server.origin(), Credentials::none()).unwrap();
        Self {
            server,
            observer,
            backend,
            transport,
        }
    }

    fn create(&self, ical: &str) -> Result<(), String> {
        let ical = CString::new(ical).unwrap();
        let backend = self.backend.raw.cast::<ECalBackendSync>();
        let mut uids: *mut GSList = ptr::null_mut();
        let mut components: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend, a list of one live string and writable out-parameters.
        unsafe {
            let objects = g_slist_prepend(ptr::null_mut(), ical.as_ptr().cast_mut().cast());
            e_cal_backend_sync_create_objects(
                backend,
                ptr::null_mut(),
                ptr::null_mut(),
                objects,
                0,
                &mut uids,
                &mut components,
                &mut error,
            );
            g_slist_free_full(uids, Some(g_free));
            e_util_free_nullable_object_slist(components);
            g_slist_free(objects);
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                return Err(message);
            }
        }
        Ok(())
    }

    fn events(&self) -> Vec<CalendarEvent> {
        self.observer.events(&self.server.account_id()).unwrap()
    }
}

#[test]
fn an_online_event_create_succeeds_when_the_read_after_it_fails() {
    let fixture = Fixture::start(
        MockServer::builder()
            .terse_calendar_event_create()
            .calls_in_request(1),
    );
    fixture.transport.set(|s| s.fail_get_status = Some(503));

    fixture
        .create(LUNCH)
        .expect("a landed online event create must succeed even when CalendarEvent/get fails");

    let events = fixture.events();
    assert_eq!(events.len(), 1);
    let cached = fixture.backend.cached_components();
    assert_eq!(cached.len(), 1);
    let (key, ical) = cached.into_iter().next().unwrap();
    assert_eq!(key.trim(), events[0].id.as_ref().unwrap().as_str());
    assert!(ical.contains("SUMMARY:Lunch"), "{ical}");
}

#[test]
fn an_online_event_create_survives_a_failed_load_after_a_concurrent_refresh() {
    let fixture = Fixture::start(MockServer::builder());
    let set = fixture
        .server
        .hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);

    let result = thread::scope(|scope| {
        let save = scope.spawn(|| fixture.create(LUNCH));
        set.wait_until_held(WAIT);
        fixture.backend.refresh();
        fixture.transport.set(|s| s.fail_get_status = Some(503));
        set.release();
        save.join().expect("save thread")
    });

    result.expect("a landed online event create must survive a failed post-refresh load");
    let events = fixture.events();
    assert_eq!(events.len(), 1);
    let cached = fixture.backend.cached_components();
    assert_eq!(cached.len(), 1);
    let (key, ical) = cached.into_iter().next().unwrap();
    assert_eq!(key.trim(), events[0].id.as_ref().unwrap().as_str());
    assert!(ical.contains("SUMMARY:Lunch"), "{ical}");
}

/// The event editor keeps the `UID` of a new event, so the second click finds the first event.
#[test]
fn a_second_online_save_after_a_lost_create_answer_makes_no_second_event() {
    let fixture = Fixture::start(MockServer::builder());
    fixture
        .transport
        .set(|s| s.drop_next_create_response = true);
    assert!(fixture.create(LUNCH).is_err());
    assert_eq!(fixture.events().len(), 1);

    let second = fixture.create(LUNCH);

    assert_eq!(fixture.events().len(), 1, "{second:?}");
    assert!(second.is_ok(), "{second:?}");
}

#[test]
fn an_unreachable_online_event_create_still_fails() {
    let fixture = Fixture::start(MockServer::builder());
    fixture.transport.set(|s| s.fail_set_status = Some(503));

    let err = fixture.create(LUNCH);
    assert!(err.is_err(), "unlanded event create must fail: {err:?}");
    assert!(fixture.events().is_empty());
    assert!(fixture.backend.cached_components().is_empty());
}
