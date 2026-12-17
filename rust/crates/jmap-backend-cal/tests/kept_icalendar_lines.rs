// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `COMMENT` and vendor `X-` lines of an event stay in the EDS cache across
//! a refresh from a server that sends the event `iCalendar` member only on request.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{E_CAL_OPERATION_FLAG_NONE, ECalBackendSync, e_cal_backend_sync_create_objects};
use glib_sys::{GError, GSList, g_error_free, g_free, g_slist_free, g_slist_free_full, gchar};
use jmap_backend_core::marshal::read_string;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use serde_json::json;

mod common;
use common::live::LiveCalBackend;

const NEW_EVENT: &str = "BEGIN:VEVENT\r\n\
UID:local-comment-1\r\n\
DTSTART:20260115T090000Z\r\n\
DTEND:20260115T100000Z\r\n\
SUMMARY:Quarterly Review\r\n\
COMMENT:Bring your badge\r\n\
X-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n\
END:VEVENT\r\n";

/// Creates `ical` through EDS and returns the uid that EDS keeps it under.
fn create(backend: &LiveCalBackend, ical: &str) -> String {
    let c_ical = CString::new(ical).unwrap();
    let mut uids: *mut GSList = ptr::null_mut();
    let mut components: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live backend, a one-node list that points at `c_ical`, and
    // out-parameters that this function frees.
    unsafe {
        let objects = glib_sys::g_slist_prepend(ptr::null_mut(), c_ical.as_ptr().cast_mut().cast());
        e_cal_backend_sync_create_objects(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            objects,
            E_CAL_OPERATION_FLAG_NONE,
            &mut uids,
            &mut components,
            &mut error,
        );
        g_slist_free(objects);
        if !error.is_null() {
            let message = CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned();
            g_error_free(error);
            panic!("create_objects failed: {message}");
        }
        let uid = read_string((*uids).data.cast::<gchar>()).expect("a uid");
        g_slist_free_full(uids, Some(g_free));
        eds_sys::e_util_free_nullable_object_slist(components);
        uid
    }
}

fn start() -> (MockServer, LiveCalBackend) {
    let server = MockServer::builder().event_ical_only_when_named().start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Work", true)
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();
    (server, backend)
}

#[test]
fn a_refresh_keeps_the_comment_of_a_saved_event() {
    let (_server, backend) = start();
    let uid = create(&backend, NEW_EVENT);
    assert!(
        backend
            .cached_component_ical(&uid)
            .contains("COMMENT:Bring your badge"),
        "{}",
        backend.cached_component_ical(&uid)
    );

    backend.refresh();

    let cached = backend.cached_component_ical(&uid);
    assert!(cached.contains("COMMENT:Bring your badge"), "{cached}");
    assert!(
        cached.contains("X-MICROSOFT-CDO-BUSYSTATUS:BUSY"),
        "{cached}"
    );
}

#[test]
fn a_refresh_after_a_change_by_another_client_shows_the_server_copy() {
    let (server, backend) = start();
    let uid = create(&backend, NEW_EVENT);
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    client
        .event_update(
            &server.account_id(),
            &Id::from(uid.as_str()),
            json!({"title": "Annual Review"}),
        )
        .unwrap();

    backend.refresh();

    let cached = backend.cached_component_ical(&uid);
    assert!(cached.contains("SUMMARY:Annual Review"), "{cached}");
    assert!(!cached.contains("COMMENT"), "{cached}");
}
