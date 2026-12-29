// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A `JmapBookBackend` as a real `EBookMetaBackend` with an `EBookCache` on disk.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Once, mpsc};
use std::thread;
use std::time::Duration;

use eds_sys::compat::e_vcard_to_string_without_loss;
use eds_sys::{
    E_CONTACT_EMAIL_1, E_CONTACT_NOTE, E_CONTACT_UID, E_SOURCE_EXTENSION_ADDRESS_BOOK,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY, EBackend, EBookBackend,
    EBookBackendSync, EBookCache, EBookMetaBackend, EContact, e_backend_set_online,
    e_book_backend_schedule_custom_operation, e_book_backend_set_writable,
    e_book_backend_sync_create_contacts, e_book_backend_sync_modify_contacts,
    e_book_cache_get_contact, e_book_cache_get_contact_extra, e_book_cache_new,
    e_book_cache_search_uids, e_book_meta_backend_refresh_sync, e_book_meta_backend_set_cache,
    e_book_meta_backend_set_connected_writable, e_book_meta_backend_set_ever_connected,
    e_contact_get_const, e_source_authentication_set_host, e_source_authentication_set_port,
    e_source_get_extension, e_source_security_set_secure,
};
use gio_sys::GCancellable;
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free_full, gchar, gpointer,
};
use gobject_sys::{g_object_new, g_object_unref};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

/// Runs the default main context in one thread for the life of the process.
///
/// EDS ends an operation there, and only then starts the next one.
fn run_main_loop() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        thread::spawn(|| {
            loop {
                // SAFETY: NULL is the default main context.
                unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GTRUE) };
            }
        });
    });
}

unsafe extern "C" fn tell_the_test(
    _backend: *mut EBookBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // SAFETY: `user_data` is the boxed sender that `wait_for_the_first_refresh` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

/// Waits for the end of the refresh that `LiveBookBackend::new` starts on another thread.
///
/// Until then the server counts the requests of that refresh too, and EDS ignores a request for a refresh.
pub fn wait_for_the_first_refresh(backend: *mut EBookMetaBackend) {
    run_main_loop();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let data = Box::into_raw(Box::new(done_tx));
    // SAFETY: a live backend. The operation goes to the end of its queue and takes the box once.
    unsafe {
        e_book_backend_schedule_custom_operation(
            backend.cast(),
            ptr::null_mut(),
            Some(tell_the_test),
            data.cast(),
            None,
        );
    }
    done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the first refresh ends");
}

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{label}-{}-{id}", std::process::id()));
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
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Owned `JmapBookBackend` registered as a real `EBookMetaBackend` GObject
/// with a SQLite `EBookCache` and live `BookSync` connection.
pub struct LiveBookBackend {
    pub raw: *mut EBookMetaBackend,
    pub cache: *mut EBookCache,
    _source: OwnedSource,
    _dir: TempDir,
}

// SAFETY: `EBookMetaBackend` and `EBookCache` are refcounted GObjects designed
// by EDS for concurrent worker access with internal locks.
unsafe impl Send for LiveBookBackend {}
unsafe impl Sync for LiveBookBackend {}

impl LiveBookBackend {
    pub fn new(server: &MockServer, book_id: &jmap_proto::Id) -> Self {
        init_gio_defaults();
        let dir = TempDir::new("book-live-backend");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-book-live-backend");
        unsafe {
            let _ =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_ADDRESS_BOOK.as_ptr());
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), GFALSE);
        }

        let gtype = register_static::<JmapBookBackend>();
        assert_ne!(gtype, 0, "JmapBookBackend failed to register");
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<EBookMetaBackend>();
        assert!(!raw.is_null(), "g_object_new returned NULL");

        let db_path = CString::new(dir.0.join("contacts.db").to_str().expect("utf8 path"))
            .expect("cstring path");
        let mut error: *mut GError = ptr::null_mut();
        let cache = unsafe {
            e_book_cache_new(
                db_path.as_ptr(),
                source.as_ptr(),
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "e_book_cache_new");
        assert!(!cache.is_null(), "e_book_cache_new returned NULL");

        let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
        let sync = jmap_book_sync::BookSync::new(client, server.account_id(), book_id.clone());

        unsafe {
            e_book_meta_backend_set_cache(raw, cache);
            (*raw.cast::<JmapBookBackend>()).store_connection(sync);
            e_book_backend_set_writable(raw.cast::<EBookBackend>(), GTRUE);
            e_book_meta_backend_set_ever_connected(raw, GTRUE);
            e_book_meta_backend_set_connected_writable(raw, GTRUE);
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

    /// The directory of the cache database. The cache stores its photo files here.
    pub fn cache_dir(&self) -> &std::path::Path {
        self._dir.path()
    }

    pub fn refresh(&self) {
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe { e_book_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_book_meta_backend_refresh_sync");
        assert_eq!(ok, GTRUE, "refresh failed");
    }

    /// Runs one refresh that `cancellable` can stop; gives the error text of a failure.
    pub fn refresh_with(&self, cancellable: *mut GCancellable) -> Result<(), String> {
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe { e_book_meta_backend_refresh_sync(self.raw, cancellable, &mut error) };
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

    /// Each contact in the cache: its uid and its vCard, unfolded, with `<cache>` for the cache directory.
    pub fn cached_contacts(&self) -> BTreeMap<String, String> {
        let mut uids: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_book_cache_search_uids(
                self.cache,
                ptr::null(),
                &mut uids,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "e_book_cache_search_uids");
        assert_eq!(ok, GTRUE, "the cache search failed");
        let mut contacts = BTreeMap::new();
        let mut link = uids;
        while !link.is_null() {
            let uid = unsafe { read_string((*link).data.cast::<gchar>()) }.expect("a uid");
            let vcard = self
                .cached_contact_vcard(&uid)
                .replace("\r\n ", "")
                .replace(self._dir.0.to_str().expect("a UTF-8 path"), "<cache>");
            contacts.insert(uid, vcard);
            link = unsafe { (*link).next };
        }
        unsafe { g_slist_free_full(uids, Some(g_free)) };
        contacts
    }

    pub fn try_cached_contact_vcard(&self, uid: &str) -> Option<String> {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut contact: *mut EContact = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_book_cache_get_contact(
                self.cache,
                c_uid.as_ptr(),
                GFALSE,
                &mut contact,
                ptr::null_mut(),
                &mut error,
            )
        };
        if !error.is_null() {
            unsafe { g_error_free(error) };
        }
        if ok == GFALSE || contact.is_null() {
            return None;
        }
        let raw_str = unsafe { e_vcard_to_string_without_loss(contact.cast()) };
        let vcard = unsafe { read_string(raw_str) };
        unsafe {
            g_free(raw_str.cast());
            g_object_unref(contact.cast());
        }
        vcard
    }

    pub fn cached_contact_vcard(&self, uid: &str) -> String {
        self.try_cached_contact_vcard(uid)
            .expect("contact should be present in cache")
    }

    pub fn cached_contact_fields(&self, uid: &str) -> (Option<String>, Option<String>) {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut contact: *mut EContact = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_book_cache_get_contact(
                self.cache,
                c_uid.as_ptr(),
                GFALSE,
                &mut contact,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "e_book_cache_get_contact");
        assert_eq!(ok, GTRUE, "contact not in cache");
        let email = unsafe {
            let p = e_contact_get_const(contact, E_CONTACT_EMAIL_1).cast::<gchar>();
            read_string(p)
        };
        let note = unsafe {
            let p = e_contact_get_const(contact, E_CONTACT_NOTE).cast::<gchar>();
            read_string(p)
        };
        unsafe { g_object_unref(contact.cast()) };
        (email, note)
    }

    pub fn cached_extra(&self, uid: &str) -> Option<String> {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut extra: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_book_cache_get_contact_extra(
                self.cache,
                c_uid.as_ptr(),
                &mut extra,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_no_gerror(error, "e_book_cache_get_contact_extra");
        assert_eq!(ok, GTRUE, "extra not in cache");
        let value = unsafe { read_string(extra) };
        unsafe { g_free(extra.cast()) };
        value
    }

    pub fn create_contact(&self, vcard: &str) -> Result<(String, Option<String>), String> {
        let c_vcard = CString::new(vcard).expect("vcard cstring");
        let vcards = [c_vcard.as_ptr(), ptr::null()];
        let mut out_contacts: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, NULL-terminated vcard array, writable out-parameters.
        let ok = unsafe {
            e_book_backend_sync_create_contacts(
                self.raw.cast::<EBookBackendSync>(),
                vcards.as_ptr(),
                0,
                &mut out_contacts,
                ptr::null_mut(),
                &mut error,
            )
        };
        let returned = if ok == GTRUE && !out_contacts.is_null() {
            // SAFETY: `out_contacts` holds an `EContact *` allocated by EDS.
            unsafe {
                let contact = (*out_contacts).data.cast::<EContact>();
                if !contact.is_null() {
                    let uid =
                        read_string(e_contact_get_const(contact, E_CONTACT_UID).cast::<gchar>())
                            .expect("created contact has UID");
                    let note =
                        read_string(e_contact_get_const(contact, E_CONTACT_NOTE).cast::<gchar>());
                    Some((uid, note))
                } else {
                    None
                }
            }
        } else {
            None
        };
        unsafe extern "C" fn unref_obj(ptr: *mut std::ffi::c_void) {
            // SAFETY: each element in `out_contacts` is an owned `EContact` GObject.
            unsafe { g_object_unref(ptr.cast()) };
        }
        // SAFETY: frees the list and unrefs every returned `EContact`.
        unsafe {
            g_slist_free_full(out_contacts, Some(unref_obj));
        }
        if ok == GTRUE {
            assert_no_gerror(error, "create_contacts returned TRUE with error");
            Ok(returned.expect("create_contacts returned no contact"))
        } else {
            let msg = if error.is_null() {
                "unknown error".to_owned()
            } else {
                // SAFETY: non-NULL GError owned by this test.
                let s = unsafe { CStr::from_ptr((*error).message) }
                    .to_string_lossy()
                    .into_owned();
                // SAFETY: frees the owned GError once.
                unsafe { g_error_free(error) };
                s
            };
            Err(msg)
        }
    }

    pub fn modify_contact(&self, vcard: &str) -> Result<Option<String>, String> {
        let c_vcard = CString::new(vcard).expect("vcard cstring");
        let vcards = [c_vcard.as_ptr(), ptr::null()];
        let mut out_contacts: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        let ok = unsafe {
            e_book_backend_sync_modify_contacts(
                self.raw.cast::<EBookBackendSync>(),
                vcards.as_ptr(),
                0,
                &mut out_contacts,
                ptr::null_mut(),
                &mut error,
            )
        };
        let returned_note = if ok == GTRUE && !out_contacts.is_null() {
            unsafe {
                let contact = (*out_contacts).data.cast::<EContact>();
                if !contact.is_null() {
                    read_string(e_contact_get_const(contact, E_CONTACT_NOTE).cast::<gchar>())
                } else {
                    None
                }
            }
        } else {
            None
        };
        unsafe extern "C" fn unref_obj(ptr: *mut std::ffi::c_void) {
            unsafe { g_object_unref(ptr.cast()) };
        }
        unsafe {
            g_slist_free_full(out_contacts, Some(unref_obj));
        }
        if ok == GTRUE {
            assert_no_gerror(error, "modify_contacts returned TRUE with error");
            Ok(returned_note)
        } else {
            let msg = if error.is_null() {
                "unknown error".to_owned()
            } else {
                let s = unsafe { CStr::from_ptr((*error).message) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { g_error_free(error) };
                s
            };
            Err(msg)
        }
    }
}

impl Drop for LiveBookBackend {
    fn drop(&mut self) {
        unsafe {
            g_object_unref(self.cache.cast());
            g_object_unref(self.raw.cast());
        }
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
