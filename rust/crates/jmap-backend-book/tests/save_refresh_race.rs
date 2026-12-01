// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Deterministic concurrency tests for contact saves racing with refreshes on
//! a live `EBookMetaBackend` and `EBookCache`.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use eds_sys::compat::e_vcard_to_string_vcard_30;
use eds_sys::{
    E_CONTACT_EMAIL_1, E_CONTACT_FULL_NAME, E_CONTACT_NOTE, E_SOURCE_EXTENSION_ADDRESS_BOOK,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY, EBackend, EBookBackend,
    EBookBackendSync, EBookCache, EBookMetaBackend, EContact, e_backend_set_online,
    e_book_backend_set_writable, e_book_backend_sync_modify_contacts, e_book_cache_get_contact,
    e_book_cache_get_contact_extra, e_book_cache_new, e_book_meta_backend_refresh_sync,
    e_book_meta_backend_set_cache, e_book_meta_backend_set_connected_writable,
    e_book_meta_backend_set_ever_connected, e_contact_get_const, e_contact_set,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free_full, gchar};
use gobject_sys::{g_object_new, g_object_ref, g_object_unref};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_book_sync::edit_base;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::contacts::ContactCard;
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

/// Owned `JmapBookBackend` registered as a real `EBookMetaBackend` GObject
/// with a SQLite `EBookCache` and live `BookSync` connection.
struct LiveBookBackend {
    raw: *mut EBookMetaBackend,
    cache: *mut EBookCache,
    _source: OwnedSource,
    _dir: TempDir,
}

// SAFETY: `EBookMetaBackend` and `EBookCache` are refcounted GObjects designed
// by EDS for concurrent worker access with internal locks.
unsafe impl Send for LiveBookBackend {}
unsafe impl Sync for LiveBookBackend {}

impl LiveBookBackend {
    fn new(server: &MockServer, book_id: &jmap_proto::Id) -> Self {
        let dir = TempDir::new("book-save-refresh-race");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-book-save-refresh-race");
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
            e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
            e_book_backend_set_writable(raw.cast::<EBookBackend>(), GTRUE);
            e_book_meta_backend_set_ever_connected(raw, GTRUE);
            e_book_meta_backend_set_connected_writable(raw, GTRUE);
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
        let ok = unsafe { e_book_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_book_meta_backend_refresh_sync");
        assert_eq!(ok, GTRUE, "refresh failed");
    }

    fn try_cached_contact_vcard(&self, uid: &str) -> Option<String> {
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
        let raw_str = unsafe { e_vcard_to_string_vcard_30(contact.cast()) };
        let vcard = unsafe { read_string(raw_str) };
        unsafe {
            g_free(raw_str.cast());
            g_object_unref(contact.cast());
        }
        vcard
    }

    fn cached_contact_vcard(&self, uid: &str) -> String {
        self.try_cached_contact_vcard(uid)
            .expect("contact should be present in cache")
    }

    fn cached_contact_fields(&self, uid: &str) -> (Option<String>, Option<String>) {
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

    fn cached_extra(&self, uid: &str) -> Option<String> {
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

    fn modify_contact(&self, vcard: &str) -> Result<Option<String>, String> {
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

fn assert_no_gerror(error: *mut GError, context: &str) {
    if !error.is_null() {
        let msg = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        unsafe { g_error_free(error) };
        panic!("{context} failed: {msg}");
    }
}

fn with_field(vcard: &str, field: eds_sys::EContactField, value: &str) -> String {
    let c_vcard = CString::new(vcard).expect("vcard cstring");
    let contact = unsafe { eds_sys::e_contact_new_from_vcard(c_vcard.as_ptr()) };
    assert!(!contact.is_null(), "e_contact_new_from_vcard failed");
    let c_value = CString::new(value).expect("value cstring");
    unsafe {
        e_contact_set(contact, field, c_value.as_ptr().cast());
        let raw = e_vcard_to_string_vcard_30(contact.cast());
        let out = read_string(raw).expect("rendered vcard");
        g_free(raw.cast());
        g_object_unref(contact.cast());
        out
    }
}

/// Drives the deterministic interleaving where a save has loaded v2 without the
/// cache lock while a refresh holds the cache write lock at `ContactCard/changes`,
/// runs `third_party_mutation` on the server, then releases the refresh.
fn run_save_refresh_interleaving(
    server: &MockServer,
    backend: &Arc<LiveBookBackend>,
    v2_vcard: String,
    third_party_mutation: impl FnOnce(),
) -> Result<Option<String>, String> {
    let set_hold = server.hold_next_method("ContactCard/set");

    let save_backend = Arc::clone(backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");

    let refresh_backend = Arc::clone(backend);
    let (refresh_tx, refresh_rx) = mpsc::channel();
    let refresh_thread = thread::spawn(move || {
        unsafe { g_object_ref(refresh_backend.raw.cast()) };
        refresh_backend.refresh();
        unsafe { g_object_unref(refresh_backend.raw.cast()) };
        refresh_tx.send(()).expect("send refresh result");
    });

    changes_hold.wait_until_held(WAIT);

    let get_after_set = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    let get_in_load = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);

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
fn save_racing_with_refresh_does_not_leave_stale_contact_in_cache() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id.clone(), "Alice Adams", "alice@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book_id, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let v1_vcard = backend.cached_contact_vcard(contact_id.as_str());
    let v2_vcard = with_field(&v1_vcard, E_CONTACT_EMAIL_1, "alice@local.example");

    let returned_note = run_save_refresh_interleaving(&server, &backend, v2_vcard, || {
        Client::connect(server.origin(), Credentials::none())
            .expect("connect third-party client")
            .contact_update(
                &account_id,
                &contact_id,
                json!({"notes": {"n1": {"note": "Remote v3 note"}}}),
            )
            .expect("third-party v3 edit");
    })
    .expect("save should succeed");

    assert_eq!(
        returned_note.as_deref(),
        Some("Remote v3 note"),
        "out_contacts returned by modify_contacts_sync should reflect reconciled v3"
    );

    // Refresh once more: incremental sync must stay consistent with v3.
    backend.refresh();
    let (email_after_refresh, note_after_refresh) =
        backend.cached_contact_fields(contact_id.as_str());
    let extra_after_refresh = backend.cached_extra(contact_id.as_str());

    assert_eq!(email_after_refresh.as_deref(), Some("alice@local.example"));
    assert_eq!(
        note_after_refresh.as_deref(),
        Some("Remote v3 note"),
        "cache kept stale v2 instead of v3 after save raced with refresh"
    );

    // Extra must keep v3 so an editor that opened v3 can save without OutOfSync.
    let v3_vcard = backend.cached_contact_vcard(contact_id.as_str());
    let (_plain, v3_stamp) = edit_base::unstamp(&v3_vcard);
    assert!(
        edit_base::base_for(extra_after_refresh.as_deref(), v3_stamp.as_deref()).is_ok(),
        "extra lost v3 stamp {v3_stamp:?}: extra={extra_after_refresh:?}"
    );

    // Follow-up edit from the v3 copy succeeds cleanly and preserves both properties.
    let v4_vcard = with_field(&v3_vcard, E_CONTACT_FULL_NAME, "Alice A. Adams");
    backend
        .modify_contact(&v4_vcard)
        .expect("edit from v3 copy should succeed without OutOfSync");
    let (final_email, final_note) = backend.cached_contact_fields(contact_id.as_str());
    assert_eq!(final_email.as_deref(), Some("alice@local.example"));
    assert_eq!(final_note.as_deref(), Some("Remote v3 note"));
}

#[test]
fn save_racing_with_refresh_removes_contact_deleted_remotely() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id.clone(), "Bob Brown", "bob@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book_id, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let v1_vcard = backend.cached_contact_vcard(contact_id.as_str());
    let v2_vcard = with_field(&v1_vcard, E_CONTACT_EMAIL_1, "bob@local.example");

    run_save_refresh_interleaving(&server, &backend, v2_vcard, || {
        Client::connect(server.origin(), Credentials::none())
            .expect("connect third-party client")
            .contact_destroy(&account_id, &contact_id)
            .expect("third-party delete");
    })
    .expect("save should complete");

    backend.refresh();
    assert!(
        backend
            .try_cached_contact_vcard(contact_id.as_str())
            .is_none(),
        "cache kept a zombie contact after remote delete raced with save"
    );
}
