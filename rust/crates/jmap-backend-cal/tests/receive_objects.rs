// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Functional tests for `ECalBackendSync::receive_objects_sync` on a real
//! `ECalMetaBackend` with a SQLite `ECalCache` and mock JMAP server.
//!
//! Covers offline failure (`ensure_connected_sync`), plain `PUBLISH` and
//! no-`METHOD` imports (must not send scheduling mail), accepted `REQUEST`
//! invitations (must reply only to the organizer), and `DISABLE_ITIP_MESSAGE`
//! suppression.

use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, E_CAL_OPERATION_FLAG_NONE,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY,
    EBackend, ECalBackend, ECalBackendSync, ECalMetaBackend, ECalOperationFlags,
    I_CAL_VEVENT_COMPONENT, e_backend_set_online, e_cal_backend_set_writable, e_cal_cache_new,
    e_cal_meta_backend_set_cache, e_source_authentication_set_host,
    e_source_authentication_set_port, e_source_get_extension, e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GTRUE, g_error_free};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;

mod common;
use common::live::{LiveCalBackend, TempDir, assert_no_gerror};

const OLGA: &str = "mailto:olga@example.com";
const VERA: &str = "mailto:vera@example.com";
const STRANGER: &str = "mailto:stranger@example.net";

fn server_with_calendar() -> (MockServer, Id) {
    let server = MockServer::builder()
        .itip_writer(jmap_ical::scheduling_ical)
        .start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_participant_identity("Olga", OLGA, true);
        account.seed_calendar("Work", true)
    });
    (server, calendar)
}

fn enable_server_scheduling(backend: &LiveCalBackend, server: &MockServer, calendar: &Id) {
    let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
    let sync =
        CalSync::new(client, server.account_id(), calendar.clone()).with_server_scheduling(true);
    // SAFETY: `backend.raw` is a live `JmapCalBackend`.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
}

fn receive_objects(
    raw: *mut ECalMetaBackend,
    calobj: &str,
    opflags: ECalOperationFlags,
) -> *mut GError {
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: live instance keeps its class referenced.
    let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
    let vfunc = class
        .parent_class
        .parent_class
        .receive_objects_sync
        .expect("receive_objects_sync is installed");

    let c_calobj = CString::new(calobj).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: `raw` is a live `JmapCalBackend`, `c_calobj` is valid, `error` is writable.
    unsafe {
        vfunc(
            raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            c_calobj.as_ptr(),
            opflags,
            &mut error,
        );
    }
    error
}

fn outbox(server: &MockServer) -> Vec<(String, String)> {
    let state = server.state();
    let state = state.lock().expect("mock state lock");
    let mut sent: Vec<(String, String)> = state
        .account(&server.account_id())
        .unwrap()
        .scheduling_outbox
        .iter()
        .map(|msg| (msg.method.clone(), msg.recipient.clone()))
        .collect();
    sent.sort();
    sent
}

fn event_uids_on_server(server: &MockServer) -> Vec<String> {
    let state = server.state();
    let state = state.lock().expect("mock state lock");
    state
        .account(&server.account_id())
        .unwrap()
        .calendar_events
        .iter()
        .filter_map(|(_, ev)| ev.uid.clone())
        .collect()
}

fn request_invitation(uid: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         METHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\n\
         UID:{uid}\r\n\
         DTSTAMP:20261101T080000Z\r\n\
         DTSTART:20261110T090000Z\r\n\
         DTEND:20261110T100000Z\r\n\
         SUMMARY:Quarterly review\r\n\
         ORGANIZER;CN=Vera:{VERA}\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED;CN=Olga:{OLGA}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION;CN=Stranger:{STRANGER}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

#[test]
fn receive_objects_when_offline_fails_and_saves_nothing() {
    // Port 1 is outside the ephemeral range, so no mock server of a test
    // that runs at the same time can take it.
    let closed_port: u16 = 1;

    let dir = TempDir::new("cal-receive-offline");
    common::live::init_gio_defaults();
    let source = OwnedSource::new("jmap-cal-receive-offline");
    // SAFETY: live source; extensions are owned by the source.
    unsafe {
        let _ = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        let auth =
            e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
        e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
        e_source_authentication_set_port(auth.cast(), closed_port);
        let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
        e_source_security_set_secure(sec.cast(), GFALSE);
    }

    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: registered type with valid construct properties, unreffed below.
    let raw = unsafe {
        g_object_new(
            gtype,
            c"source".as_ptr(),
            source.as_ptr(),
            c"kind".as_ptr(),
            I_CAL_VEVENT_COMPONENT,
            ptr::null::<std::ffi::c_void>(),
        )
    }
    .cast::<ECalMetaBackend>();
    assert!(!raw.is_null());

    let db_path = CString::new(dir.path().join("cache.db").to_str().unwrap()).unwrap();
    let mut cache_err: *mut GError = ptr::null_mut();
    // SAFETY: valid path and writable error pointer.
    let cache = unsafe { e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut cache_err) };
    assert_no_gerror(cache_err, "e_cal_cache_new");
    // SAFETY: live backend and cache; backend is offline and disconnected.
    unsafe {
        e_cal_meta_backend_set_cache(raw, cache);
        e_backend_set_online(raw.cast::<EBackend>(), GFALSE);
        e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
    }

    let error = receive_objects(
        raw,
        &request_invitation("offline-invite@example.com"),
        E_CAL_OPERATION_FLAG_NONE,
    );
    assert!(
        !error.is_null(),
        "receive_objects_sync must fail when offline"
    );
    // SAFETY: owned GError freed here, plus object refs.
    unsafe {
        g_error_free(error);
        g_object_unref(cache.cast());
        g_object_unref(raw.cast());
    }
}

#[test]
fn receive_objects_for_plain_imports_saves_without_sending_scheduling_mail() {
    let (server, calendar) = server_with_calendar();
    let backend = LiveCalBackend::new(&server, &calendar);
    enable_server_scheduling(&backend, &server, &calendar);

    let publish_ical = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         METHOD:PUBLISH\r\n\
         BEGIN:VEVENT\r\n\
         UID:import-publish@example.com\r\n\
         DTSTAMP:20261101T080000Z\r\n\
         DTSTART:20261112T090000Z\r\n\
         DTEND:20261112T100000Z\r\n\
         SUMMARY:Imported publish event\r\n\
         ORGANIZER;CN=Vera:{VERA}\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED;CN=Olga:{OLGA}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION;CN=Stranger:{STRANGER}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let error = receive_objects(backend.raw, &publish_ical, E_CAL_OPERATION_FLAG_NONE);
    assert_no_gerror(error, "receive_objects PUBLISH");

    let no_method_ical = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:import-nomethod@example.com\r\n\
         DTSTAMP:20261101T080000Z\r\n\
         DTSTART:20261113T090000Z\r\n\
         DTEND:20261113T100000Z\r\n\
         SUMMARY:Imported backup event\r\n\
         ORGANIZER;CN=Vera:{VERA}\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED;CN=Olga:{OLGA}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let error = receive_objects(backend.raw, &no_method_ical, E_CAL_OPERATION_FLAG_NONE);
    assert_no_gerror(error, "receive_objects no METHOD");

    let uids = event_uids_on_server(&server);
    assert!(uids.iter().any(|u| u == "import-publish@example.com"));
    assert!(uids.iter().any(|u| u == "import-nomethod@example.com"));
    assert!(
        outbox(&server).is_empty(),
        "plain imports must never send scheduling mail: {:?}",
        outbox(&server)
    );
}

#[test]
fn receive_objects_for_accepted_request_replies_only_to_organizer() {
    let (server, calendar) = server_with_calendar();
    let backend = LiveCalBackend::new(&server, &calendar);
    enable_server_scheduling(&backend, &server, &calendar);

    let error = receive_objects(
        backend.raw,
        &request_invitation("accepted-req@example.com"),
        E_CAL_OPERATION_FLAG_NONE,
    );
    assert_no_gerror(error, "receive_objects REQUEST");

    let uids = event_uids_on_server(&server);
    assert!(uids.iter().any(|u| u == "accepted-req@example.com"));
    assert_eq!(
        outbox(&server),
        vec![("REPLY".to_owned(), VERA.to_owned())],
        "accepted REQUEST must reply only to the organizer"
    );
}

#[test]
fn receive_objects_with_disable_itip_message_suppresses_the_reply() {
    let (server, calendar) = server_with_calendar();
    let backend = LiveCalBackend::new(&server, &calendar);
    enable_server_scheduling(&backend, &server, &calendar);

    let error = receive_objects(
        backend.raw,
        &request_invitation("quiet-req@example.com"),
        E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
    );
    assert_no_gerror(error, "receive_objects suppressed REQUEST");

    let uids = event_uids_on_server(&server);
    assert!(uids.iter().any(|u| u == "quiet-req@example.com"));
    assert!(
        outbox(&server).is_empty(),
        "DISABLE_ITIP_MESSAGE must suppress the scheduling reply: {:?}",
        outbox(&server)
    );
}

#[test]
fn receive_objects_keeps_all_day_series_with_utc_until_all_day() {
    let (server, calendar) = server_with_calendar();
    let backend = LiveCalBackend::new(&server, &calendar);
    enable_server_scheduling(&backend, &server, &calendar);

    let all_day_request = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//EN\r\n\
         METHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\n\
         UID:allday-utc-until@example.com\r\n\
         DTSTAMP:20261201T000000Z\r\n\
         DTSTART;VALUE=DATE:20261207\r\n\
         DTEND;VALUE=DATE:20261208\r\n\
         SUMMARY:All-day series\r\n\
         RRULE:FREQ=DAILY;UNTIL=20261209T230000Z\r\n\
         ORGANIZER;CN=Vera:{VERA}\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED;CN=Olga:{OLGA}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let error = receive_objects(
        backend.raw,
        &all_day_request,
        E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
    );
    assert_no_gerror(error, "receive_objects all-day UTC UNTIL");

    {
        let state = server.state();
        let state = state.lock().expect("mock state lock");
        let (_, stored) = state
            .account(&server.account_id())
            .unwrap()
            .calendar_events
            .iter()
            .find(|(_, ev)| ev.uid.as_deref() == Some("allday-utc-until@example.com"))
            .expect("all-day event stored on server");
        assert_eq!(stored.show_without_time, Some(true));
        assert_eq!(stored.time_zone, None);
        assert_eq!(
            stored
                .recurrence_rule
                .as_ref()
                .and_then(|rule| rule.until.as_deref()),
            Some("2026-12-09T00:00:00")
        );
    }

    backend.refresh();
    let cached = backend.cached_components();
    assert_eq!(cached.len(), 1);
    let reloaded = cached.values().next().expect("one cached component");
    assert!(
        reloaded.contains("DTSTART;VALUE=DATE:20261207"),
        "reloaded component must stay all-day: {reloaded}"
    );
    assert!(
        reloaded.contains("RRULE:FREQ=DAILY;UNTIL=20261209"),
        "reloaded RRULE must carry DATE UNTIL: {reloaded}"
    );
    assert!(
        !reloaded.contains("UNTIL=20261209T"),
        "reloaded RRULE must not carry a time in UNTIL: {reloaded}"
    );
}
