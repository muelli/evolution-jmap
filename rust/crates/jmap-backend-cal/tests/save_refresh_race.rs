// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic concurrency tests for event saves racing with refreshes on
//! a live `ECalMetaBackend` and `ECalCache`.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once, OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OPERATION_FLAG_NONE, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY, EBackend, ECalBackend,
    ECalBackendSync, ECalCache, ECalComponent, ECalMetaBackend, ESource, ESourceClass,
    I_CAL_VEVENT_COMPONENT, e_backend_set_online, e_cache_dup_key,
    e_cal_backend_schedule_custom_operation, e_cal_backend_set_writable,
    e_cal_backend_sync_create_objects, e_cal_backend_sync_modify_objects,
    e_cal_cache_get_component_as_string, e_cal_cache_get_component_extra, e_cal_cache_new,
    e_cal_component_get_as_string, e_cal_meta_backend_info_free, e_cal_meta_backend_refresh_sync,
    e_cal_meta_backend_set_cache, e_cal_meta_backend_set_connected_writable,
    e_cal_meta_backend_set_ever_connected, e_source_authentication_set_host,
    e_source_authentication_set_method, e_source_authentication_set_port, e_source_get_extension,
    e_source_get_type, e_source_get_uid, e_source_security_set_secure,
    e_util_free_nullable_object_slist,
};
use gio_sys::{G_IO_ERROR_CONNECTION_REFUSED, GCancellable, g_initable_new, g_io_error_quark};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_set_error_literal, g_slist_free,
    g_slist_free_full, g_slist_prepend, g_strdup, gboolean, gchar, gpointer,
};
use gobject_sys::{
    GObject, g_object_new, g_object_ref, g_object_unref, g_type_register_static_simple,
};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::edit_base;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

const WAIT: Duration = Duration::from_secs(30);

static MAIN_LOOP_THREAD: OnceLock<thread::ThreadId> = OnceLock::new();

/// Runs the default main context in one thread for the life of the process.
///
/// EDS ends an operation there, and only then starts the next one.
fn run_main_loop() {
    static STARTED: Once = Once::new();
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

unsafe extern "C" fn tell_the_test(
    _backend: *mut ECalBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // SAFETY: `user_data` is the boxed sender that `wait_for_the_first_refresh` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

/// Waits for the end of the refresh that `LiveCalBackend::new` starts on another thread.
///
/// Until then the server counts the requests of that refresh too, and EDS ignores a request for a refresh.
fn wait_for_the_first_refresh(backend: &LiveCalBackend) {
    run_main_loop();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let data = Box::into_raw(Box::new(done_tx));
    // SAFETY: a live backend. The operation goes to the end of its queue and takes the box once.
    unsafe {
        e_cal_backend_schedule_custom_operation(
            backend.raw.cast(),
            ptr::null_mut(),
            Some(tell_the_test),
            data.cast(),
            None,
        );
    }
    done_rx.recv_timeout(WAIT).expect("the first refresh ends");
}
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
    _source: Option<OwnedSource>,
    raw_source: *mut ESource,
    _dir: TempDir,
}

// SAFETY: `ECalMetaBackend` and `ECalCache` are refcounted GObjects designed by
// EDS for concurrent worker access with internal locks.
unsafe impl Send for LiveCalBackend {}
unsafe impl Sync for LiveCalBackend {}

const OLD_TOKEN: &str = "cal-race-old-token";
const FRESH_TOKEN: &str = "cal-race-fresh-token";

unsafe extern "C" fn scripted_token(
    source: *mut ESource,
    _cancellable: *mut GCancellable,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS calls this on a live source whose uid it owns.
    let uid = unsafe { CStr::from_ptr(e_source_get_uid(source)) }
        .to_string_lossy()
        .into_owned();
    match uid.split_once(':').map_or(uid.as_str(), |(key, _)| key) {
        "fresh" => {
            // SAFETY: caller owns out-parameters; `g_strdup` allocates a GLib string.
            unsafe {
                *token = g_strdup(c"cal-race-fresh-token".as_ptr());
                *expires_in = 3600;
            }
            GTRUE
        }
        "rejected" => {
            // SAFETY: `error` is writable; GLib copies the message literal.
            unsafe {
                g_set_error_literal(
                    error,
                    g_io_error_quark(),
                    G_IO_ERROR_CONNECTION_REFUSED,
                    c"invalid_grant".as_ptr(),
                );
            }
            GFALSE
        }
        other => panic!("unexpected scripted source uid: {other}"),
    }
}

unsafe extern "C" fn scripted_source_class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib passes the class struct for our `ESource` subclass.
    let class = unsafe { &mut *class.cast::<ESourceClass>() };
    class.get_oauth2_access_token_sync = Some(scripted_token);
}

fn scripted_source_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: unique static type name and exact `ESourceClass`/`ESource` sizes.
        let gtype = unsafe {
            g_type_register_static_simple(
                e_source_get_type(),
                c"JmapCalRaceScriptedOAuth2Source".as_ptr(),
                size_of::<ESourceClass>() as u32,
                Some(scripted_source_class_init),
                size_of::<ESource>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "registering scripted source type failed");
        gtype
    })
}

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
            e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
            e_cal_meta_backend_set_ever_connected(raw, GTRUE);
            e_cal_meta_backend_set_connected_writable(raw, GTRUE);
            // Last: this starts a refresh on another thread.
            e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
        }

        Self {
            raw,
            cache,
            _source: Some(source),
            raw_source: ptr::null_mut(),
            _dir: dir,
        }
    }

    fn new_scripted_oauth2(
        uid: &str,
        server: &MockServer,
        calendar_id: &jmap_proto::Id,
        token: &str,
    ) -> Self {
        let dir = TempDir::new("cal-save-refresh-race-oauth2");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let c_uid = CString::new(uid).unwrap();
        let mut source_err: *mut GError = ptr::null_mut();
        // SAFETY: `ESource` subclass is `GInitable`, property list is NUL-terminated.
        let source = unsafe {
            g_initable_new(
                scripted_source_type(),
                ptr::null_mut(),
                &mut source_err,
                c"uid".as_ptr(),
                c_uid.as_ptr(),
                ptr::null::<c_char>(),
            )
        }
        .cast::<ESource>();
        assert_no_gerror(source_err, "scripted ESource");
        assert!(!source.is_null());

        // SAFETY: live source; extensions are owned by the source.
        unsafe {
            let _ = e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            e_source_authentication_set_method(auth.cast(), c"OAuth2".as_ptr());
            let sec = e_source_get_extension(source, E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), GFALSE);
        }

        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: registered type and valid construct properties.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source,
                c"kind".as_ptr(),
                I_CAL_VEVENT_COMPONENT,
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<ECalMetaBackend>();
        assert!(!raw.is_null());

        let db_path = CString::new(dir.0.join("cache.db").to_str().expect("utf8 path"))
            .expect("cstring path");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid path and writable error pointer.
        let cache = unsafe { e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_cal_cache_new");
        assert!(!cache.is_null());

        let client =
            Client::connect(server.origin(), Credentials::bearer(token)).expect("client connect");
        let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar_id.clone());

        // SAFETY: live backend and cache.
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
            _source: None,
            raw_source: source,
            _dir: dir,
        }
    }

    /// Runs one refresh; gives the error text of a failure.
    fn try_refresh(&self) -> Result<(), String> {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend and writable error out-parameter.
        let ok = unsafe { e_cal_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        if error.is_null() {
            return if ok == GTRUE {
                Ok(())
            } else {
                Err("no error set".to_owned())
            };
        }
        // SAFETY: EDS sets a valid GError with a NUL-terminated message.
        let message = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: the error is ours to free.
        unsafe { g_error_free(error) };
        Err(message)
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

    /// The sync tag that the last refresh stored in the cache.
    fn sync_tag(&self) -> CString {
        // SAFETY: live cache; the key name is a NUL-terminated literal.
        let raw = unsafe {
            e_cache_dup_key(
                self.cache.cast(),
                c"ecmb::sync-tag".as_ptr(),
                ptr::null_mut(),
            )
        };
        // SAFETY: `raw` is an owned GLib string or NULL.
        let tag = unsafe { read_string(raw) }.expect("a refresh stored a sync tag");
        // SAFETY: frees the string that `e_cache_dup_key` returned.
        unsafe { g_free(raw.cast()) };
        CString::new(tag).expect("tag cstring")
    }

    /// The UIDs that `get_changes_sync` reports as modified since `tag`.
    fn modified_since(&self, tag: &CStr) -> Vec<String> {
        let mut new_tag: *mut gchar = ptr::null_mut();
        let mut repeat: gboolean = GFALSE;
        let mut created: *mut GSList = ptr::null_mut();
        let mut modified: *mut GSList = ptr::null_mut();
        let mut removed: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the instance class of a live backend is an `ECalMetaBackendClass`.
        let get_changes = unsafe {
            (*(*self.raw.cast::<gobject_sys::GTypeInstance>())
                .g_class
                .cast::<eds_sys::ECalMetaBackendClass>())
            .get_changes_sync
            .expect("get_changes_sync")
        };
        // SAFETY: live backend, valid tag and writable out-parameters.
        let ok = unsafe {
            get_changes(
                self.raw,
                tag.as_ptr(),
                GFALSE,
                &mut new_tag,
                &mut repeat,
                &mut created,
                &mut modified,
                &mut removed,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "get_changes_sync");
        assert_eq!(ok, GTRUE, "get_changes_sync failed");
        let mut uids = Vec::new();
        let mut link = modified;
        while !link.is_null() {
            // SAFETY: the list holds `ECalMetaBackendInfo` nodes with GLib strings.
            unsafe {
                let info = (*link).data.cast::<eds_sys::ECalMetaBackendInfo>();
                uids.extend(read_string((*info).uid));
                link = (*link).next;
            }
        }
        // SAFETY: frees what the vfunc returned.
        unsafe {
            g_free(new_tag.cast());
            g_slist_free_full(created, Some(e_cal_meta_backend_info_free));
            g_slist_free_full(modified, Some(e_cal_meta_backend_info_free));
            g_slist_free_full(removed, Some(e_cal_meta_backend_info_free));
        }
        uids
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
        // SAFETY: this struct owns one reference to `cache`; `raw` is unreffed
        // on the default `GMainContext` thread so `cal_backend_dispose` cannot
        // race with `notify_changes_timeout_cb` dispatch.
        unsafe { g_object_unref(self.cache.cast()) };
        unref_on_main_loop(self.raw);
        if !self.raw_source.is_null() {
            // SAFETY: this struct owns one reference to `raw_source`.
            unsafe { g_object_unref(self.raw_source.cast::<GObject>()) };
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
    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);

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

    set_hold.release();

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
    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);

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

    set_hold.release();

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

#[test]
fn create_objects_without_a_concurrent_refresh_succeeds_without_reconcile() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let calendar_id = server.with_account_mut(account_id, |account| {
        account.seed_calendar("Personal", true)
    });

    let backend = LiveCalBackend::new(&server, &calendar_id);
    wait_for_the_first_refresh(&backend);
    backend.refresh();

    let requests = server.api_requests();
    let new_ical = "BEGIN:VEVENT\r\nUID:local-no-race@localhost\r\nSUMMARY:Solo Create\r\nDTSTART:20260119T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n";
    let (created_uid, returned_ical) = backend
        .create_event(new_ical)
        .expect("create without race should succeed");
    // The search for the UID, and the create with its read. A reconcile reads one more time.
    assert_eq!(server.api_requests() - requests, 2);
    assert!(
        returned_ical
            .expect("new_components returned")
            .contains("SUMMARY:Solo Create")
    );
    assert!(
        backend
            .cached_component_ical(&created_uid)
            .contains("SUMMARY:Solo Create")
    );
}

/// `/changes` can leave out an object that was created and destroyed since the old
/// state (RFC 8620 section 5.2).
#[test]
fn an_event_that_leaves_the_calendar_before_the_next_refresh_goes() {
    for case in ["deleted", "moved"] {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (calendar_id, other) = server.with_account_mut(account_id.clone(), |account| {
            (
                account.seed_calendar("Personal", true),
                account.seed_calendar("Work", false),
            )
        });
        let backend = LiveCalBackend::new(&server, &calendar_id);
        backend.refresh();
        let new_ical = "BEGIN:VEVENT\r\nUID:local-short@localhost\r\nSUMMARY:Short\r\nDTSTART:20260119T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n";
        let (uid, _) = backend.create_event(new_ical).expect("create");

        let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
        let id = jmap_proto::Id::new(&uid);
        if case == "deleted" {
            client
                .event_destroy(&account_id, &id)
                .expect("remote delete");
        } else {
            let patch = json!({ "calendarIds": { other.as_str(): true } });
            client
                .event_update(&account_id, &id, patch)
                .expect("remote move");
        }
        backend.refresh();

        assert_eq!(backend.try_cached_component_ical(&uid), None, "{case}");
    }
}

/// The refresh after a create reads the new event one time, and the refresh after it not again.
#[test]
fn a_new_event_is_asked_for_until_the_next_refresh_only() {
    let server = MockServer::builder().start();
    let (calendar_id, _) = seed_standup(&server);
    let backend = LiveCalBackend::new(&server, &calendar_id);
    backend.refresh();
    let new_ical = "BEGIN:VEVENT\r\nUID:local-stays@localhost\r\nSUMMARY:Stays\r\nDTSTART:20260119T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n";
    let (uid, _) = backend.create_event(new_ical).expect("create");
    assert!(backend.sync_tag().to_string_lossy().contains(&uid));

    backend.refresh();

    assert!(!backend.sync_tag().to_string_lossy().contains(&uid));
    assert!(backend.try_cached_component_ical(&uid).is_some());
}

/// EDS removes the row of the `UID` that a new event has in its text. That `UID` can be the id
/// of a different event that a refresh stored during the save.
#[test]
fn a_refresh_during_a_create_keeps_the_event_with_the_id_of_the_new_one() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let calendar_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Personal", true)
    });
    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
    let zoe = CalendarEvent::simple(calendar_id, "Zoe", "2026-01-15T13:00:00", "PT30M");
    let zoe = client
        .event_create(&account_id, &zoe)
        .expect("another client creates Zoe")
        .id
        .expect("an id");

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let text = format!(
        "BEGIN:VEVENT\r\nUID:{}\r\nSUMMARY:Dora\r\nDTSTART:20260119T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n",
        zoe.as_str()
    );
    let create_backend = Arc::clone(&backend);
    let creating = thread::spawn(move || create_backend.create_event(&text));
    set_hold.wait_until_held(WAIT);
    backend.refresh();
    assert!(backend.try_cached_component_ical(zoe.as_str()).is_some());
    set_hold.release();
    let (dora, _) = creating.join().expect("the thread ends").expect("create");

    for (id, name) in [(zoe.as_str(), "Zoe"), (dora.as_str(), "Dora")] {
        let cached = backend.try_cached_component_ical(id).unwrap_or_default();
        assert!(cached.contains(name), "{name}: {cached:?}");
    }
}

#[test]
fn create_and_modify_on_server_error_return_early_without_reconciling() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(cal.clone(), "Initial", "2026-01-19T10:00:00", "PT1H");
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = LiveCalBackend::new(&server, &calendar_id);
    wait_for_the_first_refresh(&backend);
    backend.refresh();
    let cached_ical = backend.cached_component_ical(event_id.as_str());

    // Remove the account on the server so CalendarEvent/set fails with accountNotFound.
    server.state().lock().unwrap().accounts.remove(&account_id);

    let requests = server.api_requests();
    let create_err = backend
        .create_event(
            "BEGIN:VEVENT\r\nUID:readonly-create@localhost\r\nSUMMARY:Blocked\r\nDTSTART:20260120T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n",
        )
        .expect_err("create on missing account must fail");
    assert!(!create_err.is_empty());

    let modify_err = backend
        .modify_event(&cached_ical.replace("SUMMARY:Initial", "SUMMARY:Blocked Edit"))
        .expect_err("modify on missing account must fail");
    assert!(!modify_err.is_empty());
    // One request for each save: its first one fails.
    assert_eq!(server.api_requests() - requests, 2);
}

#[test]
fn modify_race_handles_disconnect_before_reconcile_without_crashing() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(
            cal.clone(),
            "Disconnect Reconcile",
            "2026-01-21T10:00:00",
            "PT1H",
        );
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace(
        "SUMMARY:Disconnect Reconcile",
        "SUMMARY:Disconnect Reconcile (v2)",
    );

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");
    let refresh_backend = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    set_hold.release();

    assert!(save_rx.recv_timeout(Duration::from_millis(100)).is_err());

    Client::connect(server.origin(), Credentials::none())
        .expect("connect third-party")
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "Remote v3 before disconnect"}),
        )
        .expect("third-party edit");

    // Hold the refresh's CalendarEvent/get, then drop the backend connection so
    // `load_component_for_reconcile` hits the disconnected arm after refresh finishes.
    let refresh_get_hold =
        server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    // Drop the connection in a background thread because refresh holds the session
    // read lock while its CalendarEvent/get is in flight.
    let drop_backend = Arc::clone(&backend);
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let drop_thread = thread::spawn(move || {
        // SAFETY: `drop_backend.raw` is a live `JmapCalBackend`.
        unsafe { (*drop_backend.raw.cast::<JmapCalBackend>()).drop_connection() };
        dropped_tx.send(()).expect("notify dropped");
    });
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    dropped_rx.recv_timeout(WAIT).expect("connection dropped");
    let save_result = save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save completed despite disconnect before reconcile");
    assert!(save_result.is_some());
    drop_thread.join().expect("drop thread joins");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
}

#[test]
fn modify_race_handles_reconcile_load_server_error_without_crashing() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(
            cal.clone(),
            "Error Reconcile",
            "2026-01-23T10:00:00",
            "PT1H",
        );
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace("SUMMARY:Error Reconcile", "SUMMARY:Error Reconcile (v2)");

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");
    let refresh_backend = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    set_hold.release();

    assert!(save_rx.recv_timeout(Duration::from_millis(100)).is_err());

    Client::connect(server.origin(), Credentials::none())
        .expect("connect third-party")
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "Remote v3 before account removal"}),
        )
        .expect("third-party edit");

    // Hold the refresh's CalendarEvent/get so we can make the subsequent reconcile
    // CalendarEvent/get fail with accountNotFound (a non-401 SyncError).
    let refresh_get_hold =
        server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    server.state().lock().unwrap().accounts.remove(&account_id);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save itself succeeded before reconcile error");
    assert!(save_result.is_some());
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
}

#[test]
fn modify_race_refreshes_oauth2_token_when_reconcile_load_hits_401() {
    let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(
            cal.clone(),
            "OAuth2 Reconcile",
            "2026-01-24T10:00:00",
            "PT1H",
        );
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = Arc::new(LiveCalBackend::new_scripted_oauth2(
        "fresh:reconcile",
        &server,
        &calendar_id,
        OLD_TOKEN,
    ));
    backend.refresh();
    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace("SUMMARY:OAuth2 Reconcile", "SUMMARY:OAuth2 Reconcile (v2)");

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");
    let refresh_backend = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    set_hold.release();

    assert!(save_rx.recv_timeout(Duration::from_millis(100)).is_err());

    Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
        .expect("connect third-party")
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "Remote v3 after token rotation"}),
        )
        .expect("third-party edit");

    // Hold the refresh's CalendarEvent/get, rotate the bearer token while it is held,
    // so only the reconcile load hits 401 and must refresh the OAuth2 token.
    let refresh_get_hold =
        server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    server.set_bearer_token(FRESH_TOKEN);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let returned_ical = save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save succeeds")
        .expect("new_components returned");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");

    assert!(
        returned_ical.contains("DESCRIPTION:Remote v3 after token rotation"),
        "reconcile did not refresh token and fetch v3:\n{returned_ical}"
    );
    let cached = backend.cached_component_ical(event_id.as_str());
    assert!(
        cached.contains("DESCRIPTION:Remote v3 after token rotation"),
        "cache did not receive reconciled v3 after OAuth2 refresh:\n{cached}"
    );
}

#[test]
fn modify_race_survives_rejected_oauth2_refresh_on_reconcile_401() {
    let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(
            cal.clone(),
            "Rejected OAuth2 Reconcile",
            "2026-01-25T10:00:00",
            "PT1H",
        );
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = Arc::new(LiveCalBackend::new_scripted_oauth2(
        "rejected:reconcile",
        &server,
        &calendar_id,
        OLD_TOKEN,
    ));
    backend.refresh();
    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace(
        "SUMMARY:Rejected OAuth2 Reconcile",
        "SUMMARY:Rejected OAuth2 Reconcile (v2)",
    );

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");
    let refresh_backend = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    set_hold.release();

    assert!(save_rx.recv_timeout(Duration::from_millis(100)).is_err());

    Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
        .expect("connect third-party")
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "Remote v3 with rejected refresh"}),
        )
        .expect("third-party edit");

    let refresh_get_hold =
        server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    server.set_bearer_token(FRESH_TOKEN);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save completed despite rejected reconcile refresh");
    assert!(save_result.is_some());
    assert!(
        server.unauthorized_responses() >= 1,
        "reconcile load must have hit 401"
    );
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
}

fn seed_standup(server: &MockServer) -> (jmap_proto::Id, jmap_proto::Id) {
    server.with_account_mut(server.account_id(), |account| {
        let cal_id = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut event =
            CalendarEvent::simple(cal_id.clone(), "Standup", "2026-01-15T13:00:00", "PT30M");
        event.id = Some(id.clone());
        event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        account.calendar_events.seed_with_id(id.clone(), event);
        (cal_id, id)
    })
}

/// A push after an own save must not report the saved event again. EDS would
/// load it again and redraw it in every open view.
#[test]
fn changes_leave_out_the_events_of_an_own_save() {
    let server = MockServer::builder().start();
    let (calendar_id, event_id) = seed_standup(&server);
    let backend = LiveCalBackend::new(&server, &calendar_id);
    backend.refresh();
    let tag = backend.sync_tag();

    let ical = backend.cached_component_ical(event_id.as_str());
    backend
        .modify_event(&ical.replace("SUMMARY:Standup", "SUMMARY:Standup (moved)"))
        .expect("own save");

    assert_eq!(backend.modified_since(&tag), Vec::<String>::new());
}

/// A change of another client after an own save still comes in.
#[test]
fn changes_keep_a_remote_edit_that_follows_an_own_save() {
    let server = MockServer::builder().start();
    let (calendar_id, event_id) = seed_standup(&server);
    let backend = LiveCalBackend::new(&server, &calendar_id);
    backend.refresh();
    let tag = backend.sync_tag();

    let ical = backend.cached_component_ical(event_id.as_str());
    backend
        .modify_event(&ical.replace("SUMMARY:Standup", "SUMMARY:Standup (moved)"))
        .expect("own save");
    Client::connect(server.origin(), Credentials::none())
        .expect("connect another client")
        .event_update(
            &server.account_id(),
            &event_id,
            json!({"description": "Remote"}),
        )
        .expect("remote edit");

    assert_eq!(
        backend.modified_since(&tag),
        vec![event_id.as_str().to_owned()]
    );
}

#[test]
fn a_failed_reconcile_load_still_lets_a_later_refresh_bring_the_remote_edit() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(
            cal.clone(),
            "Failed Reconcile",
            "2026-01-23T10:00:00",
            "PT1H",
        );
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace("SUMMARY:Failed Reconcile", "SUMMARY:Failed Reconcile (v2)");

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");
    let refresh_backend = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    set_hold.release();

    assert!(save_rx.recv_timeout(Duration::from_millis(100)).is_err());

    Client::connect(server.origin(), Credentials::none())
        .expect("connect third-party")
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "Remote v3 during the save"}),
        )
        .expect("third-party edit");

    // The refresh reads v3. Then the reload of the reconcile fails once.
    let refresh_get_hold =
        server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    server.fail_next_method_with_status("CalendarEvent/get", 500);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save itself succeeded before reconcile error");
    assert!(save_result.is_some());
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");

    backend.refresh();
    let ical = backend.cached_component_ical(event_id.as_str());
    assert!(ical.contains("SUMMARY:Failed Reconcile (v2)"), "{ical}");
    assert!(
        ical.contains("Remote v3 during the save"),
        "the cache must not keep the copy of the save after a failed reconcile: {ical}"
    );
}

#[test]
fn a_relist_that_fails_after_the_listing_is_tried_again() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar_id, event_id) = server.with_account_mut(account_id.clone(), |account| {
        let cal = account.seed_calendar("Personal", true);
        let id = account.calendar_events.alloc_id();
        let mut ev = CalendarEvent::simple(
            cal.clone(),
            "Failed Reconcile",
            "2026-01-23T10:00:00",
            "PT1H",
        );
        ev.id = Some(id.clone());
        ev.uid = Some(id.to_string());
        account.calendar_events.seed_with_id(id.clone(), ev);
        (cal, id)
    });

    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();
    let v1_ical = backend.cached_component_ical(event_id.as_str());
    let v2_ical = v1_ical.replace("SUMMARY:Failed Reconcile", "SUMMARY:Failed Reconcile (v2)");

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_event(&v2_ical);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("CalendarEvent/changes");
    let refresh_backend = Arc::clone(&backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    set_hold.release();

    assert!(save_rx.recv_timeout(Duration::from_millis(100)).is_err());

    Client::connect(server.origin(), Credentials::none())
        .expect("connect third-party")
        .event_update(
            &account_id,
            &event_id,
            json!({"description": "Remote v3 during the save"}),
        )
        .expect("third-party edit");

    // The refresh reads v3. Then the reload of the reconcile fails once.
    let refresh_get_hold =
        server.hold_next_method_at("CalendarEvent/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    server.fail_next_method_with_status("CalendarEvent/get", 500);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save itself succeeded before reconcile error");
    assert!(save_result.is_some());
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");

    // Another connection holds the write lock: the relist lists, then its cache writes fail.
    let locker = WriteLock::take(&backend._dir.0.join("cache.db"));
    let failed = backend.try_refresh();
    assert!(
        failed.is_err(),
        "the refresh under the lock must fail: {failed:?}"
    );
    drop(locker);
    backend.refresh();
    let ical = backend.cached_component_ical(event_id.as_str());
    assert!(ical.contains("SUMMARY:Failed Reconcile (v2)"), "{ical}");
    assert!(
        ical.contains("Remote v3 during the save"),
        "the cache must not keep the copy of the save after a failed reconcile: {ical}"
    );
}

#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open(filename: *const c_char, db: *mut *mut std::ffi::c_void) -> c_int;
    fn sqlite3_exec(
        db: *mut std::ffi::c_void,
        sql: *const c_char,
        callback: *const std::ffi::c_void,
        arg: *mut std::ffi::c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut std::ffi::c_void) -> c_int;
}

/// A second SQLite connection that holds the write lock of a file until the drop.
struct WriteLock(*mut std::ffi::c_void);

impl WriteLock {
    fn take(path: &std::path::Path) -> Self {
        let path = CString::new(path.to_str().expect("utf8 path")).expect("cstring path");
        let mut db = ptr::null_mut();
        // SAFETY: valid NUL-terminated path and a writable out-parameter.
        assert_eq!(
            unsafe { sqlite3_open(path.as_ptr(), &mut db) },
            0,
            "sqlite3_open"
        );
        // SAFETY: `db` is open; the SQL is NUL-terminated; no callback.
        let rc = unsafe {
            sqlite3_exec(
                db,
                c"BEGIN IMMEDIATE".as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(rc, 0, "BEGIN IMMEDIATE");
        Self(db)
    }
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        // SAFETY: `self.0` is open; closing it also rolls back the transaction.
        unsafe { sqlite3_close(self.0) };
    }
}

/// Stalwart gives no answer for a `UID` that is no id. A refresh would ask for it for good.
#[test]
fn a_refresh_during_a_create_does_not_ask_for_the_uid_of_the_new_event() {
    let server = MockServer::builder().event_get_omits_foreign_ids().start();
    let account_id = server.account_id();
    let calendar_id = server.with_account_mut(account_id, |account| {
        account.seed_calendar("Personal", true)
    });
    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let row = "0123456789abcdef0123456789abcdef01234567";
    let text = format!(
        "BEGIN:VEVENT\r\nUID:{row}\r\nSUMMARY:Dora\r\nDTSTART:20260119T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n"
    );
    let create_backend = Arc::clone(&backend);
    let creating = thread::spawn(move || create_backend.create_event(&text));
    set_hold.wait_until_held(WAIT);
    backend.refresh();
    set_hold.release();
    let (dora, _) = creating.join().expect("the thread ends").expect("create");

    let tag = backend.sync_tag().to_string_lossy().into_owned();
    assert!(!tag.contains(row), "{tag}");
    assert!(backend.try_cached_component_ical(&dora).is_some());
}

/// No event on the server has the `UID` of the text, because the event has a uid of its own.
/// The next refresh must not list the whole calendar for this.
#[test]
fn a_refresh_during_a_create_keeps_the_sync_tag_for_an_event_with_its_own_uid() {
    let server = MockServer::builder().event_get_omits_foreign_ids().start();
    let account_id = server.account_id();
    let calendar_id = server.with_account_mut(account_id, |account| {
        account.seed_calendar("Personal", true)
    });
    let backend = Arc::new(LiveCalBackend::new(&server, &calendar_id));
    backend.refresh();

    let set_hold = server.hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);
    let text = "BEGIN:VEVENT\r\nUID:zz9\r\nX-JMAP-UID:dora@example.com\r\nSUMMARY:Dora\r\nDTSTART:20260119T100000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n";
    let create_backend = Arc::clone(&backend);
    let creating = thread::spawn(move || create_backend.create_event(text));
    set_hold.wait_until_held(WAIT);
    backend.refresh();
    set_hold.release();
    let (dora, _) = creating.join().expect("the thread ends").expect("create");

    let before = server.method_calls().len();
    backend.refresh();
    let calls = server.method_calls()[before..].to_vec();
    assert!(
        calls.contains(&"CalendarEvent/changes".to_owned()),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&"CalendarEvent/query".to_owned()),
        "{calls:?}"
    );
    assert!(backend.try_cached_component_ical(&dora).is_some());
}
