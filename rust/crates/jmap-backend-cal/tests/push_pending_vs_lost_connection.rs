// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `get_changes_sync` vfunc finds no session (a sign-in race between
//! EDS's own connect check and the vfunc). A push that arrived just before
//! must not be forgotten.

use std::ffi::CStr;
use std::ptr;

use eds_sys::ECalMetaBackendClass;
use glib_sys::{GError, GFALSE, GSList, g_error_free, gboolean, gchar};
use gobject_sys::GTypeInstance;
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_proto::calendars::CalendarEvent;

mod common;
use common::live::LiveCalBackend;

fn push_arrives(backend: &LiveCalBackend) {
    // SAFETY: `raw` is a live backend, owned by `backend`.
    unsafe { jmap_backend_cal::backend::push_arrived(backend.raw) };
}

fn pending(backend: &LiveCalBackend) -> bool {
    // SAFETY: `raw` is a live `JmapCalBackend` instance.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).push_pending() }
}

fn take_gerror(error: *mut GError) -> Option<String> {
    if error.is_null() {
        return None;
    }
    // SAFETY: a non-null error that this function owns.
    unsafe {
        let text = CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned();
        g_error_free(error);
        Some(text)
    }
}

/// Calls the `get_changes_sync` vfunc directly, without EDS's own connect
/// check: it only runs the code this crate installed in the class.
fn call_get_changes_sync(backend: &LiveCalBackend) -> Result<(), String> {
    let mut error: *mut GError = ptr::null_mut();
    let mut new_sync_tag: *mut gchar = ptr::null_mut();
    let mut repeat: gboolean = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();
    // SAFETY: `raw` is a live `ECalMetaBackend` with this crate's class, and
    // every out-parameter is a local, initialized slot.
    let ok = unsafe {
        let class = (*backend.raw.cast::<GTypeInstance>())
            .g_class
            .cast::<ECalMetaBackendClass>();
        let get_changes_sync = (*class).get_changes_sync.expect("get_changes_sync");
        get_changes_sync(
            backend.raw,
            ptr::null(),
            GFALSE,
            &mut new_sync_tag,
            &mut repeat,
            &mut created,
            &mut modified,
            &mut removed,
            ptr::null_mut(),
            &mut error,
        )
    };
    match (ok != GFALSE, take_gerror(error)) {
        (true, None) => Ok(()),
        (_, failure) => Err(failure.unwrap_or_else(|| "no error text".to_owned())),
    }
}

#[test]
fn a_push_pending_survives_get_changes_finding_no_connection() {
    let server = jmap_mock::MockServer::builder().start();
    let calendar_id = server.with_account_mut(server.account_id(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event =
            CalendarEvent::simple(cal_id.clone(), "Only", "2026-01-15T13:00:00", "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        cal_id
    });
    let backend = LiveCalBackend::new(&server, &calendar_id);
    backend.refresh();

    push_arrives(&backend);
    assert!(pending(&backend), "a push must set the pending flag");

    // A sign-in elsewhere drops the session between EDS's own connect check
    // and the vfunc call: the vfunc runs with no session.
    // SAFETY: `raw` is a live `JmapCalBackend` instance.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).drop_connection() };
    let result = call_get_changes_sync(&backend);
    assert!(
        result.is_err(),
        "get_changes_sync must fail with no session"
    );

    assert!(
        pending(&backend),
        "the pending push must survive get_changes_sync finding no connection"
    );
}
