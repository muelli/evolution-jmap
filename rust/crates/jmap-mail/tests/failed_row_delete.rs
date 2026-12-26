// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A refresh whose delete of a row fails on disk.
//!
//! Camel removes a row from memory first and then from its database. The delete
//! on disk can fail, for example when another connection holds the write lock
//! for longer than Camel waits. If the refresh then stores its new state, the
//! next start loads the row again, and no delta from that state names the
//! message. The message stays for good. A trigger makes the delete fail here,
//! because Camel waits about 15 s for each locked statement.

mod common;

use std::ffi::{CStr, CString};
use std::path::Path;
use std::process::Command;
use std::ptr;

use common::Account;
use common::signals::uid_list;
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    camel_folder_get_folder_summary, camel_folder_info_free, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_message_info_get_folder_flagged,
    camel_store_get_folder_info_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mail::summary::set_summary_state;
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::mail::role;
use jmap_proto::{Id, State};

#[test]
fn a_row_whose_delete_failed_in_a_delta_leaves_at_the_next_refresh_and_after_a_restart() {
    failed_delete(false);
}

#[test]
fn a_row_whose_delete_failed_in_a_listing_leaves_at_the_next_refresh_and_after_a_restart() {
    failed_delete(true);
}

/// With `relist`, the server refuses the state of the folder, so the refresh
/// lists the mailbox in full instead of a delta.
fn failed_delete(relist: bool) {
    let server = MockServer::builder().start();
    // A push connect refreshes the open folders at a time the test does not control.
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
        "jmap-failed-row-delete-{}-{relist}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);

    let account = Account::open_at(scratch.clone()).keep_directory();
    connect(&account, &server);
    list_folders(&account);
    let folder = open(&account, "Inbox");
    refresh(folder);
    let gone = listed(folder).pop().expect("the folder listed nothing");
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        assert!(account.destroy_email(&Id::new(gone.clone())));
    }

    // The delta removes the row, and the delete on disk fails.
    let db = Path::new(&account.cache_dir()).join("folders.db");
    sql(
        &db,
        "CREATE TRIGGER refuse BEFORE DELETE ON Inbox \
         BEGIN SELECT RAISE(ABORT, 'the disk refuses'); END",
    );
    if relist {
        // SAFETY: a live folder with a summary of ours.
        unsafe {
            set_summary_state(
                camel_folder_get_folder_summary(folder),
                State::new("a state from some other server"),
            );
        }
    }
    refresh(folder);
    sql(&db, "DROP TRIGGER refuse");
    let key = CString::new(gone.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder with a summary of ours, and a uid alive across the
    // calls. The row reference that `camel_folder_summary_get` gives is released.
    unsafe {
        let row = camel_folder_summary_get(camel_folder_get_folder_summary(folder), key.as_ptr());
        assert!(
            !row.is_null(),
            "the row whose delete failed left the folder"
        );
        assert_eq!(
            camel_message_info_get_folder_flagged(row),
            GFALSE,
            "the row whose delete failed waits to go to the server"
        );
        g_object_unref(row.cast());
    }

    refresh(folder);
    let uids = listed(folder);
    assert!(
        !uids.contains(&gone),
        "the destroyed message {gone} stays after the next refresh: {uids:?}"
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
        "the destroyed message {gone} came back after a restart: {uids:?}"
    );
    assert_eq!(uids.len(), 1, "{uids:?}");
}

/// Runs `statement` on `db` through a second connection, as another process would.
fn sql(db: &Path, statement: &str) {
    let status = Command::new("python3")
        .args([
            "-c",
            "import sqlite3,sys\n\
             c=sqlite3.connect(sys.argv[1],isolation_level=None)\n\
             c.execute(sys.argv[2])",
            db.to_str().expect("a UTF-8 path"),
            statement,
        ])
        .status()
        .expect("python3 starts");
    assert!(status.success(), "{statement} failed");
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
