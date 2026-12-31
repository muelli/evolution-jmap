// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A received message can change only the event that its `UID` names.
//!
//! Runs on a real `ECalMetaBackend` with a SQLite `ECalCache` and the mock JMAP server.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, E_CAL_OBJ_MOD_THIS, E_CAL_OPERATION_FLAG_NONE,
    E_CLIENT_ERROR_PERMISSION_DENIED, E_CLIENT_ERROR_REPOSITORY_OFFLINE,
    E_SOURCE_EXTENSION_AUTHENTICATION, ECalBackendSync, ECalBackendSyncClass, e_backend_get_source,
    e_backend_set_online, e_cal_client_error_quark, e_client_error_quark,
    e_source_authentication_set_port, e_source_get_extension,
};
use glib_sys::{
    GError, GFALSE, g_error_free, g_free, g_slist_free, g_slist_free_full, g_slist_prepend,
};
use gobject_sys::{g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::json;

mod common;
use common::live::{LiveCalBackend, assert_no_gerror};

const TEAM: &str = "team@example.com";

/// A server with one weekly event for each uid. One occurrence of each is moved.
fn series(uids: &[&str]) -> (MockServer, LiveCalBackend) {
    series_by(uids, false)
}

/// As [`series`]; `organised` tells if the user organises the events.
fn series_by(uids: &[&str], organised: bool) -> (MockServer, LiveCalBackend) {
    let server = MockServer::builder().start();
    let calendar: Id = server.with_account_mut(server.account_id(), |account| {
        let calendar = account.seed_calendar("Work", true);
        for uid in uids {
            let mut event =
                CalendarEvent::simple(calendar.clone(), "Meeting", "2026-11-02T09:00:00", "PT1H")
                    .with_recurrence_rule(RecurrenceRule::new("weekly"));
            event.uid = Some((*uid).to_owned());
            // The backend refuses to delete an event that the user organises.
            // The mock server sets `isOrigin` for an event without an organizer.
            event.is_origin = Some(organised);
            if !organised {
                event.organizer_calendar_address = Some("mailto:vera@example.com".to_owned());
            }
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

/// One occurrence of the weekly series `uid`, which starts at `start`.
fn occurrence(uid: &str, recurrence_id: &str, start: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nRECURRENCE-ID:{recurrence_id}\r\nDTSTAMP:20261101T080000Z\r\n\
         DTSTART:{start}\r\nDURATION:PT1H\r\nSUMMARY:Meeting\r\nEND:VEVENT\r\n"
    )
}

/// A new weekly series `uid`.
fn new_series(uid: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261102T090000\r\n\
         DURATION:PT1H\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Meeting\r\nEND:VEVENT\r\n"
    )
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

#[track_caller]
fn assert_client_error(error: *mut GError, code: u32) {
    assert!(!error.is_null(), "expected an error");
    // SAFETY: `error` is an owned `GError`, freed once.
    unsafe {
        let seen = ((*error).domain, (*error).code);
        g_error_free(error);
        assert_eq!(seen, (e_client_error_quark(), code as i32));
    }
}

/// The overrides of the event `uid` on the server.
fn overrides(server: &MockServer, uid: &str) -> BTreeMap<String, serde_json::Value> {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    let (_, event) = account
        .calendar_events
        .iter()
        .find(|(_, event)| event.uid.as_deref() == Some(uid))
        .expect("the event is on the server");
    event.recurrence_overrides.clone().unwrap_or_default()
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

/// Another client puts the one event of the server into a second calendar too.
/// Returns the calendars of the event.
fn in_a_second_calendar(server: &MockServer) -> BTreeMap<Id, bool> {
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let account_id = server.account_id();
    let second = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Team", false)
    });
    let id = Id::from(JMAP_ID);
    let patch = json!({ format!("calendarIds/{second}"): true });
    client.event_update(&account_id, &id, patch).unwrap();
    let events = client.event_get(&account_id, &[id]).unwrap().list;
    let calendars = events[0].calendar_ids.clone().unwrap();
    assert_eq!(calendars.len(), 2);
    calendars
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

#[test]
fn a_cancellation_with_the_uid_of_an_event_deletes_it() {
    let (server, backend) = series(&[TEAM]);

    let error = receive(&backend, &message("CANCEL", &event(TEAM)));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(on_server(&server), [""; 0]);
    assert_eq!(backend.cached_components(), BTreeMap::new());
}

#[test]
fn a_cancellation_deletes_the_event_from_each_calendar() {
    // The organizer cancelled the meeting. A second calendar must not keep it.
    let (server, backend) = series(&[TEAM]);
    in_a_second_calendar(&server);

    let cancel = event(TEAM).replace("SUMMARY", "STATUS:CANCELLED\r\nSUMMARY");
    let error = receive(&backend, &message("CANCEL", &cancel));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(on_server(&server), [""; 0]);
    assert_eq!(backend.cached_components(), BTreeMap::new());
}

#[test]
fn a_guest_who_is_taken_off_the_list_keeps_the_event_in_the_other_calendar() {
    // RFC 5546 3.2.5: a CANCEL without `STATUS` removes the guest. The meeting takes place.
    let (server, backend) = series(&[TEAM]);
    in_a_second_calendar(&server);

    let error = receive(&backend, &message("CANCEL", &event(TEAM)));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(on_server(&server), [TEAM]);
    assert_eq!(backend.cached_components(), BTreeMap::new());
}

#[test]
fn a_cancelled_occurrence_keeps_the_event_in_each_calendar() {
    let (server, backend) = series(&[TEAM]);
    let calendars = in_a_second_calendar(&server);

    let cancel = occurrence(TEAM, "20261116T090000", "20261116T090000");
    let error = receive(&backend, &message("CANCEL", &cancel));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(
        overrides(&server, TEAM)["2026-11-16T09:00:00"],
        json!({ "excluded": true })
    );
    let held = server.with_account_mut(server.account_id(), |account| {
        account
            .calendar_events
            .iter()
            .next()
            .unwrap()
            .1
            .calendar_ids
            .clone()
    });
    assert_eq!(held, Some(calendars));
}

#[test]
fn a_cancellation_of_one_occurrence_removes_only_that_occurrence() {
    let (server, backend) = series(&[TEAM]);

    let cancel = occurrence(TEAM, "20261116T090000", "20261116T090000");
    let error = receive(&backend, &message("CANCEL", &cancel));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(on_server(&server), [TEAM]);
    let overrides = overrides(&server, TEAM);
    assert_eq!(
        overrides["2026-11-16T09:00:00"],
        json!({ "excluded": true })
    );
    assert!(
        overrides.contains_key("2026-11-09T09:00:00"),
        "{overrides:?}"
    );
}

#[test]
fn a_moved_occurrence_with_the_uid_of_an_event_moves_it() {
    let (server, backend) = series(&[TEAM]);

    let moved = occurrence(TEAM, "20261123T090000", "20261123T160000");
    let error = receive(&backend, &message("REQUEST", &moved));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), [TEAM]);
    let overrides = overrides(&server, TEAM);
    assert_eq!(
        overrides["2026-11-23T09:00:00"]["start"],
        json!("2026-11-23T16:00:00")
    );
    assert_eq!(backend.cached_components().len(), 3);
}

#[test]
fn a_cancellation_of_an_event_that_the_user_organises_is_refused_as_such() {
    let (server, backend) = series_by(&[TEAM], true);
    let before = backend.cached_components();

    let error = receive(&backend, &message("CANCEL", &event(TEAM)));
    assert_client_error(error, E_CLIENT_ERROR_PERMISSION_DENIED);

    assert_eq!(on_server(&server), [TEAM]);
    assert_eq!(backend.cached_components(), before);
}

#[test]
fn a_new_series_with_a_moved_occurrence_keeps_the_occurrence() {
    let (server, backend) = series(&[]);

    let events = new_series("new@example.com")
        + &occurrence("new@example.com", "20261109T090000", "20261109T140000");
    let error = receive(&backend, &message("REQUEST", &events));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), ["new@example.com"]);
    let overrides = overrides(&server, "new@example.com");
    assert_eq!(
        overrides["2026-11-09T09:00:00"]["start"],
        json!("2026-11-09T14:00:00")
    );
    assert_eq!(backend.cached_components().len(), 2);
}

#[test]
fn a_failed_connection_fails_the_receive() {
    // EDS gives no reason, so the error does not tell one.
    let server = MockServer::builder().basic_auth("vera", "hunter2").start();
    let backend = LiveCalBackend::without_connection(&server);

    let error = receive(&backend, &message("REQUEST", &event("new@example.com")));
    assert_client_error(error, E_CLIENT_ERROR_REPOSITORY_OFFLINE);
}

#[test]
fn a_cancellation_of_a_series_with_a_moved_date_deletes_the_series() {
    let (server, backend) = series(&[TEAM]);

    let events = new_series(TEAM) + &occurrence(TEAM, "20261109T090000", "20261109T140000");
    let error = receive(&backend, &message("CANCEL", &events));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(on_server(&server), [""; 0]);
    assert_eq!(backend.cached_components(), BTreeMap::new());
}

#[test]
fn a_cancellation_of_a_new_series_with_a_moved_date_changes_nothing() {
    let (server, backend) = series(&[]);

    let events = new_series("new@example.com")
        + &occurrence("new@example.com", "20261109T090000", "20261109T140000");
    assert_not_found(receive(&backend, &message("CANCEL", &events)));

    assert_eq!(on_server(&server), [""; 0]);
    assert_eq!(backend.cached_components(), BTreeMap::new());
}

#[test]
fn a_cancellation_of_one_date_of_an_event_that_the_user_organises_is_refused() {
    let (server, backend) = series_by(&[TEAM], true);
    let before = backend.cached_components();

    let cancel = occurrence(TEAM, "20261116T090000", "20261116T090000");
    let error = receive(&backend, &message("CANCEL", &cancel));
    assert_client_error(error, E_CLIENT_ERROR_PERMISSION_DENIED);

    let overrides = overrides(&server, TEAM);
    assert!(
        !overrides.contains_key("2026-11-16T09:00:00"),
        "{overrides:?}"
    );
    assert_eq!(backend.cached_components(), before);
}

#[test]
fn a_cancellation_with_a_backslash_or_a_line_break_in_its_uid_deletes_the_event() {
    // The uid on the server, and as a message writes it.
    for (uid, written) in [
        ("a\\b@example.com", r"a\\b@example.com"),
        ("a\nb@example.com", r"a\nb@example.com"),
        ("a, b@example.com", r"a\, b@example.com"),
    ] {
        let (server, backend) = series(&[uid]);

        let error = receive(&backend, &message("CANCEL", &event(written)));
        assert_no_gerror(error, written);

        assert_eq!(on_server(&server), [""; 0], "{written}");
        assert_eq!(backend.cached_components(), BTreeMap::new(), "{written}");
    }
}

/// Sets the title of the event `uid` on the server, as another client does.
fn retitle(server: &MockServer, uid: &str, title: &str) {
    server.with_account_mut(server.account_id(), |account| {
        let id = account
            .calendar_events
            .iter()
            .find(|(_, event)| event.uid.as_deref() == Some(uid))
            .map(|(id, _)| id.clone())
            .expect("the event is on the server");
        account.calendar_events.get_mut(&id).unwrap().title = Some(title.to_owned());
    });
}

fn title(server: &MockServer, uid: &str) -> Option<String> {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    account
        .calendar_events
        .iter()
        .find(|(_, event)| event.uid.as_deref() == Some(uid))
        .and_then(|(_, event)| event.title.clone())
}

#[test]
fn a_cancellation_of_one_date_keeps_a_newer_title_on_the_server() {
    let (server, backend) = series(&[TEAM]);
    retitle(&server, TEAM, "Planning");

    let cancel = occurrence(TEAM, "20261116T090000", "20261116T090000");
    let error = receive(&backend, &message("CANCEL", &cancel));
    assert_no_gerror(error, "receive_objects CANCEL");

    assert_eq!(title(&server, TEAM).as_deref(), Some("Planning"));
    let overrides = overrides(&server, TEAM);
    assert_eq!(
        overrides["2026-11-16T09:00:00"],
        json!({ "excluded": true })
    );
}

#[test]
fn an_invitation_with_the_uid_of_an_event_changes_that_event_in_the_cache() {
    let (server, backend) = series(&[TEAM]);

    let update = new_series(TEAM).replace("SUMMARY:Meeting", "SUMMARY:Lunch");
    let error = receive(&backend, &message("REQUEST", &update));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), [TEAM]);
    assert_eq!(title(&server, TEAM).as_deref(), Some("Lunch"));
    let after = backend.cached_components();
    assert_eq!(after.len(), 2, "{after:?}");
    let master = &after[&format!("{JMAP_ID} ")];
    assert!(master.contains("SUMMARY:Lunch"), "{master}");
}

#[test]
fn an_invitation_whose_uid_two_cached_events_have_changes_neither() {
    let (server, backend) = series(&[TEAM, TEAM]);
    let before = backend.cached_components();

    // The server refuses a third event with that uid.
    let error = receive(&backend, &message("REQUEST", &event(TEAM)));
    assert!(!error.is_null(), "expected the refusal of the server");
    // SAFETY: `error` is an owned `GError`, freed once.
    unsafe { g_error_free(error) };

    assert_eq!(backend.cached_components(), before);
    let meeting = Some("Meeting".to_owned());
    assert_eq!(titles_on(&server), [meeting.clone(), meeting]);
}

fn titles_on(server: &MockServer) -> Vec<Option<String>> {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    account
        .calendar_events
        .iter()
        .map(|(_, event)| event.title.clone())
        .collect()
}

#[test]
fn an_invitation_with_the_jmap_id_of_one_event_and_the_uid_of_another_changes_the_other() {
    // The first event gets the id `CE1`, which the second one has as its uid.
    let (server, backend) = series(&[TEAM, JMAP_ID]);

    let error = receive(&backend, &message("REQUEST", &event(JMAP_ID)));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), [JMAP_ID, TEAM]);
    assert_eq!(title(&server, JMAP_ID).as_deref(), Some("Lunch"));
    assert_eq!(title(&server, TEAM).as_deref(), Some("Meeting"));
}

#[test]
fn a_new_series_with_its_moved_date_first_keeps_the_moved_date() {
    let (server, backend) = series(&[]);

    let events = occurrence("new@example.com", "20261109T090000", "20261109T140000")
        + &new_series("new@example.com");
    let error = receive(&backend, &message("REQUEST", &events));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), ["new@example.com"]);
    let overrides = overrides(&server, "new@example.com");
    assert_eq!(
        overrides["2026-11-09T09:00:00"]["start"],
        json!("2026-11-09T14:00:00")
    );
    assert_eq!(backend.cached_components().len(), 2);
}

#[test]
fn a_new_series_in_a_time_zone_keeps_its_moved_date() {
    let (server, backend) = series(&[]);

    let zoned = |text: String| {
        text.replace("DTSTART:", "DTSTART;TZID=Europe/Berlin:")
            .replace("RECURRENCE-ID:", "RECURRENCE-ID;TZID=Europe/Berlin:")
    };
    let events = zoned(new_series("new@example.com"))
        + &zoned(occurrence(
            "new@example.com",
            "20261109T090000",
            "20261109T140000",
        ));
    let error = receive(&backend, &message("REQUEST", &events));
    assert_no_gerror(error, "receive_objects REQUEST");

    assert_eq!(on_server(&server), ["new@example.com"]);
    let overrides = overrides(&server, "new@example.com");
    assert_eq!(
        overrides["2026-11-09T09:00:00"]["start"],
        json!("2026-11-09T14:00:00")
    );
    assert_eq!(backend.cached_components().len(), 2);
}

/// An invitation in the time zone `name`, which it defines with the UTC offset `offset`.
fn invitation(uid: &str, name: &str, offset: &str) -> String {
    let start = format!("DTSTART;TZID=\"{name}\":20261110T130000");
    let event = event(uid).replace("DTSTART:20261110T130000Z", &start);
    let zone = format!(
        "BEGIN:VTIMEZONE\r\nTZID:{name}\r\nBEGIN:STANDARD\r\nDTSTART:16010101T000000\r\n\
         TZOFFSETFROM:{offset}\r\nTZOFFSETTO:{offset}\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n"
    );
    message("REQUEST", &(zone + &event))
}

/// The time zone of the event `uid` on the server.
fn time_zone(server: &MockServer, uid: &str) -> String {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    let mut events = account.calendar_events.iter();
    let (_, event) = events
        .find(|(_, event)| event.uid.as_deref() == Some(uid))
        .expect("the event is on the server");
    assert_eq!(event.start.as_deref(), Some("2026-11-10T13:00:00"));
    event.time_zone.clone().expect("a time zone")
}

#[test]
fn two_invitations_can_define_the_same_time_zone_name_in_different_ways() {
    for name in ["Customized Time Zone", "/example.com/Office", "Office"] {
        let (server, backend) = series(&[]);
        let messages = [
            ("a", "+0300", "Asia/Riyadh"),
            ("b", "-0500", "America/Cancun"),
            ("c", "+0300", "Asia/Riyadh"),
            ("d", "-0500", "America/Cancun"),
            // The organizer selects a different time zone.
            ("a", "-0500", "America/Cancun"),
        ];
        for (uid, offset, expected) in messages {
            let error = receive(&backend, &invitation(uid, name, offset));
            assert_no_gerror(error, "receive_objects REQUEST");
            assert_eq!(time_zone(&server, uid), expected, "{name}, {uid}");
        }
        assert_eq!(on_server(&server), ["a", "b", "c", "d"], "{name}");
    }
}

#[test]
fn a_known_time_zone_name_keeps_its_time_zone() {
    for (name, expected) in [
        ("Europe/Berlin", "Europe/Berlin"),
        ("W. Europe Standard Time", "Europe/Berlin"),
    ] {
        let (server, backend) = series(&[]);
        for (uid, offset) in [("a", "+0100"), ("b", "+0200")] {
            let error = receive(&backend, &invitation(uid, name, offset));
            assert_no_gerror(error, "receive_objects REQUEST");
            assert_eq!(time_zone(&server, uid), expected, "{name}, {uid}");
        }
    }
}

#[test]
fn a_moved_day_keeps_its_time_in_a_time_zone_with_a_known_name() {
    let (server, backend) = series(&[]);
    let name = "Customized Time Zone";
    let first = invitation("first", name, "+0300");
    assert_no_gerror(receive(&backend, &first), "receive_objects REQUEST");

    let zoned = |text: String| {
        text.replace("DTSTART:", &format!("DTSTART;TZID={name}:"))
            .replace("RECURRENCE-ID:", &format!("RECURRENCE-ID;TZID={name}:"))
    };
    let moved = occurrence("new", "20261109T090000", "20261109T140000");
    let events = zoned(new_series("new") + &moved);
    let invitation = invitation("new", name, "-0500");
    let (zone, _) = invitation.split_once("BEGIN:VEVENT").unwrap();
    let text = format!("{zone}{events}END:VCALENDAR\r\n");
    assert_no_gerror(receive(&backend, &text), "receive_objects REQUEST");

    let overrides = overrides(&server, "new");
    assert_eq!(overrides.len(), 1, "{overrides:?}");
    assert_eq!(
        overrides["2026-11-09T09:00:00"],
        json!({"start": "2026-11-09T14:00:00", "timeZone": "America/Cancun"})
    );
}

/// Gives `backend` the time zone `name`, as Evolution does before it copies an event.
fn give_time_zone(backend: &LiveCalBackend, name: &str, offset: &str) {
    let text = invitation("none", name, offset);
    let (_, zone) = text.split_once("METHOD:REQUEST\r\n").unwrap();
    let (zone, _) = zone.split_once("BEGIN:VEVENT").unwrap();
    let zone = CString::new(zone).unwrap();
    let mut error = ptr::null_mut();
    // SAFETY: the backend is live, the text is valid and `error` is writable.
    unsafe {
        vfuncs().add_timezone_sync.unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            zone.as_ptr(),
            &mut error,
        );
    }
    assert_no_gerror(error, "add_timezone");
}

/// Releases an object of a list.
unsafe extern "C" fn unref(object: glib_sys::gpointer) {
    // SAFETY: the list owns one reference to each object.
    unsafe { g_object_unref(object.cast()) };
}

/// Creates the event `text`, and returns the uid of its row.
fn create(backend: &LiveCalBackend, text: &str) -> String {
    let text = CString::new(text).unwrap();
    let (mut uids, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the backend is live, and each list and its entries are freed one time.
    unsafe {
        let one = g_slist_prepend(ptr::null_mut(), text.as_ptr().cast_mut().cast());
        vfuncs().create_objects_sync.unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            one,
            E_CAL_OPERATION_FLAG_NONE,
            &mut uids,
            &mut new,
            &mut error,
        );
        g_slist_free(one);
        assert_no_gerror(error, "create_objects");
        let uid = CStr::from_ptr((*uids).data.cast()).to_str().unwrap();
        let uid = uid.to_owned();
        g_slist_free_full(uids, Some(g_free));
        g_slist_free_full(new, Some(unref));
        uid
    }
}

/// Changes only the occurrence `text`.
fn modify_one(backend: &LiveCalBackend, text: &str) {
    let text = CString::new(text).unwrap();
    let (mut old, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: as in `create`.
    unsafe {
        let one = g_slist_prepend(ptr::null_mut(), text.as_ptr().cast_mut().cast());
        vfuncs().modify_objects_sync.unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            one,
            E_CAL_OBJ_MOD_THIS,
            E_CAL_OPERATION_FLAG_NONE,
            &mut old,
            &mut new,
            &mut error,
        );
        g_slist_free(one);
        assert_no_gerror(error, "modify_objects");
        g_slist_free_full(old, Some(unref));
        g_slist_free_full(new, Some(unref));
    }
}

/// `text` with its local times in the time zone `name`.
fn in_zone(text: &str, name: &str) -> String {
    text.replace("DTSTART:", &format!("DTSTART;TZID={name}:"))
        .replace("RECURRENCE-ID:", &format!("RECURRENCE-ID;TZID={name}:"))
}

#[test]
fn two_copied_events_can_define_the_same_time_zone_name_in_different_ways() {
    let name = "Customized Time Zone";
    let (server, backend) = series(&[]);
    for (uid, offset, expected) in [
        ("a", "+0300", "Asia/Riyadh"),
        ("b", "-0500", "America/Cancun"),
        ("c", "+0300", "Asia/Riyadh"),
        ("d", "-0500", "America/Cancun"),
    ] {
        give_time_zone(&backend, name, offset);
        let local = event(uid).replace("20261110T130000Z", "20261110T130000");
        create(&backend, &in_zone(&local, name));
        assert_eq!(time_zone(&server, uid), expected, "{uid}");
    }
}

#[test]
fn a_copied_series_and_its_moved_day_keep_their_own_time_zone() {
    let name = "Customized Time Zone";
    let (server, backend) = series(&[]);
    give_time_zone(&backend, name, "+0300");
    give_time_zone(&backend, name, "-0500");
    let row = create(&backend, &in_zone(&new_series("new"), name));
    let moved = occurrence(&row, "20261109T090000", "20261109T140000");
    modify_one(&backend, &in_zone(&moved, name));

    let state = server.state();
    let state = state.lock().unwrap();
    let events = &state.account(&server.account_id()).unwrap().calendar_events;
    let (_, series) = events.iter().next().expect("the series is on the server");
    assert_eq!(series.time_zone.as_deref(), Some("America/Cancun"));
    let overrides = series.recurrence_overrides.as_ref().unwrap();
    let moved = &overrides["2026-11-09T09:00:00"];
    assert_eq!(moved["start"], "2026-11-09T14:00:00", "{overrides:?}");
    let zone = moved.get("timeZone");
    assert!(zone.is_none_or(|zone| zone == "America/Cancun"), "{moved}");
}

/// Takes the server away. EDS goes online again by itself if it can reach the port.
fn go_offline(backend: &LiveCalBackend) {
    // SAFETY: a live backend, which owns its source, and the source owns the extension.
    unsafe {
        let source = e_backend_get_source(backend.raw.cast());
        let name = E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr();
        let address = e_source_get_extension(source, name);
        e_source_authentication_set_port(address.cast(), 1);
        e_backend_set_online(backend.raw.cast(), GFALSE);
    }
}

#[test]
fn offline_a_change_of_an_older_event_keeps_its_time_zone() {
    let name = "Customized Time Zone";
    let (server, backend) = series(&[]);
    go_offline(&backend);
    give_time_zone(&backend, name, "+0300");
    let old = create(&backend, &in_zone(&new_series("old"), name));
    give_time_zone(&backend, name, "-0500");
    let new = create(&backend, &in_zone(&new_series("new"), name));
    for row in [&old, &new] {
        let moved = occurrence(row, "20261109T090000", "20261109T140000");
        modify_one(&backend, &in_zone(&moved, name));
    }

    assert!(on_server(&server).is_empty(), "the test ran online");
    let rows = backend.cached_components();
    assert_eq!(rows.len(), 4, "{rows:?}");
    for (id, text) in &rows {
        let is_old = id.starts_with(&old);
        let zones: Vec<_> = text.split("TZID=").skip(1).collect();
        assert!(!zones.is_empty(), "{text}");
        for zone in zones {
            let has_old_name = zone.starts_with("Customized Time Zone:");
            assert_eq!(has_old_name, is_old, "{id}: {text}");
        }
    }
}
