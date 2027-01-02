// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A `JmapCalBackend` as a real `ECalMetaBackend` with an `ECalCache` on disk.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};
use std::thread::{self, ThreadId};

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_RESOURCE,
    E_SOURCE_EXTENSION_SECURITY, EBackend, ECalBackend, ECalCache, ECalMetaBackend,
    I_CAL_VEVENT_COMPONENT, e_backend_set_online, e_cal_backend_set_cache_dir,
    e_cal_backend_set_writable, e_cal_cache_get_component_as_string, e_cal_cache_new,
    e_cal_cache_search_ids, e_cal_component_id_free, e_cal_component_id_get_rid,
    e_cal_component_id_get_uid, e_cal_meta_backend_refresh_sync, e_cal_meta_backend_set_cache,
    e_cal_meta_backend_set_connected_writable, e_cal_meta_backend_set_ever_connected,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_resource_set_identity, e_source_security_set_secure,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free_full, gchar};
use gobject_sys::{g_object_new, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);
/// Held while a directory comes or goes, because the last one takes its parent with it.
static DIRS: Mutex<()> = Mutex::new(());

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        // A backend reads the notes in the directories beside its own one. Those of a stopped
        // test process can name the port of this one.
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{label}-{}", std::process::id()))
            .join(id.to_string());
        let _dirs = DIRS.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _dirs = DIRS.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = self.0.parent().map(std::fs::remove_dir);
    }
}

/// Owned `JmapCalBackend` registered as a real `ECalMetaBackend` GObject
/// with a SQLite `ECalCache` and live `CalSync` connection.
pub struct LiveCalBackend {
    pub raw: *mut ECalMetaBackend,
    pub cache: *mut ECalCache,
    _source: OwnedSource,
    _dir: TempDir,
}

// SAFETY: `ECalMetaBackend` and `ECalCache` are refcounted GObjects designed by
// EDS for concurrent worker access with internal locks.
unsafe impl Send for LiveCalBackend {}
unsafe impl Sync for LiveCalBackend {}

impl LiveCalBackend {
    pub fn new(server: &MockServer, calendar_id: &jmap_proto::Id) -> Self {
        let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
        let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar_id.clone());
        Self::with_connection(server, Some(sync))
    }

    /// A backend that has no connection. It logs in with no credentials when it needs one.
    pub fn without_connection(server: &MockServer) -> Self {
        Self::with_connection(server, None)
    }

    fn with_connection(server: &MockServer, sync: Option<jmap_cal_sync::CalSync>) -> Self {
        init_gio_defaults();
        run_main_loop();
        let dir = TempDir::new("cal-live-backend");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-cal-live-backend");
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
        let dir_path = CString::new(dir.0.to_str().expect("utf8 path")).expect("cstring path");

        unsafe {
            // The files of an event are here. Each test server gives the same ids.
            e_cal_backend_set_cache_dir(raw.cast::<ECalBackend>(), dir_path.as_ptr());
            e_cal_meta_backend_set_cache(raw, cache);
            if let Some(sync) = sync {
                (*raw.cast::<JmapCalBackend>()).store_connection(sync);
            }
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

    /// Names the calendar in the source, as the collection backend does.
    pub fn name_calendar(&self, calendar_id: &jmap_proto::Id) {
        let id = CString::new(calendar_id.as_str()).expect("calendar id cstring");
        // SAFETY: a live source, which owns its extension, and a valid string.
        unsafe {
            let name = E_SOURCE_EXTENSION_RESOURCE.as_ptr();
            let resource = e_source_get_extension(self._source.as_ptr(), name);
            e_source_resource_set_identity(resource.cast(), id.as_ptr());
        }
    }

    pub fn refresh(&self) {
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe { e_cal_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_cal_meta_backend_refresh_sync");
        assert_eq!(ok, GTRUE, "refresh failed");
    }

    /// Runs one refresh that `cancellable` can stop; gives the error text of a failure.
    pub fn refresh_with(&self, cancellable: *mut GCancellable) -> Result<(), String> {
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe { e_cal_meta_backend_refresh_sync(self.raw, cancellable, &mut error) };
        if error.is_null() {
            return if ok == GTRUE {
                Ok(())
            } else {
                Err("no error set".to_owned())
            };
        }
        let message = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        unsafe { g_error_free(error) };
        Err(message)
    }

    /// Each component in the cache: its uid and recurrence id, and its iCalendar text.
    pub fn cached_components(&self) -> BTreeMap<String, String> {
        let mut ids: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_cal_cache_search_ids(
                self.cache,
                ptr::null(),
                &mut ids,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "e_cal_cache_search_ids");
        assert_eq!(ok, GTRUE, "the cache search failed");
        let mut components = BTreeMap::new();
        let mut link = ids;
        while !link.is_null() {
            let id = unsafe { (*link).data.cast::<eds_sys::ECalComponentId>() };
            let uid = unsafe { read_string(e_cal_component_id_get_uid(id)) }.expect("a uid");
            let rid = unsafe { e_cal_component_id_get_rid(id) };
            let mut ical: *mut gchar = ptr::null_mut();
            let c_uid = CString::new(uid.as_str()).expect("uid cstring");
            let ok = unsafe {
                e_cal_cache_get_component_as_string(
                    self.cache,
                    c_uid.as_ptr(),
                    rid,
                    &mut ical,
                    ptr::null_mut(),
                    &mut error,
                )
            };
            assert_no_gerror(error, "e_cal_cache_get_component_as_string");
            assert_eq!(ok, GTRUE, "a listed component is not in the cache");
            let key = format!("{uid} {}", unsafe { read_string(rid) }.unwrap_or_default());
            components.insert(key, unsafe { read_string(ical) }.expect("a component"));
            unsafe { g_free(ical.cast()) };
            link = unsafe { (*link).next };
        }
        unsafe { g_slist_free_full(ids, Some(e_cal_component_id_free)) };
        components
    }

    pub fn try_cached_component_ical(&self, uid: &str) -> Option<String> {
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

    pub fn cached_component_ical(&self, uid: &str) -> String {
        self.try_cached_component_ical(uid)
            .expect("component should be present in cache")
    }
}

impl Drop for LiveCalBackend {
    fn drop(&mut self) {
        // SAFETY: `self.cache` is owned by this struct; `self.raw` holds its own
        // reference until `unref_on_main_loop` disposes it.
        unsafe { g_object_unref(self.cache.cast()) };
        unref_on_main_loop(self.raw);
    }
}

pub fn assert_no_gerror(error: *mut GError, context: &str) {
    if !error.is_null() {
        let msg = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        unsafe { g_error_free(error) };
        panic!("{context} failed: {msg}");
    }
}

/// Initializes GIO's default VFS and proxy resolver once on a single thread.
///
/// Concurrent first-time calls to `g_vfs_get_default` and
/// `g_proxy_resolver_get_default` can deadlock in GLib and libproxy via a
/// lock-order inversion between the GIO module lock and the GVfs once-init.
pub fn init_gio_defaults() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // SAFETY: GIO singletons with no preconditions; pointers are borrowed.
        unsafe {
            let _ = gio_sys::g_vfs_get_default();
            let _ = gio_sys::g_proxy_resolver_get_default();
        }
    });
}

static MAIN_LOOP_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// Runs the default main context in one thread for the life of the process.
///
/// EDS starts the next operation of a backend from the main loop, when the
/// operation before it has finished.
pub fn run_main_loop() {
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

/// Drops an `ECalMetaBackend` reference on the default `GMainContext` thread.
///
/// `cal_backend_dispose` calls `g_source_remove` on EDS's 333 ms change
/// notification timeout. GLib's `g_source_remove` looks up the `GSource`
/// without taking a reference before calling `g_source_destroy`, which races
/// with `g_main_context_dispatch_unlocked` freeing that source when dispose
/// runs off the main-context thread. Real `evolution-calendar-factory` drops
/// backends on the main thread.
pub fn unref_on_main_loop(raw: *mut ECalMetaBackend) {
    let Some(&main_thread) = MAIN_LOOP_THREAD.get() else {
        // SAFETY: no main-loop thread runs in this process; caller owns one ref.
        unsafe { g_object_unref(raw.cast()) };
        return;
    };
    if main_thread == thread::current().id() {
        // SAFETY: already on the default `GMainContext` thread; caller owns one ref.
        unsafe { g_object_unref(raw.cast()) };
        return;
    }

    struct SendBackend(*mut ECalMetaBackend);
    // SAFETY: `ECalMetaBackend` is a refcounted GObject; ownership of this
    // reference transfers to the main-loop thread for `g_object_unref`.
    unsafe impl Send for SendBackend {}

    let backend = SendBackend(raw);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let unref = move || {
        let backend = backend;
        // SAFETY: caller transferred ownership of one reference to this closure.
        unsafe { g_object_unref(backend.0.cast()) };
        let _ = done_tx.send(());
    };
    // SAFETY: NULL is the default main context, iterated for the life of the
    // process by `run_main_loop`. `queue_in` always dispatches on that thread.
    unsafe {
        jmap_backend_core::invoke::queue_in(ptr::null_mut(), "drop_live_cal_backend", unref);
    }
    done_rx.recv().expect("main loop thread unreffed backend");
}
