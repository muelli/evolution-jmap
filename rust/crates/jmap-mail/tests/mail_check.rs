// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A mail check of Evolution refreshes each folder with one `GCancellable`.
//!
//! `Email/changes` answers for the full account, so one request is enough for
//! all folders of the check. A refresh by the user has its own `GCancellable`
//! and must ask the server again.

mod common;

use std::ffi::CString;
use std::ptr;

use common::{Account, calls_of, connect_and_wait_for_push, sync_against};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelFolder, camel_folder_get_folder_summary,
    camel_folder_refresh_info_sync, camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_message_info_get_flags, camel_message_info_set_flags, camel_store_get_folder_sync,
};
use gio_sys::{GCancellable, g_cancellable_new};
use glib_sys::{GError, GFALSE};
use gobject_sys::g_object_unref;
use jmap_mail::push::refresh_open_folders;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::Email;

const FOLDERS: usize = 6;

/// The operation of one mail check, or of one click on Refresh.
struct Operation(*mut GCancellable);

impl Operation {
    fn new() -> Self {
        // SAFETY: the constructor has no precondition.
        Self(unsafe { g_cancellable_new() })
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // SAFETY: this value owns the one reference.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// An account whose folders `Folder 0` to `Folder 5` are open and up to date.
struct Checked {
    server: MockServer,
    account: Account,
    mailboxes: Vec<Id>,
    folders: Vec<*mut CamelFolder>,
}

impl Checked {
    fn new() -> Self {
        let server = MockServer::builder().start();
        let mailboxes: Vec<Id> = (0..FOLDERS)
            .map(|index| {
                edit(&server, |account| {
                    account.seed_mailbox(&format!("Folder {index}"), None)
                })
            })
            .collect();
        for mailbox in &mailboxes {
            edit(&server, |account| account.seed_email(mail(mailbox, "Old")));
        }
        let account = Account::open();
        connect_and_wait_for_push(&account, &server, sync_against(&server));
        let folders = (0..FOLDERS)
            .map(|index| open(&account, &format!("Folder {index}")))
            .collect();
        let checked = Self {
            server,
            account,
            mailboxes,
            folders,
        };
        for folder in &checked.folders {
            refresh(*folder, ptr::null_mut());
        }
        checked
    }

    fn check(&self, operation: &Operation) {
        for folder in &self.folders {
            refresh(*folder, operation.0);
        }
    }

    /// The `Email/changes` and `Email/get` calls that `action` causes.
    fn calls(&self, action: impl FnOnce()) -> (usize, usize) {
        let count = || {
            (
                calls_of(&self.server, "Email/changes"),
                calls_of(&self.server, "Email/get"),
            )
        };
        let before = count();
        action();
        let after = count();
        (after.0 - before.0, after.1 - before.1)
    }
}

impl Drop for Checked {
    fn drop(&mut self) {
        for folder in &self.folders {
            // SAFETY: `open` gave this value one reference for each folder.
            unsafe { g_object_unref(folder.cast()) };
        }
    }
}

fn edit<R>(server: &MockServer, edit: impl FnOnce(&mut jmap_mock::AccountState) -> R) -> R {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    edit(state.account_mut(&account_id).unwrap())
}

/// Changes a message as a different client does.
fn change(server: &MockServer, uid: &str, change: impl FnOnce(&mut Email)) {
    let uid = Id::new(uid);
    edit(server, |account| {
        account.emails.transaction(|emails| {
            let mut email = emails.get(&uid).expect("the message").clone();
            change(&mut email);
            assert!(emails.update(&uid, email));
        });
    });
}

fn mail(mailbox: &Id, subject: &str) -> EmailSeed {
    EmailSeed::new(
        mailbox.clone(),
        ("Bob", "bob@example.com"),
        subject,
        "a body",
        "2026-01-01T09:00:00Z",
    )
}

fn open(account: &Account, path: &str) -> *mut CamelFolder {
    let path = CString::new(path).expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a path that outlives the call, and a NULL error.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(!folder.is_null(), "the folder does not open");
    folder
}

fn refresh(folder: *mut CamelFolder, cancellable: *mut GCancellable) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder, NULL or a live cancellable, and a NULL error.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, cancellable, &mut error) };
    assert_ne!(ok, GFALSE, "the refresh failed");
}

fn uids(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder; the array goes back to Camel one time.
    unsafe {
        let array = folder_dup_uids(folder);
        let mut uids = common::signals::uid_list(array);
        folder_free_uids(folder, array);
        uids.sort();
        uids
    }
}

/// Marks a message as read if `mark` is set, and returns whether it is read.
fn seen(folder: *mut CamelFolder, uid: &str, mark: bool) -> bool {
    let uid = CString::new(uid).unwrap();
    // SAFETY: a live folder, a uid that outlives the call, and a row that this
    // code owns until the unref.
    unsafe {
        let row = camel_folder_summary_get(camel_folder_get_folder_summary(folder), uid.as_ptr());
        assert!(!row.is_null(), "no such message");
        if mark {
            camel_message_info_set_flags(row, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
        }
        let seen = camel_message_info_get_flags(row) & CAMEL_MESSAGE_SEEN != 0;
        g_object_unref(row.cast());
        seen
    }
}

#[test]
fn a_mail_check_with_no_change_asks_the_server_one_time() {
    let checked = Checked::new();
    let calls = checked.calls(|| checked.check(&Operation::new()));
    assert_eq!(calls, (1, 0));
}

#[test]
fn a_mail_check_gets_a_new_message_one_time() {
    let checked = Checked::new();
    let new = edit(&checked.server, |account| {
        account.deliver_email(mail(&checked.mailboxes[4], "New"))
    });

    let calls = checked.calls(|| checked.check(&Operation::new()));

    assert_eq!(calls, (1, 1));
    for (index, folder) in checked.folders.iter().enumerate() {
        let holds = uids(*folder).contains(&new.to_string());
        assert_eq!(holds, index == 4, "folder {index}");
    }
    // Each folder kept the state of the answer.
    let calls = checked.calls(|| checked.check(&Operation::new()));
    assert_eq!(calls, (1, 0));
}

#[test]
fn a_mail_check_shows_a_message_that_moved_and_one_that_went_away() {
    let checked = Checked::new();
    let moved = uids(checked.folders[1])[0].clone();
    let gone = uids(checked.folders[2])[0].clone();
    edit(&checked.server, |account| {
        account.destroy_email(&Id::new(gone.as_str()));
    });
    change(&checked.server, &moved, |email| {
        email.mailbox_ids = Some([(checked.mailboxes[3].clone(), true)].into());
    });

    checked.check(&Operation::new());

    assert!(uids(checked.folders[1]).is_empty());
    assert!(uids(checked.folders[2]).is_empty());
    assert!(uids(checked.folders[3]).contains(&moved));
    assert_eq!(uids(checked.folders[3]).len(), 2);
}

#[test]
fn a_refresh_by_the_user_asks_the_server_again() {
    let checked = Checked::new();
    let walk = Operation::new();
    refresh(checked.folders[0], walk.0);
    let new = edit(&checked.server, |account| {
        account.deliver_email(mail(&checked.mailboxes[1], "New"))
    });

    refresh(checked.folders[1], Operation::new().0);

    assert!(uids(checked.folders[1]).contains(&new.to_string()));
}

#[test]
fn a_second_refresh_of_one_folder_in_one_operation_asks_again() {
    let checked = Checked::new();
    let walk = Operation::new();
    refresh(checked.folders[0], walk.0);
    let new = edit(&checked.server, |account| {
        account.deliver_email(mail(&checked.mailboxes[0], "New"))
    });

    refresh(checked.folders[0], walk.0);

    assert!(uids(checked.folders[0]).contains(&new.to_string()));
}

#[test]
fn a_refresh_with_no_operation_always_asks() {
    let checked = Checked::new();
    let calls = checked.calls(|| {
        for folder in &checked.folders {
            refresh(*folder, ptr::null_mut());
        }
    });
    assert_eq!(calls, (FOLDERS, 0));
}

#[test]
fn a_mail_check_does_not_undo_a_change_that_the_user_makes_during_it() {
    let checked = Checked::new();
    let folder = checked.folders[5];
    let uid = uids(folder)[0].clone();
    // The first answer names the message, and it is unread there.
    change(&checked.server, &uid, |email| {
        email.keywords = Some([("$flagged".to_owned(), true)].into());
    });
    let walk = Operation::new();
    refresh(checked.folders[0], walk.0);

    seen(folder, &uid, true);
    // SAFETY: a live folder, and NULL where Camel accepts it.
    let saved =
        unsafe { camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), ptr::null_mut()) };
    assert_ne!(saved, GFALSE);
    refresh(folder, walk.0);

    assert!(seen(folder, &uid, false), "the message is unread again");
}

#[test]
fn a_push_asks_the_server_one_time_for_all_open_folders() {
    let checked = Checked::new();
    // SAFETY: the store is live, and `account` holds its reference.
    let calls = checked.calls(|| unsafe { refresh_open_folders(checked.account.store) });
    assert_eq!(calls, (1, 0));
}
