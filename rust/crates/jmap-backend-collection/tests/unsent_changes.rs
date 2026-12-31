// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A collection that leaves the listing of the server stays in Evolution while its cache has a
//! change that is not on the server. The caches here are the real ones of EDS.

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Once;
use std::time::SystemTime;

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_CACHE_IS_ONLINE, ECache, ESource, ESourceRegistryServer,
    e_book_cache_new, e_book_cache_put_contact, e_cache_clear_offline_changes, e_cal_cache_new,
    e_cal_cache_put_component, e_cal_component_new_from_string, e_contact_new_from_vcard,
    e_server_side_source_new, e_source_get_uid, e_source_ref_main_context,
    e_source_registry_server_new, g_file_new_for_path,
};
use glib_sys::{
    GFALSE, g_main_context_acquire, g_main_context_iteration, g_main_context_release,
    g_main_context_unref,
};
use gobject_sys::g_object_unref;
use jmap_backend_collection::child_source::apply;
use jmap_backend_collection::removal::remove_obsolete;
use jmap_backend_core::marshal::read_string;
use jmap_collection_sync::child_source::Connection;
use jmap_collection_sync::pending::Due;
use jmap_collection_sync::{Child, ChildKind, CollectionLayout, Fanout, Parts, ServiceAccount};
use jmap_proto::Id;

mod common;
use common::with_timeout;

const EVENT: &str = "BEGIN:VEVENT\r\nUID:e1\r\nDTSTART:20270101T100000Z\r\nSUMMARY:Standup\r\n\
                     END:VEVENT\r\n";
const CONTACT: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c1\r\nFN:Vera Vibes\r\nEND:VCARD\r\n";

/// The user cache directory of this test binary. GLib reads the variable one time.
fn cache_home() -> PathBuf {
    static SET: Once = Once::new();
    let dir = std::env::temp_dir().join(format!("jmap-unsent-{}", std::process::id()));
    SET.call_once(|| {
        std::fs::create_dir_all(&dir).expect("create the scratch directory");
        // SAFETY: each test calls this first, and `Once` lets the others wait.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &dir) };
    });
    dir
}

/// A child as `evolution-source-registry` holds it, with a keyfile on disk.
struct Registered {
    server: *mut ESourceRegistryServer,
    source: *mut ESource,
    keyfile: PathBuf,
    kind: ChildKind,
}

impl Registered {
    fn new(kind: ChildKind, collection: &str) -> Self {
        let name = collection.replace('/', "-");
        let keyfile = cache_home().join(format!("{kind:?}-{name}.source"));
        let path = c_path(&keyfile);
        let mut error = ptr::null_mut();
        // SAFETY: the path is NUL-terminated and the callee copies it.
        let (server, source) = unsafe {
            let server = e_source_registry_server_new().cast::<ESourceRegistryServer>();
            let file = g_file_new_for_path(path.as_ptr());
            let source = e_server_side_source_new(server, file, &mut error);
            g_object_unref(file.cast());
            (server, source)
        };
        assert!(!source.is_null(), "e_server_side_source_new failed");
        let child = Child {
            resource_id: kind.resource_id(&Id::new(collection)),
            kind,
            display_name: collection.to_owned(),
            account_id: Id::new("A1"),
            collection_id: Id::new(collection),
            is_default: false,
            color: None,
            read_only: false,
            remote_deletable: true,
            shareable: true,
        };
        let connection = Connection {
            host: "jmap.example.com".to_owned(),
            port: None,
            user: None,
            auth_method: None,
            secure: true,
        };
        // SAFETY: a live source that this process owns.
        unsafe { apply(source, &child.settings(&connection)) }.expect("a child");
        std::fs::write(&keyfile, "[Data Source]\n").expect("write the keyfile");
        Self {
            server,
            source,
            keyfile,
            kind,
        }
    }

    /// The file that the calendar or address book factory uses for this source.
    fn cache_file(&self) -> PathBuf {
        // SAFETY: a live source, whose uid is a NUL-terminated string.
        let uid = unsafe { read_string(e_source_get_uid(self.source)) }.expect("a uid");
        let folder = match self.kind {
            ChildKind::AddressBook => "addressbook",
            ChildKind::Calendar => "calendar",
        };
        let folder = cache_home().join("evolution").join(folder).join(uid);
        std::fs::create_dir_all(&folder).unwrap();
        folder.join("cache.db")
    }

    /// Opens the cache with one object, stored `offline` or as the copy of the server.
    fn cache_with_an_object(&self, offline: bool) -> *mut ECache {
        let file = c_path(&self.cache_file());
        let flag = match offline {
            true => E_CACHE_IS_OFFLINE,
            false => E_CACHE_IS_ONLINE,
        };
        let (none, mut error) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: NUL-terminated strings, a live source, and new objects that this code owns.
        unsafe {
            let (cache, stored) = match self.kind {
                ChildKind::Calendar => {
                    let cache = e_cal_cache_new(file.as_ptr(), none, &mut error);
                    let text = CString::new(EVENT).unwrap();
                    let event = e_cal_component_new_from_string(text.as_ptr());
                    let stored = e_cal_cache_put_component(
                        cache,
                        event,
                        ptr::null(),
                        0,
                        flag,
                        none,
                        &mut error,
                    );
                    g_object_unref(event.cast());
                    (cache.cast::<ECache>(), stored)
                }
                ChildKind::AddressBook => {
                    let cache = e_book_cache_new(file.as_ptr(), self.source, none, &mut error);
                    let text = CString::new(CONTACT).unwrap();
                    let contact = e_contact_new_from_vcard(text.as_ptr());
                    let stored = e_book_cache_put_contact(
                        cache,
                        contact,
                        ptr::null(),
                        0,
                        flag,
                        none,
                        &mut error,
                    );
                    g_object_unref(contact.cast());
                    (cache.cast::<ECache>(), stored)
                }
            };
            assert!(stored != 0 && error.is_null(), "the cache has no object");
            cache
        }
    }

    /// Whether a fan-out whose listing has no collection leaves this child in Evolution.
    fn survives(&self) -> bool {
        let account = ServiceAccount {
            id: Id::new("A1"),
            name: "Vera Vibes".to_owned(),
            read_only: false,
        };
        let fanout = Fanout {
            shared: Vec::new(),
            parts: Parts::ALL,
            layout: CollectionLayout {
                mail: None,
                contacts: Some(account.clone()),
                calendars: Some(account),
            },
            address_books: Vec::new(),
            calendars: Vec::new(),
        };
        // SAFETY: a live child of this test.
        let refused = unsafe { remove_obsolete(&fanout, &[self.source]) };
        assert!(refused.is_empty(), "EDS refused the removal: {refused:?}");
        self.keyfile.exists()
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: the only reference to each object. The source has a weak one to the server.
        unsafe {
            g_object_unref(self.source.cast());
            g_object_unref(self.server.cast());
        }
    }
}

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().expect("a UTF-8 path")).expect("no NUL in the path")
}

/// Closes `cache`, as the factory does when it stops.
fn close(cache: *mut ECache) {
    // SAFETY: the only reference, from the constructor.
    unsafe { g_object_unref(cache.cast()) };
}

/// Whether `source` has the mark of an ended share.
///
/// Another test can hold the context of the source for a moment. The mark then waits in its
/// queue, so this function first runs what waits there.
fn is_marked(source: *mut ESource) -> bool {
    // SAFETY: a live source of this test. The reference to its context ends after the last use,
    // and the release belongs to the acquire before it.
    unsafe {
        let context = e_source_ref_main_context(source);
        while g_main_context_acquire(context) == GFALSE {
            std::thread::yield_now();
        }
        while g_main_context_iteration(context, GFALSE) != GFALSE {}
        let marked = jmap_config::ended_share::read(source).is_some();
        g_main_context_release(context);
        g_main_context_unref(context);
        marked
    }
}

fn stays_until_the_change_is_sent(kind: ChildKind, collection: &str) {
    let child = Registered::new(kind, collection);
    // The factory has the cache open during the fan-out.
    let cache = child.cache_with_an_object(true);

    assert!(child.survives(), "the unsent change went away");
    let marked = is_marked(child.source);
    assert_eq!(
        marked,
        collection.contains('/'),
        "only a share gets the mark"
    );

    let mut error = ptr::null_mut();
    // SAFETY: a live cache. An upload clears the mark in the same way.
    let cleared = unsafe { e_cache_clear_offline_changes(cache, ptr::null_mut(), &mut error) };
    assert!(cleared != 0 && error.is_null());
    assert!(!child.survives(), "nothing waits, so the child goes");
    close(cache);
}

#[test]
fn a_calendar_with_an_unsent_event_stays_until_the_event_is_sent() {
    with_timeout(|| stays_until_the_change_is_sent(ChildKind::Calendar, "Cal1"));
}

#[test]
fn an_address_book_with_an_unsent_contact_stays_until_the_contact_is_sent() {
    with_timeout(|| stays_until_the_change_is_sent(ChildKind::AddressBook, "AB1"));
}

#[test]
fn a_calendar_whose_events_are_all_on_the_server_goes() {
    with_timeout(|| {
        let child = Registered::new(ChildKind::Calendar, "Cal2");
        close(child.cache_with_an_object(false));

        assert!(!child.survives());
    });
}

/// The check must not make a cache for a calendar that never had one.
#[test]
fn a_calendar_with_no_cache_goes_and_gets_none() {
    with_timeout(|| {
        let child = Registered::new(ChildKind::Calendar, "Cal3");
        let file = child.cache_file();

        assert!(!child.survives());
        assert!(!file.exists());
    });
}

#[test]
fn a_calendar_that_the_user_deleted_goes_also_with_an_unsent_event() {
    with_timeout(|| {
        let child = Registered::new(ChildKind::Calendar, "Cal6");
        close(child.cache_with_an_object(true));
        let due = Due::after_window(SystemTime::now());
        // SAFETY: a live source of this test.
        unsafe { jmap_config::pending_delete::write(child.source, Some(due)) };

        assert!(!child.survives());
    });
}

#[test]
fn a_shared_calendar_with_an_unsent_event_stays_until_the_event_is_sent() {
    with_timeout(|| stays_until_the_change_is_sent(ChildKind::Calendar, "A2/Cal5"));
}

#[test]
fn a_shared_address_book_with_an_unsent_contact_stays_until_the_contact_is_sent() {
    with_timeout(|| stays_until_the_change_is_sent(ChildKind::AddressBook, "A2/AB5"));
}

/// Nobody can tell if a cache that does not open has an unsent change.
#[test]
fn a_calendar_whose_cache_does_not_open_stays() {
    with_timeout(|| {
        let child = Registered::new(ChildKind::Calendar, "Cal4");
        std::fs::write(
            child.cache_file(),
            "this is no database, but it is long enough",
        )
        .unwrap();

        assert!(child.survives());
    });
}
