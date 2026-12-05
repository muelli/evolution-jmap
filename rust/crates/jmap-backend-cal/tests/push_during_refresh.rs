// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A push that arrives while a scheduled refresh runs on a live
//! `ECalMetaBackend`. EDS drops a schedule request during a refresh.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY,
    EBackend, ECalBackend, ECalCache, ECalMetaBackend, I_CAL_VEVENT_COMPONENT,
    e_backend_set_online, e_cal_backend_set_writable, e_cal_cache_get_component_as_string,
    e_cal_cache_new, e_cal_meta_backend_refresh_sync, e_cal_meta_backend_set_cache,
    e_cal_meta_backend_set_connected_writable, e_cal_meta_backend_set_ever_connected,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GTRUE, g_error_free, g_free, gchar};
use gobject_sys::{g_object_new, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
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
        run_main_loop();
        let dir = TempDir::new("cal-push-during-refresh");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-cal-push-during-refresh");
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

/// Runs the default main context in one thread for the life of the process.
///
/// EDS starts the next operation of a backend from the main loop, when the
/// operation before it has finished.
fn run_main_loop() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        thread::spawn(|| {
            loop {
                // SAFETY: NULL is the default main context.
                unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GTRUE) };
            }
        });
    });
}

/// Runs the action of the push pump.
fn push_arrives(backend: &LiveCalBackend) {
    // SAFETY: `raw` is a live backend, owned by `backend`.
    unsafe { jmap_backend_cal::backend::push_arrived(backend.raw) };
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + WAIT;
    while std::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    eprintln!("timed out: {what}");
    false
}

#[test]
fn a_push_during_a_refresh_is_not_lost() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, first, second) = server.with_account_mut(account_id.clone(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let mut seed = |title: &str| {
            let id = account.calendar_events.alloc_id();
            let mut event =
                CalendarEvent::simple(cal_id.clone(), title, "2026-01-15T13:00:00", "PT30M");
            event.id = Some(id.clone());
            event.uid = Some(format!("urn:example:event:{}", id.as_str()));
            account.calendar_events.seed_with_id(id.clone(), event);
            id
        };
        let first = seed("First");
        let second = seed("Second");
        (cal_id, first, second)
    });
    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let other = Client::connect(server.origin(), Credentials::none()).expect("second client");
    let description = |id: &jmap_proto::Id| {
        backend
            .cached_component_ical(id.as_str())
            .lines()
            .find(|line| line.starts_with("DESCRIPTION"))
            .map(|line| line.trim().to_owned())
    };

    // Change 1 and its push. The refresh stops after the server made the
    // `/changes` answer, before the client reads it.
    other
        .event_update(&account_id, &first, json!({"description": "first change"}))
        .expect("first change");
    let changes_before = count(&server, "CalendarEvent/changes");
    let hold = server.hold_next_method_at("CalendarEvent/changes", HoldPoint::BeforeResponse);
    push_arrives(&backend);
    hold.wait_until_held(WAIT);

    // Change 2 is to a different event. Its push arrives while that refresh runs.
    other
        .event_update(
            &account_id,
            &second,
            json!({"description": "second change"}),
        )
        .expect("second change");
    push_arrives(&backend);
    hold.release();

    assert!(
        wait_for("the first change in the cache", || description(&first)
            .is_some()),
        "the refresh did not finish"
    );
    let seen = wait_for("the second change in the cache", || {
        description(&second).is_some()
    });
    assert!(
        seen,
        "the push for the second change was dropped: the cache has {:?} for the second event, and {} `CalendarEvent/changes` ran after the first push",
        description(&second),
        count(&server, "CalendarEvent/changes") - changes_before,
    );
}

/// Seeds one calendar with one event and gives a backend that has it in the cache.
fn synced_backend(server: &MockServer) -> (Arc<LiveCalBackend>, jmap_proto::Id) {
    let (calendar_id, event) = server.with_account_mut(server.account_id(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event =
            CalendarEvent::simple(cal_id.clone(), "Only", "2026-01-15T13:00:00", "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        (cal_id, id)
    });
    let backend = Arc::new(LiveCalBackend::new(server, &calendar_id));
    backend.refresh();
    (backend, event)
}

/// Waits until the count of `method` calls is the same for 500 ms, then gives it.
fn settled_count(server: &MockServer, method: &str) -> usize {
    let mut last = count(server, method);
    loop {
        thread::sleep(Duration::from_millis(500));
        let now = count(server, method);
        if now == last {
            return now;
        }
        last = now;
    }
}

#[test]
fn a_push_with_no_refresh_in_progress_makes_one_refresh() {
    let server = MockServer::builder().start();
    let (backend, event) = synced_backend(&server);
    let other = Client::connect(server.origin(), Credentials::none()).expect("second client");
    other
        .event_update(
            &server.account_id(),
            &event,
            json!({"description": "changed"}),
        )
        .expect("change");
    let before = count(&server, "CalendarEvent/changes");

    push_arrives(&backend);

    assert!(
        wait_for("the change in the cache", || {
            backend
                .cached_component_ical(event.as_str())
                .contains("DESCRIPTION")
        }),
        "the push did not refresh the calendar"
    );
    assert_eq!(
        settled_count(&server, "CalendarEvent/changes") - before,
        1,
        "a push with no refresh in progress must not make a second refresh"
    );
}

#[test]
fn a_push_while_the_server_is_away_does_not_make_a_refresh_loop() {
    let server = MockServer::builder().start();
    let (backend, _event) = synced_backend(&server);
    // With no server, EDS keeps the backend offline and ends each refresh
    // before it asks for the changes.
    drop(server);
    // SAFETY: `raw` is a live backend.
    unsafe { e_backend_set_online(backend.raw.cast::<EBackend>(), GFALSE) };
    static COMPLETED: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn on_completed(_: *mut ECalMetaBackend, _: glib_sys::gpointer) {
        COMPLETED.fetch_add(1, Ordering::SeqCst);
    }
    // SAFETY: the handler has the signature of "refresh-completed".
    unsafe {
        gobject_sys::g_signal_connect_data(
            backend.raw.cast(),
            c"refresh-completed".as_ptr(),
            jmap_backend_core::callback::gcallback(
                on_completed as unsafe extern "C" fn(*mut ECalMetaBackend, glib_sys::gpointer),
            ),
            ptr::null_mut(),
            None,
            0,
        );
    }

    push_arrives(&backend);

    assert!(
        wait_for("the refresh to end", || COMPLETED.load(Ordering::SeqCst)
            >= 1),
        "no refresh ran"
    );
    let mut last = COMPLETED.load(Ordering::SeqCst);
    loop {
        thread::sleep(Duration::from_millis(500));
        let now = COMPLETED.load(Ordering::SeqCst);
        assert!(
            now <= 2,
            "one push made {now} refreshes with the server away"
        );
        if now == last {
            break;
        }
        last = now;
    }
}

fn count(server: &MockServer, method: &str) -> usize {
    server
        .method_calls()
        .iter()
        .filter(|name| name.as_str() == method)
        .count()
}
