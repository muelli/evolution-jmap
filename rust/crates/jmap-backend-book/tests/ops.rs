// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `EBookMetaBackend` vfunc bodies called over `BookSync`.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND, E_CLIENT_ERROR_INVALID_ARG, E_CLIENT_ERROR_OUT_OF_SYNC,
    E_CLIENT_ERROR_REPOSITORY_OFFLINE, E_CONFLICT_RESOLUTION_FAIL,
    E_CONFLICT_RESOLUTION_KEEP_LOCAL, E_CONFLICT_RESOLUTION_KEEP_SERVER,
    E_CONFLICT_RESOLUTION_USE_NEWER, E_CONFLICT_RESOLUTION_WRITE_COPY, E_CONTACT_ANNIVERSARY,
    E_CONTACT_BIRTH_DATE, E_CONTACT_EMAIL_1, E_CONTACT_EMAIL_2, E_CONTACT_HOMEPAGE_URL,
    E_CONTACT_IS_LIST, E_CONTACT_MANAGER, E_CONTACT_NOTE, E_CONTACT_PGP_CERT,
    E_CONTACT_PHONE_ASSISTANT, E_CONTACT_PHONE_CALLBACK, E_CONTACT_PHONE_CAR,
    E_CONTACT_PHONE_COMPANY, E_CONTACT_PHONE_ISDN, E_CONTACT_PHONE_RADIO, E_CONTACT_PHONE_TELEX,
    E_CONTACT_PHONE_TTYTDD, E_CONTACT_SPOUSE, E_CONTACT_X509_CERT, EBookMetaBackendInfo,
    EConflictResolution, EContact, EContactCert, e_book_client_error_quark,
    e_book_meta_backend_info_free, e_client_error_quark, e_contact_cert_free, e_contact_get,
    e_contact_get_const, e_contact_set,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free_full, g_slist_length,
    g_slist_nth_data, gboolean, gchar,
};
use jmap_backend_book::marshal;
use jmap_backend_book::ops::{self, Outcome};
use jmap_book_sync::{BookSync, OnConflict, SyncError, edit_base};
use jmap_proto::Id;
use serde_json::json;

mod common;
use common::Fixture;

/// The four out-parameters EDS hands `get_changes_sync`, plus the sync tag.
struct ChangeOuts {
    tag: *mut gchar,
    repeat: gboolean,
    created: *mut GSList,
    modified: *mut GSList,
    removed: *mut GSList,
}

impl Default for ChangeOuts {
    /// `repeat` starts TRUE to verify that `get_changes` explicitly clears it.
    fn default() -> Self {
        Self {
            tag: ptr::null_mut(),
            repeat: GTRUE,
            created: ptr::null_mut(),
            modified: ptr::null_mut(),
            removed: ptr::null_mut(),
        }
    }
}

impl Drop for ChangeOuts {
    fn drop(&mut self) {
        unsafe {
            g_free(self.tag.cast());
            g_slist_free_full(self.created, Some(e_book_meta_backend_info_free));
            g_slist_free_full(self.modified, Some(e_book_meta_backend_info_free));
            g_slist_free_full(self.removed, Some(e_book_meta_backend_info_free));
        }
    }
}

/// Reads a `GSList` node as an `EBookMetaBackendInfo`, the way
/// `e_book_meta_backend_process_changes_sync` does.
unsafe fn nth_info(list: *mut GSList, n: u32) -> (String, String, String) {
    unsafe {
        let node = g_slist_nth_data(list, n).cast::<EBookMetaBackendInfo>();
        assert!(!node.is_null(), "no node {n}");
        // Empty for a NULL field rather than a dereference: `revision` and
        // `object` are documented nullable, and a removal leaves both unset.
        let text = |p: *mut gchar| {
            if p.is_null() {
                String::new()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        };
        (
            text((*node).uid),
            text((*node).revision),
            text((*node).object),
        )
    }
}

unsafe fn take_string(out: &mut *mut gchar) -> String {
    unsafe {
        assert!(!out.is_null(), "the out-parameter was left NULL");
        let text = CStr::from_ptr(*out).to_string_lossy().into_owned();
        g_free(out.cast());
        *out = ptr::null_mut();
        text
    }
}

/// Asserts that a failed call set an error of exactly this domain and code,
/// and frees it. Getting the code wrong is not cosmetic: Evolution branches on
/// it, and `EBookMetaBackend` itself branches on `CONTACT_NOT_FOUND`.
unsafe fn assert_error(error: &mut *mut GError, domain: u32, code: i32) {
    unsafe {
        assert!(!error.is_null(), "the call failed without setting an error");
        assert_eq!((**error).domain, domain, "error domain");
        assert_eq!((**error).code, code, "error code");
        assert!(!(**error).message.is_null(), "the error has no message");
        g_error_free(*error);
        *error = ptr::null_mut();
    }
}

// ---------------------------------------------------------------------------
// list_existing_sync

#[test]
fn list_existing_hands_back_one_node_per_card_in_this_book() {
    let fixture = Fixture::start();
    let mine = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.seed(&fixture.theirs, "Someone Else", "else@example.com");

    let mut tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::list_existing(
            &fixture.sync(),
            &|_| None,
            &mut tag,
            &mut objects,
            &mut error,
        );

        assert_eq!(ok, GTRUE);
        assert!(error.is_null(), "a successful call must not set an error");
        assert_eq!(g_slist_length(objects), 1, "the other book leaked in");

        let (uid, revision, object) = nth_info(objects, 0);
        assert_eq!(uid, mine.to_string());
        assert!(!revision.is_empty(), "a card needs a change token");
        assert!(object.contains("FN:Vera Oldenburg"), "{object}");

        assert!(!take_string(&mut tag).is_empty(), "no sync tag");
        g_slist_free_full(objects, Some(e_book_meta_backend_info_free));
    }
}

/// EDS reads "no objects" as a NULL list; the sync tag is still needed, or the
/// next sync has no state to go from.
#[test]
fn an_empty_book_lists_as_a_null_list_with_a_sync_tag() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.theirs, "Someone Else", "else@example.com");

    let mut tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        assert_eq!(
            ops::list_existing(
                &fixture.sync(),
                &|_| None,
                &mut tag,
                &mut objects,
                &mut error
            ),
            GTRUE
        );
        assert!(objects.is_null());
        assert!(!take_string(&mut tag).is_empty());
    }
}

/// Unrequested NULL out-parameters are skipped and not allocated.
#[test]
fn out_parameters_the_caller_did_not_ask_for_are_skipped() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::list_existing(
            &fixture.sync(),
            &|_| None,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
    }
}

#[test]
fn list_existing_populates_requested_out_parameters_when_others_are_null() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");

    let mut error: *mut GError = ptr::null_mut();
    let mut tag: *mut gchar = ptr::null_mut();

    unsafe {
        let ok = ops::list_existing(
            &fixture.sync(),
            &|_| None,
            &mut tag,
            ptr::null_mut(),
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        assert!(!take_string(&mut tag).is_empty());
    }

    let mut objects: *mut GSList = ptr::null_mut();
    unsafe {
        let ok = ops::list_existing(
            &fixture.sync(),
            &|_| None,
            ptr::null_mut(),
            &mut objects,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        assert_eq!(g_slist_length(objects), 1);
        g_slist_free_full(objects, Some(e_book_meta_backend_info_free));
    }
}

// ---------------------------------------------------------------------------
// load_contact_sync

#[test]
fn load_contact_yields_an_econtact_keyed_by_the_jmap_id() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let uid = CString::new(id.to_string()).unwrap();

    let mut contact: *mut EContact = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::load_contact(
            &fixture.sync(),
            uid.as_ptr(),
            ptr::null(),
            &mut contact,
            &mut extra,
            &mut error,
        );

        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        assert!(!contact.is_null(), "no contact was written");
        assert_eq!(marshal::contact_uid(contact).as_deref(), Some(id.as_str()));
        let vcard = marshal::vcard_from_contact(contact).expect("rendered");
        assert!(vcard.contains("FN:Vera Oldenburg"), "{vcard}");
        let revision = fixture.sync().load_contact(id.as_str()).unwrap().revision;
        assert!(
            vcard.contains(&format!("X-JMAP-BASE:{revision}")),
            "the contact carries no stamp of its base: {vcard}"
        );
        assert!(!take_string(&mut extra).is_empty(), "no extra");
        marshal::contact_unref(contact);
    }
}

/// Verifies contact not found returns `E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND`.
#[test]
fn loading_an_unknown_contact_reports_contact_not_found_and_writes_nothing() {
    let fixture = Fixture::start();
    let uid = CString::new("no-such-card").unwrap();

    let mut contact: *mut EContact = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::load_contact(
            &fixture.sync(),
            uid.as_ptr(),
            ptr::null(),
            &mut contact,
            ptr::null_mut(),
            &mut error,
        );

        assert_eq!(ok, GFALSE);
        assert!(contact.is_null(), "a failed load must leave the out NULL");
        assert_error(
            &mut error,
            e_book_client_error_quark(),
            E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND as i32,
        );
    }
}

// ---------------------------------------------------------------------------
// save_contact_sync

#[test]
fn saving_a_new_contact_creates_it_under_the_identifier_the_server_assigns() {
    let fixture = Fixture::start();
    // What Evolution hands a backend for a brand-new contact: a uid it
    // invented locally, which is not a JMAP id and must not become one.
    let contact = marshal::contact_from_vcard(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         UID:pas-id-6890AB\r\n\
         FN:Vera Oldenburg\r\n\
         EMAIL:vera@example.com\r\n\
         END:VCARD\r\n",
    );
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &fixture.sync(),
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            ptr::null_mut(),
            &mut None,
            &mut error,
        );

        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        assert_ne!(
            assigned, "pas-id-6890AB",
            "the local uid reached the server"
        );
        assert_eq!(fixture.uids(), vec![assigned]);
        marshal::contact_unref(contact);
    }
}

#[test]
fn saving_an_existing_contact_patches_it_rather_than_adding_a_second() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let edited = sync
        .load_contact(id.as_str())
        .unwrap()
        .vcard
        .replace("FN:Vera Oldenburg", "FN:Vera Oldenburg-Meier");
    let contact = marshal::contact_from_vcard(&edited);
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            ptr::null_mut(),
            &mut None,
            &mut error,
        );

        assert_eq!(ok, GTRUE);
        assert_eq!(take_string(&mut new_uid), id.to_string());
        assert_eq!(fixture.uids(), vec![id.to_string()], "a duplicate was made");
        assert!(
            sync.load_contact(id.as_str())
                .unwrap()
                .vcard
                .contains("FN:Vera Oldenburg-Meier")
        );
        marshal::contact_unref(contact);
    }
}

/// An edit whose contact carries no identifier would otherwise be sent as a
/// create, which silently duplicates the user's contact on the server. A
/// visible failure is the better answer.
#[test]
fn an_edit_without_an_identifier_is_refused_rather_than_duplicating() {
    let fixture = Fixture::start();
    let contact =
        marshal::contact_from_vcard("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nobody\r\nEND:VCARD\r\n");
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &fixture.sync(),
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            ptr::null_mut(),
            &mut None,
            &mut error,
        );

        assert_eq!(ok, GFALSE);
        assert!(new_uid.is_null());
        assert_error(
            &mut error,
            e_client_error_quark(),
            E_CLIENT_ERROR_INVALID_ARG as i32,
        );
        assert!(fixture.uids().is_empty(), "the book was written to anyway");
        marshal::contact_unref(contact);
    }
}

#[test]
fn saving_no_contact_at_all_is_an_invalid_argument_not_a_panic() {
    let fixture = Fixture::start();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &fixture.sync(),
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            ptr::null_mut(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut None,
            &mut error,
        );

        assert_eq!(ok, GFALSE);
        assert_error(
            &mut error,
            e_client_error_quark(),
            E_CLIENT_ERROR_INVALID_ARG as i32,
        );
    }
}

// ---------------------------------------------------------------------------
// remove_contact_sync

#[test]
fn removing_a_contact_destroys_it_on_the_server() {
    let fixture = Fixture::start();
    let doomed = fixture.seed(&fixture.ours, "Ines Tollow", "ines@example.com");
    let kept = fixture.seed(&fixture.ours, "Ada Reinsch", "ada@example.com");
    let uid = CString::new(doomed.to_string()).unwrap();

    let mut error: *mut GError = ptr::null_mut();
    unsafe {
        assert_eq!(
            ops::remove_contact(&fixture.sync(), uid.as_ptr(), &mut None, &mut error),
            GTRUE
        );
        assert!(error.is_null());
    }
    assert_eq!(fixture.uids(), vec![kept.to_string()]);
}

#[test]
fn removing_nothing_is_an_invalid_argument_not_a_null_dereference() {
    let fixture = Fixture::start();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::remove_contact(&fixture.sync(), ptr::null(), &mut None, &mut error);
        assert_eq!(ok, GFALSE);
        assert_error(
            &mut error,
            e_client_error_quark(),
            E_CLIENT_ERROR_INVALID_ARG as i32,
        );
    }
}

// ---------------------------------------------------------------------------
// get_changes_sync

#[test]
fn get_changes_reports_changed_cards_and_the_ones_that_are_gone() {
    let fixture = Fixture::start();
    let doomed = fixture.seed(&fixture.ours, "Ines Tollow", "ines@example.com");
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();
    let tag = CString::new(state.as_str()).unwrap();

    let created = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    sync.remove_contact(doomed.as_str()).unwrap();

    let mut outs = ChangeOuts::default();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let outcome = ops::get_changes(
            &sync,
            tag.as_ptr(),
            &mut outs.tag,
            &mut outs.repeat,
            &mut outs.created,
            &mut outs.modified,
            &mut outs.removed,
            &mut error,
        );

        assert!(matches!(outcome, Outcome::Reported), "{outcome:?}");
        assert!(error.is_null());
        assert_eq!(outs.repeat, GFALSE, "the paging is done inside get_changes");
        assert!(!outs.tag.is_null(), "no sync tag for the next round");

        assert_eq!(g_slist_length(outs.modified), 1);
        assert_eq!(nth_info(outs.modified, 0).0, created.to_string());
        assert_eq!(g_slist_length(outs.removed), 1);
        // Read as an `EBookMetaBackendInfo`.
        assert_eq!(nth_info(outs.removed, 0).0, doomed.to_string());
    }
}

/// When called without a sync tag (NULL or empty string), `get_changes` returns `Outcome::ListInstead`.
#[test]
fn get_changes_without_a_sync_tag_asks_for_a_full_listing_without_asking_the_server() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    drop(fixture);

    let empty = CString::new("").unwrap();
    for tag in [ptr::null(), empty.as_ptr()] {
        let mut outs = ChangeOuts::default();
        let mut error: *mut GError = ptr::null_mut();

        unsafe {
            let outcome = ops::get_changes(
                &sync,
                tag,
                &mut outs.tag,
                &mut outs.repeat,
                &mut outs.created,
                &mut outs.modified,
                &mut outs.removed,
                &mut error,
            );

            assert!(matches!(outcome, Outcome::ListInstead), "{outcome:?}");
            assert!(error.is_null(), "the fallback is not a failure");
            assert!(
                outs.tag.is_null(),
                "nothing may be written before the fallback"
            );
            assert!(outs.modified.is_null() && outs.removed.is_null());
        }
    }
}

/// When the server rejects an expired state, `get_changes` falls back to `Outcome::ListInstead`.
#[test]
fn a_state_the_server_cannot_diff_from_falls_back_to_a_full_listing() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let tag = CString::new("state-from-another-server").unwrap();

    let mut outs = ChangeOuts::default();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let outcome = ops::get_changes(
            &fixture.sync(),
            tag.as_ptr(),
            &mut outs.tag,
            &mut outs.repeat,
            &mut outs.created,
            &mut outs.modified,
            &mut outs.removed,
            &mut error,
        );

        assert!(matches!(outcome, Outcome::ListInstead), "{outcome:?}");
        assert!(error.is_null(), "the fallback is not a failure");
    }
}

#[test]
fn get_changes_skips_unrequested_out_parameters_and_populates_requested_ones() {
    let fixture = Fixture::start();
    let doomed = fixture.seed(&fixture.ours, "Ines Tollow", "ines@example.com");
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();
    let tag = CString::new(state.as_str()).unwrap();

    let created = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    sync.remove_contact(doomed.as_str()).unwrap();

    let mut error: *mut GError = ptr::null_mut();

    // All out-parameters NULL.
    unsafe {
        let outcome = ops::get_changes(
            &sync,
            tag.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        assert!(matches!(outcome, Outcome::Reported), "{outcome:?}");
        assert!(error.is_null());
    }

    // Only sync tag and repeat requested.
    let mut new_tag: *mut gchar = ptr::null_mut();
    let mut repeat: gboolean = GTRUE;
    unsafe {
        let outcome = ops::get_changes(
            &sync,
            tag.as_ptr(),
            &mut new_tag,
            &mut repeat,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        assert!(matches!(outcome, Outcome::Reported), "{outcome:?}");
        assert!(error.is_null());
        assert_eq!(repeat, GFALSE);
        assert!(!take_string(&mut new_tag).is_empty());
    }

    // Only modified list requested.
    let mut modified: *mut GSList = ptr::null_mut();
    unsafe {
        let outcome = ops::get_changes(
            &sync,
            tag.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut modified,
            ptr::null_mut(),
            &mut error,
        );
        assert!(matches!(outcome, Outcome::Reported), "{outcome:?}");
        assert!(error.is_null());
        assert_eq!(g_slist_length(modified), 1);
        assert_eq!(nth_info(modified, 0).0, created.to_string());
        g_slist_free_full(modified, Some(e_book_meta_backend_info_free));
    }

    // Only removed list requested.
    let mut removed: *mut GSList = ptr::null_mut();
    unsafe {
        let outcome = ops::get_changes(
            &sync,
            tag.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut removed,
            &mut error,
        );
        assert!(matches!(outcome, Outcome::Reported), "{outcome:?}");
        assert!(error.is_null());
        assert_eq!(g_slist_length(removed), 1);
        assert_eq!(nth_info(removed, 0).0, doomed.to_string());
        g_slist_free_full(removed, Some(e_book_meta_backend_info_free));
    }
}

// ---------------------------------------------------------------------------
// the base of an edit, which EDS keeps as the extra of a contact

/// The `extra` of node `n`, or an empty string for NULL.
unsafe fn nth_extra(list: *mut GSList, n: u32) -> String {
    unsafe {
        let node = g_slist_nth_data(list, n).cast::<EBookMetaBackendInfo>();
        assert!(!node.is_null(), "no node {n}");
        let extra = (*node).extra;
        if extra.is_null() {
            String::new()
        } else {
            CStr::from_ptr(extra).to_string_lossy().into_owned()
        }
    }
}

/// Loads `uid` through `ops::load_contact` and returns the extra it stores.
fn loaded_extra(sync: &BookSync, uid: &Id) -> String {
    reloaded_extra(sync, uid, None)
}

/// [`loaded_extra`] for a refresh over the cached extra `previous`.
fn reloaded_extra(sync: &BookSync, uid: &Id, previous: Option<&str>) -> String {
    let uid = CString::new(uid.as_str()).unwrap();
    let previous = previous.map(|text| CString::new(text).unwrap());
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    unsafe {
        let ok = ops::load_contact(
            sync,
            uid.as_ptr(),
            previous.as_ref().map_or(ptr::null(), |text| text.as_ptr()),
            ptr::null_mut(),
            &mut extra,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        take_string(&mut extra)
    }
}

/// Saves `vcard` as an edit of `extra` with `resolution`. Returns the result,
/// the error and the new extra.
fn save_edit(
    sync: &BookSync,
    vcard: &str,
    extra: &str,
    resolution: EConflictResolution,
) -> (gboolean, *mut GError, String) {
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());
    let extra = CString::new(extra).unwrap();
    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    unsafe {
        let ok = ops::save_contact(
            sync,
            GTRUE,
            resolution,
            contact,
            extra.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        marshal::contact_unref(contact);
        let new_extra = if ok == GTRUE {
            g_free(new_uid.cast());
            take_string(&mut new_extra)
        } else {
            assert!(new_extra.is_null(), "a failed save wrote an extra");
            String::new()
        };
        (ok, error, new_extra)
    }
}

#[test]
fn every_listed_node_carries_its_vcard_as_the_extra() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut existing: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    unsafe {
        let ok = ops::list_existing(
            &fixture.sync(),
            &|_| None,
            &mut sync_tag,
            &mut existing,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        let (_, revision, object) = nth_info(existing, 0);
        assert!(object.contains("FN:Vera Oldenburg"), "{object}");
        // The object carries the stamp of its base; the extra does not.
        assert_eq!(
            edit_base::stamp(&nth_extra(existing, 0), "VCARD", &revision),
            object
        );
        g_free(sync_tag.cast());
        g_slist_free_full(existing, Some(e_book_meta_backend_info_free));
    }
}

#[test]
fn a_load_stores_the_vcard_as_the_extra() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    assert_eq!(
        loaded_extra(&sync, &id),
        sync.load_contact(id.as_str()).unwrap().vcard
    );
}

/// The M2 finding: an edit of one property must not revert a remote edit of another.
#[test]
fn an_edit_with_its_extra_keeps_a_remote_edit_of_another_property() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let extra = loaded_extra(&sync, &id);
    fixture
        .client()
        .contact_update(
            &fixture.account_id,
            &id,
            json!({"emails/e0/address": "vera@remote.example"}),
        )
        .unwrap();

    let edited = extra.replace("FN:Vera Oldenburg", "FN:Vera Local");
    let (ok, error, new_extra) =
        save_edit(&sync, &edited, &extra, E_CONFLICT_RESOLUTION_KEEP_LOCAL);

    assert_eq!(ok, GTRUE);
    assert!(error.is_null());
    let stored = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(stored.contains("FN:Vera Local"), "{stored}");
    assert!(
        stored.contains("vera@remote.example"),
        "the remote edit was reverted: {stored}"
    );
    assert_eq!(
        edit_base::versions_of(&new_extra),
        [stored, extra],
        "the new extra is not the stored vCard, then the base"
    );
}

/// The E1 finding: a refresh replaced the extra while an editor kept the old copy open.
#[test]
fn a_stale_copy_keeps_a_remote_edit_after_a_refresh_replaced_the_extra() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let extra = loaded_extra(&sync, &id);
    fixture
        .client()
        .contact_update(
            &fixture.account_id,
            &id,
            json!({"emails/e0/address": "vera@remote.example"}),
        )
        .unwrap();
    let refreshed = reloaded_extra(&sync, &id, Some(&extra));

    let copy = edit_base::stamp(&extra, "VCARD", &edit_base::revision_of(&extra));
    let edited = copy.replace("FN:Vera Oldenburg", "FN:Vera Local");
    let (ok, error, _) = save_edit(&sync, &edited, &refreshed, E_CONFLICT_RESOLUTION_KEEP_LOCAL);

    assert_eq!(ok, GTRUE);
    assert!(error.is_null());
    let stored = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(stored.contains("FN:Vera Local"), "{stored}");
    assert!(
        stored.contains("vera@remote.example"),
        "the stale copy reverted the remote edit: {stored}"
    );
    assert!(
        !stored.contains("X-JMAP-BASE"),
        "the stamp reached the server: {stored}"
    );
}

/// A copy older than every version that the extra keeps has no base, so it must not overwrite.
#[test]
fn a_stamp_that_the_extra_no_longer_keeps_is_out_of_sync() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let extra = loaded_extra(&sync, &id);
    fixture
        .client()
        .contact_update(
            &fixture.account_id,
            &id,
            json!({"emails/e0/address": "vera@remote.example"}),
        )
        .unwrap();
    let refreshed = loaded_extra(&sync, &id);

    let copy = edit_base::stamp(&extra, "VCARD", &edit_base::revision_of(&extra));
    let edited = copy.replace("FN:Vera Oldenburg", "FN:Vera Local");
    let (ok, mut error, _) =
        save_edit(&sync, &edited, &refreshed, E_CONFLICT_RESOLUTION_KEEP_LOCAL);

    assert_eq!(ok, GFALSE);
    unsafe {
        assert_error(
            &mut error,
            e_client_error_quark(),
            E_CLIENT_ERROR_OUT_OF_SYNC as i32,
        );
    }
    let stored = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(stored.contains("FN:Vera Oldenburg"), "{stored}");
    assert!(stored.contains("vera@remote.example"), "{stored}");
}

/// A NUL in a server card must not put each later edit of the contact out of sync.
#[test]
fn an_edit_of_a_contact_with_a_nul_from_the_server_is_not_out_of_sync() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera\u{0}Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let uid = CString::new(id.as_str()).unwrap();
    let mut contact: *mut EContact = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    let (copy, extra) = unsafe {
        let ok = ops::load_contact(
            &sync,
            uid.as_ptr(),
            ptr::null(),
            &mut contact,
            &mut extra,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        let copy = marshal::vcard_from_contact(contact).unwrap();
        marshal::contact_unref(contact);
        (copy, take_string(&mut extra))
    };

    let edited = copy.replace("vera@example.com", "vera@local.example");
    assert_ne!(edited, copy);
    let (ok, error, _) = save_edit(&sync, &edited, &extra, E_CONFLICT_RESOLUTION_FAIL);

    assert!(error.is_null(), "the edit failed: {}", unsafe {
        CStr::from_ptr((*error).message).to_string_lossy()
    });
    assert_eq!(ok, GTRUE);
    let stored = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(stored.contains("vera@local.example"), "{stored}");
    let card = fixture
        .client()
        .contact_get(&fixture.account_id, std::slice::from_ref(&id))
        .unwrap()
        .list
        .remove(0);
    assert_eq!(
        card.name.and_then(|name| name.full).as_deref(),
        Some("Vera\u{0}Oldenburg"),
        "the edit changed the name that the user did not edit"
    );
}

#[test]
fn keep_server_keeps_the_remote_value_of_a_property_both_sides_changed() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let extra = loaded_extra(&sync, &id);
    fixture
        .client()
        .contact_update(
            &fixture.account_id,
            &id,
            json!({"emails/e0/address": "vera@remote.example"}),
        )
        .unwrap();

    let edited = extra.replace("vera@example.com", "vera@local.example");
    let (ok, error, _) = save_edit(&sync, &edited, &extra, E_CONFLICT_RESOLUTION_KEEP_SERVER);

    assert_eq!(ok, GTRUE);
    assert!(error.is_null());
    let stored = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(stored.contains("vera@remote.example"), "{stored}");
}

#[test]
fn fail_reports_out_of_sync_for_a_property_both_sides_changed() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let extra = loaded_extra(&sync, &id);
    fixture
        .client()
        .contact_update(
            &fixture.account_id,
            &id,
            json!({"emails/e0/address": "vera@remote.example"}),
        )
        .unwrap();

    let edited = extra.replace("vera@example.com", "vera@local.example");
    let (ok, mut error, _) = save_edit(&sync, &edited, &extra, E_CONFLICT_RESOLUTION_FAIL);

    assert_eq!(ok, GFALSE);
    unsafe {
        assert_error(
            &mut error,
            e_client_error_quark(),
            E_CLIENT_ERROR_OUT_OF_SYNC as i32,
        );
    }
    let stored = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(stored.contains("vera@remote.example"), "{stored}");
}

#[test]
fn each_conflict_resolution_maps_to_its_on_conflict() {
    let cases = [
        (E_CONFLICT_RESOLUTION_FAIL, OnConflict::Fail),
        (E_CONFLICT_RESOLUTION_KEEP_SERVER, OnConflict::KeepServer),
        (E_CONFLICT_RESOLUTION_KEEP_LOCAL, OnConflict::KeepLocal),
        (E_CONFLICT_RESOLUTION_USE_NEWER, OnConflict::KeepLocal),
        (E_CONFLICT_RESOLUTION_WRITE_COPY, OnConflict::KeepLocal),
        (99, OnConflict::KeepLocal),
    ];
    for (resolution, expected) in cases {
        assert_eq!(ops::on_conflict(resolution), expected, "{resolution}");
    }
}

#[test]
fn on_conflict_shares_core_mapping() {
    let core_fn = jmap_backend_core::marshal::on_conflict as *const () as usize;
    let ops_fn = ops::on_conflict as *const () as usize;
    assert_eq!(ops_fn, core_fn);
}

// ---------------------------------------------------------------------------
// the error mapping itself

/// Verifies `SyncError` variants map to expected `GError` domains and codes.
#[test]
fn each_sync_error_carries_the_code_evolution_routes_on() {
    let cases: Vec<(SyncError, u32, i32)> = vec![
        (
            SyncError::NotFound("K1".to_owned()),
            unsafe { e_book_client_error_quark() },
            E_BOOK_CLIENT_ERROR_CONTACT_NOT_FOUND as i32,
        ),
        (
            SyncError::Client(jmap_client::Error::Transport("down".to_owned())),
            unsafe { e_client_error_quark() },
            E_CLIENT_ERROR_REPOSITORY_OFFLINE as i32,
        ),
        (
            SyncError::VCard(jmap_vcard::VCardError::NotAVCard),
            unsafe { e_client_error_quark() },
            E_CLIENT_ERROR_INVALID_ARG as i32,
        ),
        (
            SyncError::OutOfSync("K2".to_owned()),
            unsafe { e_client_error_quark() },
            E_CLIENT_ERROR_OUT_OF_SYNC as i32,
        ),
        (
            SyncError::PhotoTooLarge {
                photo_octets: 1_048_576,
            },
            unsafe { e_client_error_quark() },
            E_CLIENT_ERROR_INVALID_ARG as i32,
        ),
    ];

    for (error, domain, code) in cases {
        let mut gerror = ops::to_gerror(&error);
        // SAFETY: to_gerror hands ownership of a fresh GError over.
        unsafe { assert_error(&mut gerror, domain, code) };
    }
}

#[test]
fn loading_nothing_is_an_invalid_argument_not_a_panic() {
    let fixture = Fixture::start();
    let mut error: *mut GError = ptr::null_mut();
    let mut contact: *mut EContact = ptr::null_mut();

    unsafe {
        let ok = ops::load_contact(
            &fixture.sync(),
            ptr::null(),
            ptr::null(),
            &mut contact,
            ptr::null_mut(),
            &mut error,
        );
        assert_eq!(ok, GFALSE);
        assert_error(
            &mut error,
            e_client_error_quark(),
            E_CLIENT_ERROR_INVALID_ARG as i32,
        );
    }
}

#[test]
fn ops_report_errors_when_server_connection_fails() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let id = fixture.seed_default("Vera Oldenburg", "vera@example.com");
    let uid = CString::new(id.to_string()).unwrap();
    let contact_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Alice\r\nEND:VCARD\r\n";
    let contact = marshal::contact_from_vcard(contact_vcard);
    assert!(!contact.is_null());

    // Drop the server to simulate connection/transport failures
    drop(fixture.server);

    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        // 1. list_existing fails
        let mut objects: *mut GSList = ptr::null_mut();
        let mut tag: *mut gchar = ptr::null_mut();
        assert_eq!(
            ops::list_existing(&sync, &|_| None, &mut tag, &mut objects, &mut error),
            GFALSE
        );
        assert!(!error.is_null());
        glib_sys::g_clear_error(&mut error);

        // 2. get_changes fails with Outcome::Failed
        let tag_c = CString::new("state-1").unwrap();
        let mut outs = ChangeOuts::default();
        let outcome = ops::get_changes(
            &sync,
            tag_c.as_ptr(),
            &mut outs.tag,
            &mut outs.repeat,
            &mut outs.created,
            &mut outs.modified,
            &mut outs.removed,
            &mut error,
        );
        assert!(matches!(outcome, Outcome::Failed), "{outcome:?}");
        assert!(!error.is_null());
        glib_sys::g_clear_error(&mut error);

        // 3. load_contact fails
        let mut out_contact: *mut EContact = ptr::null_mut();
        assert_eq!(
            ops::load_contact(
                &sync,
                uid.as_ptr(),
                ptr::null(),
                &mut out_contact,
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert!(!error.is_null());
        glib_sys::g_clear_error(&mut error);

        // 4. save_contact fails
        let mut new_uid: *mut gchar = ptr::null_mut();
        let mut new_extra: *mut gchar = ptr::null_mut();
        assert_eq!(
            ops::save_contact(
                &sync,
                GFALSE,
                E_CONFLICT_RESOLUTION_FAIL,
                contact,
                ptr::null(),
                &mut new_uid,
                &mut new_extra,
                &mut None,
                &mut error,
            ),
            GFALSE
        );
        assert!(!error.is_null());
        glib_sys::g_clear_error(&mut error);

        // 5. remove_contact fails
        assert_eq!(
            ops::remove_contact(&sync, uid.as_ptr(), &mut None, &mut error),
            GFALSE
        );
        assert!(!error.is_null());
        glib_sys::g_clear_error(&mut error);

        marshal::contact_unref(contact);
    }
}

#[test]
fn saving_and_loading_a_contact_round_trips_x509_and_pgp_certificates() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let contact = marshal::contact_from_vcard(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         FN:Alice Cert\r\n\
         EMAIL:alice@example.com\r\n\
         KEY;ENCODING=b;TYPE=X509:MIIBCgKCAQE=\r\n\
         KEY;ENCODING=b;TYPE=PGP:UEdQS0VZREFUQQ==\r\n\
         END:VCARD\r\n",
    );
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            ptr::null_mut(),
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        marshal::contact_unref(contact);

        // Load back from the mock server through EDS marshaling and verify both certs.
        let uid_c = CString::new(assigned).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            ptr::null_mut(),
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());

        let x509 = e_contact_get(loaded, E_CONTACT_X509_CERT).cast::<EContactCert>();
        assert!(!x509.is_null(), "loaded contact missing X.509 cert");
        let got_x509 = std::slice::from_raw_parts((*x509).data.cast::<u8>(), (*x509).length);
        assert_eq!(got_x509, &[0x30, 0x82, 0x01, 0x0a, 0x02, 0x82, 0x01, 0x01]);
        e_contact_cert_free(x509);

        let pgp = e_contact_get(loaded, E_CONTACT_PGP_CERT).cast::<EContactCert>();
        assert!(!pgp.is_null(), "loaded contact missing PGP cert");
        let got_pgp = std::slice::from_raw_parts((*pgp).data.cast::<u8>(), (*pgp).length);
        assert_eq!(got_pgp, b"PGPKEYDATA");
        e_contact_cert_free(pgp);

        marshal::contact_unref(loaded);
    }
}

#[test]
fn saving_updating_and_loading_a_contact_preserves_specialized_phone_slots() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let contact = marshal::contact_from_vcard(
        "BEGIN:VCARD\r\n\
         VERSION:3.0\r\n\
         FN:Alice Phones\r\n\
         EMAIL:alice@example.com\r\n\
         TEL;TYPE=WORK,VOICE,TEXT:+49 30 9999\r\n\
         TEL;TYPE=MAIN-NUMBER:+49 30 8888\r\n\
         END:VCARD\r\n",
    );
    assert!(!contact.is_null());

    let eds_slots: &[(u32, &str, &str)] = &[
        (E_CONTACT_PHONE_TTYTDD, "+49 30 2001", "textphone"),
        (E_CONTACT_PHONE_CAR, "+49 30 2002", "muelli.github.io:car"),
        (E_CONTACT_PHONE_ISDN, "+49 30 2003", "muelli.github.io:isdn"),
        (
            E_CONTACT_PHONE_CALLBACK,
            "+49 30 2004",
            "muelli.github.io:callback",
        ),
        (
            E_CONTACT_PHONE_COMPANY,
            "+49 30 2005",
            "muelli.github.io:company",
        ),
        (
            E_CONTACT_PHONE_RADIO,
            "+49 30 2006",
            "muelli.github.io:radio",
        ),
        (
            E_CONTACT_PHONE_TELEX,
            "+49 30 2007",
            "muelli.github.io:telex",
        ),
        (
            E_CONTACT_PHONE_ASSISTANT,
            "+49 30 2008",
            "muelli.github.io:assistant",
        ),
    ];

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        for &(field, number, _) in eds_slots {
            let num_c = CString::new(number).unwrap();
            e_contact_set(contact, field, num_c.as_ptr().cast());
        }

        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        let extra = take_string(&mut new_extra);
        marshal::contact_unref(contact);

        // Verify stored features on jmap-mock before reload.
        let stored = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned.clone())])
            .expect("contacts_get")
            .list
            .into_iter()
            .next()
            .expect("stored card");
        let stored_phones = stored.phones.as_ref().expect("stored phones");
        for &(_, number, expected_feature) in eds_slots {
            let found = stored_phones
                .values()
                .find(|p| p.number == number)
                .unwrap_or_else(|| panic!("missing phone {number} in {stored_phones:?}"));
            assert_eq!(
                found.features,
                Some(json!({ expected_feature: true })),
                "wrong feature stored for {number}"
            );
        }
        let voice_text = stored_phones
            .values()
            .find(|p| p.number == "+49 30 9999")
            .expect("voice+text phone");
        assert_eq!(
            voice_text.features,
            Some(json!({"voice": true, "text": true}))
        );
        let main_num = stored_phones
            .values()
            .find(|p| p.number == "+49 30 8888")
            .expect("main-number phone");
        assert_eq!(main_num.features, Some(json!({"main-number": true})));

        // Load back through EDS marshaling and verify every EDS slot is populated.
        let uid_c = CString::new(assigned.clone()).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let mut loaded_extra: *mut gchar = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let loaded_extra_str = take_string(&mut loaded_extra);
        let base_extra = if loaded_extra_str.is_empty() {
            extra
        } else {
            loaded_extra_str
        };

        for &(field, number, _) in eds_slots {
            let val = e_contact_get_const(loaded, field);
            assert!(!val.is_null(), "loaded contact missing slot {field}");
            assert_eq!(CStr::from_ptr(val.cast()).to_str().unwrap(), number);
        }

        // Update the Car Phone number through EDS and save back; verify the edit lands
        // and the unstated `text` feature on the VOICE+TEXT number survives.
        e_contact_set(loaded, E_CONTACT_PHONE_CAR, c"+49 30 7777".as_ptr().cast());
        let base_c = CString::new(base_extra).unwrap();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned)])
            .expect("contacts_get")
            .list
            .into_iter()
            .next()
            .expect("updated card");
        let updated_phones = updated.phones.as_ref().expect("updated phones");
        let updated_car = updated_phones
            .values()
            .find(|p| p.number == "+49 30 7777")
            .expect("updated car phone");
        assert_eq!(
            updated_car.features,
            Some(json!({"muelli.github.io:car": true}))
        );
        let kept_voice_text = updated_phones
            .values()
            .find(|p| p.number == "+49 30 9999")
            .expect("kept voice+text phone");
        assert_eq!(
            kept_voice_text.features,
            Some(json!({"voice": true, "text": true}))
        );
        let kept_main = updated_phones
            .values()
            .find(|p| p.number == "+49 30 8888")
            .expect("kept main-number phone");
        assert_eq!(kept_main.features, Some(json!({"main-number": true})));
    }
}

#[test]
fn partial_dates_and_deathdate_import_and_survive_unrelated_edits() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Ada Lovelace\r\n",
        "BDAY:--12-10\r\n",
        "ANNIVERSARY:1835-07\r\n",
        "DEATHDATE:1852-11-27\r\n",
        "NOTE:Original note\r\n",
        "END:VCARD\r\n",
    );
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        let extra = take_string(&mut new_extra);
        marshal::contact_unref(contact);

        // Verify all three imported anniversaries land on jmap-mock.
        let stored = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned.clone())])
            .expect("contact_get")
            .list
            .into_iter()
            .next()
            .expect("stored card");
        let stored_anniv = stored.anniversaries.as_ref().expect("stored anniversaries");
        assert_eq!(stored_anniv.len(), 3, "got {stored_anniv:?}");
        assert!(
            stored_anniv.values().any(|a| a.kind == "birth"
                && a.date == Some(json!({"@type": "PartialDate", "month": 12, "day": 10}))),
            "missing yearless birth in {stored_anniv:?}"
        );
        assert!(
            stored_anniv.values().any(|a| a.kind == "wedding"
                && a.date == Some(json!({"@type": "PartialDate", "year": 1835, "month": 7}))),
            "missing year-month wedding in {stored_anniv:?}"
        );
        assert!(
            stored_anniv.values().any(|a| a.kind == "death"
                && a.date
                    == Some(json!({"@type": "PartialDate", "year": 1852, "month": 11, "day": 27}))),
            "missing deathdate in {stored_anniv:?}"
        );

        // Reload through EDS: partial dates and death must stay hidden so EDS 3.56 does not clamp them.
        let uid_c = CString::new(assigned.clone()).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let mut loaded_extra: *mut gchar = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let loaded_extra_str = take_string(&mut loaded_extra);
        let base_extra = if loaded_extra_str.is_empty() {
            extra
        } else {
            loaded_extra_str
        };

        let bday_ptr = e_contact_get(loaded, E_CONTACT_BIRTH_DATE);
        assert!(
            bday_ptr.is_null(),
            "yearless birthday must stay hidden from EDS 3.56"
        );
        let anniv_ptr = e_contact_get(loaded, E_CONTACT_ANNIVERSARY);
        assert!(
            anniv_ptr.is_null(),
            "year-month anniversary must stay hidden from EDS 3.56"
        );

        // Make an unrelated edit in Evolution and save back; server anniversaries must survive intact.
        e_contact_set(loaded, E_CONTACT_NOTE, c"Updated note".as_ptr().cast());
        let base_c = CString::new(base_extra).unwrap();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned)])
            .expect("contact_get after update")
            .list
            .into_iter()
            .next()
            .expect("updated card");
        assert_eq!(
            updated
                .notes
                .as_ref()
                .and_then(|n| n.values().next())
                .map(|n| n.note.as_str()),
            Some("Updated note")
        );
        let updated_anniv = updated
            .anniversaries
            .as_ref()
            .expect("anniversaries preserved");
        assert_eq!(updated_anniv, stored_anniv);
    }
}

#[test]
fn vcard4_group_kind_and_members_import_and_reload_as_contact_list() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    // Seed a member contact on the mock so the member lookup of BookSync can
    // map the member reference onto its server JSContact uid.
    let member_vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "UID:urn:uuid:550e8400-e29b-41d4-a716-446655440000\r\n",
        "FN:Alice Member\r\n",
        "EMAIL:alice@example.com\r\n",
        "END:VCARD\r\n",
    );
    let member_contact = marshal::contact_from_vcard(member_vcard);
    assert!(!member_contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let member_ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            member_contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(member_ok, GTRUE);
        assert!(error.is_null());
        let member_id = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(member_contact);

        let vcard = format!(
            concat!(
                "BEGIN:VCARD\r\n",
                "VERSION:4.0\r\n",
                "FN:Engineering Group\r\n",
                "KIND:group\r\n",
                "MEMBER:{member_id}\r\n",
                "NOTE:Initial group\r\n",
                "END:VCARD\r\n",
            ),
            member_id = member_id
        );
        let contact = marshal::contact_from_vcard(&vcard);
        assert!(!contact.is_null());

        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        let extra = take_string(&mut new_extra);
        marshal::contact_unref(contact);

        let stored = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned.clone())])
            .expect("contact_get")
            .list
            .into_iter()
            .next()
            .expect("stored group card");
        assert_eq!(stored.kind.as_deref(), Some("group"));
        let members = stored.members.as_ref().expect("stored members");
        assert_eq!(
            members.get("urn:uuid:550e8400-e29b-41d4-a716-446655440000"),
            Some(&true)
        );

        let uid_c = CString::new(assigned.clone()).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let mut loaded_extra: *mut gchar = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let loaded_extra_str = take_string(&mut loaded_extra);
        let base_extra = if loaded_extra_str.is_empty() {
            extra
        } else {
            loaded_extra_str
        };

        let is_list = e_contact_get(loaded, E_CONTACT_IS_LIST) as usize;
        assert_ne!(is_list, 0, "reloaded group must set E_CONTACT_IS_LIST");

        e_contact_set(
            loaded,
            E_CONTACT_NOTE,
            c"Updated group note".as_ptr().cast(),
        );
        let base_c = CString::new(base_extra).unwrap();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned)])
            .expect("contact_get after update")
            .list
            .into_iter()
            .next()
            .expect("updated group card");
        assert_eq!(updated.kind.as_deref(), Some("group"));
        assert_eq!(updated.members, stored.members);
    }
}

#[test]
fn vcard4_impp_and_numeric_pref_import_and_survive_unrelated_edits() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Grace Hopper\r\n",
        "EMAIL;PREF=2;TYPE=work:second@example.com\r\n",
        "EMAIL;PREF=1;TYPE=home:first@example.com\r\n",
        "URL;PREF=3;TYPE=work:https://work.example/\r\n",
        "URL;PREF=1:https://primary.example/\r\n",
        "IMPP;SERVICE-TYPE=Telegram;USERNAME=grace_tg;PREF=2:https://t.me/grace_tg\r\n",
        "IMPP;TYPE=work;USERNAME=grace.x:xmpp:grace@example.org\r\n",
        "NOTE:Original note\r\n",
        "END:VCARD\r\n",
    );
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        let extra = take_string(&mut new_extra);
        marshal::contact_unref(contact);

        let stored = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned.clone())])
            .expect("contact_get")
            .list
            .into_iter()
            .next()
            .expect("stored card");

        let stored_emails = stored.emails.as_ref().expect("stored emails");
        let first_email = stored_emails
            .values()
            .find(|e| e.address == "first@example.com")
            .expect("first email");
        let second_email = stored_emails
            .values()
            .find(|e| e.address == "second@example.com")
            .expect("second email");
        assert_eq!(first_email.pref, Some(1));
        assert_eq!(second_email.pref, Some(2));

        let stored_links = stored.links.as_ref().expect("stored links");
        let primary_link = stored_links
            .values()
            .find(|l| l.uri == "https://primary.example/")
            .expect("primary link");
        let work_link = stored_links
            .values()
            .find(|l| l.uri == "https://work.example/")
            .expect("work link");
        assert_eq!(primary_link.pref, Some(1));
        assert_eq!(work_link.pref, Some(3));

        let stored_services = stored.online_services.as_ref().expect("stored services");
        let telegram = stored_services
            .values()
            .find(|s| s.service.as_deref() == Some("Telegram"))
            .expect("Telegram service");
        assert_eq!(telegram.user.as_deref(), Some("grace_tg"));
        assert_eq!(telegram.uri.as_deref(), Some("https://t.me/grace_tg"));
        assert_eq!(telegram.pref, Some(2));
        let jabber = stored_services
            .values()
            .find(|s| s.service.as_deref() == Some("Jabber"))
            .expect("Jabber service");
        assert_eq!(jabber.user.as_deref(), Some("grace.x"));
        assert_eq!(jabber.uri.as_deref(), Some("xmpp:grace@example.org"));

        // Reload into EDS: lowest pref rank must land in EMAIL_1 and HOMEPAGE_URL.
        let uid_c = CString::new(assigned.clone()).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let mut loaded_extra: *mut gchar = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let loaded_extra_str = take_string(&mut loaded_extra);
        let base_extra = if loaded_extra_str.is_empty() {
            extra
        } else {
            loaded_extra_str
        };

        let email1 = CStr::from_ptr(e_contact_get_const(loaded, E_CONTACT_EMAIL_1).cast())
            .to_str()
            .unwrap();
        let email2 = CStr::from_ptr(e_contact_get_const(loaded, E_CONTACT_EMAIL_2).cast())
            .to_str()
            .unwrap();
        let homepage = CStr::from_ptr(e_contact_get_const(loaded, E_CONTACT_HOMEPAGE_URL).cast())
            .to_str()
            .unwrap();
        assert_eq!(email1, "first@example.com");
        assert_eq!(email2, "second@example.com");
        assert_eq!(homepage, "https://primary.example/");

        // Unrelated edit must preserve numeric pref ranks, Telegram, and Jabber URI on server.
        e_contact_set(loaded, E_CONTACT_NOTE, c"Edited note".as_ptr().cast());
        let base_c = CString::new(base_extra).unwrap();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned)])
            .expect("contact_get after update")
            .list
            .into_iter()
            .next()
            .expect("updated card");
        assert_eq!(updated.emails, stored.emails);
        assert_eq!(updated.links, stored.links);
        assert_eq!(updated.online_services, stored.online_services);
    }
}

#[test]
fn vcard4_adr_cc_geo_tz_import_and_survive_edits() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Emmy Noether\r\n",
        "ADR;TYPE=work;CC=de;GEO=\"geo:51.5339,9.9355;u=20\";TZ=\"Europe/Berlin\":;;Bunsenstrasse 3;Goettingen;;37073;Germany\r\n",
        "NOTE:Original note\r\n",
        "END:VCARD\r\n",
    );
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        let extra = take_string(&mut new_extra);
        marshal::contact_unref(contact);

        let stored = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned.clone())])
            .expect("contact_get")
            .list
            .into_iter()
            .next()
            .expect("stored card");

        let stored_addr = stored
            .addresses
            .as_ref()
            .and_then(|addrs| addrs.values().next())
            .expect("stored address");
        assert_eq!(stored_addr.country_code.as_deref(), Some("DE"));
        assert_eq!(
            stored_addr.coordinates.as_deref(),
            Some("geo:51.5339,9.9355;u=20")
        );
        assert_eq!(stored_addr.time_zone.as_deref(), Some("Europe/Berlin"));

        // Reload into EDS and apply an unrelated note edit.
        let uid_c = CString::new(assigned.clone()).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let mut loaded_extra: *mut gchar = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let loaded_extra_str = take_string(&mut loaded_extra);
        let base_extra = if loaded_extra_str.is_empty() {
            extra
        } else {
            loaded_extra_str
        };

        e_contact_set(loaded, E_CONTACT_NOTE, c"Updated note".as_ptr().cast());
        let base_c = CString::new(base_extra).unwrap();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned)])
            .expect("contact_get after update")
            .list
            .into_iter()
            .next()
            .expect("updated card");
        let updated_addr = updated
            .addresses
            .as_ref()
            .and_then(|addrs| addrs.values().next())
            .expect("updated address");
        assert_eq!(updated_addr.country_code.as_deref(), Some("DE"));
        assert_eq!(
            updated_addr.coordinates.as_deref(),
            Some("geo:51.5339,9.9355;u=20")
        );
        assert_eq!(updated_addr.time_zone.as_deref(), Some("Europe/Berlin"));
    }
}

#[test]
fn vcard4_related_uri_imports_and_survives_clearing_visible_relation() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Ada Lovelace\r\n",
        "RELATED;TYPE=spouse:urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6\r\n",
        "RELATED;TYPE=\"co-worker,friend\":mailto:bob@example.com\r\n",
        "RELATED;TYPE=manager:Charles Babbage\r\n",
        "NOTE:Original note\r\n",
        "END:VCARD\r\n",
    );
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let ok = ops::save_contact(
            &sync,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            contact,
            ptr::null(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(ok, GTRUE);
        assert!(error.is_null());
        let assigned = take_string(&mut new_uid);
        let extra = take_string(&mut new_extra);
        marshal::contact_unref(contact);

        let stored = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned.clone())])
            .expect("contact_get")
            .list
            .into_iter()
            .next()
            .expect("stored card");

        let stored_rel = stored.related_to.as_ref().expect("stored relatedTo");
        assert_eq!(
            stored_rel["urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6"].relation,
            Some([("spouse".to_owned(), json!(true))].into())
        );
        assert_eq!(
            stored_rel["mailto:bob@example.com"].relation,
            Some(
                [
                    ("co-worker".to_owned(), json!(true)),
                    ("friend".to_owned(), json!(true)),
                ]
                .into()
            )
        );
        assert_eq!(
            stored_rel["Charles Babbage"].relation,
            Some([("manager".to_owned(), json!(true))].into())
        );

        // Reload into EDS: only the plain-name manager appears, and URI keys stay hidden.
        let uid_c = CString::new(assigned.clone()).unwrap();
        let mut loaded: *mut EContact = ptr::null_mut();
        let mut loaded_extra: *mut gchar = ptr::null_mut();
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let loaded_extra_str = take_string(&mut loaded_extra);
        let base_extra = if loaded_extra_str.is_empty() {
            extra
        } else {
            loaded_extra_str
        };

        let spouse_ptr = e_contact_get_const(loaded, E_CONTACT_SPOUSE).cast::<std::ffi::c_char>();
        assert!(
            spouse_ptr.is_null() || CStr::from_ptr(spouse_ptr).to_str().unwrap().is_empty(),
            "URI spouse must not appear in EDS Spouse field"
        );
        let manager_ptr = e_contact_get_const(loaded, E_CONTACT_MANAGER).cast::<std::ffi::c_char>();
        assert!(!manager_ptr.is_null());
        assert_eq!(
            CStr::from_ptr(manager_ptr).to_str().unwrap(),
            "Charles Babbage"
        );

        // Clear the sole visible relation and edit the note: hidden URI relations must survive.
        e_contact_set(loaded, E_CONTACT_MANAGER, c"".as_ptr().cast());
        e_contact_set(loaded, E_CONTACT_NOTE, c"Updated note".as_ptr().cast());
        let base_c = CString::new(base_extra).unwrap();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[Id::new(assigned)])
            .expect("contact_get after update")
            .list
            .into_iter()
            .next()
            .expect("updated card");
        let updated_rel = updated.related_to.as_ref().expect("updated relatedTo");
        assert!(!updated_rel.contains_key("Charles Babbage"));
        assert_eq!(
            updated_rel["urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6"].relation,
            Some([("spouse".to_owned(), json!(true))].into())
        );
        assert_eq!(
            updated_rel["mailto:bob@example.com"].relation,
            Some(
                [
                    ("co-worker".to_owned(), json!(true)),
                    ("friend".to_owned(), json!(true)),
                ]
                .into()
            )
        );
    }
}

#[test]
fn scheduling_addresses_order_by_pref_and_skip_unroundtrippable_uris() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut card = jmap_proto::contacts::ContactCard::simple(
        fixture.ours.clone(),
        "Ada Lovelace",
        "ada@example.com",
    );
    card.scheduling_addresses = Some(
        [
            (
                "s1".to_owned(),
                jmap_proto::contacts::SchedulingAddress::new("mailto:secondary@example.com")
                    .with_pref(2),
            ),
            (
                "s2".to_owned(),
                jmap_proto::contacts::SchedulingAddress::new("mailto:primary@example.com")
                    .with_pref(1),
            ),
            (
                "s_pad".to_owned(),
                jmap_proto::contacts::SchedulingAddress::new(" mailto:padded@example.com"),
            ),
        ]
        .into(),
    );
    let assigned = fixture
        .client()
        .contact_create(&fixture.account_id, &card)
        .expect("contact_create")
        .id
        .expect("assigned id");

    let uid_c = CString::new(assigned.as_str()).unwrap();
    let mut loaded: *mut EContact = ptr::null_mut();
    let mut loaded_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let load_ok = ops::load_contact(
            &sync,
            uid_c.as_ptr(),
            ptr::null(),
            &mut loaded,
            &mut loaded_extra,
            &mut error,
        );
        assert_eq!(load_ok, GTRUE);
        assert!(error.is_null());
        assert!(!loaded.is_null());
        let base_extra = take_string(&mut loaded_extra);

        let vcard = marshal::vcard_from_contact(loaded).expect("vcard_from_contact");
        let unfolded = vcard.replace("\r\n ", "").replace("\r\n\t", "");
        let caladruri: Vec<&str> = unfolded
            .lines()
            .filter(|line| line.starts_with("X-EVOLUTION-CALADRURI"))
            .collect();
        assert_eq!(
            caladruri,
            vec![
                "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s2;VALUE=URI:mailto:primary@example.com",
                "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s1;VALUE=URI:mailto:secondary@example.com",
            ],
            "expected X-EVOLUTION-CALADRURI ordered by pref and without padded URI, got:\n{unfolded}"
        );

        // Save an unrelated note edit: server schedulingAddresses including s_pad stay intact.
        e_contact_set(loaded, E_CONTACT_NOTE, c"Edited note".as_ptr().cast());
        let base_c = CString::new(base_extra).unwrap();
        let mut new_uid: *mut gchar = ptr::null_mut();
        let mut new_extra: *mut gchar = ptr::null_mut();
        let update_ok = ops::save_contact(
            &sync,
            GTRUE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            loaded,
            base_c.as_ptr(),
            &mut new_uid,
            &mut new_extra,
            &mut None,
            &mut error,
        );
        assert_eq!(update_ok, GTRUE);
        assert!(error.is_null());
        let _ = take_string(&mut new_uid);
        let _ = take_string(&mut new_extra);
        marshal::contact_unref(loaded);

        let updated = fixture
            .client()
            .contact_get(&fixture.account_id, &[assigned])
            .expect("contact_get after update")
            .list
            .into_iter()
            .next()
            .expect("updated card");
        let sched = updated
            .scheduling_addresses
            .as_ref()
            .expect("schedulingAddresses preserved");
        assert_eq!(sched["s1"].uri, "mailto:secondary@example.com");
        assert_eq!(sched["s2"].uri, "mailto:primary@example.com");
        assert_eq!(sched["s_pad"].uri, " mailto:padded@example.com");
    }
}
