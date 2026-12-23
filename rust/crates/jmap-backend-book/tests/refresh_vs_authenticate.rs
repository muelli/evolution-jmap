// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sign-in that arrives while a refresh falls back to a full listing, on a
//! live `EBookMetaBackend`.
//!
//! EDS runs `authenticate_sync` in its own thread. It holds the connect lock
//! of the meta backend for the disconnect and the connect. The full listing
//! of the parent class takes the same lock.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_EXTENSION_ADDRESS_BOOK,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY, EBackend, EBackendClass,
    EBookBackend, EBookCache, EBookMetaBackend, EContact, e_backend_set_online,
    e_book_backend_set_writable, e_book_cache_get_contact, e_book_cache_new,
    e_book_meta_backend_refresh_sync, e_book_meta_backend_set_cache,
    e_book_meta_backend_set_connected_writable, e_book_meta_backend_set_ever_connected,
    e_book_meta_backend_set_sync_tag, e_named_parameters_free, e_named_parameters_new,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GTRUE, g_error_free, g_free, gchar};
use gobject_sys::{GTypeInstance, g_object_new, g_object_unref};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::contacts::ContactCard;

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

/// A `JmapBookBackend` as a real `EBookMetaBackend`, with a cache and a connection.
struct LiveBookBackend {
    raw: *mut EBookMetaBackend,
    cache: *mut EBookCache,
    _source: OwnedSource,
    _dir: TempDir,
}

// SAFETY: EDS made the backend and the cache for use from many threads.
unsafe impl Send for LiveBookBackend {}
// SAFETY: as above.
unsafe impl Sync for LiveBookBackend {}

impl LiveBookBackend {
    fn new(server: &MockServer, book_id: &jmap_proto::Id) -> Self {
        run_main_loop();
        let dir = TempDir::new("book-refresh-vs-authenticate");
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");

        let source = OwnedSource::new("jmap-book-refresh-vs-authenticate");
        // SAFETY: a live source; each extension has the type of its setter.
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
        // SAFETY: a registered type and its construct property.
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
        // SAFETY: a valid path, a live source and a local error slot.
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

        // SAFETY: `raw` is a live instance of `JmapBookBackend`.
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

    /// Refreshes and gives the error text of a failure.
    fn refresh(&self) -> Result<(), String> {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend and a local error slot.
        let ok = unsafe { e_book_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut error) };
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

    fn has_contact(&self, uid: &str) -> bool {
        let c_uid = CString::new(uid).expect("uid cstring");
        let mut contact: *mut EContact = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live cache, a valid uid and local out-parameters.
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
        let _ = take_gerror(error);
        if contact.is_null() {
            return false;
        }
        // SAFETY: the call gave one reference.
        unsafe { g_object_unref(contact.cast()) };
        ok != GFALSE
    }
}

impl Drop for LiveBookBackend {
    fn drop(&mut self) {
        // SAFETY: this struct owns one reference to each object.
        unsafe {
            g_object_unref(self.cache.cast());
            g_object_unref(self.raw.cast());
        }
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

/// Runs the default main context in one thread for the life of the process.
///
/// A push refresh waits for the main loop before it starts.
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

#[test]
fn a_sign_in_during_the_full_listing_of_a_refresh_does_not_stop_the_address_book() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (book_id, contact_id) = server.with_account_mut(account_id, |account| {
        let book_id = account.seed_address_book("Personal", true);
        let id = account.contact_cards.alloc_id();
        let mut card = ContactCard::simple(book_id.clone(), "Alice Adams", "alice@example.com");
        card.id = Some(id.clone());
        card.uid = Some(format!("urn:example:card:{}", id.as_str()));
        account.contact_cards.seed_with_id(id.clone(), card);
        (book_id, id)
    });
    let backend = Arc::new(LiveBookBackend::new(&server, &book_id));

    // The server does not know this state, so it answers `cannotCalculateChanges`
    // and the backend lists the address book through the parent class.
    // SAFETY: a live backend and a valid string.
    unsafe {
        e_book_meta_backend_set_sync_tag(backend.raw, c"a-state-of-an-older-server".as_ptr())
    };
    let changes_hold = server.hold_next_method_at("ContactCard/changes", HoldPoint::BeforeResponse);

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
        backend.has_contact(contact_id.as_str()),
        "the full listing did not reach the cache"
    );
}
