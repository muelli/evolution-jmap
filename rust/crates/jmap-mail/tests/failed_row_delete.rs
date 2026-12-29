// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A refresh, an expunge or a move whose delete of a row fails on disk, and a
//! folder whose rows do not load from the disk.
//!
//! Camel removes a row from memory first and then from its database. The delete
//! on disk can fail, for example when another connection holds the write lock
//! for longer than Camel waits. If the folder then stores a newer state, the
//! next start loads the row again, and no delta from that state names the
//! message. The message stays for good. A trigger makes the delete fail here,
//! because Camel waits about 15 s for each locked statement.

mod common;

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;

use common::Account;
use common::array::StringArray;
use common::signals::uid_list;
use common::summary_db::sql;
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE,
    CamelDataWrapper, CamelFolder, CamelFolderClass, camel_data_wrapper_construct_from_data_sync,
    camel_folder_expunge_sync, camel_folder_get_folder_summary, camel_folder_info_free,
    camel_folder_refresh_info_sync, camel_folder_summary_check_uid, camel_folder_summary_get,
    camel_folder_summary_get_unread_count, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_message_info_get_folder_flagged,
    camel_message_info_ref_summary, camel_message_info_set_flags, camel_mime_message_new,
    camel_store_get_folder_info_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_free, gchar, gssize};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::summary::{adopt_origin, apply_delta, apply_listing, set_summary_state};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::mail::role;
use jmap_proto::{Id, State};

#[test]
fn a_row_whose_delete_failed_in_a_delta_leaves_at_the_next_refresh_and_after_a_restart() {
    failed_delete(Action::Delta);
}

#[test]
fn a_row_whose_delete_failed_in_a_listing_leaves_at_the_next_refresh_and_after_a_restart() {
    failed_delete(Action::Listing);
}

#[test]
fn a_row_whose_delete_failed_in_an_expunge_leaves_at_the_next_refresh_and_after_a_restart() {
    failed_delete(Action::Expunge);
}

#[test]
fn a_local_row_whose_delete_failed_after_its_append_landed_leaves_at_the_next_refresh() {
    failed_delete(Action::Append);
}

#[test]
fn a_row_whose_delete_failed_in_a_move_leaves_at_the_next_refresh_and_after_a_restart() {
    failed_delete(Action::Move);
}

/// The change that removes a row while the delete on disk fails.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    /// Another client destroys the message, and a delta removes the row.
    Delta,
    /// As [`Action::Delta`], but the server refuses the state of the folder,
    /// so the refresh lists the mailbox in full.
    Listing,
    /// The user deletes the message and expunges the folder, which has no trash.
    Expunge,
    /// The user moves the message into another folder.
    Move,
    /// The user appends a message offline. At the reconnect, the append lands,
    /// and the local row of the queued append must go.
    Append,
}

fn failed_delete(action: Action) {
    let server = MockServer::builder().start();
    // A push connect refreshes the open folders at a time the test does not control.
    let _no_push = server.hold_event_source();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Archive", None);
        account.seed_email(seed(&inbox, "First"));
        account.seed_email(seed(&inbox, "Second"));
    }
    let scratch = std::env::temp_dir().join(format!(
        "jmap-failed-row-delete-{}-{action:?}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);

    let account = Account::open_at(scratch.clone()).keep_directory();
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let mut gone = listed(folder).pop().expect("the folder listed nothing");
    if action == Action::Append {
        assert!(account.jmap().drop_connection());
        gone = append_offline(folder);
        connect(&account, &server);
    }
    let key = CString::new(gone.as_str()).expect("a uid with no NUL");
    if matches!(action, Action::Delta | Action::Listing) {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        assert!(account.destroy_email(&Id::new(gone.clone())));
    }

    // The action removes the row, and the delete on disk fails.
    let db = Path::new(&account.cache_dir()).join("folders.db");
    sql(
        &db,
        "CREATE TRIGGER refuse BEFORE DELETE ON {inbox} \
         BEGIN SELECT RAISE(ABORT, 'the disk refuses'); END",
    );
    match action {
        Action::Delta => refresh(folder),
        Action::Listing => {
            // SAFETY: a live folder with a summary of ours.
            unsafe {
                set_summary_state(
                    camel_folder_get_folder_summary(folder),
                    State::new("a state from some other server"),
                );
            }
            refresh(folder);
        }
        Action::Expunge => {
            // SAFETY: a live folder with a summary of ours, a uid alive across
            // the calls, and a row reference that is released.
            unsafe {
                let row =
                    camel_folder_summary_get(camel_folder_get_folder_summary(folder), key.as_ptr());
                assert!(!row.is_null(), "no row for {gone}");
                camel_message_info_set_flags(row, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED);
                g_object_unref(row.cast());
            }
            let mut error: *mut GError = ptr::null_mut();
            // SAFETY: a live folder of ours, and a writable, NULL out-parameter.
            let ok = unsafe { camel_folder_expunge_sync(folder, ptr::null_mut(), &mut error) };
            assert_ne!(ok, GFALSE, "the expunge failed: {}", message(error));
        }
        Action::Move => {
            let archive = open(&account, "Archive");
            let uids = StringArray::of(&[gone.as_str()]);
            let mut error: *mut GError = ptr::null_mut();
            // SAFETY: two live folders of ours, a uid array that outlives the
            // call, no out-parameter for the new uids, and a writable error
            // that is NULL.
            let ok = unsafe {
                camel_folder_transfer_messages_to_sync(
                    folder,
                    uids.as_ptr(),
                    archive,
                    GTRUE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut error,
                )
            };
            assert_ne!(ok, GFALSE, "the move failed: {}", message(error));
            // SAFETY: the reference `open` gave.
            unsafe { g_object_unref(archive.cast()) };
        }
        Action::Append => {
            let mut error: *mut GError = ptr::null_mut();
            // SAFETY: a live folder of ours, and a writable, NULL out-parameter.
            let ok = unsafe {
                camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error)
            };
            assert_ne!(ok, GFALSE, "the synchronize failed: {}", message(error));
        }
    }
    sql(&db, "DROP TRIGGER refuse");
    // SAFETY: a live folder with a summary of ours, and a uid alive across the
    // calls. The row reference that `camel_folder_summary_get` gives is released.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        // `camel_folder_summary_get` reads a row from the disk when memory has none.
        assert_ne!(
            camel_folder_summary_check_uid(summary, key.as_ptr()),
            GFALSE,
            "the row whose delete failed left the folder"
        );
        let row = camel_folder_summary_get(summary, key.as_ptr());
        assert!(!row.is_null(), "no row for {gone}");
        // A row that is not linked to the summary changes no count when the user reads it.
        let owner = camel_message_info_ref_summary(row);
        assert!(!owner.is_null(), "the kept row has no summary");
        g_object_unref(owner.cast());
        if matches!(action, Action::Delta | Action::Listing) {
            assert_eq!(
                camel_message_info_get_folder_flagged(row),
                GFALSE,
                "the row whose delete failed waits to go to the server"
            );
        }
        g_object_unref(row.cast());
    }

    refresh(folder);
    let uids = listed(folder);
    assert!(
        !uids.contains(&gone),
        "the message {gone} stays after the next refresh: {uids:?}"
    );
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    drop(account);

    let account = Account::open_at(scratch);
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let uids = listed(folder);
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    assert!(
        !uids.contains(&gone),
        "the message {gone} came back after a restart: {uids:?}"
    );
    let left = match action {
        Action::Append => 3,
        _ => 1,
    };
    assert_eq!(uids.len(), left, "{uids:?}");
}

/// A row that is not in memory, and whose read and delete both fail. Nothing
/// can go back after the delete, so the refresh must not take the uid away.
#[test]
fn a_row_that_does_not_load_and_whose_delete_failed_leaves_at_the_next_refresh() {
    let server = MockServer::builder().start();
    let _no_push = server.hold_event_source();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(seed(&inbox, "First"));
        account.seed_email(seed(&inbox, "Second"));
    }
    let scratch = std::env::temp_dir().join(format!(
        "jmap-failed-row-delete-{}-unloaded",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    let account = Account::open_at(scratch.clone()).keep_directory();
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let gone = listed(folder).pop().expect("the folder listed nothing");
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    drop(account);

    // A new start loads the uids, but no row.
    let account = Account::open_at(scratch.clone()).keep_directory();
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        assert!(account.destroy_email(&Id::new(gone.clone())));
    }
    let db = Path::new(&account.cache_dir()).join("folders.db");
    sql(&db, "ALTER TABLE {inbox} RENAME TO away");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and a writable, NULL out-parameter. The
    // refresh can fail here: only the rows matter.
    unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    sql(&db, "ALTER TABLE away RENAME TO {inbox}");
    let key = CString::new(gone.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder with a summary, and a uid alive across the call.
    let kept = unsafe {
        camel_folder_summary_check_uid(camel_folder_get_folder_summary(folder), key.as_ptr())
    };
    assert_ne!(kept, GFALSE, "the uid of a row still on disk left memory");

    refresh(folder);
    assert!(
        !listed(folder).contains(&gone),
        "{gone} stays after the next refresh"
    );
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    drop(account);

    let account = Account::open_at(scratch);
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let uids = listed(folder);
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    assert_eq!(uids.len(), 1, "{gone} came back after a restart: {uids:?}");
}

#[test]
fn a_summary_that_did_not_load_loads_at_the_next_refresh() {
    failed_load(Repaired::BeforeRefresh);
}

#[test]
fn a_summary_that_does_not_load_at_the_refresh_leaves_no_row_after_a_restart() {
    failed_load(Repaired::BeforeRestart);
}

#[test]
fn a_summary_that_loads_after_a_second_failure_lists_in_full() {
    failed_load(Repaired::InSession);
}

/// When the rows can be read again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Repaired {
    BeforeRefresh,
    /// After one refresh that could not read them, in the same session.
    InSession,
    /// As [`Repaired::InSession`], but only after the session.
    BeforeRestart,
}

/// Opens a folder whose rows cannot be read, while another client destroys a
/// message. The delta names a row that is only on disk. If the refresh stores
/// the new state, no later delta names that row again.
fn failed_load(repaired: Repaired) {
    let server = MockServer::builder().start();
    let _no_push = server.hold_event_source();
    let inbox = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(seed(&inbox, "First"));
        account.seed_email(seed(&inbox, "Second"));
        inbox
    };
    let scratch = std::env::temp_dir().join(format!(
        "jmap-failed-summary-load-{}-{repaired:?}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);
    let account = Account::open_at(scratch.clone()).keep_directory();
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let mut left = listed(folder);
    let gone = left.pop().expect("the folder listed nothing");
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    let db = Path::new(&account.cache_dir()).join("folders.db");
    drop(account);

    // The read of the uids fails at the open.
    sql(&db, "ALTER TABLE {inbox} RENAME COLUMN flags TO away");
    let account = Account::open_at(scratch.clone()).keep_directory();
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    assert!(listed(folder).is_empty(), "the fixture broke no load");
    if repaired == Repaired::BeforeRefresh {
        sql(&db, "ALTER TABLE {inbox} RENAME COLUMN away TO flags");
    }
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        assert!(account.destroy_email(&Id::new(gone.clone())));
    }
    refresh(folder);
    assert_eq!(listed(folder), left, "after the refresh");
    if repaired == Repaired::BeforeRefresh {
        assert_eq!(unread(folder), 1, "the unread count after the refresh");
    }
    if repaired == Repaired::InSession {
        // A message that arrives and leaves after the state on disk. A delta
        // from that state need not name it (RFC 8620 §5.2).
        let third = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.deliver_email(seed(&inbox, "Third"))
        };
        refresh(folder);
        assert!(listed(folder).contains(&third.to_string()));
        sql(&db, "ALTER TABLE {inbox} RENAME COLUMN away TO flags");
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            assert!(account.destroy_email(&third));
        }
        refresh(folder);
        assert_eq!(listed(folder), left, "after the rows loaded");
    }
    if repaired == Repaired::BeforeRestart {
        sql(&db, "ALTER TABLE {inbox} RENAME COLUMN away TO flags");
    }
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    drop(account);

    let account = Account::open_at(scratch);
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let uids = listed(folder);
    assert_eq!(unread(folder), 1, "the unread count after a restart");
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    assert_eq!(uids, left, "{gone} came back after a restart");
}

fn unread(folder: *mut CamelFolder) -> u32 {
    // SAFETY: a live folder with a summary.
    unsafe { camel_folder_summary_get_unread_count(camel_folder_get_folder_summary(folder)) }
}

/// Appends a message to `folder` while the store has no connection, and
/// returns the uid of the local row.
fn append_offline(folder: *mut CamelFolder) -> String {
    const MESSAGE: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Subject: Draft\r\n\
Message-ID: <draft@example.com>\r\n\
Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\
\r\n\
A draft.\r\n";
    let mut uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a fresh message that this function owns, a live buffer of the
    // length given, and out-parameters that are writable and NULL. The class
    // reference runs class_init, which installs the vfunc; the wrapper would
    // try to connect first and fail. The uid is freed after the copy.
    unsafe {
        let mime = camel_mime_message_new();
        let parsed = camel_data_wrapper_construct_from_data_sync(
            mime.cast::<CamelDataWrapper>(),
            MESSAGE.as_ptr().cast(),
            MESSAGE.len() as gssize,
            ptr::null_mut(),
            &mut error,
        );
        assert_ne!(parsed, GFALSE, "the message would not parse");
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let append = (*class)
            .append_message_sync
            .expect("the folder cannot append messages");
        let ok = append(
            folder,
            mime,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        g_object_unref(mime.cast());
        assert_ne!(ok, GFALSE, "the offline append failed: {}", message(error));
        assert!(!uid.is_null(), "the offline append gave no uid");
        let text = CStr::from_ptr(uid).to_string_lossy().into_owned();
        g_free(uid.cast());
        text
    }
}

fn seed(inbox: &Id, subject: &str) -> EmailSeed {
    EmailSeed::new(
        inbox.clone(),
        ("Bob", "bob@example.com"),
        subject,
        "Body.",
        "2026-01-15T09:30:00Z",
    )
}

fn connect(account: &Account, server: &MockServer) {
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, server.account_id()));
}

fn list_folders(account: &Account) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NULL `top` for the whole tree, and an
    // out-parameter that is writable and NULL. The tree is freed with the
    // function that Camel documents for it.
    unsafe {
        let tree = camel_store_get_folder_info_sync(
            account.store,
            ptr::null(),
            CAMEL_STORE_FOLDER_INFO_REFRESH,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!tree.is_null() && error.is_null(), "the listing failed");
        camel_folder_info_free(tree);
    }
}

fn open(account: &Account, path: &str) -> *mut CamelFolder {
    let path = CString::new(path).expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a path alive across the call, and an
    // out-parameter that is writable and NULL.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(
        !folder.is_null() && error.is_null(),
        "the folder would not open"
    );
    folder
}

fn refresh(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and a writable, NULL out-parameter.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    assert_ne!(
        ok,
        GFALSE,
        "the folder would not refresh: {}",
        message(error)
    );
}

fn message(error: *mut GError) -> String {
    if error.is_null() {
        return "no error".to_owned();
    }
    // SAFETY: a live GError whose message is NUL-terminated.
    unsafe {
        CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned()
    }
}

/// The uids that Camel draws the message list from.
fn listed(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder; the array is freed with the function that Camel
    // documents for it.
    unsafe {
        let array = folder_dup_uids(folder);
        let uids = uid_list(array);
        folder_free_uids(folder, array);
        uids
    }
}

/// The first read of a row fails and the next one works, for some rows in each
/// removal. The row of a message that the server does not have yet must stay.
#[test]
fn an_unsent_message_stays_when_a_read_of_its_row_fails() {
    /// Enough rows, so that each run fails some first reads and no second read.
    const ROWS: usize = 60;
    for removal in [Removal::Delta, Removal::Listing, Removal::OtherServer] {
        let scratch = std::env::temp_dir().join(format!(
            "jmap-failed-row-read-{}-{removal:?}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&scratch);
        let server = MockServer::builder().start();
        let _no_push = server.hold_event_source();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.seed_mailbox("Inbox", Some(role::INBOX));
        }
        let account = Account::open_at(scratch.clone()).keep_directory();
        connect(&account, &server);
        list_folders(&account);
        let folder = open(&account, "Inbox");
        refresh(folder);
        assert!(account.jmap().drop_connection());
        let queued: Vec<String> = (0..ROWS).map(|_| append_offline(folder)).collect();
        // SAFETY: the reference `open` gave.
        unsafe { g_object_unref(folder.cast()) };
        drop(account);

        // A new start loads the uids, but no row.
        let account = Account::open_at(scratch);
        connect(&account, &server);
        list_folders(&account);
        let folder = open(&account, "Inbox");
        assert_eq!(listed(folder).len(), ROWS);
        let db = Path::new(&account.cache_dir()).join("folders.db");
        for statement in [
            "ALTER TABLE {inbox} RENAME TO away",
            "CREATE VIEW {inbox} AS SELECT * FROM away WHERE random() % 2 = 0",
            "CREATE TRIGGER remove INSTEAD OF DELETE ON {inbox} \
             BEGIN DELETE FROM away WHERE uid = OLD.uid; END",
        ] {
            sql(&db, statement);
        }
        // SAFETY: a live folder with a summary of ours.
        unsafe {
            let summary = camel_folder_get_folder_summary(folder);
            match removal {
                Removal::Delta => {
                    let absent: Vec<Id> = queued.iter().map(Id::new).collect();
                    apply_delta(summary, &[], &absent);
                }
                Removal::Listing => {
                    apply_listing(summary, &[]);
                }
                Removal::OtherServer => {
                    let origin = "https://new.example/jmap A1";
                    adopt_origin(summary, origin, &Id::new("Mbx0001"), None);
                }
            }
        }
        let left = listed(folder);
        let lost = queued.iter().filter(|uid| !left.contains(uid)).count();
        // SAFETY: the reference `open` gave.
        unsafe { g_object_unref(folder.cast()) };
        assert_eq!(lost, 0, "{removal:?} removed unsent messages");
    }
}

/// What removes the rows in [`an_unsent_message_stays_when_a_read_of_its_row_fails`].
#[derive(Clone, Copy, Debug)]
enum Removal {
    Delta,
    Listing,
    OtherServer,
}
