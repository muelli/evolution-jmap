// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A refresh that runs while a client saves an event: with a received message, a
//! deleted occurrence, or a batch that fails after its first event.
//!
//! The save reads the event back with no cache lock, so a refresh can store a newer
//! copy and its sync tag before the save stores its own copy.

mod common;

use std::ffi::CString;
use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use common::live::{LiveCalBackend, assert_no_gerror};
use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS, E_CAL_OPERATION_FLAG_NONE, ECalBackendSync,
    ECalBackendSyncClass, ECalComponentId, e_cal_component_id_free, e_cal_component_id_new,
    e_util_free_nullable_object_slist,
};
use glib_sys::{g_clear_error, g_slist_free, g_slist_prepend};
use gobject_sys::g_type_class_peek;
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::json;

const WAIT: Duration = Duration::from_secs(10);
const TEAM: &str = "team@example.com";

struct Fixture {
    server: MockServer,
    backend: LiveCalBackend,
    id: Id,
}

impl Fixture {
    /// A server and a cache with one weekly event of a different organizer.
    fn start() -> Self {
        let server = MockServer::builder().start();
        let calendar = server.with_account_mut(server.account_id(), |account| {
            let calendar = account.seed_calendar("Work", true);
            let mut event =
                CalendarEvent::simple(calendar.clone(), "Meeting", "2026-11-02T09:00:00", "PT1H")
                    .with_recurrence_rule(RecurrenceRule::new("weekly"));
            event.uid = Some(TEAM.to_owned());
            event.is_origin = Some(false);
            event.organizer_calendar_address = Some("mailto:vera@example.com".to_owned());
            account.seed_calendar_event(event);
            calendar
        });
        let backend = LiveCalBackend::new(&server, &calendar);
        backend.refresh();
        let cached = backend.cached_components();
        assert_eq!(cached.len(), 1);
        let id = Id::new(cached.keys().next().unwrap().trim());
        Self {
            server,
            backend,
            id,
        }
    }

    /// Runs `save`. A refresh gets a change of another client after the save read the
    /// event, and before the save stores it.
    fn race(&self, save: impl FnOnce(&LiveCalBackend) + Send) {
        let set = self.server.hold_next_method("CalendarEvent/set");
        let (done, saved) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                save(&self.backend);
                done.send(()).unwrap();
            });
            set.wait_until_held(WAIT);
            let changes = self.server.hold_next_method("CalendarEvent/changes");
            let refresh = scope.spawn(|| self.backend.refresh());
            changes.wait_until_held(WAIT);
            let read_back = self
                .server
                .hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
            set.release();
            read_back.wait_until_held(WAIT);
            read_back.release();
            assert!(
                saved.recv_timeout(Duration::from_millis(200)).is_err(),
                "the refresh holds the cache lock, so the save waits"
            );
            Client::connect(self.server.origin(), Credentials::none())
                .expect("connected")
                .event_update(
                    &self.server.account_id(),
                    &self.id,
                    json!({ "description": "Room 7" }),
                )
                .expect("the server changed the event");
            changes.release();
            refresh.join().expect("the refresh");
            saved.recv_timeout(WAIT).expect("the save ends");
        });
    }

    fn cached(&self) -> String {
        self.backend.cached_component_ical(self.id.as_str())
    }
}

fn vfuncs() -> &'static ECalBackendSyncClass {
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: a static type keeps its class, and a live instance referenced it.
    let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
    &class.parent_class.parent_class
}

fn receive(backend: &LiveCalBackend, text: &str) {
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
    assert_no_gerror(error, "receive_objects");
}

fn delete_occurrence(backend: &LiveCalBackend, uid: &str, recurrence_id: &str) {
    let (uid, rid) = (
        CString::new(uid).unwrap(),
        CString::new(recurrence_id).unwrap(),
    );
    let (mut old, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the backend is live and the out-parameters are writable. The list and its
    // id are freed once, after the call.
    unsafe {
        let id: *mut ECalComponentId = e_cal_component_id_new(uid.as_ptr(), rid.as_ptr());
        let ids = g_slist_prepend(ptr::null_mut(), id.cast());
        vfuncs().remove_objects_sync.unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            ids,
            E_CAL_OBJ_MOD_THIS,
            E_CAL_OPERATION_FLAG_NONE,
            &mut old,
            &mut new,
            &mut error,
        );
        e_util_free_nullable_object_slist(old);
        e_util_free_nullable_object_slist(new);
        g_slist_free(ids);
        e_cal_component_id_free(id.cast());
    }
    assert_no_gerror(error, "remove_objects");
}

/// Changes the events of `icals`. Returns whether the call gave an error.
fn modify(backend: &LiveCalBackend, icals: &[String]) -> bool {
    let icals: Vec<_> = icals
        .iter()
        .map(|ical| CString::new(ical.as_str()).unwrap())
        .collect();
    let (mut old, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the backend is live, the strings outlive the call and the out-parameters
    // are writable. Each list and the error are freed once.
    unsafe {
        let mut objects = ptr::null_mut();
        for ical in icals.iter().rev() {
            objects = g_slist_prepend(objects, ical.as_ptr().cast_mut().cast());
        }
        vfuncs().modify_objects_sync.unwrap()(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            objects,
            E_CAL_OBJ_MOD_ALL,
            E_CAL_OPERATION_FLAG_NONE,
            &mut old,
            &mut new,
            &mut error,
        );
        e_util_free_nullable_object_slist(old);
        e_util_free_nullable_object_slist(new);
        g_slist_free(objects);
        let failed = !error.is_null();
        g_clear_error(&mut error);
        failed
    }
}

#[test]
fn a_received_change_keeps_what_a_refresh_brought_at_the_same_time() {
    let fixture = Fixture::start();

    fixture.race(|backend| {
        receive(
            backend,
            &format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nMETHOD:REQUEST\r\n\
                 BEGIN:VEVENT\r\nUID:{TEAM}\r\nDTSTAMP:20261101T080000Z\r\n\
                 DTSTART:20261102T090000\r\nDURATION:PT1H\r\nRRULE:FREQ=WEEKLY\r\nSEQUENCE:2\r\n\
                 ORGANIZER:mailto:vera@example.com\r\nSUMMARY:Planning\r\nEND:VEVENT\r\n\
                 END:VCALENDAR\r\n"
            ),
        );
    });

    fixture.backend.refresh();
    let cached = fixture.cached();
    assert!(cached.contains("SUMMARY:Planning"), "{cached}");
    assert!(cached.contains("DESCRIPTION:Room 7"), "{cached}");
}

#[test]
fn a_deleted_occurrence_keeps_what_a_refresh_brought_at_the_same_time() {
    let fixture = Fixture::start();

    fixture.race(|backend| delete_occurrence(backend, fixture.id.as_str(), "20261109T090000"));

    fixture.backend.refresh();
    let cached = fixture.cached();
    assert!(cached.contains("EXDATE"), "{cached}");
    assert!(cached.contains("DESCRIPTION:Room 7"), "{cached}");
}

#[test]
fn a_batch_that_fails_keeps_what_a_refresh_brought_to_its_saved_event() {
    let fixture = Fixture::start();
    let edited = fixture
        .cached()
        .replace("SUMMARY:Meeting", "SUMMARY:Planning");
    let unknown = "BEGIN:VEVENT\r\nUID:CE99\r\nDTSTAMP:20261101T080000Z\r\n\
                   DTSTART:20261110T130000Z\r\nSUMMARY:Lunch\r\nEND:VEVENT\r\n";

    fixture.race(|backend| {
        assert!(modify(backend, &[edited, unknown.to_owned()]));
    });

    fixture.backend.refresh();
    let cached = fixture.cached();
    assert!(cached.contains("SUMMARY:Planning"), "{cached}");
    assert!(cached.contains("DESCRIPTION:Room 7"), "{cached}");
}
