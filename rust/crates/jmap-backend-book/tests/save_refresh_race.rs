// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic concurrency tests for contact saves racing with refreshes on
//! a live `EBookMetaBackend` and `EBookCache`.

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr;
use std::sync::{Arc, Once, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::compat::e_vcard_to_string_without_loss;
use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CONTACT_EMAIL_1, E_CONTACT_FULL_NAME, E_CONTACT_NOTE, E_CONTACT_UID,
    E_OFFLINE_STATE_UNKNOWN, E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_SECURITY, EBackend, EBookBackend, EBookBackendSync, EBookCache,
    EBookMetaBackend, EContact, ESource, ESourceClass, e_backend_set_online,
    e_book_backend_schedule_custom_operation, e_book_backend_set_writable,
    e_book_backend_sync_modify_contacts, e_book_cache_get_contact, e_book_cache_new,
    e_book_cache_put_contact, e_book_cache_remove_contact, e_book_meta_backend_dup_sync_tag,
    e_book_meta_backend_info_free, e_book_meta_backend_refresh_sync,
    e_book_meta_backend_schedule_refresh, e_book_meta_backend_set_cache,
    e_book_meta_backend_set_connected_writable, e_book_meta_backend_set_ever_connected,
    e_cache_get_offline_state, e_contact_get_const, e_contact_set,
    e_source_authentication_set_host, e_source_authentication_set_method,
    e_source_authentication_set_port, e_source_get_extension, e_source_get_type, e_source_get_uid,
    e_source_security_set_secure,
};
use gio_sys::{G_IO_ERROR_CONNECTION_REFUSED, GCancellable, g_initable_new, g_io_error_quark};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_set_error_literal, g_slist_free_full,
    g_strdup, gboolean, gchar, gpointer,
};
use gobject_sys::{
    GObject, g_object_new, g_object_ref, g_object_unref, g_type_register_static_simple,
};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_book::marshal;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_book_sync::edit_base;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::contacts::ContactCard;
use serde_json::json;

mod common;
use common::live::{LiveBookBackend, TempDir, assert_no_gerror, init_gio_defaults};

const WAIT: Duration = Duration::from_secs(30);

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
fn wait_for_the_first_refresh(backend: *mut EBookMetaBackend) {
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
    done_rx.recv_timeout(WAIT).expect("the first refresh ends");
}

fn with_field(vcard: &str, field: eds_sys::EContactField, value: &str) -> String {
    let c_vcard = CString::new(vcard).expect("vcard cstring");
    let contact = unsafe { eds_sys::e_contact_new_from_vcard(c_vcard.as_ptr()) };
    assert!(!contact.is_null(), "e_contact_new_from_vcard failed");
    let c_value = CString::new(value).expect("value cstring");
    unsafe {
        e_contact_set(contact, field, c_value.as_ptr().cast());
        let raw = e_vcard_to_string_without_loss(contact.cast());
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
    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);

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

/// Drives the deterministic interleaving where a create has saved and loaded v1
/// without the cache lock while a refresh holds the cache write lock at
/// `ContactCard/changes`, runs `third_party_mutation` on the newly assigned ID,
/// then releases the refresh.
fn run_create_refresh_interleaving(
    server: &MockServer,
    account_id: &jmap_proto::Id,
    backend: &Arc<LiveBookBackend>,
    new_vcard: String,
    third_party_mutation: impl FnOnce(&jmap_proto::Id),
) -> Result<(String, Option<String>), String> {
    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);

    let create_backend = Arc::clone(backend);
    let (create_tx, create_rx) = mpsc::channel();
    let create_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the duration of the worker call.
        unsafe { g_object_ref(create_backend.raw.cast()) };
        let result = create_backend.create_contact(&new_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(create_backend.raw.cast()) };
        create_tx.send(result).expect("send create result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");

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
            .contact_cards
            .iter()
            .next()
            .map(|(id, _)| id.clone())
            .expect("created contact present on mock server")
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
fn create_racing_with_refresh_does_not_leave_stale_contact_in_cache() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let new_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-local-create-1\r\nFN:Clara Chen\r\nEMAIL:clara@local.example\r\nEND:VCARD\r\n".to_owned();

    let (created_uid, returned_note) =
        run_create_refresh_interleaving(&server, &account_id, &backend, new_vcard, |created_id| {
            Client::connect(server.origin(), Credentials::none())
                .expect("connect third-party client")
                .contact_update(
                    &account_id,
                    created_id,
                    json!({"notes": {"n1": {"note": "Remote v2 note"}}}),
                )
                .expect("third-party v2 edit");
        })
        .expect("create should succeed");

    assert_ne!(
        created_uid, "pas-id-local-create-1",
        "server should assign a new identifier"
    );
    assert_eq!(
        returned_note.as_deref(),
        Some("Remote v2 note"),
        "out_contacts returned by create_contacts_sync should reflect reconciled v2"
    );

    backend.refresh();
    let (email_after_refresh, note_after_refresh) = backend.cached_contact_fields(&created_uid);
    let extra_after_refresh = backend.cached_extra(&created_uid);

    assert_eq!(email_after_refresh.as_deref(), Some("clara@local.example"));
    assert_eq!(
        note_after_refresh.as_deref(),
        Some("Remote v2 note"),
        "cache kept stale v1 instead of v2 after create raced with refresh"
    );

    let v2_vcard = backend.cached_contact_vcard(&created_uid);
    let (_plain, v2_stamp) = edit_base::unstamp(&v2_vcard);
    assert!(
        edit_base::base_for(extra_after_refresh.as_deref(), v2_stamp.as_deref()).is_ok(),
        "extra lost v2 stamp {v2_stamp:?}: extra={extra_after_refresh:?}"
    );

    let v3_vcard = with_field(&v2_vcard, E_CONTACT_FULL_NAME, "Clara C. Chen");
    backend
        .modify_contact(&v3_vcard)
        .expect("edit from v2 copy should succeed without OutOfSync");
    let (final_email, final_note) = backend.cached_contact_fields(&created_uid);
    assert_eq!(final_email.as_deref(), Some("clara@local.example"));
    assert_eq!(final_note.as_deref(), Some("Remote v2 note"));
}

#[test]
fn create_racing_with_refresh_removes_contact_deleted_remotely() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let new_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-local-create-2\r\nFN:Dora Diaz\r\nEMAIL:dora@local.example\r\nEND:VCARD\r\n".to_owned();

    let (created_uid, _) =
        run_create_refresh_interleaving(&server, &account_id, &backend, new_vcard, |created_id| {
            Client::connect(server.origin(), Credentials::none())
                .expect("connect third-party client")
                .contact_destroy(&account_id, created_id)
                .expect("third-party delete");
        })
        .expect("create should complete");

    backend.refresh();
    assert!(
        backend.try_cached_contact_vcard(&created_uid).is_none(),
        "cache kept a zombie contact after remote delete raced with create"
    );
}

const OLD_TOKEN: &str = "book-race-old-token";
const FRESH_TOKEN: &str = "book-race-fresh-token";

unsafe extern "C" fn scripted_token(
    source: *mut ESource,
    _cancellable: *mut GCancellable,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS invokes the vfunc on a live source whose uid it owns.
    let uid = unsafe { CStr::from_ptr(e_source_get_uid(source)) }
        .to_string_lossy()
        .into_owned();
    match uid.split_once(':').map_or(uid.as_str(), |(key, _)| key) {
        "fresh" => {
            // SAFETY: caller owns out-parameters; `g_strdup` allocates a GLib string.
            unsafe {
                *token = g_strdup(c"book-race-fresh-token".as_ptr());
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
                c"JmapBookRaceScriptedOAuth2Source".as_ptr(),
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

/// Real `EBookMetaBackend` + SQLite `EBookCache` backed by a scripted OAuth 2.0 `ESource`.
struct ScriptedLiveBookBackend {
    raw: *mut EBookMetaBackend,
    cache: *mut EBookCache,
    source: *mut ESource,
    _dir: TempDir,
}

// SAFETY: `EBookMetaBackend` and `EBookCache` are thread-safe refcounted GObjects.
unsafe impl Send for ScriptedLiveBookBackend {}
unsafe impl Sync for ScriptedLiveBookBackend {}

impl ScriptedLiveBookBackend {
    fn new(uid: &str, server: &MockServer, book_id: &jmap_proto::Id, token: &str) -> Self {
        init_gio_defaults();
        let dir = TempDir::new("book-race-oauth2");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");
        let c_uid = CString::new(uid).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: `ESource` subclass is `GInitable`, property list is NUL-terminated.
        let source = unsafe {
            g_initable_new(
                scripted_source_type(),
                ptr::null_mut(),
                &mut error,
                c"uid".as_ptr(),
                c_uid.as_ptr(),
                ptr::null::<c_char>(),
            )
        }
        .cast::<ESource>();
        assert_no_gerror(error, "g_initable_new");
        assert!(!source.is_null());

        // SAFETY: live source; extensions are owned by the source.
        unsafe {
            let _ = e_source_get_extension(source, E_SOURCE_EXTENSION_ADDRESS_BOOK.as_ptr());
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            e_source_authentication_set_method(auth.cast(), c"OAuth2".as_ptr());
            let sec = e_source_get_extension(source, E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), GFALSE);
        }

        let gtype = register_static::<JmapBookBackend>();
        assert_ne!(gtype, 0, "JmapBookBackend failed to register");
        // SAFETY: registered type and valid construct properties.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source,
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<EBookMetaBackend>();
        assert!(!raw.is_null(), "g_object_new returned NULL");

        let db_path = CString::new(
            std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
                .join(format!("book-race-oauth2-{uid}-{}.db", std::process::id()))
                .to_str()
                .expect("utf8 path"),
        )
        .expect("cstring path");
        let _ = std::fs::remove_file(db_path.to_str().unwrap());
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid path, live source, and writable error out-parameter.
        let cache =
            unsafe { e_book_cache_new(db_path.as_ptr(), source, ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_book_cache_new");
        assert!(!cache.is_null());

        let client = Client::connect(server.origin(), Credentials::bearer(token)).expect("connect");
        let sync = jmap_book_sync::BookSync::new(client, server.account_id(), book_id.clone());
        // SAFETY: `raw` is a live `JmapBookBackend`.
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
            source,
            _dir: dir,
        }
    }

    fn refresh(&self) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend and writable error out-parameter.
        let ok = unsafe { e_book_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
        assert_no_gerror(error, "e_book_meta_backend_refresh_sync");
        assert_eq!(ok, GTRUE, "refresh failed");
    }

    fn try_cached_contact_vcard(&self, uid: &str) -> Option<String> {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut contact: *mut EContact = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live cache and valid out-parameters.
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
            // SAFETY: owned GError from `e_book_cache_get_contact`.
            unsafe { g_error_free(error) };
        }
        if ok == GFALSE || contact.is_null() {
            return None;
        }
        // SAFETY: live contact ref returned by cache, unreffed below.
        unsafe {
            let raw_str = e_vcard_to_string_without_loss(contact.cast());
            let vcard = read_string(raw_str);
            g_free(raw_str.cast());
            g_object_unref(contact.cast());
            vcard
        }
    }

    fn save_offline(&self, vcard: &str) {
        let contact = marshal::contact_from_vcard(vcard);
        // SAFETY: a live cache, and a contact that this function owns.
        let ok = unsafe {
            let ok = e_book_cache_put_contact(
                self.cache,
                contact,
                ptr::null(),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            marshal::contact_unref(contact);
            ok
        };
        assert_eq!(ok, GTRUE);
    }

    /// Runs the refresh of EDS that first uploads the offline changes of `uids`.
    fn upload(&self, uids: &[&str]) {
        // SAFETY: a live backend.
        unsafe { e_book_meta_backend_schedule_refresh(self.raw) };
        let end = Instant::now() + WAIT;
        for uid in uids {
            let uid = CString::new(*uid).unwrap();
            // SAFETY: a live cache and a NUL-terminated string.
            while unsafe {
                e_cache_get_offline_state(
                    self.cache.cast(),
                    uid.as_ptr(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            } != E_OFFLINE_STATE_UNKNOWN
            {
                assert!(Instant::now() < end, "{uid:?} still waits");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    fn delete_offline(&self, uid: &str) {
        let uid = CString::new(uid).unwrap();
        // SAFETY: a live cache and a NUL-terminated string.
        let ok = unsafe {
            e_book_cache_remove_contact(
                self.cache,
                uid.as_ptr(),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_eq!(ok, GTRUE);
    }

    fn cached_contact_fields(&self, uid: &str) -> (Option<String>, Option<String>) {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut contact: *mut EContact = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live cache and writable out-parameters.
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
        // SAFETY: live contact owned by this call, unreffed before returning.
        unsafe {
            let email = read_string(e_contact_get_const(contact, E_CONTACT_EMAIL_1).cast());
            let note = read_string(e_contact_get_const(contact, E_CONTACT_NOTE).cast());
            g_object_unref(contact.cast());
            (email, note)
        }
    }

    fn modify_contact(&self, vcard: &str) -> Result<Option<String>, String> {
        let c_vcard = CString::new(vcard).expect("vcard cstring");
        let vcards = [c_vcard.as_ptr(), ptr::null()];
        let mut out_contacts: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, NULL-terminated vcard array, writable out-parameters.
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
            // SAFETY: `out_contacts` holds an `EContact *` allocated by EDS.
            unsafe {
                let contact = (*out_contacts).data.cast::<EContact>();
                if !contact.is_null() {
                    read_string(e_contact_get_const(contact, E_CONTACT_NOTE).cast())
                } else {
                    None
                }
            }
        } else {
            None
        };
        unsafe extern "C" fn unref_obj(ptr: *mut std::ffi::c_void) {
            // SAFETY: each element in `out_contacts` is an owned `EContact`.
            unsafe { g_object_unref(ptr.cast()) };
        }
        // SAFETY: frees the list and unrefs each returned `EContact`.
        unsafe { g_slist_free_full(out_contacts, Some(unref_obj)) };
        if ok == GTRUE {
            assert_no_gerror(error, "modify_contacts returned TRUE with error");
            Ok(returned_note)
        } else {
            let msg = if error.is_null() {
                "unknown error".to_owned()
            } else {
                // SAFETY: owned non-NULL GError.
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
}

impl Drop for ScriptedLiveBookBackend {
    fn drop(&mut self) {
        // SAFETY: each holds one owned reference.
        unsafe {
            g_object_unref(self.cache.cast());
            g_object_unref(self.raw.cast());
            g_object_unref(self.source.cast::<GObject>());
        }
    }
}

fn modify_contacts_batch(
    backend: &LiveBookBackend,
    vcards: &[String],
) -> Result<Vec<(String, Option<String>)>, String> {
    let c_vcards: Vec<CString> = vcards
        .iter()
        .map(|v| CString::new(v.as_str()).expect("vcard cstring"))
        .collect();
    let mut ptrs: Vec<*const c_char> = c_vcards.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(ptr::null());
    let mut out_contacts: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live backend, NULL-terminated vcard array, writable out-parameters.
    let ok = unsafe {
        e_book_backend_sync_modify_contacts(
            backend.raw.cast::<EBookBackendSync>(),
            ptrs.as_ptr(),
            0,
            &mut out_contacts,
            ptr::null_mut(),
            &mut error,
        )
    };
    let mut results = Vec::new();
    if ok == GTRUE {
        let mut link = out_contacts;
        while !link.is_null() {
            // SAFETY: each element in `out_contacts` is a live `EContact *`.
            unsafe {
                let contact = (*link).data.cast::<EContact>();
                if !contact.is_null() {
                    let uid = read_string(e_contact_get_const(contact, E_CONTACT_UID).cast())
                        .expect("returned contact has UID");
                    let note = read_string(e_contact_get_const(contact, E_CONTACT_NOTE).cast());
                    results.push((uid, note));
                }
                link = (*link).next;
            }
        }
    }
    unsafe extern "C" fn unref_obj(ptr: *mut std::ffi::c_void) {
        // SAFETY: each element in `out_contacts` is an owned `EContact`.
        unsafe { g_object_unref(ptr.cast()) };
    }
    // SAFETY: frees the list and unrefs each returned `EContact`.
    unsafe { g_slist_free_full(out_contacts, Some(unref_obj)) };
    if ok == GTRUE {
        assert_no_gerror(error, "modify_contacts returned TRUE with error");
        Ok(results)
    } else {
        let msg = if error.is_null() {
            "unknown error".to_owned()
        } else {
            // SAFETY: owned non-NULL GError.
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

#[test]
fn create_contacts_without_a_concurrent_refresh_succeeds_without_reconcile() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id, |account| {
        account.seed_address_book("Personal", true)
    });

    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();

    let new_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-solo-create\r\nFN:Solo Contact\r\nEMAIL:solo@example.com\r\nEND:VCARD\r\n";
    let (created_uid, _) = backend
        .create_contact(new_vcard)
        .expect("create without race should succeed");
    assert!(
        backend
            .cached_contact_vcard(&created_uid)
            .contains("FN:Solo Contact")
    );
}

/// `/changes` can leave out an object that was created and destroyed since the old
/// state (RFC 8620 section 5.2).
#[test]
fn a_contact_that_leaves_the_book_before_the_next_refresh_goes() {
    for case in ["deleted", "moved"] {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (book_id, other) = server.with_account_mut(account_id.clone(), |account| {
            (
                account.seed_address_book("Personal", true),
                account.seed_address_book("Work", false),
            )
        });
        let backend = LiveBookBackend::new(&server, &book_id);
        backend.refresh();
        let new_vcard =
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-short\r\nFN:Short Stay\r\nEND:VCARD\r\n";
        let (uid, _) = backend.create_contact(new_vcard).expect("create");

        let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
        let id = jmap_proto::Id::new(&uid);
        if case == "deleted" {
            client
                .contact_destroy(&account_id, &id)
                .expect("remote delete");
        } else {
            let patch = json!({ "addressBookIds": { other.as_str(): true } });
            client
                .contact_update(&account_id, &id, patch)
                .expect("remote move");
        }
        backend.refresh();

        assert_eq!(backend.try_cached_contact_vcard(&uid), None, "{case}");
    }
}

/// The refresh after a create reads the new contact one time, and the refresh after it not again.
#[test]
fn a_new_contact_is_asked_for_until_the_next_refresh_only() {
    let server = MockServer::builder().start();
    let (book_id, _) = seed_alice(&server);
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    let new_vcard =
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-stays\r\nFN:Long Stay\r\nEND:VCARD\r\n";
    let (uid, _) = backend.create_contact(new_vcard).expect("create");
    assert!(sync_tag(&backend).to_string_lossy().contains(&uid));

    backend.refresh();

    assert!(!sync_tag(&backend).to_string_lossy().contains(&uid));
    assert!(backend.try_cached_contact_vcard(&uid).is_some());
}

/// EDS removes the row of the `UID` that a new contact has in its text. That `UID` can be the id
/// of a different contact that a refresh stored during the save.
#[test]
fn a_refresh_during_a_create_keeps_the_contact_with_the_id_of_the_new_one() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });
    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    wait_for_the_first_refresh(backend.raw);
    backend.refresh();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connect");
    let zoe = ContactCard::simple(book_id, "Zoe Zane", "zoe@example.com");
    let zoe = client
        .contact_create(&account_id, &zoe)
        .expect("another client creates Zoe")
        .id
        .expect("an id");

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let text = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{}\r\nFN:Dora Dean\r\nEND:VCARD\r\n",
        zoe.as_str()
    );
    let create_backend = Arc::clone(&backend);
    let creating = thread::spawn(move || create_backend.create_contact(&text));
    set_hold.wait_until_held(WAIT);
    backend.refresh();
    assert!(backend.try_cached_contact_vcard(zoe.as_str()).is_some());
    set_hold.release();
    let (dora, _) = creating.join().expect("the thread ends").expect("create");

    // The backend asks for a refresh itself.
    let end = std::time::Instant::now() + WAIT;
    while backend.try_cached_contact_vcard(zoe.as_str()).is_none()
        && std::time::Instant::now() < end
    {
        thread::sleep(Duration::from_millis(10));
    }
    for (id, name) in [(zoe.as_str(), "Zoe"), (dora.as_str(), "Dora")] {
        let cached = backend.try_cached_contact_vcard(id).unwrap_or_default();
        assert!(cached.contains(name), "{name}: {cached:?}");
    }
}

#[test]
fn create_and_modify_on_server_error_return_early_without_reconciling() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "Initial Name", "init@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });

    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    let cached_vcard = backend.cached_contact_vcard(contact_id.as_str());

    // Remove the account on the server so ContactCard/set fails with accountNotFound.
    server.state().lock().unwrap().accounts.remove(&account_id);

    let create_err = backend
        .create_contact(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id-blocked\r\nFN:Blocked\r\nEND:VCARD\r\n",
        )
        .expect_err("create on missing account must fail");
    assert!(!create_err.is_empty());

    let modify_err = backend
        .modify_contact(&with_field(
            &cached_vcard,
            E_CONTACT_FULL_NAME,
            "Blocked Edit",
        ))
        .expect_err("modify on missing account must fail");
    assert!(!modify_err.is_empty());
}

/// The first contact of the batch is on the server, although the batch fails.
#[test]
fn a_batch_that_fails_reconciles_its_saved_contact() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "Alpha One", "a@example.com");
        card.id = Some(id.clone());
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    let cached = backend.cached_contact_vcard(id.as_str());
    let edited = with_field(&cached, E_CONTACT_EMAIL_1, "a@local.example");
    let unknown = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:C99\r\nFN:Nobody\r\nEND:VCARD\r\n".to_owned();

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    thread::scope(|scope| {
        let save = scope.spawn(|| modify_contacts_batch(&backend, &[edited, unknown]));
        set_hold.wait_until_held(WAIT);
        let changes_hold = server.hold_next_method("ContactCard/changes");
        let refresh = scope.spawn(|| backend.refresh());
        changes_hold.wait_until_held(WAIT);
        set_hold.release();
        // The save now waits for the cache lock of the refresh.
        thread::sleep(Duration::from_millis(200));
        assert!(!save.is_finished());
        Client::connect(server.origin(), Credentials::none())
            .expect("connected")
            .contact_update(
                &account_id,
                &id,
                json!({"notes": {"n1": {"note": "Remote note"}}}),
            )
            .expect("remote edit");
        changes_hold.release();
        refresh.join().expect("the refresh");
        save.join()
            .expect("the save")
            .expect_err("the second contact is unknown");
    });

    backend.refresh();
    let cached = backend.cached_contact_vcard(id.as_str());
    assert!(cached.contains("a@local.example"), "{cached}");
    assert!(cached.contains("Remote note"), "{cached}");
}

#[test]
fn batch_modify_racing_with_refresh_reconciles_both_contacts() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, id_a, id_b) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id_a = account.contact_cards.alloc_id();
        let mut card_a = ContactCard::simple(book.clone(), "Alpha One", "a@example.com");
        card_a.id = Some(id_a.clone());
        card_a.uid = Some(format!("urn:example:card:{}", id_a.as_str()));
        account.contact_cards.seed_with_id(id_a.clone(), card_a);

        let id_b = account.contact_cards.alloc_id();
        let mut card_b = ContactCard::simple(book.clone(), "Beta Two", "b@example.com");
        card_b.id = Some(id_b.clone());
        card_b.uid = Some(format!("urn:example:card:{}", id_b.as_str()));
        account.contact_cards.seed_with_id(id_b.clone(), card_b);
        (book, id_a, id_b)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();

    let v2_a = with_field(
        &backend.cached_contact_vcard(id_a.as_str()),
        E_CONTACT_EMAIL_1,
        "a@local.example",
    );
    let v2_b = with_field(
        &backend.cached_contact_vcard(id_b.as_str()),
        E_CONTACT_EMAIL_1,
        "b@local.example",
    );

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = modify_contacts_batch(&save_backend, &[v2_a, v2_b]);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send batch save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");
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

    // Release the first ContactCard/set and wait for both post-set loads of
    // contact A to finish so EDS is blocked on the cache write lock held by
    // refresh before processing contact B.
    set_hold.release();
    assert!(
        save_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "batch modify should wait for the cache lock held by refresh"
    );

    let third_party = Client::connect(server.origin(), Credentials::none()).expect("third-party");
    third_party
        .contact_update(
            &account_id,
            &id_a,
            json!({"notes": {"n1": {"note": "Remote A v3"}}}),
        )
        .expect("remote edit A");
    third_party
        .contact_update(
            &account_id,
            &id_b,
            json!({"notes": {"n1": {"note": "Remote B v3"}}}),
        )
        .expect("remote edit B");
    changes_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let returned = save_rx
        .recv_timeout(WAIT)
        .expect("batch save finishes")
        .expect("batch save succeeds");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");

    assert_eq!(returned.len(), 2);
    assert!(
        returned
            .iter()
            .any(|(uid, note)| uid == id_a.as_str() && note.as_deref() == Some("Remote A v3")),
        "returned batch out_contacts missing reconciled A: {returned:?}"
    );
    assert!(
        returned
            .iter()
            .any(|(uid, note)| uid == id_b.as_str() && note.as_deref() == Some("Remote B v3")),
        "returned batch out_contacts missing reconciled B: {returned:?}"
    );
    assert_eq!(
        backend.cached_contact_fields(id_a.as_str()).1.as_deref(),
        Some("Remote A v3")
    );
    assert_eq!(
        backend.cached_contact_fields(id_b.as_str()).1.as_deref(),
        Some("Remote B v3")
    );
}

#[test]
fn modify_race_handles_disconnect_before_reconcile_without_crashing() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "Disconnect Reconcile", "d@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();
    let v2_vcard = with_field(
        &backend.cached_contact_vcard(contact_id.as_str()),
        E_CONTACT_EMAIL_1,
        "d@local.example",
    );

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");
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
        .contact_update(
            &account_id,
            &contact_id,
            json!({"notes": {"n1": {"note": "Remote v3 before disconnect"}}}),
        )
        .expect("third-party edit");

    // Hold the refresh's ContactCard/get, then drop the backend connection so
    // `load_contact_for_reconcile` hits the disconnected arm after refresh finishes.
    let refresh_get_hold = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    let drop_backend = Arc::clone(&backend);
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let drop_thread = thread::spawn(move || {
        // SAFETY: `drop_backend.raw` is a live `JmapBookBackend`.
        unsafe { (*drop_backend.raw.cast::<JmapBookBackend>()).drop_connection() };
        dropped_tx.send(()).expect("notify dropped");
    });
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    dropped_rx.recv_timeout(WAIT).expect("connection dropped");
    save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save completed despite disconnect before reconcile");
    drop_thread.join().expect("drop thread joins");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
}

#[test]
fn modify_race_handles_reconcile_load_server_error_without_crashing() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "Error Reconcile", "e@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();
    let v2_vcard = with_field(
        &backend.cached_contact_vcard(contact_id.as_str()),
        E_CONTACT_EMAIL_1,
        "e@local.example",
    );

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");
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
        .contact_update(
            &account_id,
            &contact_id,
            json!({"notes": {"n1": {"note": "Remote v3 before account removal"}}}),
        )
        .expect("third-party edit");

    // Hold the refresh's ContactCard/get so we can make the subsequent reconcile
    // ContactCard/get fail with accountNotFound (a non-401 SyncError).
    let refresh_get_hold = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    changes_hold.release();

    refresh_get_hold.wait_until_held(WAIT);
    server.state().lock().unwrap().accounts.remove(&account_id);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("save itself succeeded before reconcile error");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
}

/// Drives a save/refresh race on a scripted OAuth 2.0 backend and rotates the
/// server bearer token to `rotated_token` right before reconcile runs its
/// `ContactCard/get`.
fn run_oauth2_reconcile_race(
    uid: &str,
    rotated_token: &str,
    third_party_mutation: impl FnOnce(&MockServer, &jmap_proto::Id, &jmap_proto::Id),
) -> (
    MockServer,
    Arc<ScriptedLiveBookBackend>,
    jmap_proto::Id,
    Result<Option<String>, String>,
) {
    let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "OAuth2 Reconcile", "o@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });

    let backend = Arc::new(ScriptedLiveBookBackend::new(
        uid, &server, &book_id, OLD_TOKEN,
    ));
    backend.refresh();
    let v1_vcard = backend
        .try_cached_contact_vcard(contact_id.as_str())
        .expect("initial contact cached");
    let v2_vcard = with_field(&v1_vcard, E_CONTACT_EMAIL_1, "o@local.example");

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });

    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");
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

    third_party_mutation(&server, &account_id, &contact_id);

    // If the contact still exists, refresh will call ContactCard/get and we rotate
    // the bearer token while that get is held. If the contact was deleted, refresh
    // does not call ContactCard/get, so we rotate the token after changes finishes
    // (or hold ContactCard/changes before response to rotate right before reconcile).
    let contact_still_exists = server.with_account(account_id.clone(), |account| {
        account.contact_cards.get(&contact_id).is_some()
    });
    if contact_still_exists {
        let refresh_get_hold =
            server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
        changes_hold.release();
        refresh_get_hold.wait_until_held(WAIT);
        server.set_bearer_token(rotated_token);
        refresh_get_hold.release();
    } else {
        // `changes_hold` is already past HTTP auth; rotating the token before releasing
        // lets ContactCard/changes finish with `destroyed` while the following reconcile
        // ContactCard/get hits 401 and must refresh the OAuth 2.0 token.
        server.set_bearer_token(rotated_token);
        changes_hold.release();
    }

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    let save_result = save_rx.recv_timeout(WAIT).expect("save finishes");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");
    (server, backend, contact_id, save_result)
}

#[test]
fn modify_race_refreshes_oauth2_token_when_reconcile_load_hits_401() {
    let (_server, backend, contact_id, result) = run_oauth2_reconcile_race(
        "fresh:reconcile-edit",
        FRESH_TOKEN,
        |server, account_id, contact_id| {
            Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
                .expect("connect third-party")
                .contact_update(
                    account_id,
                    contact_id,
                    json!({"notes": {"n1": {"note": "Remote v3 after token rotation"}}}),
                )
                .expect("third-party edit");
        },
    );

    let returned_note = result.expect("save succeeds");
    assert_eq!(
        returned_note.as_deref(),
        Some("Remote v3 after token rotation"),
        "reconcile did not refresh token and fetch v3"
    );
    assert_eq!(
        backend
            .cached_contact_fields(contact_id.as_str())
            .1
            .as_deref(),
        Some("Remote v3 after token rotation"),
        "cache did not receive reconciled v3 after OAuth2 refresh"
    );
}

/// The server refuses the old token at the first upload of the copy.
#[test]
fn a_copy_stays_when_its_upload_needs_a_new_token_and_the_original_goes() {
    for deletes in [false, true] {
        let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
        let account_id = server.account_id();
        let (book_id, original) = server.with_account_mut(account_id.clone(), |account| {
            let book = account.seed_address_book("Personal", true);
            let id = account.contact_cards.alloc_id();
            let mut card = ContactCard::simple(book.clone(), "Dora Dean", "d@example.com");
            card.id = Some(id.clone());
            card.uid = Some("dora@example.com".to_owned());
            account.contact_cards.seed_with_id(id.clone(), card);
            (book, id)
        });
        let backend = ScriptedLiveBookBackend::new(
            &format!("fresh:copy-{deletes}"),
            &server,
            &book_id,
            OLD_TOKEN,
        );
        wait_for_the_first_refresh(backend.raw);
        backend.refresh();
        let vcard = backend
            .try_cached_contact_vcard(original.as_str())
            .expect("the contact is in the cache");
        let copy = vcard.replace(&format!("UID:{}\r\n", original.as_str()), "UID:0-copy\r\n");
        assert!(copy.contains("X-JMAP-UID"), "{copy}");
        backend.save_offline(&copy);
        let mut waiting = vec!["0-copy"];
        if deletes {
            backend.delete_offline(original.as_str());
            waiting.push(original.as_str());
        }

        server.set_bearer_token(FRESH_TOKEN);
        backend.upload(&waiting);

        let ids = server.with_account(account_id, |account| {
            account
                .contact_cards
                .iter()
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>()
        });
        assert!(server.unauthorized_responses() >= 1);
        assert_eq!(ids.len(), if deletes { 1 } else { 2 }, "{ids:?}");
        assert_eq!(ids.contains(&original), !deletes, "{ids:?}");
    }
}

#[test]
fn modify_race_removes_remotely_deleted_contact_after_oauth2_refresh_on_reconcile_401() {
    let (server, backend, contact_id, result) = run_oauth2_reconcile_race(
        "fresh:reconcile-delete",
        FRESH_TOKEN,
        |server, account_id, contact_id| {
            Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
                .expect("connect third-party")
                .contact_destroy(account_id, contact_id)
                .expect("third-party delete");
        },
    );

    result.expect("save completes");
    assert!(
        server.unauthorized_responses() >= 1,
        "reconcile load must have hit 401 before retrying"
    );
    assert!(
        backend
            .try_cached_contact_vcard(contact_id.as_str())
            .is_none(),
        "reconcile did not remove zombie contact after OAuth2 refresh returned NotFound"
    );
}

#[test]
fn modify_race_survives_error_on_reconcile_retry_after_oauth2_refresh() {
    // Rotate server token to one that neither OLD_TOKEN nor FRESH_TOKEN matches,
    // so the retry after OAuth 2.0 refresh fails once instead of looping.
    let (server, _backend, _contact_id, result) = run_oauth2_reconcile_race(
        "fresh:reconcile-retry-fail",
        "book-race-other-token",
        |server, account_id, contact_id| {
            Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
                .expect("connect third-party")
                .contact_update(
                    account_id,
                    contact_id,
                    json!({"notes": {"n1": {"note": "Remote v3 with rejected retry token"}}}),
                )
                .expect("third-party edit");
        },
    );

    result.expect("save completed despite reconcile retry failure");
    assert_eq!(
        server.unauthorized_responses(),
        2,
        "reconcile must try once with old token and once with refreshed token, then stop"
    );
}

#[test]
fn modify_race_survives_rejected_oauth2_refresh_on_reconcile_401() {
    let (server, _backend, _contact_id, result) = run_oauth2_reconcile_race(
        "rejected:reconcile-reject",
        FRESH_TOKEN,
        |server, account_id, contact_id| {
            Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
                .expect("connect third-party")
                .contact_update(
                    account_id,
                    contact_id,
                    json!({"notes": {"n1": {"note": "Remote v3 with rejected refresh"}}}),
                )
                .expect("third-party edit");
        },
    );

    result.expect("save completed despite rejected reconcile refresh");
    assert!(
        server.unauthorized_responses() >= 1,
        "reconcile load must have hit 401"
    );
}

fn seed_alice(server: &MockServer) -> (jmap_proto::Id, jmap_proto::Id) {
    server.with_account_mut(server.account_id(), |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id.clone(), "Alice Adams", "alice@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book_id, id)
    })
}

/// The sync tag that the last refresh of `backend` stored.
fn sync_tag(backend: &LiveBookBackend) -> CString {
    // SAFETY: live backend; the call gives an owned string or NULL.
    let raw = unsafe { e_book_meta_backend_dup_sync_tag(backend.raw) };
    // SAFETY: `raw` is an owned GLib string or NULL.
    let tag = unsafe { read_string(raw) }.expect("a refresh stored a sync tag");
    // SAFETY: frees the string that `e_book_meta_backend_dup_sync_tag` returned.
    unsafe { g_free(raw.cast()) };
    CString::new(tag).expect("tag cstring")
}

/// The UIDs that `get_changes_sync` of `backend` reports as modified since `tag`.
fn modified_since(backend: &LiveBookBackend, tag: &CStr) -> Vec<String> {
    let mut new_tag: *mut gchar = ptr::null_mut();
    let mut repeat: gboolean = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the instance class of a live backend is an `EBookMetaBackendClass`.
    let get_changes = unsafe {
        (*(*backend.raw.cast::<gobject_sys::GTypeInstance>())
            .g_class
            .cast::<eds_sys::EBookMetaBackendClass>())
        .get_changes_sync
        .expect("get_changes_sync")
    };
    // SAFETY: live backend, valid tag and writable out-parameters.
    let ok = unsafe {
        get_changes(
            backend.raw,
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
        // SAFETY: the list holds `EBookMetaBackendInfo` nodes with GLib strings.
        unsafe {
            let info = (*link).data.cast::<eds_sys::EBookMetaBackendInfo>();
            uids.extend(read_string((*info).uid));
            link = (*link).next;
        }
    }
    // SAFETY: frees what the vfunc returned.
    unsafe {
        g_free(new_tag.cast());
        g_slist_free_full(created, Some(e_book_meta_backend_info_free));
        g_slist_free_full(modified, Some(e_book_meta_backend_info_free));
        g_slist_free_full(removed, Some(e_book_meta_backend_info_free));
    }
    uids
}

/// A push after an own save must not report the saved contact again. EDS would
/// load it again and notify every open view.
#[test]
fn changes_leave_out_the_contacts_of_an_own_save() {
    let server = MockServer::builder().start();
    let (book_id, contact_id) = seed_alice(&server);
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    let tag = sync_tag(&backend);

    let vcard = backend.cached_contact_vcard(contact_id.as_str());
    backend
        .modify_contact(&with_field(
            &vcard,
            E_CONTACT_EMAIL_1,
            "alice@local.example",
        ))
        .expect("own save");

    assert_eq!(modified_since(&backend, &tag), Vec::<String>::new());
}

/// A change of another client after an own save still comes in.
#[test]
fn changes_keep_a_remote_edit_that_follows_an_own_save() {
    let server = MockServer::builder().start();
    let (book_id, contact_id) = seed_alice(&server);
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    let tag = sync_tag(&backend);

    let vcard = backend.cached_contact_vcard(contact_id.as_str());
    backend
        .modify_contact(&with_field(
            &vcard,
            E_CONTACT_EMAIL_1,
            "alice@local.example",
        ))
        .expect("own save");
    Client::connect(server.origin(), Credentials::none())
        .expect("connect another client")
        .contact_update(
            &server.account_id(),
            &contact_id,
            json!({"notes": {"n1": {"note": "Remote"}}}),
        )
        .expect("remote edit");

    assert_eq!(
        modified_since(&backend, &tag),
        vec![contact_id.as_str().to_owned()]
    );
}

#[test]
fn a_failed_reconcile_load_still_lets_a_later_refresh_bring_the_remote_edit() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "Failed Reconcile", "f@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();
    let v2_vcard = with_field(
        &backend.cached_contact_vcard(contact_id.as_str()),
        E_CONTACT_EMAIL_1,
        "f@local.example",
    );

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });
    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");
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
        .contact_update(
            &account_id,
            &contact_id,
            json!({"notes": {"n1": {"note": "Remote v3 during the save"}}}),
        )
        .expect("third-party edit");

    // The refresh reads v3. Then the reload of the reconcile fails once.
    let refresh_get_hold = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    changes_hold.release();
    refresh_get_hold.wait_until_held(WAIT);
    server.fail_next_method_with_status("ContactCard/get", 500);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("the save itself succeeded");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");

    backend.refresh();
    let (email, note) = backend.cached_contact_fields(contact_id.as_str());
    assert_eq!(email.as_deref(), Some("f@local.example"));
    assert_eq!(
        note.as_deref(),
        Some("Remote v3 during the save"),
        "the cache must not keep the copy of the save after a failed reconcile"
    );
}

#[test]
fn a_relist_that_fails_after_the_listing_is_tried_again() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id.clone(), |account| {
        let book = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book.clone(), "Failed Reconcile", "f@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book, id)
    });

    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));
    backend.refresh();
    let v2_vcard = with_field(
        &backend.cached_contact_vcard(contact_id.as_str()),
        E_CONTACT_EMAIL_1,
        "f@local.example",
    );

    let set_hold = server.hold_next_method_at("ContactCard/set", HoldPoint::BeforeResponse);
    let save_backend = Arc::clone(&backend);
    let (save_tx, save_rx) = mpsc::channel();
    let save_thread = thread::spawn(move || {
        // SAFETY: keeps the GObject alive for the worker call.
        unsafe { g_object_ref(save_backend.raw.cast()) };
        let result = save_backend.modify_contact(&v2_vcard);
        // SAFETY: releases the reference acquired above.
        unsafe { g_object_unref(save_backend.raw.cast()) };
        save_tx.send(result).expect("send save result");
    });
    set_hold.wait_until_held(WAIT);

    let changes_hold = server.hold_next_method("ContactCard/changes");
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
        .contact_update(
            &account_id,
            &contact_id,
            json!({"notes": {"n1": {"note": "Remote v3 during the save"}}}),
        )
        .expect("third-party edit");

    // The refresh reads v3. Then the reload of the reconcile fails once.
    let refresh_get_hold = server.hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
    changes_hold.release();
    refresh_get_hold.wait_until_held(WAIT);
    server.fail_next_method_with_status("ContactCard/get", 500);
    refresh_get_hold.release();

    refresh_rx.recv_timeout(WAIT).expect("refresh finishes");
    save_rx
        .recv_timeout(WAIT)
        .expect("save finishes")
        .expect("the save itself succeeded");
    save_thread.join().expect("save thread joins");
    refresh_thread.join().expect("refresh thread joins");

    // Another connection holds the write lock: the relist lists, then its cache writes fail.
    let locker = WriteLock::take(&backend.cache_dir().join("contacts.db"));
    let failed = backend.refresh_with(ptr::null_mut());
    assert!(
        failed.is_err(),
        "the refresh under the lock must fail: {failed:?}"
    );
    drop(locker);
    backend.refresh();
    let (email, note) = backend.cached_contact_fields(contact_id.as_str());
    assert_eq!(email.as_deref(), Some("f@local.example"));
    assert_eq!(
        note.as_deref(),
        Some("Remote v3 during the save"),
        "the cache must not keep the copy of the save after a failed reconcile"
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
