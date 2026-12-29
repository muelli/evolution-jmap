// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline changes against a real JMAP server: another client renames or deletes the
//! folder, or the user puts a message back. `docs/manual-test-live-server.md` tells how
//! to run this file. Without the write account, each test skips.

mod common;

use std::ffi::CString;
use std::path::PathBuf;
use std::ptr;

use common::Account;
use common::append::append_source;
use common::array::StringArray;
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_FLAGGED, CAMEL_STORE_FOLDER_INFO_REFRESH,
    CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelOfflineStore, camel_folder_get_folder_summary,
    camel_folder_refresh_info_sync, camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_message_info_set_flags,
    camel_offline_store_set_online_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, g_clear_error};
use gobject_sys::g_object_unref;
use jmap_mail_sync::{FolderInfo, FolderRole, Keywords, MailSync, MessageSummary};
use jmap_proto::Id;
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::{connect_for_write, unique_suffix};

fn connection() -> Option<MailSync> {
    let client = connect_for_write()?;
    let account = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    Some(MailSync::new(client, account))
}

fn source(subject: &str) -> Vec<u8> {
    format!(
        "From: agent@example.invalid\r\nTo: agent@example.invalid\r\n\
         Message-ID: <{subject}@example.invalid>\r\n\
         Date: Thu, 15 Jan 2026 09:00:00 +0000\r\nSubject: {subject}\r\n\r\nBody.\r\n"
    )
    .into_bytes()
}

/// An open folder that holds one reference.
struct Folder(*mut CamelFolder);

impl Drop for Folder {
    fn drop(&mut self) {
        // SAFETY: the reference that `open` took.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

fn open(account: &Account, path: &str) -> Folder {
    let name = CString::new(path).unwrap();
    // SAFETY: a live store and a path that lives across the call; NULL is a valid
    // cancellable and error.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            name.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert!(!folder.is_null(), "the folder {path:?} did not open");
    Folder(folder)
}

impl Folder {
    fn refresh(&self) {
        // SAFETY: a live folder; NULL is a valid cancellable and error.
        let ok =
            unsafe { camel_folder_refresh_info_sync(self.0, ptr::null_mut(), ptr::null_mut()) };
        assert_ne!(ok, GFALSE, "the refresh failed");
    }

    /// Offline this can give an error, so the tests look at the server instead.
    fn synchronize(&self) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder and a writable NULL out-parameter.
        unsafe {
            camel_folder_synchronize_sync(self.0, GFALSE, ptr::null_mut(), &mut error);
            g_clear_error(&mut error);
        }
    }

    fn mark(&self, uid: &Id, flag: u32) {
        let uid = CString::new(uid.as_str()).unwrap();
        // SAFETY: a live folder and a uid that lives across the call; the row
        // reference is released here.
        unsafe {
            let row =
                camel_folder_summary_get(camel_folder_get_folder_summary(self.0), uid.as_ptr());
            assert!(!row.is_null(), "no row {uid:?}");
            camel_message_info_set_flags(row, flag, flag);
            g_object_unref(row.cast());
        }
    }

    fn transfer(&self, uid: &Id, target: &Folder, moves: bool) {
        let uids = StringArray::of(&[uid.as_str()]);
        // SAFETY: two live folders of one store and an array that lives across
        // the call; NULL is valid for the other arguments.
        let ok = unsafe {
            camel_folder_transfer_messages_to_sync(
                self.0,
                uids.as_ptr(),
                target.0,
                moves.into(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_ne!(ok, GFALSE, "the transfer failed");
    }
}

/// The connection of another client, and the folders to delete at the end.
struct Fixture {
    other: MailSync,
    suffix: u128,
    folders: Vec<FolderInfo>,
}

impl Fixture {
    fn start(names: &[&str]) -> Option<Self> {
        let Some(other) = connection() else {
            eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping");
            return None;
        };
        let suffix = unique_suffix();
        let create = |name: &&str| {
            other
                .create_folder(None, &format!("agent-{name}-{suffix}"))
                .expect("a new folder")
        };
        let folders = names.iter().map(create).collect();
        Some(Self {
            other,
            suffix,
            folders,
        })
    }

    fn import(&self, folder: usize, subject: &str) -> Id {
        self.other
            .import_message(
                &self.folders[folder].id,
                source(subject),
                &Keywords::default(),
                None,
            )
            .expect("a message on the server")
    }

    fn subject(&self, name: &str) -> String {
        format!("agent-{name}-{}", self.suffix)
    }

    /// Starts with a connection, as Evolution does.
    fn login(&self, directory: Option<PathBuf>) -> Account {
        let account = directory.map_or_else(Account::open, Account::open_at);
        account.connect(connection().expect("the write account"));
        account
            .jmap()
            .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
            .expect("the folder tree");
        account
    }

    /// The messages of this test in the mailbox `id`.
    fn on_server(&self, id: &Id) -> Vec<MessageSummary> {
        let suffix = self.suffix.to_string();
        let ours = |message: &MessageSummary| {
            let subject = message.subject.as_deref();
            subject.is_some_and(|subject| subject.ends_with(&suffix))
        };
        let (_, mut messages) = self.other.messages(id).expect("the messages");
        messages.retain(ours);
        messages.sort_by(|a, b| a.subject.cmp(&b.subject));
        messages
    }

    fn subjects(&self, id: &Id) -> Vec<String> {
        let messages = self.on_server(id).into_iter();
        messages.filter_map(|message| message.subject).collect()
    }

    /// The mailbox of the account at `path`.
    fn mailbox(&self, account: &Account, path: &str) -> Id {
        let folders = account.jmap().folders(0).expect("the folder tree");
        let found = folders.iter().find(|folder| folder.path == path);
        found.expect(path).id.clone()
    }

    /// Removes the messages of this test from the mailbox `id`.
    fn empty(&self, id: &Id) {
        for message in self.on_server(id) {
            self.other
                .expunge_message(&message.uid, id)
                .expect("cleanup");
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        for folder in &self.folders {
            self.empty(&folder.id);
            self.other.delete_folder(&folder.id).expect("cleanup");
        }
    }
}

/// Work Offline.
fn go_offline(account: &Account) {
    // SAFETY: a live store, which is a `CamelOfflineStore`; NULL is a valid
    // cancellable and error.
    let offline = unsafe {
        camel_offline_store_set_online_sync(
            account.store.cast::<CamelOfflineStore>(),
            GFALSE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(offline, GFALSE, "the store did not go offline");
    account.jmap().drop_connection();
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn offline_changes_of_a_renamed_folder_reach_the_real_server() {
    let Some(fixture) = Fixture::start(&["work"]) else {
        return;
    };
    let (listed, offline) = (fixture.subject("listed"), fixture.subject("offline"));
    let uid = fixture.import(0, &listed);
    let work = &fixture.folders[0];
    let account = fixture.login(None).keep_directory();
    {
        let folder = open(&account, &work.path);
        folder.refresh();
        go_offline(&account);
        folder.mark(&uid, CAMEL_MESSAGE_FLAGGED);
        append_source(folder.0, &source(&offline));
        folder.synchronize();
    }
    let directory = account.directory();
    drop(account);
    let new_name = fixture.subject("plans");
    fixture
        .other
        .rename_folder(&work.id, None, &new_name)
        .expect("the rename of another client");

    let account = fixture.login(Some(directory));
    let folder = open(&account, &new_name);
    folder.refresh();
    folder.synchronize();

    let messages = fixture.on_server(&work.id);
    let found: Vec<_> = messages
        .iter()
        .map(|message| (message.subject.clone().unwrap(), message.flags.flagged))
        .collect();
    assert_eq!(found, [(listed, true), (offline, false)]);
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_offline_message_of_a_deleted_folder_goes_to_the_real_inbox_one_time() {
    let Some(mut fixture) = Fixture::start(&["work"]) else {
        return;
    };
    let work = fixture.folders.remove(0);
    let offline = fixture.subject("offline");
    let account = fixture.login(None).keep_directory();
    {
        let folder = open(&account, &work.path);
        folder.refresh();
        go_offline(&account);
        append_source(folder.0, &source(&offline));
        folder.synchronize();
    }
    let directory = account.directory();
    drop(account);
    fixture
        .other
        .delete_folder(&work.id)
        .expect("the deletion of another client");

    for _ in 0..2 {
        let account = fixture.login(Some(directory.clone())).keep_directory();
        let id = fixture.mailbox(&account, "Inbox");
        let inbox = open(&account, "Inbox");
        inbox.refresh();
        inbox.synchronize();
        inbox.refresh();
        assert_eq!(fixture.subjects(&id), [offline.as_str()]);
    }
    let account = fixture.login(Some(directory));
    fixture.empty(&fixture.mailbox(&account, "Inbox"));
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_message_that_comes_back_through_a_third_folder_stays_on_the_real_server() {
    let Some(fixture) = Fixture::start(&["first", "second", "third"]) else {
        return;
    };
    let subject = fixture.subject("listed");
    let uid = fixture.import(0, &subject);
    let account = fixture.login(None);
    let folders: Vec<_> = fixture
        .folders
        .iter()
        .map(|folder| open(&account, &folder.path))
        .collect();
    let [first, second, third] = &folders[..] else {
        unreachable!()
    };
    first.refresh();
    go_offline(&account);
    first.transfer(&uid, second, true);
    second.transfer(&uid, third, false);
    third.transfer(&uid, first, false);

    account.connect(connection().expect("the write account"));
    for folder in [first, second, third, second] {
        folder.synchronize();
    }

    let places: Vec<_> = fixture
        .folders
        .iter()
        .map(|folder| fixture.subjects(&folder.id).len())
        .collect();
    assert_eq!(places, [1, 1, 1]);
}

/// The user saves a message offline and deletes it before the upload.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_deletion_reaches_the_real_trash_after_an_offline_save() {
    let Some(fixture) = Fixture::start(&["work"]) else {
        return;
    };
    let offline = fixture.subject("offline");
    let account = fixture.login(None);
    let folder = open(&account, &fixture.folders[0].path);
    folder.refresh();
    go_offline(&account);
    let uid = append_source(folder.0, &source(&offline));
    folder.mark(&uid, CAMEL_MESSAGE_DELETED);
    folder.synchronize();

    account.connect(connection().expect("the write account"));
    folder.synchronize();
    folder.refresh();
    folder.synchronize();

    let folders = account.jmap().folders(0).expect("the folder tree");
    let trash = folders
        .iter()
        .find(|folder| folder.role == Some(FolderRole::Trash))
        .expect("a trash folder");
    assert_eq!(fixture.subjects(&trash.id), [offline]);
    assert_eq!(fixture.subjects(&fixture.folders[0].id), [""; 0]);
    fixture.empty(&trash.id);
}
