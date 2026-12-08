// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Deterministic concurrency tests for event saves racing with refreshes on
//! a live `ECalMetaBackend` and `ECalCache`.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OPERATION_FLAG_NONE, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY, EBackend, ECalBackend,
    ECalBackendSync, ECalCache, ECalComponent, ECalMetaBackend, I_CAL_VEVENT_COMPONENT,
    e_backend_set_online, e_cal_backend_set_writable, e_cal_backend_sync_create_objects,
    e_cal_backend_sync_modify_objects, e_cal_cache_get_component_as_string,
    e_cal_cache_get_component_extra, e_cal_cache_new, e_cal_component_get_as_string,
    e_cal_meta_backend_refresh_sync, e_cal_meta_backend_set_cache,
    e_cal_meta_backend_set_connected_writable, e_cal_meta_backend_set_ever_connected,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure, e_util_free_nullable_object_slist,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free, g_slist_free_full,
    g_slist_prepend, gchar,
};
use gobject_sys::{g_object_new, g_object_ref, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::edit_base;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

const WAIT: Duration = Duration::from_secs(5);
static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Owned `JmapCalBackend` registered as a real `ECalMetaBackend` GObject
/// with a SQLite `ECalCache` and live `CalSync` connection.
struct LiveCalBackend {
    raw: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    _source: OwnedSource,
    _dir: TempDir,
}

// SAFETY: `ECalMetaBackend` and `ECalCache` are refcounted GObjects designed by
// EDS for concurrent worker access with internal locks.
unsafe impl Send for LiveCalBackend {}
unsafe impl Sync for LiveCalBackend {}

impl LiveCalBackend {
    fn new(server: &MockServer, calendar_id: &jmap_proto::Id) -> Self {
        let dir = TempDir::new("cal-save-refresh-race");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-cal-save-refresh-race");
        unsafe {
            let _ = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), GFALSE);
        }

        let gtype = register_static::<JmapCalBackend>();
        assert_ne!(gtype, 0, "JmapCalBackend failed to register");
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

        let db_path = CString::new(dir.0.join("cache.db").to_str().expect("utf8 path"))
            .expect("cstring path");
        let mut error: *mut GError = ptr::null_mut();
        let cache = unsafe { e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_cal_cache_new");
        assert!(!cache.is_null(), "e_cal_cache_new returned NULL");

        let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
        let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar_id.clone());

        unsafe {
            e_cal_meta_backend_set_cache(raw, cache);
            (*raw.cast::<JmapCalBackend>()).store_connection(sync);
            e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
            e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
            e_cal_meta_backend_set_ever_connected(raw, GTRUE);
            e_cal_meta_backend_set_connected_writable(raw, GTRUE);
        }

        Self {
            raw,
            cache,
            _source: source,
            _dir: dir,
        }
    }

    fn refresh(&self) {
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe { e_cal_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_cal_meta_backend_refresh_sync");
        assert_eq!(ok, GTRUE, "refresh failed");
    }

    fn try_cached_component_ical(&self, uid: &str) -> Option<String> {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut out: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_cal_cache_get_component_as_string(
                self.cache,
                c_uid.as_ptr(),
                ptr::null(),
                &mut out,
                ptr::null_mut(),
                &mut error,
            )
        };
        if !error.is_null() {
            unsafe { g_error_free(error) };
        }
        if ok == GFALSE || out.is_null() {
            return None;
        }
        let value = unsafe { read_string(out) };
        unsafe { g_free(out.cast()) };
        value
    }

    fn cached_component_ical(&self, uid: &str) -> String {
        self.try_cached_component_ical(uid)
            .expect("component should be present in cache")
    }

    fn cached_extra(&self, uid: &str) -> Option<String> {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut extra: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_cal_cache_get_component_extra(
                self.cache,
                c_uid.as_ptr(),
                ptr::null(),
                &mut extra,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "e_cal_cache_get_component_extra");
        assert_eq!(ok, GTRUE, "extra not in cache");
        let value = unsafe { read_string(extra) };
        unsafe { g_free(extra.cast()) };
        value
    }

    fn create_event(&self, ical: &str) -> Result<(String, Option<String>), String> {
        let c_ical = CString::new(ical).expect("ical cstring");
        // SAFETY: allocates a single-node GSList pointing at the stack CString for the call.
        let objects =
            unsafe { g_slist_prepend(ptr::null_mut(), c_ical.as_ptr().cast_mut().cast()) };
        let mut uids: *mut GSList = ptr::null_mut();
        let mut new_components: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, valid single-element object list, writable out-parameters.
        unsafe {
            e_cal_backend_sync_create_objects(
                self.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                objects,
                E_CAL_OPERATION_FLAG_NONE,
                &mut uids,
                &mut new_components,
                &mut error,
            );
        }
        let returned_uid = if error.is_null() && !uids.is_null() {
            // SAFETY: `uids` holds NUL-terminated GLib strings allocated by EDS.
            unsafe { read_string((*uids).data.cast::<gchar>()) }
        } else {
            None
        };
        let returned_ical = if error.is_null() && !new_components.is_null() {
            // SAFETY: `new_components` holds owned `ECalComponent *` objects.
            unsafe {
                let comp = (*new_components).data.cast::<ECalComponent>();
                if !comp.is_null() {
                    let raw = e_cal_component_get_as_string(comp);
                    let text = read_string(raw);
                    g_free(raw.cast());
                    text
                } else {
                    None
                }
            }
        } else {
            None
        };
        // SAFETY: frees all lists and components allocated above or by EDS.
        unsafe {
            g_slist_free(objects);
            g_slist_free_full(uids, Some(g_free));
            e_util_free_nullable_object_slist(new_components);
        }
        if error.is_null() {
            Ok((
                returned_uid.expect("create_objects returned no UID"),
                returned_ical,
            ))
        } else {
            // SAFETY: non-NULL GError owned by this test.
            let msg = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            // SAFETY: frees the owned GError once.
            unsafe { g_error_free(error) };
            Err(msg)
        }
    }

    fn modify_event(&self, ical: &str) -> Result<Option<String>, String> {
        let c_ical = CString::new(ical).expect("ical cstring");
        let objects =
            unsafe { g_slist_prepend(ptr::null_mut(), c_ical.as_ptr().cast_mut().cast()) };
        let mut old_components: *mut GSList = ptr::null_mut();
        let mut new_components: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        unsafe {
            e_cal_backend_sync_modify_objects(
                self.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                objects,
                E_CAL_OBJ_MOD_ALL,
                E_CAL_OPERATION_FLAG_NONE,
                &mut old_components,
                &mut new_components,
                &mut error,
            );
        }
        let returned_ical = if error.is_null() && !new_components.is_null() {
            unsafe {
                let comp = (*new_components).data.cast::<ECalComponent>();
                if !comp.is_null() {
                    let raw = e_cal_component_get_as_string(comp);
                    let text = read_string(raw);
                    g_free(raw.cast());
                    text
                } else {
                    None
                }
            }
        } else {
            None
        };
        unsafe {
            g_slist_free(objects);
            e_util_free_nullable_object_slist(old_components);
            e_util_free_nullable_object_slist(new_components);
        }
        if error.is_null() {
            Ok(returned_ical)
        } else {
            let msg = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            Err(msg)
        }
    }
}

impl Drop for LiveCalBackend {
    fn drop(&mut self) {
        unsafe {
            g_object_unref(self.cache.cast());
            g_object_unref(self.raw.cast());
        }
    }
}

fn assert_no_gerror(error: *mut GError, context: &str) {
    if !error.is_null() {
        let msg = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        unsafe { g_error_free(error) };
        panic!("{context} failed: {msg}");
    }
}

/// Drives the deterministic interleaving where a save has loaded v2 without the
/// cache lock while a refresh holds the cache write lock at `CalendarEvent/changes`,
/// runs `third_party_mutation` on the server, then releases the refresh.
fn run_save_refresh_interleaving(
    server: &MockServer,
    backend: &Arc<LiveCalBackend>,
    v2_ical: String,
    third_party_mutation: impl FnOnce(),
) -> Result<Option<String>, String> {
    let set_hold = server.hold_next_method("CalendarEvent/set");

    let save_backend = Arc::clone(backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");

    let refresh_backend = Arc::clone(backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    let get_after_set = server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    let get_in_load = server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);

    set_hold.release();

    get_after_set.wait_until_held(WAIT);
    get_after_set.release();
    if get_in_load.try_wait_until_held(Duration::from_secs(1)) {
        get_in_load.release();
    } else {
        drop(get_in_load);
    }

    assert!(
        save_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "save should be blocked on the cache lock while refresh holds it"
    );

    third_party_mutation();
    changes_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx.recv_timeout(WAIT).expect("save finishes");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
    save_result
}

#[test]
fn save_racing_with_refresh_does_not_leave_stale_event_in_cache() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(
            cal_id.clone(),
            "Team Standup",
            "2026-01-15T13:00:00",
            "PT30M",
        );
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        (cal_id, id)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();

    let v1_ical = backend.cached_component_ical(event_id.as_str());
    assert!(
        v1_ical.contains("SUMMARY:Team Standup"),
        "initial cached event missing summary: {v1_ical}"
    );
    let v2_ical = v1_ical.replace("SUMMARY:Team Standup", "SUMMARY:Team Standup (local)");

    let returned_ical = run_save_refresh_interleaving(&server, &backend, v2_ical, || {
        Client::connect(server.origin(), Credentials::none())
            .expect("connect third-party client")
            .event_update(
                &account_id,
                &event_id,
                json!({"description": "Remote v3 description"}),
            )
            .expect("third-party v3 edit");
    })
    .expect("save should succeed")
    .expect("new_components returned");

    assert!(
        returned_ical.contains("DESCRIPTION:Remote v3 description"),
        "new_components returned by modify_objects_sync should reflect reconciled v3:\n{returned_ical}"
    );

    // Refresh once more: incremental sync must stay consistent with v3.
    backend.refresh();
    let ical_after_refresh = backend.cached_component_ical(event_id.as_str());
    let extra_after_refresh = backend.cached_extra(event_id.as_str());

    assert!(
        ical_after_refresh.contains("SUMMARY:Team Standup (local)"),
        "local edit missing from cache: {ical_after_refresh}"
    );
    assert!(
        ical_after_refresh.contains("DESCRIPTION:Remote v3 description"),
        "cache kept stale v2 instead of v3 after save raced with refresh:\n{ical_after_refresh}"
    );

    // Extra must keep v3 so an editor that opened v3 can save without OutOfSync.
    let (_plain, v3_stamp) = edit_base::unstamp(&ical_after_refresh);
    assert!(
        edit_base::base_for(extra_after_refresh.as_deref(), v3_stamp.as_deref()).is_ok(),
        "extra lost v3 stamp {v3_stamp:?}: extra={extra_after_refresh:?}"
    );

    // Follow-up edit from the v3 copy succeeds cleanly and preserves both properties.
    let v4_ical =
        ical_after_refresh.replace("SUMMARY:Team Standup (local)", "SUMMARY:Team Standup (v4)");
    backend
        .modify_event(&v4_ical)
        .expect("edit from v3 copy should succeed without OutOfSync");
    let final_ical = backend.cached_component_ical(event_id.as_str());
    assert!(final_ical.contains("SUMMARY:Team Standup (v4)"));
    assert!(final_ical.contains("DESCRIPTION:Remote v3 description"));
}

#[test]
fn save_racing_with_refresh_removes_event_deleted_remotely() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event = CalendarEvent::simple(
            cal_id.clone(),
            "Sprint Review",
            "2026-01-16T15:00:00",
            "PT1H",
        );
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        (cal_id, id)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();

    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace("SUMMARY:Sprint Review", "SUMMARY:Sprint Review (local)");

    run_save_refresh_interleaving(&server, &backend, v2_ical, || {
        Client::connect(server.origin(), Credentials::none())
            .expect("connect third-party client")
            .event_destroy(&account_id, &event_id)
            .expect("third-party event delete");
    })
    .expect("save should complete");

    backend.refresh();
    assert!(
        backend
            .try_cached_component_ical(event_id.as_str())
            .is_none(),
        "cache kept a zombie event after remote delete raced with save"
    );
}

/// Drives the deterministic interleaving where a create has saved and loaded v1
/// without the cache lock while a refresh holds the cache write lock at
/// `CalendarEvent/changes`, runs `third_party_mutation` on the newly assigned ID,
/// then releases the refresh.
fn run_create_refresh_interleaving(
    server: &MockServer,
    account_id: &jmap_proto::Id,
    backend: &Arc<LiveCalBackend>,
    new_ical: String,
    third_party_mutation: impl FnOnce(&jmap_proto::Id),
) -> Result<(String, Option<String>), String> {
    let set_hold = server.hold_next_method("CalendarEvent/set");

    let create_backend = Arc::clone(backend);
    let (create_tx, create_rx) = mpsc::channel();
    let create_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the duration of the worker call.
        unsafe { g_object_ref(create_backend.raw.cast()) };
        let result = create_backend.create_event(&new_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(create_backend.raw.cast()) };
        create_tx.send(result).expect("send create result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");

    let refresh_backend = Arc::clone(backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the duration of the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    let get_after_set = server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    let get_in_load = server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);

    set_hold.release();

    get_after_set.wait_until_held(WAIT);
    get_after_set.release();
    if get_in_load.try_wait_until_held(Duration::from_secs(1)) {
        get_in_load.release();
    } else {
        drop(get_in_load);
    }

    assert!(
        create_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "create should be blocked on the cache lock while refresh holds it"
    );

    let created_id = server.with_account(account_id.clone(), |account| {
        account
            .calendar_events
            .iter()
            .next()
            .map(|(id, _)| id.clone())
            .expect("created event present on mock server")
    });

    third_party_mutation(&created_id);
    changes_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let create_result = create_rx.recv_timeout(WAIT).expect("create finishes");
    create_thread.join().expect("create thread joins");
    refresh_thread.join().expect("refresh thread joins");
    create_result
}

#[test]
fn create_racing_with_refresh_does_not_leave_stale_event_in_cache() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let calendar_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Personal", true)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();

    let new_ical = "BEGIN:VEVENT\r\nUID:local-create-event-1@localhost\r\nSUMMARY:Design Review\r\nDTSTART:20260117T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n".to_owned();

    let (created_uid, returned_ical) =
        run_create_refresh_interleaving(&server, &account_id, &backend, new_ical, |created_id| {
            Client::connect(server.origin(), Credentials::none())
                .expect("connect third-party client")
                .event_update(
                    &account_id,
                    created_id,
                    json!({"description": "Remote v2 description"}),
                )
                .expect("third-party v2 edit");
        })
        .expect("create should succeed");
    let returned_ical = returned_ical.expect("new_components returned");

    assert_ne!(
        created_uid, "local-create-event-1@localhost",
        "server should assign a new identifier"
    );
    assert!(
        returned_ical.contains("DESCRIPTION:Remote v2 description"),
        "new_components returned by create_objects_sync should reflect reconciled v2:\n{returned_ical}"
    );

    backend.refresh();
    let ical_after_refresh = backend.cached_component_ical(&created_uid);
    let extra_after_refresh = backend.cached_extra(&created_uid);

    assert!(
        ical_after_refresh.contains("SUMMARY:Design Review"),
        "created summary missing from cache: {ical_after_refresh}"
    );
    assert!(
        ical_after_refresh.contains("DESCRIPTION:Remote v2 description"),
        "cache kept stale v1 instead of v2 after create raced with refresh:\n{ical_after_refresh}"
    );

    let (_plain, v2_stamp) = edit_base::unstamp(&ical_after_refresh);
    assert!(
        edit_base::base_for(extra_after_refresh.as_deref(), v2_stamp.as_deref()).is_ok(),
        "extra lost v2 stamp {v2_stamp:?}: extra={extra_after_refresh:?}"
    );

    let v3_ical = ical_after_refresh.replace("SUMMARY:Design Review", "SUMMARY:Design Review (v3)");
    backend
        .modify_event(&v3_ical)
        .expect("edit from v2 copy should succeed without OutOfSync");
    let final_ical = backend.cached_component_ical(&created_uid);
    assert!(final_ical.contains("SUMMARY:Design Review (v3)"));
    assert!(final_ical.contains("DESCRIPTION:Remote v2 description"));
}

#[test]
fn create_racing_with_refresh_removes_event_deleted_remotely() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let calendar_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Personal", true)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();

    let new_ical = "BEGIN:VEVENT\r\nUID:local-create-event-2@localhost\r\nSUMMARY:Cancelled Sync\r\nDTSTART:20260118T110000Z\r\nDURATION:PT30M\r\nEND:VEVENT\r\n".to_owned();

    let (created_uid, _) =
        run_create_refresh_interleaving(&server, &account_id, &backend, new_ical, |created_id| {
            Client::connect(server.origin(), Credentials::none())
                .expect("connect third-party client")
                .event_destroy(&account_id, created_id)
                .expect("third-party delete");
        })
        .expect("create should complete");

    backend.refresh();
    assert!(
        backend.try_cached_component_ical(&created_uid).is_none(),
        "cache kept a zombie event after remote delete raced with create"
    );
}
