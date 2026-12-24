// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A received message can change only the event that its `UID` names.
//!
//! Runs on a real `ECalMetaBackend` with a SQLite `ECalCache` and the mock JMAP server.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, E_CAL_OPERATION_FLAG_NONE, ECalBackendSync,
    ECalBackendSyncClass, e_cal_client_error_quark,
};
use glib_sys::{GError, g_error_free};
use gobject_sys::g_type_class_peek;
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::json;

mod common;
use common::live::{LiveCalBackend, assert_no_gerror};

const TEAM: &str = "team@example.com";

/// A server with one weekly event for each uid. One occurrence of each is moved.
fn series(uids: &[&str]) -> (MockServer, LiveCalBackend) {
    let server = MockServer::builder().start();
    let calendar: Id = server.with_account_mut(server.account_id(), |account| {
        let calendar = account.seed_calendar("Work", true);
        for uid in uids {
            let mut event =
                CalendarEvent::simple(calendar.clone(), "Meeting", "2026-11-02T09:00:00", "PT1H")
                    .with_recurrence_rule(RecurrenceRule::new("weekly"));
            event.uid = Some((*uid).to_owned());
            // The backend refuses to delete an event that the user organises.
            event.is_origin = Some(false);
            event.organizer_calendar_address = Some("mailto:vera@example.com".to_owned());
            event.recurrence_overrides = Some(BTreeMap::from([(
                "2026-11-09T09:00:00".to_owned(),
                json!({ "start": "2026-11-09T14:00:00" }),
            )]));
            account.seed_calendar_event(event);
        }
        calendar
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();
    assert_eq!(backend.cached_components().len(), 2 * uids.len());
    (server, backend)
}

fn vfuncs() -> &'static ECalBackendSyncClass {
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: a static type keeps its class, and a live instance referenced it.
    let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
    &class.parent_class.parent_class
}

fn event(uid: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261110T130000Z\r\n\
         SUMMARY:Lunch\r\nEND:VEVENT\r\n"
    )
}

/// An event as Evolution exports it: `id` is its JMAP id.
fn exported(id: &str, uid: &str) -> String {
    event(id).replace("SUMMARY", &format!("X-JMAP-UID:{uid}\r\nSUMMARY"))
}

fn message(method: &str, events: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nMETHOD:{method}\r\n{events}\
         END:VCALENDAR\r\n"
    )
}

fn receive(backend: &LiveCalBackend, text: &str) -> *mut GError {
    let text = CString::new(text).unwrap();
    let mut error = ptr::null_mut();
    // SAFETY: the backend is live, the text is valid and `error` is writable.
    unsafe {
        vfuncs().receive_objects_sync.unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            text.as_ptr(),
            E_CAL_OPERATION_FLAG_NONE,
            &mut error,
        );
    }
    error
}

#[track_caller]
fn assert_not_found(error: *mut GError) {
    assert!(!error.is_null(), "expected an error");
    // SAFETY: `error` is an owned `GError`, freed once.
    unsafe {
        let seen = ((*error).domain, (*error).code);
        g_error_free(error);
        assert_eq!(
            seen,
            (
                e_cal_client_error_quark(),
                E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND as i32
            )
        );
    }
}

fn on_server(server: &MockServer) -> Vec<String> {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    let mut uids: Vec<_> = account
        .calendar_events
        .iter()
        .filter_map(|(_, event)| event.uid.clone())
        .collect();
    uids.sort();
    uids
}

/// The cache holds each event under its JMAP id. The mock server starts with this one.
const JMAP_ID: &str = "CE1";

#[test]
fn a_cancellation_does_not_delete_the_event_with_that_jmap_id() {
    let (server, backend) = series(&[TEAM]);
    let before = backend.cached_components();
    assert!(
        before.keys().all(|id| id.starts_with(JMAP_ID)),
        "{before:?}"
    );

    assert_not_found(receive(&backend, &message("CANCEL", &event(JMAP_ID))));

    assert_eq!(on_server(&server), [TEAM]);
    assert_eq!(backend.cached_components(), before);
}

#[test]
fn an_event_whose_uid_is_the_jmap_id_of_another_becomes_a_new_event() {
    // The parent also accepts an event with no VCALENDAR around it.
    for text in [message("REQUEST", &event(JMAP_ID)), event(JMAP_ID)] {
        let (server, backend) = series(&[TEAM]);
        let before = backend.cached_components();

        assert_no_gerror(receive(&backend, &text), "receive_objects");

        assert_eq!(on_server(&server), [JMAP_ID, TEAM]);
        let after = backend.cached_components();
        assert!(before.iter().all(|(id, text)| after.get(id) == Some(text)));
    }
}

#[test]
fn an_import_does_not_change_an_event_that_it_just_created() {
    let (server, backend) = series(&[]);

    // The first event gets the id that the second one has as its `UID`.
    let events = exported("CE9", "a@example.com") + &exported(JMAP_ID, "b@example.com");
    let error = receive(&backend, &message("PUBLISH", &events));
    assert_no_gerror(error, "receive_objects PUBLISH");

    assert_eq!(on_server(&server), ["a@example.com", "b@example.com"]);
}

#[test]
fn an_invitation_cannot_name_a_different_event_in_x_jmap_uid() {
    let request = |text: &str| message("REQUEST", text);
    let named = exported("new@example.com", TEAM);
    for text in [
        request(&named),
        request(&named.replace("X-JMAP-UID", "X-Jmap-Uid")),
        request(&named.replace("SUMMARY", "X-JMAP-UID:team\r\nSUMMARY")),
        request(&named.replace("UID:new@example.com\r\n", "")),
        request(&named) + "FOO:1\r\n",
        message(
            "PUBLISH",
            &named.replace("SUMMARY", "METHOD:REQUEST\r\nSUMMARY"),
        ),
    ] {
        let (server, backend) = series(&[TEAM]);
        let before = backend.cached_components();

        assert_no_gerror(receive(&backend, &text), &text);

        let uids = on_server(&server);
        assert_eq!(uids.len(), 2, "{text}{uids:?}");
        let after = backend.cached_components();
        assert!(before.iter().all(|(id, text)| after.get(id) == Some(text)));
    }
}

#[test]
fn a_received_uid_keeps_its_special_characters() {
    let (server, backend) = series(&[]);

    let uid = |name| format!(r"{name}\,a\;b\\c:d");
    for (method, events) in [
        ("REQUEST", event(&uid("one"))),
        ("REQUEST", exported(&uid("two"), &uid("other"))),
        ("PUBLISH", event(&uid("three"))),
        ("PUBLISH", exported("CE9", &uid("four"))),
    ] {
        assert_no_gerror(receive(&backend, &message(method, &events)), method);
    }

    let expected = ["four", "one", "three", "two"].map(|name| format!(r"{name},a;b\c:d"));
    assert_eq!(on_server(&server), expected);
}

#[test]
fn an_invitation_with_the_uid_of_an_event_still_updates_it() {
    let (server, backend) = series(&[TEAM]);

    let error = receive(&backend, &message("REQUEST", &event(TEAM)));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), [TEAM]);
}

#[test]
fn an_exported_event_can_still_be_imported() {
    let (server, backend) = series(&[TEAM]);

    let error = receive(&backend, &message("PUBLISH", &exported(JMAP_ID, TEAM)));
    assert_no_gerror(error, "receive_objects PUBLISH");

    assert_eq!(on_server(&server), [TEAM]);
}

#[test]
fn a_message_with_the_event_of_the_cache_still_reaches_that_event() {
    // Evolution sends this for an answer from the calendar view.
    let (server, backend) = series(&[TEAM]);
    let cached = exported(JMAP_ID, TEAM);

    let error = receive(&backend, &message("REQUEST", &cached));
    assert_no_gerror(error, "receive_objects REQUEST");
    assert_eq!(on_server(&server), [TEAM]);

    let error = receive(&backend, &message("CANCEL", &cached));
    assert_no_gerror(error, "receive_objects CANCEL");
    assert!(on_server(&server).is_empty());
}

#[test]
fn an_invitation_to_a_new_event_still_creates_it() {
    let (server, backend) = series(&[TEAM]);

    let error = receive(&backend, &message("REQUEST", &event("new@example.com")));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), ["new@example.com", TEAM]);
}
