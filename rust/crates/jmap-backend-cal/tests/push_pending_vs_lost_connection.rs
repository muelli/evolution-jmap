// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `get_changes_sync` vfunc finds no session (a sign-in race between
//! EDS's own connect check and the vfunc). A push that arrived just before
//! must not be forgotten.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;

use common::live::TempDir;
use eds_sys::{
    ECalMetaBackend, ECalMetaBackendClass, I_CAL_VEVENT_COMPONENT, e_cal_cache_new,
    e_cal_meta_backend_info_free, e_cal_meta_backend_set_cache,
};
use glib_sys::{GError, GFALSE, GSList, g_error_free, g_free, g_slist_free_full, gboolean, gchar};
use gobject_sys::{GTypeInstance, g_object_new, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::calendars::CalendarEvent;

/// Offline `JmapCalBackend` GObject with no background main loop or scheduled
/// EDS refreshes, so direct `get_changes_sync` calls cannot race with EDS's
/// worker thread clearing `push_pending`.
struct OfflineCalBackend {
    raw: *mut ECalMetaBackend,
    _source: OwnedSource,
    _dir: TempDir,
}

impl OfflineCalBackend {
    fn new() -> Self {
        let source = OwnedSource::new("jmap-cal-push-pending-test");
        let gtype = register_static::<JmapCalBackend>();
        assert_ne!(gtype, 0, "JmapCalBackend failed to register");
        // SAFETY: registered type with valid construct properties, unreffed in `Drop`.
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
        assert!(!raw.is_null(), "g_object_new returned NULL");
        // The default cache stays on the disk, and the next run would find the server of this one.
        let dir = TempDir::new("cal-push-pending");
        let path = CString::new(dir.path().join("cache.db").to_str().unwrap()).unwrap();
        // SAFETY: a live backend and a NUL-terminated path. The backend takes its own reference.
        unsafe {
            let cache = e_cal_cache_new(path.as_ptr(), ptr::null_mut(), ptr::null_mut());
            assert!(!cache.is_null(), "e_cal_cache_new returned NULL");
            e_cal_meta_backend_set_cache(raw, cache);
            g_object_unref(cache.cast());
        }
        Self {
            raw,
            _source: source,
            _dir: dir,
        }
    }

    fn set_push_pending(&self) {
        // SAFETY: `raw` is a live `JmapCalBackend` instance.
        unsafe { (*self.raw.cast::<JmapCalBackend>()).set_push_pending() };
    }

    fn push_pending(&self) -> bool {
        // SAFETY: `raw` is a live `JmapCalBackend` instance.
        unsafe { (*self.raw.cast::<JmapCalBackend>()).push_pending() }
    }

    fn store_connection(&self, sync: CalSync) {
        // SAFETY: `raw` is a live `JmapCalBackend` instance.
        unsafe { (*self.raw.cast::<JmapCalBackend>()).store_connection(sync) };
    }
}

impl Drop for OfflineCalBackend {
    fn drop(&mut self) {
        // SAFETY: releases the single reference returned by `g_object_new`.
        unsafe { g_object_unref(self.raw.cast()) };
    }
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
fn call_get_changes_sync(
    backend: &OfflineCalBackend,
    last_sync_tag: Option<&str>,
) -> Result<(), String> {
    let c_tag = last_sync_tag.map(|tag| CString::new(tag).expect("sync tag cstring"));
    let mut error: *mut GError = ptr::null_mut();
    let mut new_sync_tag: *mut gchar = ptr::null_mut();
    let mut repeat: gboolean = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();
    // SAFETY: `raw` is a live `ECalMetaBackend` with this crate's class, and
    // every out-parameter is a local, initialized slot freed below.
    let ok = unsafe {
        let class = (*backend.raw.cast::<GTypeInstance>())
            .g_class
            .cast::<ECalMetaBackendClass>();
        let get_changes_sync = (*class).get_changes_sync.expect("get_changes_sync");
        let ok = get_changes_sync(
            backend.raw,
            c_tag.as_ref().map_or(ptr::null(), |tag| tag.as_ptr()),
            GFALSE,
            &mut new_sync_tag,
            &mut repeat,
            &mut created,
            &mut modified,
            &mut removed,
            ptr::null_mut(),
            &mut error,
        );
        g_free(new_sync_tag.cast());
        g_slist_free_full(created, Some(e_cal_meta_backend_info_free));
        g_slist_free_full(modified, Some(e_cal_meta_backend_info_free));
        g_slist_free_full(removed, Some(e_cal_meta_backend_info_free));
        ok
    };
    match (ok != GFALSE, take_gerror(error)) {
        (true, None) => Ok(()),
        (_, failure) => Err(failure.unwrap_or_else(|| "no error text".to_owned())),
    }
}

#[test]
fn a_push_pending_survives_get_changes_finding_no_connection() {
    let backend = OfflineCalBackend::new();

    backend.set_push_pending();
    assert!(
        backend.push_pending(),
        "a pending push must set the pending flag"
    );

    // A sign-in elsewhere drops the session between EDS's own connect check
    // and the vfunc call: the vfunc runs with no session.
    let result = call_get_changes_sync(&backend, None);
    assert!(
        result.is_err(),
        "get_changes_sync must fail with no session"
    );

    assert!(
        backend.push_pending(),
        "the pending push must survive get_changes_sync finding no connection"
    );
}

/// A connection to a new server with one event, and the sync tag of its calendar.
fn connection() -> (MockServer, CalSync, String) {
    let server = MockServer::builder().start();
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
    let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
    let sync = CalSync::new(client, server.account_id(), calendar_id);
    let (sync_tag, _) = sync.list_existing().expect("initial list_existing");
    let sync_tag = sync_tag.as_str().to_owned();
    (server, sync, sync_tag)
}

#[test]
fn a_connected_get_changes_clears_push_pending() {
    let (_server, sync, sync_tag) = connection();

    let backend = OfflineCalBackend::new();
    backend.store_connection(sync);
    backend.set_push_pending();
    assert!(backend.push_pending());

    let result = call_get_changes_sync(&backend, Some(&sync_tag));
    assert!(
        result.is_ok(),
        "get_changes_sync with a live session must succeed: {result:?}"
    );
    assert!(
        !backend.push_pending(),
        "get_changes_sync must clear the pending push once a live session handles it"
    );
}

#[test]
fn a_listing_after_a_change_of_the_server_clears_push_pending() {
    let backend = OfflineCalBackend::new();
    let (_old_server, old, tag) = connection();
    backend.store_connection(old);
    call_get_changes_sync(&backend, Some(&tag)).expect("the old server answers");

    let (_new_server, new, _) = connection();
    backend.store_connection(new);
    backend.set_push_pending();
    call_get_changes_sync(&backend, Some(&tag)).expect("the new server answers");

    assert!(!backend.push_pending(), "the listing has the pushed change");
}
