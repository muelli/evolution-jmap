// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sign-in that arrives while a refresh falls back to a full listing, on a
//! live `ECalMetaBackend`.
//!
//! EDS runs `authenticate_sync` in its own thread. It holds the connect lock
//! of the meta backend for the disconnect and the connect. The full listing
//! of the parent class takes the same lock.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::{self, ThreadId};
use std::time::Duration;

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY, EBackend, EBackendClass, ECalBackend,
    ECalCache, ECalMetaBackend, I_CAL_VEVENT_COMPONENT, e_backend_set_online,
    e_cal_backend_set_writable, e_cal_cache_get_component_as_string, e_cal_cache_new,
    e_cal_meta_backend_refresh_sync, e_cal_meta_backend_set_cache,
    e_cal_meta_backend_set_connected_writable, e_cal_meta_backend_set_ever_connected,
    e_cal_meta_backend_set_sync_tag, e_named_parameters_free, e_named_parameters_new,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GTRUE, g_error_free, g_free, gchar};
use gobject_sys::{GTypeInstance, g_object_new, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::calendars::CalendarEvent;

const WAIT: Duration = Duration::from_secs(10);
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

/// A `JmapCalBackend` as a real `ECalMetaBackend`, with a cache and a connection.
struct LiveCalBackend {
    raw: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    _source: OwnedSource,
    _dir: TempDir,
}

// SAFETY: EDS made the backend and the cache for use from many threads.
unsafe impl Send for LiveCalBackend {}
// SAFETY: as above.
unsafe impl Sync for LiveCalBackend {}

impl LiveCalBackend {
    fn new(server: &MockServer, calendar_id: &jmap_proto::Id) -> Self {
        run_main_loop();
        let dir = TempDir::new("cal-refresh-vs-authenticate");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-cal-refresh-vs-authenticate");
        // SAFETY: a live source; each extension has the type of its setter.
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
        // SAFETY: a registered type and its construct properties.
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
        // SAFETY: a valid path and a local error slot.
        let cache = unsafe { e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_cal_cache_new");
        assert!(!cache.is_null(), "e_cal_cache_new returned NULL");

        let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
        let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar_id.clone());

        // SAFETY: `raw` is a live instance of `JmapCalBackend`.
        unsafe {
            e_cal_meta_backend_set_cache(raw, cache);
            (*raw.cast::<JmapCalBackend>()).store_connection(sync);
            e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
            e_cal_meta_backend_set_ever_connected(raw, GTRUE);
            e_cal_meta_backend_set_connected_writable(raw, GTRUE);
            // Last: this starts a refresh on another thread.
            e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
        }

        Self {
            raw,
            cache,
            _source: source,
            _dir: dir,
        }
    }

    /// Refreshes and gives the error text of a failure.
    fn refresh(&self) -> Result<(), String> {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend and a local error slot.
        let ok = unsafe { e_cal_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        let failure = take_gerror(error);
        match (ok != GFALSE, failure) {
            (true, None) => Ok(()),
            (_, failure) => Err(failure.unwrap_or_else(|| "no error text".to_owned())),
        }
    }

    /// Signs in with no credentials, as the authentication thread of EDS does.
    fn authenticate(&self) -> Result<(), String> {
        let mut error: *mut GError = ptr::null_mut();
        let mut certificate_pem: *mut gchar = ptr::null_mut();
        let mut certificate_errors = 0;
        // SAFETY: a live backend with the class of an `EBackend`, owned
        // credentials and local out-parameters.
        let result = unsafe {
            let class = (*self.raw.cast::<GTypeInstance>())
                .g_class
                .cast::<EBackendClass>();
            let authenticate_sync = (*class).authenticate_sync.expect("authenticate_sync");
            let credentials = e_named_parameters_new();
            let result = authenticate_sync(
                self.raw.cast::<EBackend>(),
                credentials,
                &mut certificate_pem,
                &mut certificate_errors,
                ptr::null_mut(),
                &mut error,
            );
            e_named_parameters_free(credentials);
            g_free(certificate_pem.cast());
            result
        };
        match take_gerror(error) {
            None if result == E_SOURCE_AUTHENTICATION_ACCEPTED => Ok(()),
            failure => Err(failure.unwrap_or_else(|| format!("authentication result {result}"))),
        }
    }

    fn has_event(&self, uid: &str) -> bool {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut text: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live cache, a valid uid and local out-parameters.
        let ok = unsafe {
            e_cal_cache_get_component_as_string(
                self.cache,
                c_uid.as_ptr(),
                ptr::null(),
                &mut text,
                ptr::null_mut(),
                &mut error,
            )
        };
        let _ = take_gerror(error);
        let found = ok != GFALSE && !text.is_null();
        // SAFETY: the call gave an owned string or NULL.
        unsafe { g_free(text.cast()) };
        found
    }
}

impl Drop for LiveCalBackend {
    fn drop(&mut self) {
        // SAFETY: this struct owns one reference to `cache`; `raw` is unreffed
        // on the default `GMainContext` thread so `cal_backend_dispose` cannot
        // race with `notify_changes_timeout_cb` dispatch.
        unsafe { g_object_unref(self.cache.cast()) };
        unref_on_main_loop(self.raw);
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

fn assert_no_gerror(error: *mut GError, context: &str) {
    if let Some(text) = take_gerror(error) {
        panic!("{context} failed: {text}");
    }
}

static MAIN_LOOP_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// Runs the default main context in one thread for the life of the process.
///
/// EDS starts the next operation of a backend from the main loop.
fn run_main_loop() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let (ready_tx, ready_rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = MAIN_LOOP_THREAD.set(thread::current().id());
            let _ = ready_tx.send(());
            loop {
                // SAFETY: NULL is the default main context.
                unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GTRUE) };
            }
        });
        ready_rx.recv().expect("main loop thread started");
    });
}

fn unref_on_main_loop(raw: *mut ECalMetaBackend) {
    let Some(&main_thread) = MAIN_LOOP_THREAD.get() else {
        // SAFETY: no main-loop thread runs; caller owns one reference.
        unsafe { g_object_unref(raw.cast()) };
        return;
    };
    if main_thread == thread::current().id() {
        // SAFETY: already on the main-loop thread; caller owns one reference.
        unsafe { g_object_unref(raw.cast()) };
        return;
    }

    struct SendBackend(*mut ECalMetaBackend);
    // SAFETY: `ECalMetaBackend` is a refcounted GObject transferred for unref.
    unsafe impl Send for SendBackend {}

    let backend = SendBackend(raw);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let unref = move || {
        let backend = backend;
        // SAFETY: caller transferred ownership of one reference.
        unsafe { g_object_unref(backend.0.cast()) };
        let _ = done_tx.send(());
    };
    // SAFETY: NULL is the default main context iterated by `run_main_loop`.
    unsafe {
        jmap_backend_core::invoke::queue_in(ptr::null_mut(), "drop_live_cal_backend", unref);
    }
    done_rx.recv().expect("main loop thread unreffed backend");
}

#[test]
fn a_sign_in_during_the_full_listing_of_a_refresh_does_not_stop_the_calendar() {
    let server = MockServer::builder().start();
    let (calendar_id, event_id) = server.with_account_mut(server.account_id(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event =
            CalendarEvent::simple(cal_id.clone(), "Only", "2026-01-15T13:00:00", "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        (cal_id, id)
    });
    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));

    // The server does not know this state, so it answers `cannotCalculateChanges`
    // and the backend lists the calendar through the parent class.
    // SAFETY: a live backend and a valid string.
    unsafe { e_cal_meta_backend_set_sync_tag(backend.raw, c"a-state-of-an-older-server".as_ptr()) };
    let changes_hold =
        server.hold_next_method_at("CalendarEvent/changes", HoldPoint::BeforeResponse);

    let refresher = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        let _ = refresh_tx.send(refresher.refresh());
    });
    changes_hold.wait_until_held(WAIT);

    // The sign-in takes the connect lock and waits in `disconnect_sync` for the
    // refresh, which is in `get_changes_sync`.
    let signer = Arc::clone(&backend);
    let (sign_in_tx, sign_in_rx) = mpsc::channel();
    let sign_in_thread = thread::spawn(move || {
        let _ = sign_in_tx.send(signer.authenticate());
    });
    thread::sleep(Duration::from_millis(500));
    changes_hold.release();

    let refreshed = refresh_rx
        .recv_timeout(WAIT)
        .expect("the refresh and the sign-in wait for each other");
    let signed_in = sign_in_rx
        .recv_timeout(WAIT)
        .expect("the sign-in did not end");
    refresh_thread.join().expect("refresh thread");
    sign_in_thread.join().expect("sign-in thread");

    assert_eq!(signed_in, Ok(()), "the sign-in failed");
    assert_eq!(refreshed, Ok(()), "the refresh failed");
    assert!(
        backend.has_event(event_id.as_str()),
        "the full listing did not reach the cache"
    );
}
