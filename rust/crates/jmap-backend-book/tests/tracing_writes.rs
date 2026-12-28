// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Structured tracing tests for `jmap-backend-book`.
//!
//! Asserts structured fields attached to `tracing` events during address book
//! operations.

use std::ffi::{CString, c_void};
use std::ptr;

use eds_sys::{
    E_CONFLICT_RESOLUTION_KEEP_LOCAL, E_SOURCE_AUTHENTICATION_ACCEPTED,
    E_SOURCE_AUTHENTICATION_REJECTED, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_SECURITY, e_contact_new_from_vcard, e_source_authentication_set_host,
    e_source_authentication_set_port, e_source_get_extension, e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GSList, GTRUE, g_free, g_slist_free_full, gchar};
use gobject_sys::g_object_unref;
use jmap_backend_book::connect::{self, open_book};
use jmap_backend_book::ops::{self, Outcome};
use jmap_backend_core::source::OwnedSource;
use jmap_client::Credentials;
use jmap_tracing_capture::capture;
use tracing::Level;

const CONTACT_VCARD: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
FN:Alice Example\r\n\
N:Example;Alice;;;\r\n\
EMAIL;TYPE=WORK:alice@example.com\r\n\
END:VCARD\r\n";

unsafe extern "C" fn unref_object(ptr: *mut c_void) {
    unsafe { g_object_unref(ptr.cast()) };
}

fn has(captured: &[(Level, String, String)], level: Level, name: &str, value: &str) -> bool {
    captured
        .iter()
        .any(|(l, n, v)| *l == level && n == name && v == value)
}

mod common;
use common::Fixture;
use common::live::LiveBookBackend;
use jmap_mock::MockServer;

struct TestSource(OwnedSource);

impl TestSource {
    fn new(origin: &str) -> Self {
        let source = OwnedSource::new("jmap-tracing-source");

        let (host, port) = origin
            .trim_start_matches("http://")
            .split_once(':')
            .expect("the mock origin has a port");
        let host = CString::new(host).unwrap();
        unsafe {
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), host.as_ptr());
            e_source_authentication_set_port(auth.cast(), port.parse().unwrap());
            let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), 0);
        }
        Self(source)
    }
}

#[test]
fn open_book_traces_account_id_and_address_book_id() {
    let fixture = Fixture::start();
    let config = fixture.config();

    let (_, captured) = capture(|| {
        let _ = open_book(&config, Credentials::none()).expect("opened");
    });

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in open_book, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id in open_book, got {captured:?}"
    );
}

#[test]
fn list_existing_traces_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let result = unsafe {
            ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error)
        };
        assert_eq!(result, GTRUE);
    });

    unsafe {
        if !sync_tag.is_null() {
            g_free(sync_tag.cast());
        }
        if !objects.is_null() {
            g_slist_free_full(objects, Some(unref_object));
        }
    }

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in list_existing, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id in list_existing, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|(lvl, name, _)| *lvl == Level::DEBUG && name == "state"),
        "expected state field in list_existing, got {captured:?}"
    );
}

#[test]
fn list_existing_traces_entry_at_trace() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error)
        };
    });

    unsafe {
        if !sync_tag.is_null() {
            g_free(sync_tag.cast());
        }
        if !objects.is_null() {
            g_slist_free_full(objects, Some(unref_object));
        }
    }

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id at TRACE on list_existing entry, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id at TRACE on list_existing entry, got {captured:?}"
    );
}

#[test]
fn get_changes_traces_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    // First, list existing to get the state tag under capture guard.
    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    capture(|| unsafe {
        ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error);
        if !objects.is_null() {
            g_slist_free_full(objects, Some(unref_object));
        }
    });
    assert!(!sync_tag.is_null());

    let mut new_sync_tag: *mut gchar = ptr::null_mut();
    let mut repeat = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();

    let (_, captured) = capture(|| {
        let outcome = unsafe {
            ops::get_changes(
                &sync,
                sync_tag,
                &mut new_sync_tag,
                &mut repeat,
                &mut created,
                &mut modified,
                &mut removed,
                &mut error,
            )
        };
        assert!(matches!(outcome, Outcome::Reported));
    });

    unsafe {
        g_free(sync_tag.cast());
        if !new_sync_tag.is_null() {
            g_free(new_sync_tag.cast());
        }
        if !modified.is_null() {
            g_slist_free_full(modified, Some(unref_object));
        }
        if !removed.is_null() {
            g_slist_free_full(removed, Some(glib_sys::g_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in get_changes, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id in get_changes, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|(lvl, name, _)| *lvl == Level::DEBUG && name == "last_sync_tag"),
        "expected last_sync_tag in get_changes, got {captured:?}"
    );
}

#[test]
fn get_changes_traces_entry_at_trace() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    capture(|| unsafe {
        ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error);
        if !objects.is_null() {
            g_slist_free_full(objects, Some(unref_object));
        }
    });
    assert!(!sync_tag.is_null());

    let mut new_sync_tag: *mut gchar = ptr::null_mut();
    let mut repeat = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::get_changes(
                &sync,
                sync_tag,
                &mut new_sync_tag,
                &mut repeat,
                &mut created,
                &mut modified,
                &mut removed,
                &mut error,
            )
        };
    });

    unsafe {
        g_free(sync_tag.cast());
        if !new_sync_tag.is_null() {
            g_free(new_sync_tag.cast());
        }
        if !modified.is_null() {
            g_slist_free_full(modified, Some(unref_object));
        }
        if !removed.is_null() {
            g_slist_free_full(removed, Some(glib_sys::g_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id at TRACE on get_changes entry, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id at TRACE on get_changes entry, got {captured:?}"
    );
}

#[test]
fn save_load_and_remove_contact_trace_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard_c = CString::new(CONTACT_VCARD).unwrap();
    let contact = unsafe { e_contact_new_from_vcard(vcard_c.as_ptr()) };
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured_save) = capture(|| {
        let result = unsafe {
            ops::save_contact(
                &sync,
                GFALSE,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                contact,
                ptr::null(),
                &mut new_uid,
                &mut extra,
                &mut None,
                &mut error,
            )
        };
        assert_eq!(result, GTRUE);
    });

    assert!(
        has(
            &captured_save,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in save_contact, got {captured_save:?}"
    );
    assert!(
        has(
            &captured_save,
            Level::DEBUG,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id in save_contact, got {captured_save:?}"
    );
    assert!(
        has(&captured_save, Level::DEBUG, "overwrite_existing", "false"),
        "expected overwrite_existing in save_contact, got {captured_save:?}"
    );

    assert!(!new_uid.is_null());
    // SAFETY: the save hands over its extra, a GLib string or NULL.
    unsafe { g_free(extra.cast()) };
    extra = ptr::null_mut();
    let uid_str = unsafe { std::ffi::CStr::from_ptr(new_uid).to_str().unwrap() };

    let mut loaded_contact = ptr::null_mut();
    let (_, captured_load) = capture(|| {
        let result = unsafe {
            ops::load_contact(
                &sync,
                new_uid,
                ptr::null(),
                &mut loaded_contact,
                &mut extra,
                &mut error,
            )
        };
        assert_eq!(result, GTRUE);
    });

    assert!(
        has(
            &captured_load,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in load_contact, got {captured_load:?}"
    );
    // SAFETY: the load hands over its extra, a GLib string or NULL.
    unsafe { g_free(extra.cast()) };
    assert!(
        has(&captured_load, Level::DEBUG, "uid", uid_str),
        "expected uid in load_contact, got {captured_load:?}"
    );

    let (_, captured_remove) = capture(|| {
        let result = unsafe { ops::remove_contact(&sync, new_uid, &mut None, &mut error) };
        assert_eq!(result, GTRUE);
    });

    assert!(
        has(
            &captured_remove,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in remove_contact, got {captured_remove:?}"
    );
    assert!(
        has(&captured_remove, Level::DEBUG, "uid", uid_str),
        "expected uid in remove_contact, got {captured_remove:?}"
    );

    unsafe {
        g_free(new_uid.cast());
        if !loaded_contact.is_null() {
            g_object_unref(loaded_contact.cast());
        }
        g_object_unref(contact.cast());
    }
}

#[test]
fn connect_from_source_traces_structured_fields() {
    let fixture = Fixture::start();
    let source = TestSource::new(fixture.server.origin());
    let mut auth_result = E_SOURCE_AUTHENTICATION_REJECTED;
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let sync = unsafe {
            connect::connect(
                source.0.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                &mut auth_result,
                &mut error,
            )
        };
        assert!(sync.is_some());
    });

    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ACCEPTED);
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in connect, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id in connect, got {captured:?}"
    );
}

#[test]
fn connect_traces_the_account_uid_at_entry() {
    let fixture = Fixture::start();
    let source = TestSource::new(fixture.server.origin());
    let mut auth_result = E_SOURCE_AUTHENTICATION_REJECTED;
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            connect::connect(
                source.0.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                &mut auth_result,
                &mut error,
            )
        };
    });

    assert!(
        has(&captured, Level::TRACE, "account_id", "jmap-tracing-source"),
        "expected the source uid at TRACE on connect_sync entry, got {captured:?}"
    );
}

#[test]
fn load_contact_traces_the_uid_at_entry() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let uid = CString::new("no-such-contact").unwrap();
    let mut out_contact = ptr::null_mut();
    let mut out_extra: *mut gchar = ptr::null_mut();
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::load_contact(
                &sync,
                uid.as_ptr(),
                ptr::null(),
                &mut out_contact,
                &mut out_extra,
                &mut error,
            )
        };
    });

    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
        if !out_extra.is_null() {
            g_free(out_extra.cast());
        }
    }

    assert!(
        has(&captured, Level::TRACE, "uid", "no-such-contact"),
        "expected uid at TRACE on load_contact entry, got {captured:?}"
    );
}

#[test]
fn save_contact_traces_entry_at_trace() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard_c = CString::new(CONTACT_VCARD).unwrap();
    let contact = unsafe { e_contact_new_from_vcard(vcard_c.as_ptr()) };
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::save_contact(
                &sync,
                GFALSE,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                contact,
                ptr::null(),
                &mut new_uid,
                &mut extra,
                &mut None,
                &mut error,
            )
        };
    });

    unsafe {
        if !new_uid.is_null() {
            g_free(new_uid.cast());
        }
        if !extra.is_null() {
            g_free(extra.cast());
        }
        g_object_unref(contact.cast());
    }

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id at TRACE on save_contact entry, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "address_book_id",
            fixture.ours.as_ref()
        ),
        "expected address_book_id at TRACE on save_contact entry, got {captured:?}"
    );
}

#[test]
fn create_contacts_sync_traces_entry_at_trace() {
    let server = MockServer::builder().start();
    let book_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_address_book("Personal", true)
    });
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();

    let (_, captured) = capture(|| {
        let _ = backend.create_contact(CONTACT_VCARD);
    });

    assert!(
        has(&captured, Level::TRACE, "context", "create_contacts_sync"),
        "expected create_contacts_sync vfunc entry trace, got {captured:?}"
    );
    assert!(
        has(&captured, Level::TRACE, "count", "1"),
        "expected a vcard count of 1 in the create_contacts_sync entry trace, got {captured:?}"
    );
}

#[test]
fn modify_contacts_sync_traces_entry_at_trace() {
    let server = MockServer::builder().start();
    let book_id = server.with_account_mut(server.account_id(), |account| {
        account.seed_address_book("Personal", true)
    });
    let backend = LiveBookBackend::new(&server, &book_id);
    backend.refresh();
    let (uid, _) = backend
        .create_contact(CONTACT_VCARD)
        .expect("contact is created");

    let edited = CONTACT_VCARD.replace("END:VCARD", &format!("UID:{uid}\r\nEND:VCARD"));
    let (_, captured) = capture(|| {
        let _ = backend.modify_contact(&edited);
    });

    assert!(
        has(&captured, Level::TRACE, "context", "modify_contacts_sync"),
        "expected modify_contacts_sync vfunc entry trace, got {captured:?}"
    );
    assert!(
        has(&captured, Level::TRACE, "count", "1"),
        "expected a vcard count of 1 in the modify_contacts_sync entry trace, got {captured:?}"
    );
}

#[test]
fn remove_contact_traces_the_uid_at_entry() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let uid = CString::new("no-such-contact").unwrap();
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe { ops::remove_contact(&sync, uid.as_ptr(), &mut None, &mut error) };
    });

    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }

    assert!(
        has(&captured, Level::TRACE, "uid", "no-such-contact"),
        "expected uid at TRACE on remove_contact entry, got {captured:?}"
    );
}
