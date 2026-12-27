// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The requests of a save. EDS loads the contact right after the save, and this
//! load uses the server copy that the save read.

mod common;

use std::ffi::CString;
use std::ptr;
use std::thread;
use std::time::Duration;

use common::live::LiveBookBackend;
use eds_sys::{EContact, e_book_meta_backend_load_contact_sync};
use glib_sys::{GError, GFALSE, gchar};
use jmap_backend_book::marshal;
use jmap_backend_core::marshal::take_string;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::Id;
use serde_json::json;

const WAIT: Duration = Duration::from_secs(10);
const DORA: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:local-1\r\nFN:Dora Dean\r\nN:Dean;Dora;;;\r\nNOTE:Lunch\r\nEND:VCARD\r\n";

struct Fixture {
    server: MockServer,
    backend: LiveBookBackend,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().start();
        let book = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let backend = LiveBookBackend::new(&server, &book);
        backend.refresh();
        Self { server, backend }
    }

    fn requests_of<T>(&self, action: impl FnOnce() -> T) -> (T, Vec<String>) {
        let before = self.server.method_calls().len();
        let result = action();
        (result, self.server.method_calls().split_off(before))
    }

    /// Changes the note as a different client does it.
    fn change_the_note(&self, uid: &str, note: &str) {
        Client::connect(self.server.origin(), Credentials::none())
            .expect("connected")
            .contact_update(
                &self.server.account_id(),
                &Id::new(uid),
                json!({ "notes": { "n1": { "note": note } } }),
            )
            .expect("the server changed the note");
    }

    /// Loads the contact as EDS does it, and gives its vCard.
    fn load(&self, uid: &str, extra: &str) -> String {
        let (uid, extra) = (CString::new(uid).unwrap(), CString::new(extra).unwrap());
        let mut contact: *mut EContact = ptr::null_mut();
        let mut new_extra: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend, NUL-terminated strings and writable out-parameters.
        // This function frees what the call gives.
        unsafe {
            let ok = e_book_meta_backend_load_contact_sync(
                self.backend.raw,
                uid.as_ptr(),
                extra.as_ptr(),
                &mut contact,
                &mut new_extra,
                ptr::null_mut(),
                &mut error,
            );
            assert!(ok != GFALSE && error.is_null());
            take_string(new_extra);
            let vcard = marshal::vcard_from_contact(contact).expect("a vCard");
            marshal::contact_unref(contact);
            vcard
        }
    }
}

#[test]
fn a_new_contact_is_read_back_one_time() {
    let fixture = Fixture::start();

    let ((uid, note), requests) =
        fixture.requests_of(|| fixture.backend.create_contact(DORA).expect("the save"));

    assert_eq!(requests, ["ContactCard/set", "ContactCard/get"]);
    assert_eq!(note.as_deref(), Some("Lunch"));
    let cached = fixture.backend.cached_contact_vcard(&uid);
    assert!(cached.contains("X-JMAP-BASE:"), "{cached}");
}

#[test]
fn a_changed_contact_is_read_back_one_time() {
    let fixture = Fixture::start();
    let (uid, _) = fixture.backend.create_contact(DORA).expect("the save");
    let vcard = fixture.backend.cached_contact_vcard(&uid);
    // The server has a change that the cache does not have yet.
    fixture.change_the_note(&uid, "Dinner");

    let edited = vcard.replace("FN:Dora Dean", "FN:Dora D. Dean");
    let (note, requests) =
        fixture.requests_of(|| fixture.backend.modify_contact(&edited).expect("the save"));

    assert_eq!(
        requests,
        ["ContactCard/get", "ContactCard/set", "ContactCard/get"]
    );
    assert_eq!(note.as_deref(), Some("Dinner"));
    let cached = fixture.backend.cached_contact_vcard(&uid);
    assert!(cached.contains("FN:Dora D. Dean"), "{cached}");

    // The stamp and the extra of the cache fit together, so a second edit has its base.
    let again = cached.replace("FN:Dora D. Dean", "FN:Dora Dean");
    fixture.backend.modify_contact(&again).expect("the save");
    let cached = fixture.backend.cached_contact_vcard(&uid);
    assert!(cached.contains("FN:Dora Dean"), "{cached}");
}

/// Only the load of the save itself uses the answer.
#[test]
fn a_later_load_asks_the_server() {
    let fixture = Fixture::start();
    let (uid, _) = fixture.backend.create_contact(DORA).expect("the save");
    let extra = fixture.backend.cached_extra(&uid).expect("an extra");
    fixture.change_the_note(&uid, "Dinner");

    let (vcard, requests) = fixture.requests_of(|| fixture.load(&uid, &extra));

    assert_eq!(requests, ["ContactCard/get"]);
    assert!(vcard.contains(":Dinner"), "{vcard}");
}

/// A refresh stores a newer sync tag, so an older copy would stay in the cache.
#[test]
fn a_refresh_before_the_load_makes_the_answer_old() {
    let fixture = Fixture::start();
    let (uid, _) = fixture.backend.create_contact(DORA).expect("the save");
    let vcard = fixture.backend.cached_contact_vcard(&uid);
    let edited = vcard.replace("FN:Dora Dean", "FN:Dora D. Dean");
    let set = fixture.server.hold_next_method("ContactCard/set");

    let ((), requests) = thread::scope(|scope| {
        let save = scope.spawn(|| fixture.backend.modify_contact(&edited).expect("the save"));
        set.wait_until_held(WAIT);
        let after_the_save = fixture
            .server
            .hold_next_method_at("ContactCard/get", HoldPoint::BeforeResponse);
        set.release();
        after_the_save.wait_until_held(WAIT);
        fixture.change_the_note(&uid, "Dinner");
        fixture.backend.refresh();
        fixture.requests_of(|| {
            after_the_save.release();
            save.join().expect("the save");
        })
    });

    // The load of the save, and the load of the reconcile.
    assert_eq!(requests, ["ContactCard/get", "ContactCard/get"]);
    let cached = fixture.backend.cached_contact_vcard(&uid);
    assert!(cached.contains(":Dinner"), "{cached}");
}
