// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `CamelFolderSummary`: the folder's own copy of what is in the mailbox.
//!
//! The previous increment built one row. This is the collection those rows
//! go into. It turns a folder from an object with a name into a folder with
//! contents. Camel asks a summary for the message count it shows beside the
//! folder, for the uid list the message list is drawn from, and for the row
//! behind every line in it. A folder without one answers none of those,
//! which is why `CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY` (the flag that says
//! the question may be asked at all) could not be set before now.
//!
//! Filling it is not a copy of the listing either, because a listing
//! arrives more than once. The second one meets rows that are already
//! there, and the tests below are mostly about what happens then: which
//! columns a refresh is allowed to rewrite (the ones JMAP calls mutable,
//! and no others), what happens to a row whose message has left the
//! mailbox, and what happens to the marks the *user* made. The server has
//! never heard of those marks, and they would otherwise be undone by every
//! refresh.

mod common;

use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::ptr;

use common::Account;
use eds_sys::compat::{CamelSummaryFolderRecord, summary_dup_uids, summary_free_uids};
use eds_sys::{
    CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY, CAMEL_FOLDER_SUMMARY_DIRTY, CAMEL_MESSAGE_DELETED,
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FOLDER_FLAGGED, CAMEL_MESSAGE_SEEN, CamelFolder,
    CamelFolderSummary, CamelFolderSummaryClass, camel_folder_get_flags,
    camel_folder_get_folder_summary, camel_folder_has_summary_capability,
    camel_folder_summary_check_uid, camel_folder_summary_count, camel_folder_summary_get,
    camel_folder_summary_get_flags, camel_folder_summary_get_folder,
    camel_folder_summary_get_next_uid, camel_folder_summary_get_type,
    camel_folder_summary_get_unread_count, camel_folder_summary_header_load,
    camel_folder_summary_load, camel_folder_summary_save, camel_folder_summary_set_flags,
    camel_message_info_clone, camel_message_info_get_dirty, camel_message_info_get_flags,
    camel_message_info_get_subject, camel_message_info_get_uid, camel_message_info_get_user_flag,
    camel_message_info_ref_summary, camel_message_info_set_flags,
};
use glib_sys::{GError, GFALSE, GTRUE, gboolean};
use gobject_sys::{
    GTypeInstance, g_object_unref, g_type_class_peek, g_type_class_ref, g_type_class_unref,
};
use jmap_mail::folder::new_folder;
use jmap_mail::message_info::{
    message_info_type, server_blob_id, server_keywords, server_thread_id,
};
use jmap_mail::summary::{
    Adopted, adopt_origin, apply_delta, apply_listing, set_summary_state, summary_origin,
    summary_state, summary_type,
};
use jmap_mail_sync::{FolderInfo, Keywords, MessageFlags, MessageSummary};
use jmap_proto::{Id, State};

/// A folder for a mailbox nobody has listed yet, together with the account
/// it hangs off. The store has to outlive the folder, so this returns both.
fn open_folder(account: &Account) -> *mut CamelFolder {
    let mailbox = FolderInfo {
        id: Id::new("Mbx0001"),
        path: "Inbox".to_owned(),
        display_name: "Inbox".to_owned(),
        role: None,
        total: 0,
        unread: 0,
        subscribed: true,
        may_add_items: None,
        may_remove_items: None,
        may_set_seen: None,
        may_set_keywords: None,
        may_share: None,
        account_id: None,
        children: Vec::new(),
    };
    // SAFETY: `account.store` is a live `CamelStore` for as long as the
    // `Account` is.
    let folder = unsafe { new_folder(account.store, &mailbox) };
    assert!(!folder.is_null(), "no folder for the mailbox");
    folder
}

/// The summary Camel would find on that folder.
///
/// # Safety
///
/// `folder` must be a live folder.
unsafe fn summary_of(folder: *mut CamelFolder) -> *mut CamelFolderSummary {
    // SAFETY: the accessor returns the summary the folder owns, borrowed.
    let summary = unsafe { camel_folder_get_folder_summary(folder) };
    assert!(!summary.is_null(), "the folder kept no summary");
    summary
}

/// A row with nothing in it but the one thing a row cannot be without.
fn message(uid: &str) -> MessageSummary {
    MessageSummary {
        uid: Id::new(uid),
        blob_id: None,
        thread_id: None,
        flags: MessageFlags::default(),
        tags: Vec::new(),
        size: 0,
        received_at: None,
        sent_at: None,
        subject: None,
        from: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        message_id: None,
        references: Vec::new(),
        preview: None,
    }
}

/// Every uid the summary holds a row for.
///
/// # Safety
///
/// `summary` must be a live summary.
unsafe fn uids(summary: *mut CamelFolderSummary) -> BTreeSet<String> {
    // SAFETY: the array is a snapshot the caller owns and frees; every element
    // is a NUL-terminated string that lives until it is freed with the array.
    unsafe {
        let array = summary_dup_uids(summary);
        assert!(!array.is_null(), "the summary listed no uids at all");
        let uids = (0..(*array).len)
            .map(|index| {
                let uid = *(*array).pdata.add(index as usize);
                CStr::from_ptr(uid.cast()).to_string_lossy().into_owned()
            })
            .collect();
        summary_free_uids(array);
        uids
    }
}

/// The row for one uid, or `None` where the summary has none. The caller
/// owns what it gets back.
///
/// # Safety
///
/// `summary` must be a live summary.
unsafe fn row(
    summary: *mut CamelFolderSummary,
    uid: &str,
) -> Option<*mut eds_sys::CamelMessageInfo> {
    let uid = CString::new(uid).expect("a uid with no NUL in it");
    // SAFETY: the uid outlives both calls, and `get` returns a reference the
    // caller owns.
    unsafe {
        if camel_folder_summary_check_uid(summary, uid.as_ptr()) == GFALSE {
            return None;
        }
        let info = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the summary knew the uid and had no row");
        Some(info)
    }
}

/// A folder is a name until it has somewhere to keep its contents. Camel
/// gives a summary a back-pointer to its folder; that is how it reaches the
/// store's database. The flag is Camel's own precondition: it tests
/// `HAS_SUMMARY_CAPABILITY` before it asks a folder for a message count. So
/// a folder with a summary and without the flag is one whose contents are
/// never asked for.
#[test]
fn a_folder_keeps_a_summary_of_its_own() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is a live folder this test owns.
    unsafe {
        let summary = summary_of(folder);
        assert_eq!(
            camel_folder_summary_get_folder(summary),
            folder,
            "a summary belongs to the folder it was made for"
        );
        assert_ne!(camel_folder_has_summary_capability(folder), GFALSE);
        assert_ne!(
            camel_folder_get_flags(folder) & CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY,
            0
        );
        assert_eq!(
            camel_folder_summary_count(summary),
            0,
            "a folder nobody has listed yet holds nothing"
        );
        g_object_unref(folder.cast());
    }
}

/// The listing, as rows. One row per message, and no others. A summary is
/// what Camel draws the message list from, so a row too many is a message
/// the user sees and cannot open.
#[test]
fn a_listing_becomes_the_folders_rows() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live, and so is the summary borrowed from it.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);

        assert_eq!(camel_folder_summary_count(summary), 2);
        assert_eq!(
            uids(summary),
            BTreeSet::from(["M1001".to_owned(), "M1002".to_owned()])
        );
        g_object_unref(folder.cast());
    }
}

/// A listing is a poll: Camel redraws the message list for every uid a
/// refresh names as added or removed, so an unchanged mailbox must report no
/// change at all. An `Email` id with a NUL, CR or LF (RFC 8621 §2 forbids one,
/// but a non-conforming server could still send it) is stored under a
/// rewritten uid (`c_string`'s U+FFFD substitution, see `folder_info.rs`).
/// The set this function builds to find rows the listing no longer names must
/// use that same rewritten form, or such a row never matches its own listing
/// and flaps: removed and immediately re-added, every single refresh.
#[test]
fn an_id_that_needs_sanitizing_does_not_flap_on_every_listing() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live, and so is the summary borrowed from it.
    unsafe {
        let summary = summary_of(folder);
        let listing = [message("M1001\nInjected")];
        apply_listing(summary, &listing);
        assert_eq!(camel_folder_summary_count(summary), 1);

        let changes = apply_listing(summary, &listing);
        assert!(
            changes.is_empty(),
            "an unchanged listing reported a change for an id the sanitizer rewrites"
        );
        g_object_unref(folder.cast());
    }
}

/// A row that does not know its own summary cannot tell Camel about a later
/// flag change: `camel_message_info_update_summary_and_folder` reads the
/// back-pointer first and does nothing at all when it is NULL, so the
/// unread/junk counts never move and the folder never emits `changed`. Camel
/// sets the pointer only as a construct property, so a row must be built
/// with its summary from the start.
#[test]
fn a_listed_row_knows_the_summary_that_holds_it() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live, and so is the summary borrowed from it.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);

        let info = row(summary, "M1001").expect("the row this test just listed");
        let owner = camel_message_info_ref_summary(info);
        assert_eq!(
            owner, summary,
            "the row does not point back to the summary that holds it"
        );
        g_object_unref(owner.cast());
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// A JMAP `Email` id is already everything Camel wants a uid to be: unique
/// in the mailbox, immutable, and the thing every later request names the
/// message by. A row under any other name is one that nothing can ever be
/// fetched for. Camel also has a counter of its own that it numbers rows
/// from. So this asserts not only that the row can be found under the
/// server's id, but also that the counter never moved. That second half
/// would still be wrong if a row had been numbered and had happened to land
/// on its own name.
#[test]
fn a_row_keeps_the_id_the_server_gave_it() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live, and the row borrowed below is unreffed here.
    unsafe {
        let summary = summary_of(folder);
        let before = camel_folder_summary_get_next_uid(summary);

        apply_listing(summary, &[message("M1001")]);

        let info = row(summary, "M1001").expect("a row for the message");
        assert_eq!(
            CStr::from_ptr(camel_message_info_get_uid(info)).to_string_lossy(),
            "M1001"
        );
        assert_eq!(
            camel_folder_summary_get_next_uid(summary),
            before,
            "the summary numbered a message the server had already named"
        );
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// The rest of the row comes along with it. The columns `message_info`
/// fills are what a summary is read for. The unread count Camel shows
/// beside the folder is maintained out of the flags word as rows go in.
#[test]
fn a_row_carries_what_the_message_said() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut read = message("M1001");
    read.subject = Some("Q3 plans".to_owned());
    read.flags.seen = true;
    let unread = message("M1002");

    // SAFETY: `folder` is live and the row is unreffed before it goes.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[read, unread]);

        let info = row(summary, "M1001").expect("a row for the message");
        assert_eq!(
            CStr::from_ptr(camel_message_info_get_subject(info)).to_string_lossy(),
            "Q3 plans"
        );
        assert_ne!(camel_message_info_get_flags(info) & CAMEL_MESSAGE_SEEN, 0);
        assert_eq!(
            camel_folder_summary_get_unread_count(summary),
            1,
            "one of the two messages was read"
        );
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// A mailbox is listed again every time the folder is refreshed, and the second
/// listing is mostly the first one. Adding what is already there twice would be
/// every message shown twice.
#[test]
fn a_second_listing_does_not_list_the_same_message_twice() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);
        apply_listing(summary, &[message("M1001"), message("M1002")]);

        assert_eq!(camel_folder_summary_count(summary), 2);
        g_object_unref(folder.cast());
    }
}

/// A message that left the mailbox (deleted, or moved somewhere else, which
/// in JMAP is the same `Email/set`) is a row that Camel would otherwise keep
/// showing and be unable to open. `Email/query` answering without it is the
/// only notice there is.
#[test]
fn a_message_that_left_the_mailbox_loses_its_row() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(
            summary,
            &[message("M1001"), message("M1002"), message("M1003")],
        );
        apply_listing(summary, &[message("M1001"), message("M1003")]);

        assert_eq!(
            uids(summary),
            BTreeSet::from(["M1001".to_owned(), "M1003".to_owned()])
        );
        assert_eq!(camel_folder_summary_count(summary), 2);
        g_object_unref(folder.cast());
    }
}

/// What a refresh is allowed to rewrite. RFC 8621 §4.1 makes every property
/// of an `Email` immutable except `keywords` and `mailboxIds`. So a message
/// that was read since the last listing is the same row with one bit
/// different. Rewriting the whole row would re-derive a dozen columns that
/// cannot have changed, on every message, on every refresh.
#[test]
fn a_message_read_since_the_last_listing_is_marked_read_on_the_row_it_has() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut read = message("M1001");
    read.flags.seen = true;

    // SAFETY: `folder` is live and both rows are unreffed here.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);
        let before = row(summary, "M1001").expect("a row for the message");
        assert_eq!(camel_message_info_get_flags(before) & CAMEL_MESSAGE_SEEN, 0);

        apply_listing(summary, &[read]);

        let after = row(summary, "M1001").expect("a row for the message");
        assert_ne!(camel_message_info_get_flags(after) & CAMEL_MESSAGE_SEEN, 0);
        assert_eq!(after, before, "the row was replaced rather than updated");
        g_object_unref(before.cast());
        g_object_unref(after.cast());
        g_object_unref(folder.cast());
    }
}

/// The marks the server has never heard of. `CAMEL_MESSAGE_DELETED` is one
/// the user made locally. JMAP has no deleted keyword, so nothing in a
/// listing says anything about it. A refresh that cleared it because the
/// server was silent would undo a deletion the user is waiting to have
/// expunged. `FLAGGED` is the opposite case in the same word: the server
/// does speak to it, so a listing that stops carrying `$flagged` takes it
/// off.
#[test]
fn a_refresh_does_not_undo_a_mark_the_server_never_saw() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut flagged = message("M1001");
    flagged.flags.flagged = true;

    // SAFETY: `folder` is live and every row taken is unreffed.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[flagged]);

        let info = row(summary, "M1001").expect("a row for the message");
        camel_message_info_set_flags(info, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED);
        g_object_unref(info.cast());

        apply_listing(summary, &[message("M1001")]);

        let info = row(summary, "M1001").expect("a row for the message");
        let flags = camel_message_info_get_flags(info);
        assert_ne!(
            flags & CAMEL_MESSAGE_DELETED,
            0,
            "the refresh undid a deletion the user had made"
        );
        assert_eq!(
            flags & CAMEL_MESSAGE_FLAGGED,
            0,
            "the server stopped saying the message was flagged"
        );
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// Labels are keywords too (the ones Camel has no bit for), so the same
/// rule applies to them. It has to apply to the whole set, not to one name
/// at a time: a keyword the listing no longer carries is a label the user
/// took off in some other client, and Camel is only told about it by its
/// absence.
///
/// This test takes labels off one at a time, then down to none, because the
/// last one is the case an implementation gets wrong. A listing that
/// carries no keywords at all looks exactly like a listing with nothing to
/// say about them, but it is not. User flags have no way to spell "absent",
/// so an empty set is the whole answer, not a missing one.
#[test]
fn a_label_taken_off_at_the_server_comes_off_the_row() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut labelled = message("M1001");
    labelled.tags = vec!["urgent".to_owned(), "personal".to_owned()];
    let mut relabelled = message("M1001");
    relabelled.tags = vec!["personal".to_owned()];

    // SAFETY: `folder` is live and every row taken is unreffed.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[labelled]);
        apply_listing(summary, &[relabelled]);

        let info = row(summary, "M1001").expect("a row for the message");
        assert_eq!(
            camel_message_info_get_user_flag(info, c"urgent".as_ptr()),
            GFALSE,
            "the label was taken off at the server"
        );
        assert_eq!(
            camel_message_info_get_user_flag(info, c"personal".as_ptr()),
            GTRUE
        );
        g_object_unref(info.cast());

        apply_listing(summary, &[message("M1001")]);

        let info = row(summary, "M1001").expect("a row for the message");
        assert_eq!(
            camel_message_info_get_user_flag(info, c"personal".as_ptr()),
            GFALSE,
            "the last label was taken off at the server too"
        );
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// A mailbox that lost everything. Camel's own answer to an empty listing
/// is an empty folder, not an untouched one. A folder whose rows all
/// vanished is exactly what emptying the trash looks like.
#[test]
fn a_mailbox_that_emptied_empties_the_summary() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);
        apply_listing(summary, &[]);

        assert_eq!(camel_folder_summary_count(summary), 0);
        assert!(row(summary, "M1001").is_none());
        g_object_unref(folder.cast());
    }
}

// ---------------------------------------------------------------------------
// what the listing is reported to have changed

/// The rows are only half of what a listing produces. The other half is
/// the diff. Camel draws a message list once, and then redraws it from the
/// `changed` signal. So a folder that filled its summary and said nothing
/// is a folder whose new mail appears only when the user next clicks away
/// and back.
#[test]
fn a_first_listing_reports_every_row_as_added() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        let changes = apply_listing(summary, &[message("M1001"), message("M1002")]);

        assert!(!changes.is_empty());
        assert_eq!(changes.added(), ["M1001", "M1002"]);
        assert!(changes.removed().is_empty());
        assert!(changes.changed().is_empty());
        g_object_unref(folder.cast());
    }
}

/// The listing that found what it found last time. A refresh is a poll
/// (Camel runs one on a timer, and one every time the folder is opened), so
/// the common answer is that nothing happened. Reporting it as a change
/// would redraw the user's message list, and lose the scroll position,
/// every minute.
#[test]
fn a_listing_that_found_nothing_new_reports_nothing() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);
        let changes = apply_listing(summary, &[message("M1001"), message("M1002")]);

        assert!(changes.is_empty(), "an unchanged mailbox reported a change");
        assert!(changes.added().is_empty());
        assert!(changes.removed().is_empty());
        assert!(changes.changed().is_empty());
        g_object_unref(folder.cast());
    }
}

/// The two columns a refresh may rewrite are the two it may report. A message
/// read in another client is the row Camel has to redraw in bold-no-longer, and
/// nothing else about it moved.
#[test]
fn a_row_whose_flags_moved_is_reported_as_changed() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut read = message("M1001");
    read.flags.seen = true;

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);
        let changes = apply_listing(summary, &[read, message("M1002")]);

        assert_eq!(changes.changed(), ["M1001"]);
        assert!(changes.added().is_empty());
        assert!(changes.removed().is_empty());
        g_object_unref(folder.cast());
    }
}

/// A label is the same kind of change, through a column Camel has no bit
/// for. It has to count as one: Evolution colours the message list by
/// label.
#[test]
fn a_row_whose_labels_moved_is_reported_as_changed() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut labelled = message("M1001");
    labelled.tags = vec!["urgent".to_owned()];

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);
        let changes = apply_listing(summary, &[labelled]);

        assert_eq!(changes.changed(), ["M1001"]);
        g_object_unref(folder.cast());
    }
}

/// The row that went. Camel takes a message off the list only on this
/// notice. A removal reported as nothing is a line the user can click and
/// not open.
#[test]
fn a_message_that_left_the_mailbox_is_reported_as_removed() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);
        let changes = apply_listing(summary, &[message("M1002")]);

        assert_eq!(changes.removed(), ["M1001"]);
        assert!(changes.added().is_empty());
        assert!(changes.changed().is_empty());
        g_object_unref(folder.cast());
    }
}

/// Nothing is ever recent, and that is a decision, not an omission. Camel's
/// fourth list is what runs the user's incoming filters. A JMAP listing
/// cannot tell a message that just arrived from one that was always there:
/// the first refresh of an account finds the whole mailbox. Reporting
/// those as recent would file, or delete, every message the user already
/// had.
#[test]
fn nothing_a_listing_found_is_recent() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        let changes = apply_listing(summary, &[message("M1001")]);

        assert!(changes.recent().is_empty());
        g_object_unref(folder.cast());
    }
}

/// Both mutable columns in one listing. A message read *and* relabelled
/// between two refreshes is ordinary (Evolution's own "mark as read and
/// file it" rule does both at once). It is the case a verdict built with
/// `||` gets wrong: short-circuiting on the flags means the labels are
/// never written at all, and the row keeps a label that was taken off days
/// ago.
#[test]
fn a_row_that_moved_in_both_columns_has_both_of_them_written() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut labelled = message("M1001");
    labelled.tags = vec!["urgent".to_owned()];
    let mut read = message("M1001");
    read.flags.seen = true;

    // SAFETY: `folder` is live and every row taken is unreffed.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[labelled]);
        let changes = apply_listing(summary, &[read]);

        let info = row(summary, "M1001").expect("a row for the message");
        assert_ne!(camel_message_info_get_flags(info) & CAMEL_MESSAGE_SEEN, 0);
        assert_eq!(
            camel_message_info_get_user_flag(info, c"urgent".as_ptr()),
            GFALSE,
            "the flags were written and the labels were not"
        );
        assert_eq!(changes.changed(), ["M1001"]);
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// The reason the summary is a subclass at all. Camel builds rows itself
/// whenever it reads a folder back off disk, and this class field is the
/// only thing that says which kind to build. So the answer here and the
/// answer `new_message_info` gives have to be the same one, or a folder
/// would hold two kinds of row, depending on where each came from.
#[test]
fn the_summary_declares_the_provider_s_own_row_type() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live and owns its summary, whose class is owned by the
    // type system and outlives both.
    unsafe {
        let summary = summary_of(folder);
        let class = (*summary.cast::<GTypeInstance>())
            .g_class
            .cast::<CamelFolderSummaryClass>();
        assert!(!class.is_null(), "the summary has no class");

        assert_eq!((*class).message_info_type, message_info_type());
        g_object_unref(folder.cast());
    }
}

/// Camel clones a row when one has to exist outside the summary it belongs
/// to. The summary the copy is being made for decides the copy's type.
/// Cloned into this provider's summary, the copy is this provider's own
/// row. A copy that had forgotten the keywords the server holds would be a
/// row whose next flag change looked like the removal of every one of them.
#[test]
fn a_row_cloned_into_the_summary_keeps_the_keywords_it_remembered() {
    let account = Account::open();
    let folder = open_folder(&account);
    let mut listed = message("M2001");
    listed.tags = vec!["Work".to_owned()];

    // SAFETY: `folder` is live; the row and its clone are both references this
    // test owns.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, std::slice::from_ref(&listed));
        let info = row(summary, "M2001").expect("a row for the message");

        let clone = camel_message_info_clone(info, summary);
        assert!(!clone.is_null(), "Camel cloned nothing");

        assert_eq!(
            server_keywords(clone),
            Some(Keywords::new(&listed.flags, &listed.tags))
        );
        g_object_unref(clone.cast());
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// The thread id survives the same clone, for the same reason. A copy that
/// forgot it would be a row for which this provider can no longer say
/// which JMAP thread it belongs to.
#[test]
fn a_row_cloned_into_the_summary_keeps_the_thread_id_it_remembered() {
    let account = Account::open();
    let folder = open_folder(&account);
    let mut listed = message("M2002");
    listed.thread_id = Some(Id::new("T2002"));

    // SAFETY: `folder` is live; the row and its clone are both references this
    // test owns.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, std::slice::from_ref(&listed));
        let info = row(summary, "M2002").expect("a row for the message");

        let clone = camel_message_info_clone(info, summary);
        assert!(!clone.is_null(), "Camel cloned nothing");

        assert_eq!(server_thread_id(clone), Some(Id::new("T2002")));
        g_object_unref(clone.cast());
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// A new blob id is on disk after the next save, also when the listing changed
/// nothing else. A clone has it too.
#[test]
fn a_new_blob_id_is_saved_and_cloned() {
    let account = Account::open();
    let folder = open_folder(&account);
    let mut listed = message("M2003");
    listed.blob_id = Some(Id::new("B1"));

    // SAFETY: `folder` is live; each row is a reference this test owns.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, std::slice::from_ref(&listed));
        assert_ne!(camel_folder_summary_save(summary, ptr::null_mut()), GFALSE);

        for (blob, relist) in [("B2", true), ("B3", false)] {
            listed.blob_id = Some(Id::new(blob));
            let changes = match relist {
                true => apply_listing(summary, std::slice::from_ref(&listed)),
                false => apply_delta(summary, std::slice::from_ref(&listed), &[]),
            };
            assert!(changes.is_empty(), "a new blob id is no change to show");
            let info = row(summary, "M2003").expect("a row for the message");
            assert_eq!(server_blob_id(info), Some(Id::new(blob)));
            assert_ne!(camel_message_info_get_dirty(info), GFALSE);
            let clone = camel_message_info_clone(info, summary);
            assert_eq!(server_blob_id(clone), Some(Id::new(blob)));
            g_object_unref(clone.cast());
            g_object_unref(info.cast());
            assert_ne!(camel_folder_summary_save(summary, ptr::null_mut()), GFALSE);
        }
        g_object_unref(folder.cast());
    }
}

/// The whole point of storing the set at all: it has to be there after a
/// restart. A folder closed and opened again is a new summary over the
/// same rows, read back out of the store's database. This is the state in
/// which a flag change made this morning is diffed against a listing made
/// yesterday.
#[test]
fn the_keywords_a_row_remembers_outlive_the_folder_that_listed_it() {
    let account = Account::open();
    let mut listed = message("M2002");
    listed.flags.seen = true;
    listed.tags = vec!["Read later".to_owned()];

    // SAFETY: every folder is live for as long as it is used and unreffed once;
    // the error out-parameter is only read while it is in scope.
    unsafe {
        let folder = open_folder(&account);
        apply_listing(summary_of(folder), std::slice::from_ref(&listed));
        let mut error: *mut GError = ptr::null_mut();
        assert_ne!(
            camel_folder_summary_save(summary_of(folder), ptr::addr_of_mut!(error)),
            GFALSE,
            "the summary would not save"
        );
        assert!(error.is_null());
        g_object_unref(folder.cast());

        // The same mailbox, opened a second time. This is a folder with a
        // summary that holds nothing until it is loaded, which is what a
        // restart amounts to.
        let reopened = open_folder(&account);
        assert_ne!(
            camel_folder_summary_load(summary_of(reopened), ptr::addr_of_mut!(error)),
            GFALSE,
            "the summary would not load"
        );
        assert!(error.is_null());

        let info = row(summary_of(reopened), "M2002").expect("a row read back off disk");
        assert_eq!(
            server_keywords(info),
            Some(Keywords::new(&listed.flags, &listed.tags)),
            "the row came back without the keywords it was stored with"
        );
        g_object_unref(info.cast());
        g_object_unref(reopened.cast());
    }
}

/// A summary that has never listed anything has no state to ask a delta
/// from. The question has to be answerable before the first listing, not
/// only after it. A folder opened for the first time is exactly the case
/// where there is nothing. `None` is what makes the next refresh list the
/// whole mailbox, instead of asking `Email/changes` from a state it
/// invented.
#[test]
fn a_summary_that_never_listed_holds_no_state() {
    let account = Account::open();

    // SAFETY: the folder is live until it is unreffed once.
    unsafe {
        let folder = open_folder(&account);
        assert_eq!(
            summary_state(summary_of(folder)),
            None,
            "a summary that listed nothing claimed a state anyway"
        );
        g_object_unref(folder.cast());
    }
}

/// The state a listing came with, asked back. It belongs to the summary,
/// not the folder, because it is a fact about the *rows*. It says what the
/// rows are current as of, so it has to be stored where they are, and
/// loaded when they are.
#[test]
fn the_state_a_summary_was_told_is_the_state_it_reports() {
    let account = Account::open();

    // SAFETY: the folder is live until it is unreffed once.
    unsafe {
        let folder = open_folder(&account);
        set_summary_state(summary_of(folder), State::new("EmailState7"));
        assert_eq!(
            summary_state(summary_of(folder)),
            Some(State::new("EmailState7"))
        );

        // A later listing replaces it. The state is the *last* answer's,
        // never the first one's. A delta asked from a stale state re-reports
        // everything that happened in between. That is a refresh that grows
        // more expensive every time it runs.
        set_summary_state(summary_of(folder), State::new("EmailState9"));
        assert_eq!(
            summary_state(summary_of(folder)),
            Some(State::new("EmailState9"))
        );
        g_object_unref(folder.cast());
    }
}

/// The point of keeping it at all: it has to survive the folder that
/// learnt it. A state that lived only in memory would be no state at all
/// after a restart. Evolution would list every mailbox in full on the
/// first refresh of every session, which is the cost this whole mechanism
/// exists to avoid.
///
/// The state is stored in the summary's own on-disk header, which is the
/// record Camel keeps beside the rows and hands back through
/// `summary_header_load`.
#[test]
fn the_state_outlives_the_folder_that_listed_it() {
    let account = Account::open();

    // SAFETY: every folder is live until it is unreffed once; the error
    // out-parameter is only read while it is in scope.
    unsafe {
        let folder = open_folder(&account);
        set_summary_state(summary_of(folder), State::new("EmailState11"));
        let mut error: *mut GError = ptr::null_mut();
        assert_ne!(
            camel_folder_summary_save(summary_of(folder), ptr::addr_of_mut!(error)),
            GFALSE,
            "the summary would not save"
        );
        assert!(error.is_null());
        g_object_unref(folder.cast());

        // The same mailbox, opened again, with its header read back. This is
        // what Camel does when it builds a folder over rows that are already
        // on disk.
        let reopened = open_folder(&account);
        let name = CString::new("Inbox").expect("a path with no NUL in it");
        assert_ne!(
            camel_folder_summary_header_load(
                summary_of(reopened),
                account.store,
                name.as_ptr(),
                ptr::addr_of_mut!(error),
            ),
            GFALSE,
            "the summary header would not load"
        );
        assert!(error.is_null());

        assert_eq!(
            summary_state(summary_of(reopened)),
            Some(State::new("EmailState11")),
            "the summary came back without the state it was stored with"
        );
        g_object_unref(reopened.cast());
    }
}

/// The `summary_header_load` vfunc Camel would dispatch on one of this
/// provider's summaries, checked to be the provider's own.
///
/// The check is what makes the two tests below say anything. Both of them
/// assert that a header produces *no* state, which is also what the base
/// class's vfunc does, by never looking at the field. Asserting the vfunc
/// is this provider's own first is what tells "the record was read and had
/// nothing in it" apart from "nobody read the record".
///
/// # Safety
///
/// The classes are alive for as long as this crate is loaded. The ref taken
/// here is dropped by the caller.
unsafe fn header_load(
    class: *mut CamelFolderSummaryClass,
) -> unsafe extern "C" fn(*mut CamelFolderSummary, *mut CamelSummaryFolderRecord) -> gboolean {
    // SAFETY: both classes are live. This class is live because the ref is
    // held by the caller. The parent class is live because this class keeps
    // it alive.
    unsafe {
        let parent =
            g_type_class_peek(camel_folder_summary_get_type()).cast::<CamelFolderSummaryClass>();
        let load = (*class).summary_header_load.expect("no header load vfunc");
        assert!(
            !parent.is_null()
                && (*parent)
                    .summary_header_load
                    .map(|inherited| inherited as usize)
                    != Some(load as usize),
            "the summary inherited its header load rather than overriding it"
        );
        load
    }
}

/// A header written before this column existed (or by some other provider)
/// loads as a summary without a state, rather than as a failure, or as a
/// state made of whatever was in the field. The fallback costs one full
/// listing. The alternatives cost the rows.
#[test]
fn a_header_with_no_state_in_it_loads_without_one() {
    let account = Account::open();

    // SAFETY: the folder is live until it is unreffed once. The record is a
    // zeroed `CamelSummaryFolderRecord` that outlives the call, which is the
    // struct the vfunc is defined over. The class is alive for as long as
    // the ref is held.
    unsafe {
        let folder = open_folder(&account);
        let class = g_type_class_ref(summary_type()).cast::<CamelFolderSummaryClass>();
        let load = header_load(class);

        let mut record: CamelSummaryFolderRecord = std::mem::zeroed();
        assert_ne!(
            load(summary_of(folder), ptr::addr_of_mut!(record)),
            GFALSE,
            "a header with no data of ours in it would not load"
        );
        assert_eq!(
            summary_state(summary_of(folder)),
            None,
            "a header that stored no state produced one"
        );

        g_type_class_unref(class.cast());
        g_object_unref(folder.cast());
    }
}

/// A header written in a format this version does not know (by a later
/// version of this provider, on a profile that was downgraded) is the same
/// answer, rather than a state made of a field that means something else.
/// The number in front of the state is what makes the two cases tellable
/// apart.
#[test]
fn a_header_from_an_unknown_format_loads_without_a_state() {
    let account = Account::open();
    // A version this provider does not write, and behind it something shaped
    // like a state. Nothing after the number is ever read.
    let bdata = CString::new(" 99 11-EmailState7").expect("a header with no NUL in it");

    // SAFETY: the folder is live until it is unreffed once. The record is a
    // zeroed `CamelSummaryFolderRecord` whose `bdata` borrows a string that
    // outlives the call (nothing takes ownership of it). The class is alive
    // for as long as the ref is held.
    unsafe {
        let folder = open_folder(&account);
        let class = g_type_class_ref(summary_type()).cast::<CamelFolderSummaryClass>();
        let load = header_load(class);

        let mut record: CamelSummaryFolderRecord = std::mem::zeroed();
        record.bdata = bdata.as_ptr().cast_mut();
        assert_ne!(
            load(summary_of(folder), ptr::addr_of_mut!(record)),
            GFALSE,
            "a header in an unknown format would not load"
        );
        assert_eq!(
            summary_state(summary_of(folder)),
            None,
            "a header this version cannot read produced a state anyway"
        );

        g_type_class_unref(class.cast());
        g_object_unref(folder.cast());
    }
}

/// The origin is stored in the header next to the state. Without it, a
/// restart forgets the server of the rows, and a different server is then
/// adopted without a check.
#[test]
fn the_origin_outlives_the_folder_that_listed_it() {
    let account = Account::open();

    // SAFETY: every folder is live until it is unreffed once; the error
    // out-parameter is only read while it is in scope.
    unsafe {
        let folder = open_folder(&account);
        adopt_origin(
            summary_of(folder),
            "https://old.example/jmap A1",
            &Id::new("Mbx0001"),
            None,
        );
        set_summary_state(summary_of(folder), State::new("EmailState11"));
        let mut error: *mut GError = ptr::null_mut();
        assert_ne!(
            camel_folder_summary_save(summary_of(folder), ptr::addr_of_mut!(error)),
            GFALSE,
            "the summary would not save"
        );
        g_object_unref(folder.cast());

        let reopened = open_folder(&account);
        let name = CString::new("Inbox").expect("a path with no NUL in it");
        assert_ne!(
            camel_folder_summary_header_load(
                summary_of(reopened),
                account.store,
                name.as_ptr(),
                ptr::addr_of_mut!(error),
            ),
            GFALSE,
            "the summary header would not load"
        );
        assert_eq!(
            summary_origin(summary_of(reopened)).as_deref(),
            Some("https://old.example/jmap A1")
        );
        assert_eq!(
            summary_state(summary_of(reopened)),
            Some(State::new("EmailState11"))
        );
        g_object_unref(reopened.cast());
    }
}

/// A header of the format before the origin keeps its state. An upgrade does
/// not list each mailbox again.
#[test]
fn a_header_with_a_state_and_no_origin_loads_its_state() {
    let account = Account::open();
    let bdata = CString::new(" 1 11-EmailState7").expect("a header with no NUL in it");

    // SAFETY: as in the test above for an unknown format.
    unsafe {
        let folder = open_folder(&account);
        let class = g_type_class_ref(summary_type()).cast::<CamelFolderSummaryClass>();
        let load = header_load(class);

        let mut record: CamelSummaryFolderRecord = std::mem::zeroed();
        record.bdata = bdata.as_ptr().cast_mut();
        assert_ne!(load(summary_of(folder), ptr::addr_of_mut!(record)), GFALSE);
        assert_eq!(
            summary_state(summary_of(folder)),
            Some(State::new("EmailState7"))
        );
        assert_eq!(summary_origin(summary_of(folder)), None);

        g_type_class_unref(class.cast());
        g_object_unref(folder.cast());
    }
}

/// A summary with no origin adopts the first one and keeps its rows. A
/// different origin then removes the rows and the state, and reports the
/// removals.
#[test]
fn a_different_origin_removes_the_rows_and_the_state() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);
        set_summary_state(summary, State::new("EmailState3"));

        let adopted = adopt_origin(
            summary,
            "https://old.example/jmap A1",
            &Id::new("Mbx0001"),
            None,
        );
        assert!(
            matches!(adopted, Adopted::Same),
            "the first origin removed rows"
        );
        assert_eq!(uids(summary).len(), 2);
        assert!(matches!(
            adopt_origin(
                summary,
                "https://old.example/jmap A1",
                &Id::new("Mbx0001"),
                None
            ),
            Adopted::Same
        ));

        let Adopted::Replaced(replaced) = adopt_origin(
            summary,
            "https://new.example/jmap A1",
            &Id::new("Mbx0001"),
            None,
        ) else {
            panic!("the new origin replaced no rows");
        };
        assert!(uids(summary).is_empty(), "rows of the old origin stayed");
        assert_eq!(replaced.removed().len(), 2);
        assert_eq!(summary_state(summary), None, "the old state stayed");
        assert_eq!(
            summary_origin(summary).as_deref(),
            Some("https://new.example/jmap A1")
        );
        g_object_unref(folder.cast());
    }
}

/// A header with a version and no state loads no state. An empty state would
/// ask the server for the changes since nothing.
#[test]
fn a_header_with_a_version_and_no_state_loads_no_state() {
    let account = Account::open();
    let bdata = CString::new(" 2").expect("a header with no NUL in it");

    // SAFETY: as in the test above for an unknown format.
    unsafe {
        let folder = open_folder(&account);
        let class = g_type_class_ref(summary_type()).cast::<CamelFolderSummaryClass>();
        let load = header_load(class);

        let mut record: CamelSummaryFolderRecord = std::mem::zeroed();
        record.bdata = bdata.as_ptr().cast_mut();
        assert_ne!(load(summary_of(folder), ptr::addr_of_mut!(record)), GFALSE);
        assert_eq!(summary_state(summary_of(folder)), None);

        g_type_class_unref(class.cast());
        g_object_unref(folder.cast());
    }
}

/// Clears the flag that tells Camel to write the summary, as a save does.
///
/// # Safety
///
/// `summary` must be live.
unsafe fn mark_saved(summary: *mut CamelFolderSummary) {
    // SAFETY: the contract above.
    unsafe {
        let flags = camel_folder_summary_get_flags(summary);
        camel_folder_summary_set_flags(summary, flags & !CAMEL_FOLDER_SUMMARY_DIRTY);
    }
}

/// Whether the next save writes the summary.
///
/// # Safety
///
/// `summary` must be live.
unsafe fn is_dirty(summary: *mut CamelFolderSummary) -> bool {
    // SAFETY: the contract above.
    unsafe { camel_folder_summary_get_flags(summary) & CAMEL_FOLDER_SUMMARY_DIRTY != 0 }
}

/// A first origin must reach the database even when the state does not
/// change. Otherwise a header of the old format never gets its origin, and a
/// later server takes its rows without a check.
#[test]
fn a_first_origin_marks_the_summary_for_a_save() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        set_summary_state(summary, State::new("EmailState3"));
        mark_saved(summary);

        assert!(matches!(
            adopt_origin(
                summary,
                "https://old.example/jmap A1",
                &Id::new("Mbx0001"),
                None
            ),
            Adopted::Same
        ));
        assert!(is_dirty(summary), "the first origin is not saved");

        mark_saved(summary);
        adopt_origin(
            summary,
            "https://new.example/jmap A1",
            &Id::new("Mbx0001"),
            None,
        );
        assert!(is_dirty(summary), "the new origin is not saved");
        g_object_unref(folder.cast());
    }
}

/// The same origin at each refresh changes nothing. Thus it must not cause a
/// write of the database at each poll of each folder.
#[test]
fn the_known_origin_does_not_mark_the_summary_for_a_save() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        adopt_origin(
            summary,
            "https://old.example/jmap A1",
            &Id::new("Mbx0001"),
            None,
        );
        mark_saved(summary);

        assert!(matches!(
            adopt_origin(
                summary,
                "https://old.example/jmap A1",
                &Id::new("Mbx0001"),
                None
            ),
            Adopted::Same
        ));
        assert!(!is_dirty(summary), "the known origin marked a change");
        g_object_unref(folder.cast());
    }
}

/// A delta is not a listing, and the whole difference is here.
/// `Email/changes` answers for the *account*, so what it names is what
/// moved, never what is there. A row it did not mention is a row that
/// nothing was said about. `apply_listing`'s rule (anything unnamed has
/// left the mailbox) would empty the folder on the first refresh that
/// found one new message.
#[test]
fn a_delta_leaves_alone_the_rows_it_did_not_mention() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);

        let changes = apply_delta(summary, &[message("M1003")], &[]);

        assert_eq!(
            uids(summary),
            BTreeSet::from(["M1001".to_owned(), "M1002".to_owned(), "M1003".to_owned()]),
            "a delta removed the rows it was silent about"
        );
        assert_eq!(changes.added(), ["M1003"]);
        assert!(changes.removed().is_empty());
        assert!(changes.changed().is_empty());
        g_object_unref(folder.cast());
    }
}

/// The uids the delta says this mailbox no longer holds: destroyed, filed
/// elsewhere, or moved out by another client. One answer covers all three,
/// because from inside one folder those are the same thing. The row goes,
/// and Camel is told, which is the only notice the message list gets.
#[test]
fn a_message_the_delta_reports_absent_loses_its_row() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001"), message("M1002")]);

        let changes = apply_delta(summary, &[], &[Id::new("M1001")]);

        assert_eq!(uids(summary), BTreeSet::from(["M1002".to_owned()]));
        assert_eq!(changes.removed(), ["M1001"]);
        assert!(changes.added().is_empty());
        g_object_unref(folder.cast());
    }
}

/// Most of what a delta calls absent was never here. `Email/changes`
/// reports on every mailbox of the account, so a message the user filed in
/// some other folder arrives on this folder's `absent` list too. A removal
/// announced for a uid the message list never drew is a change that Camel
/// is asked to make to nothing.
#[test]
fn an_absent_uid_this_folder_never_held_is_not_reported() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);

        let changes = apply_delta(summary, &[], &[Id::new("M2001")]);

        assert_eq!(uids(summary), BTreeSet::from(["M1001".to_owned()]));
        assert!(
            changes.removed().is_empty(),
            "a message that was never in this folder was reported as leaving it"
        );
        assert!(changes.is_empty(), "a delta about elsewhere moved a folder");
        g_object_unref(folder.cast());
    }
}

/// A message the delta found in this mailbox, with no row for it yet, has
/// just arrived. This is the one place that can be said honestly, which is
/// what Camel's fourth list is for. A listing cannot say this: it finds the
/// whole mailbox, so its "added" is every message the user already had, and
/// the incoming filters would run over all of them. A delta's added rows
/// are the ones that moved since a state the folder itself recorded.
#[test]
fn a_message_a_delta_saw_arrive_is_recent() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live, and so is the row borrowed below.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);

        let mut arrival = message("M1002");
        arrival.subject = Some("Q4 plans".to_owned());
        let changes = apply_delta(summary, &[arrival], &[]);

        assert_eq!(changes.added(), ["M1002"]);
        assert_eq!(changes.recent(), ["M1002"]);

        let info = row(summary, "M1002").expect("a row for the arrival");
        assert_eq!(
            CStr::from_ptr(camel_message_info_get_subject(info)).to_string_lossy(),
            "Q4 plans",
            "the arrival's row was added without what the delta said about it"
        );
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}

/// The other half of that. A message the delta named because its flags
/// moved is one the folder already holds, so it is a change, and
/// emphatically not an arrival. Reported as recent, it would be filed,
/// forwarded, or deleted by the user's rules every time somebody marked it
/// read.
#[test]
fn a_row_the_delta_only_reflagged_is_changed_and_not_recent() {
    let account = Account::open();
    let folder = open_folder(&account);

    let mut read = message("M1001");
    read.flags.seen = true;

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);

        let changes = apply_delta(summary, &[read], &[]);

        assert_eq!(changes.changed(), ["M1001"]);
        assert!(changes.added().is_empty());
        assert!(
            changes.recent().is_empty(),
            "a message that was already here was reported as newly arrived"
        );
        assert_eq!(camel_folder_summary_count(summary), 1);
        g_object_unref(folder.cast());
    }
}

/// A row the delta mentioned, and nothing about it moved. `Email/changes`
/// is account-wide, so this is ordinary: another mailbox's message can be
/// the reason this folder was handed a delta at all. A row rewritten to
/// what it already said is not a redraw.
#[test]
fn a_delta_that_moved_nothing_reports_nothing() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live.
    unsafe {
        let summary = summary_of(folder);
        apply_listing(summary, &[message("M1001")]);

        let changes = apply_delta(summary, &[message("M1001")], &[]);

        assert!(changes.is_empty(), "an unmoved row reported a change");
        assert!(changes.added().is_empty());
        assert!(changes.changed().is_empty());
        assert!(changes.removed().is_empty());
        assert!(changes.recent().is_empty());
        g_object_unref(folder.cast());
    }
}

/// A row a delta adds is not a row waiting to be written back to the
/// server. `apply_listing` follows the same rule, for the same reason:
/// Camel marks an added row as having to be sent, and `crate::synchronize`
/// walks that list. Left set, every message that arrived would be written
/// straight back to the server it arrived from.
#[test]
fn a_row_a_delta_added_is_not_queued_for_the_server() {
    let account = Account::open();
    let folder = open_folder(&account);

    // SAFETY: `folder` is live, and the row is unreffed before the folder goes.
    unsafe {
        let summary = summary_of(folder);
        apply_delta(summary, &[message("M1001")], &[]);

        let info = row(summary, "M1001").expect("a row for the arrival");
        assert_eq!(
            camel_message_info_get_flags(info) & CAMEL_MESSAGE_FOLDER_FLAGGED,
            0,
            "an arrival was queued to be written back to the server"
        );
        g_object_unref(info.cast());
        g_object_unref(folder.cast());
    }
}
