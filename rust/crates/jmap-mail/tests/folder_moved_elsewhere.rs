// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Another client renames, moves, replaces or deletes a folder. Camel stores the rows of
//! a folder under its path, but JMAP names a mailbox by its id.

#[path = "common/camel_rekey_leak.rs"]
mod camel_rekey_leak;
mod common;

use std::collections::BTreeSet;
use std::ffi::CString;
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use common::append::append_source;
use common::array::StringArray;
use common::signals::{Context, alerts, close, watch_alerts};
use common::summary_db::sql;
use common::{Account, sync_against};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_FLAGGED, CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    CamelOfflineStore, CamelStore, camel_folder_get_folder_summary, camel_folder_lock,
    camel_folder_refresh_info_sync, camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_folder_unlock, camel_message_info_get_subject,
    camel_offline_store_set_online_sync, camel_store_delete_folder_sync,
    camel_store_get_folder_sync,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, gboolean, gchar};
use gobject_sys::g_object_unref;
use jmap_mock::{AccountState, EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

// The call for a flag change from the message list. `eds-sys` leaves it out.
unsafe extern "C" {
    fn camel_folder_set_message_flags(
        folder: *mut CamelFolder,
        uid: *const gchar,
        mask: u32,
        set: u32,
    ) -> gboolean;
    // The call for a rename in the folder tree.
    fn camel_store_rename_folder_sync(
        store: *mut CamelStore,
        old_name: *const gchar,
        new_name: *const gchar,
        cancellable: *mut GCancellable,
        error: *mut *mut GError,
    ) -> gboolean;
}

const DRAFT: &[u8] = b"From: a@example.com\r\nTo: b@example.com\r\nMessage-ID: <draft@x>\r\n\
Date: Thu, 15 Jan 2026 09:00:00 +0000\r\nSubject: offline\r\n\r\nbody\r\n";

/// An open folder that holds one reference.
struct Folder(*mut CamelFolder);

impl Drop for Folder {
    fn drop(&mut self) {
        // SAFETY: the reference that `open` took.
        unsafe { g_object_unref(self.0.cast()) };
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

fn open(account: &Account, path: &str) -> Folder {
    try_open(account, path).unwrap_or_else(|| panic!("the folder {path:?} did not open"))
}

fn try_open(account: &Account, path: &str) -> Option<Folder> {
    let path = CString::new(path).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a path that lives across the call, and a writable
    // NULL out-parameter.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    // SAFETY: NULL or an error that this call owns.
    unsafe { g_clear_error(&mut error) };
    (!folder.is_null()).then(|| Folder(folder))
}

impl Folder {
    fn refresh(&self) {
        // SAFETY: a live folder; NULL is a valid cancellable and error.
        let ok =
            unsafe { camel_folder_refresh_info_sync(self.0, ptr::null_mut(), ptr::null_mut()) };
        assert_ne!(ok, GFALSE, "the refresh failed");
    }

    fn synchronize(&self) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder and a writable NULL out-parameter.
        unsafe {
            camel_folder_synchronize_sync(self.0, GFALSE, ptr::null_mut(), &mut error);
            g_clear_error(&mut error);
        }
    }

    fn star(&self, uid: &Id) {
        let uid = CString::new(uid.as_str()).unwrap();
        // SAFETY: a live folder and a uid that lives across the call.
        let set = unsafe {
            camel_folder_set_message_flags(
                self.0,
                uid.as_ptr(),
                CAMEL_MESSAGE_FLAGGED,
                CAMEL_MESSAGE_FLAGGED,
            )
        };
        assert_ne!(set, GFALSE, "no star on {uid:?}");
    }

    fn subjects(&self) -> Vec<String> {
        let mut subjects = Vec::new();
        // SAFETY: a live folder; the array and each row are released here.
        unsafe {
            let summary = camel_folder_get_folder_summary(self.0);
            let uids = folder_dup_uids(self.0);
            for index in 0..(*uids).len as usize {
                let row = camel_folder_summary_get(summary, (*uids).pdata.add(index).read().cast());
                let subject = camel_message_info_get_subject(row);
                subjects.push(
                    std::ffi::CStr::from_ptr(subject)
                        .to_string_lossy()
                        .into_owned(),
                );
                g_object_unref(row.cast());
            }
            folder_free_uids(self.0, uids);
        }
        subjects.sort();
        subjects
    }
}

struct Fixture {
    server: MockServer,
    work: Id,
    uid: Id,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().without_event_source().start();
        let (work, uid) = server.with_account_mut(server.account_id(), |account| {
            account.seed_mailbox("Inbox", Some(role::INBOX));
            let work = account.seed_mailbox("Work", None);
            let uid = account.seed_email(EmailSeed::new(
                work.clone(),
                ("Bob", "bob@example.com"),
                "listed",
                "Body.",
                "2026-01-15T09:30:00Z",
            ));
            (work, uid)
        });
        Self { server, work, uid }
    }

    /// Lists "Work", does `offline` in it without a connection, and quits.
    fn session(&self, offline: impl FnOnce(&Folder)) -> std::path::PathBuf {
        self.session_in("Work", offline)
    }

    fn session_in(&self, path: &str, offline: impl FnOnce(&Folder)) -> std::path::PathBuf {
        let account = Account::open().keep_directory();
        account.connect(sync_against(&self.server));
        account
            .jmap()
            .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
            .expect("the folder tree");
        let work = open(&account, path);
        work.refresh();
        go_offline(&account);
        offline(&work);
        work.synchronize();
        account.directory()
    }

    /// The next start, with a connection.
    fn restart(&self, directory: std::path::PathBuf) -> Account {
        let account = Account::open_at(directory);
        account.connect(sync_against(&self.server));
        account
            .jmap()
            .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
            .expect("the folder tree");
        account
    }

    /// Changes the account as another client does.
    fn on_account<T>(&self, change: impl FnOnce(&mut AccountState) -> T) -> T {
        self.server
            .with_account_mut(self.server.account_id(), change)
    }

    fn rename(&self, name: &str) {
        self.on_account(|account| assert!(account.rename_mailbox(&self.work, name)));
    }

    /// The subjects and stars of the messages on the server.
    fn on_server(&self) -> Vec<(String, bool)> {
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                let mut found: Vec<_> = account
                    .emails
                    .iter()
                    .map(|(_, email)| {
                        let starred = email
                            .keywords
                            .as_ref()
                            .is_some_and(|keywords| keywords.contains_key("$flagged"));
                        (email.subject.clone().unwrap_or_default(), starred)
                    })
                    .collect();
                found.sort();
                found
            })
    }
}

#[test]
fn offline_changes_of_a_renamed_folder_reach_the_server() {
    let fixture = Fixture::start();
    let directory = fixture.session(|work| {
        work.star(&fixture.uid);
        append_source(work.0, DRAFT);
    });
    fixture.rename("Plans");

    let account = fixture.restart(directory);
    let plans = open(&account, "Plans");
    plans.refresh();
    plans.synchronize();

    assert_eq!(
        fixture.on_server(),
        [("listed".to_owned(), true), ("offline".to_owned(), false)]
    );
}

#[test]
fn a_new_folder_with_an_old_name_does_not_show_the_old_messages() {
    let fixture = Fixture::start();
    let directory = fixture.session(|_| {});
    fixture.rename("Old work");
    fixture.on_account(|account| account.create_mailbox("Work", None, None));

    let account = fixture.restart(directory);
    let work = open(&account, "Work");
    work.refresh();

    assert_eq!(work.subjects(), Vec::<String>::new());
}

/// Without a connection, the listing on disk already has the new names, but no
/// folder was open since then.
#[test]
fn a_renamed_folder_keeps_its_rows_at_an_offline_start() {
    let fixture = Fixture::start();
    let directory = fixture.session(|work| work.star(&fixture.uid));
    fixture.rename("Plans");
    drop(fixture.restart(directory.clone()).keep_directory());

    let account = Account::open_at(directory);
    account.set_online(false);
    let plans = open(&account, "Plans");
    assert_eq!(plans.subjects(), ["listed"]);

    account.connect(sync_against(&fixture.server));
    plans.synchronize();
    assert_eq!(fixture.on_server(), [("listed".to_owned(), true)]);
}

#[test]
fn a_subfolder_of_a_renamed_folder_keeps_its_offline_changes() {
    let fixture = Fixture::start();
    let parent = fixture.on_account(|account| {
        let parent = account.create_mailbox("Projects", None, None);
        account.mailboxes.transaction(|mailboxes| {
            let mut work = mailboxes.get(&fixture.work).unwrap().clone();
            work.parent_id = Some(parent.clone());
            mailboxes.update(&fixture.work, work);
        });
        parent
    });
    let directory = fixture.session_in("Projects/Work", |work| work.star(&fixture.uid));
    fixture.on_account(|account| assert!(account.rename_mailbox(&parent, "Plans")));

    let account = fixture.restart(directory);
    open(&account, "Plans/Work").synchronize();

    assert_eq!(fixture.on_server(), [("listed".to_owned(), true)]);
}

/// The offline changes of both folders go to the correct message.
#[test]
fn two_folders_that_exchange_their_names_keep_their_offline_changes() {
    let fixture = Fixture::start();
    let (home, other) = fixture.on_account(|account| {
        let home = account.create_mailbox("Home", None, None);
        let other = account.seed_email(EmailSeed::new(
            home.clone(),
            ("Eve", "eve@example.com"),
            "other",
            "Body.",
            "2026-01-15T09:30:00Z",
        ));
        (home, other)
    });
    let directory = fixture.session(|work| work.star(&fixture.uid));
    let account = fixture.restart(directory.clone()).keep_directory();
    {
        let folder = open(&account, "Home");
        go_offline(&account);
        folder.star(&other);
        folder.synchronize();
    }
    drop(account);
    fixture.on_account(|account| {
        assert!(account.rename_mailbox(&fixture.work, "swap"));
        assert!(account.rename_mailbox(&home, "Work"));
        assert!(account.rename_mailbox(&fixture.work, "Home"));
    });

    let account = Account::open_at(directory);
    account.connect(sync_against(&fixture.server));
    let (work, home) = (open(&account, "Work"), open(&account, "Home"));
    assert_eq!(work.subjects(), ["other"]);
    assert_eq!(home.subjects(), ["listed"]);
    work.synchronize();
    home.synchronize();
    assert_eq!(
        fixture.on_server(),
        [("listed".to_owned(), true), ("other".to_owned(), true)]
    );
}

/// Only the message that no server has goes into the new folder.
#[test]
fn an_offline_message_goes_to_the_new_folder_with_the_path_of_a_deleted_one() {
    let fixture = Fixture::start();
    let directory = fixture.session(|work| {
        append_source(work.0, DRAFT);
    });
    fixture.on_account(|account| {
        account.destroy_email(&fixture.uid);
        assert!(account.destroy_mailbox(&fixture.work));
        account.create_mailbox("Work", None, None);
    });

    let account = fixture.restart(directory);
    let work = open(&account, "Work");
    work.synchronize();
    work.refresh();

    assert_eq!(fixture.on_server(), [("offline".to_owned(), false)]);
    assert_eq!(work.subjects(), ["offline"]);
}

/// The folder tree on disk has the new folder, but the rows are from the old one.
#[test]
fn a_new_folder_with_the_path_of_a_deleted_one_shows_no_old_message_offline() {
    let fixture = Fixture::start();
    let directory = fixture.session(|_| {});
    fixture.on_account(|account| {
        assert!(account.destroy_mailbox(&fixture.work));
        account.create_mailbox("Work", None, None);
    });
    drop(fixture.restart(directory.clone()).keep_directory());

    let account = Account::open_at(directory);
    account.set_online(false);
    let opened = try_open(&account, "Work");
    assert!(opened.is_none(), "{:?}", opened.unwrap().subjects());
}

/// The open folder writes to its old path, so its rows move only after it closes.
#[test]
fn the_rows_of_an_open_folder_move_after_it_closes() {
    let context = Context::push();
    let fixture = Fixture::start();
    let directory = fixture.session(|_| {});
    let account = fixture.restart(directory);
    let inbox = open(&account, "Inbox");
    let work = open(&account, "Work");
    fixture.rename("Plans");
    account
        .jmap()
        .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
        .expect("the folder tree");
    go_offline(&account);
    // This open cannot move the rows of "Work" yet.
    let inbox = ManuallyDrop::new(inbox);
    close(&context, inbox.0);
    drop(open(&account, "Inbox"));
    work.star(&fixture.uid);
    work.synchronize();
    let work = ManuallyDrop::new(work);
    close(&context, work.0);

    let plans = open(&account, "Plans");
    assert_eq!(plans.subjects(), ["listed"]);
    account.connect(sync_against(&fixture.server));
    plans.synchronize();
    assert_eq!(fixture.on_server(), [("listed".to_owned(), true)]);
}

/// The ids of a different server name different mailboxes, so there the path
/// of the folder counts.
#[test]
fn an_offline_message_keeps_its_folder_on_another_server_with_the_same_ids() {
    let mut fixture = Fixture::start();
    let directory = fixture.session(|work| {
        append_source(work.0, DRAFT);
    });
    fixture.server = MockServer::builder().without_event_source().start();
    let work = fixture.on_account(|account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        assert_eq!(account.seed_mailbox("Plans", None), fixture.work);
        account.seed_mailbox("Work", None)
    });

    let account = fixture.restart(directory);
    open(&account, "Plans").synchronize();
    open(&account, "Work").synchronize();

    let mailboxes = fixture.on_account(|account| {
        let (_, email) = account.emails.iter().next().expect("the message is lost");
        email.mailbox_ids.clone().unwrap()
    });
    assert_eq!(mailboxes.into_keys().collect::<Vec<_>>(), [work]);
}

/// The folder of the account and the shared folder have the same id.
#[test]
fn a_shared_folder_and_an_own_folder_with_one_id_keep_their_rows() {
    let fixture = Fixture::start();
    let sharer = Id::new("agent-shared-owner");
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(sharer.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("First", None);
        let shared = sharer.seed_mailbox("Team", None);
        assert_eq!(shared, fixture.work);
        sharer.seed_email(EmailSeed::new(
            shared,
            ("Eve", "eve@example.com"),
            "shared",
            "Body.",
            "2026-01-15T09:30:00Z",
        ));
    }
    let directory = fixture.session(|_| {});
    let path = |account: &Account, name: &str| {
        let tree = account.jmap().folders(0).expect("the folder tree");
        let folder = tree.iter().find(|folder| folder.display_name == name);
        folder
            .unwrap_or_else(|| panic!("no {name} in {tree:?}"))
            .path
            .clone()
    };
    let account = fixture.restart(directory.clone()).keep_directory();
    open(&account, &path(&account, "Team")).refresh();
    drop(account);
    fixture.rename("Plans");
    fixture.server.with_account_mut(sharer, |account| {
        account.rename_mailbox(&fixture.work, "Crew")
    });

    drop(fixture.restart(directory.clone()).keep_directory());
    let account = Account::open_at(directory);
    account.set_online(false);
    assert_eq!(open(&account, "Plans").subjects(), ["listed"]);
    assert_eq!(
        open(&account, &path(&account, "Crew")).subjects(),
        ["shared"]
    );
}

impl Folder {
    fn move_to(&self, uid: &Id, target: &Folder) {
        let uids = StringArray::of(&[uid.as_str()]);
        // SAFETY: two live folders of one store and an array that lives across
        // the call; NULL is valid for the other arguments.
        let moved = unsafe {
            camel_folder_transfer_messages_to_sync(
                self.0,
                uids.as_ptr(),
                target.0,
                GTRUE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_ne!(moved, GFALSE, "the move failed");
    }
}

impl Fixture {
    fn delete_work(&self) {
        self.on_account(|account| {
            account.destroy_email(&self.uid);
            assert!(account.destroy_mailbox(&self.work));
        });
    }

    /// The folders of the messages on the server, by the subject.
    fn places(&self) -> Vec<(String, BTreeSet<String>)> {
        self.on_account(|account| {
            let name = |id: &Id| account.mailboxes.get(id).unwrap().name.clone();
            let emails = account.emails.iter();
            let places = emails.map(|(_, email)| {
                let mailboxes = email.mailbox_ids.iter().flatten();
                let names = mailboxes.map(|(id, _)| name(id).to_string()).collect();
                (email.subject.clone().unwrap_or_default(), names)
            });
            places.collect()
        })
    }
}

fn in_folder(name: &str) -> Vec<(String, BTreeSet<String>)> {
    vec![("offline".to_owned(), BTreeSet::from([name.to_owned()]))]
}

const NEWS: &str = "The folder “Work” is not on the server any more. The messages that you \
saved in it while offline are now in the folder “Inbox”.";

#[test]
fn an_offline_message_of_a_deleted_folder_goes_to_the_inbox() {
    let context = Context::push();
    let fixture = Fixture::start();
    let directory = fixture.session(|work| {
        append_source(work.0, DRAFT);
    });
    fixture.delete_work();

    let account = fixture.restart(directory.clone()).keep_directory();
    watch_alerts(account.store);
    {
        let inbox = open(&account, "Inbox");
        inbox.refresh();
        assert_eq!(inbox.subjects(), ["offline"]);
        assert_eq!(alerts(&context), [NEWS]);
        inbox.synchronize();
        inbox.refresh();
        assert_eq!(inbox.subjects(), ["offline"]);
    }
    assert_eq!(fixture.places(), in_folder("Inbox"));
    drop(account);

    // The next start does not do it again.
    let account = fixture.restart(directory);
    watch_alerts(account.store);
    let inbox = open(&account, "Inbox");
    inbox.refresh();
    inbox.synchronize();
    assert_eq!(fixture.places(), in_folder("Inbox"));
    assert_eq!(alerts(&context), [""; 0]);
}

/// Evolution shows the folder while the other client deletes it.
#[test]
fn an_offline_message_leaves_an_open_folder_that_is_deleted() {
    let fixture = Fixture::start();
    let account = fixture.restart(fixture.session(|_| {}));
    let (work, inbox) = (open(&account, "Work"), open(&account, "Inbox"));
    go_offline(&account);
    append_source(work.0, DRAFT);
    fixture.delete_work();

    account.connect(sync_against(&fixture.server));
    account
        .jmap()
        .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
        .expect("the folder tree");
    inbox.refresh();
    assert_eq!(work.subjects(), ["listed"]);
    inbox.synchronize();
    work.synchronize();

    assert_eq!(fixture.places(), in_folder("Inbox"));
}

/// The message waits for its upload, and then for a move.
#[test]
fn an_offline_message_that_the_user_moved_out_of_a_deleted_folder_arrives() {
    let context = Context::push();
    let fixture = Fixture::start();
    fixture.on_account(|account| account.create_mailbox("Archive", None, None));
    let account = fixture.restart(fixture.session(|_| {})).keep_directory();
    {
        let (work, archive) = (open(&account, "Work"), open(&account, "Archive"));
        go_offline(&account);
        let uid = append_source(work.0, DRAFT);
        work.move_to(&uid, &archive);
        work.synchronize();
    }
    let directory = account.directory();
    drop(account);
    fixture.delete_work();

    let account = fixture.restart(directory);
    watch_alerts(account.store);
    let inbox = open(&account, "Inbox");
    inbox.refresh();
    inbox.synchronize();

    assert_eq!(fixture.places(), in_folder("Archive"));
    assert_eq!(alerts(&context), [""; 0]);
}

/// The message goes to the account of the user. A queued move names a folder of
/// the other account, so it ends.
#[test]
fn an_offline_message_of_a_shared_folder_that_is_gone_goes_to_the_inbox() {
    for moves in [false, true] {
        let fixture = Fixture::start();
        let sharer = Id::new("agent-shared-owner");
        {
            let state = fixture.server.state();
            let mut state = state.lock().unwrap();
            let sharer = state.add_account(sharer.clone(), "Bob");
            sharer.is_personal = false;
            // The shared Inbox has the id of "Work" in the account of the user.
            sharer.seed_mailbox("First", None);
            sharer.seed_mailbox("Bob's Inbox", Some(role::INBOX));
            sharer.seed_mailbox("Team", None);
        }
        let account = fixture.restart(fixture.session(|_| {})).keep_directory();
        {
            let tree = account.jmap().folders(0).expect("the folder tree");
            let team = tree.iter().find(|folder| folder.display_name == "Team");
            let team = open(&account, &team.expect("no shared folder").path);
            let bobs_inbox = tree.iter().find(|one| one.display_name == "Bob's Inbox");
            let bobs_inbox = open(&account, &bobs_inbox.unwrap().path);
            team.refresh();
            go_offline(&account);
            let uid = append_source(team.0, DRAFT);
            if moves {
                team.move_to(&uid, &bobs_inbox);
            }
            team.synchronize();
        }
        let directory = account.directory();
        drop(account);
        fixture.server.with_account_mut(sharer, |account| {
            let team = account.mailboxes.iter().find(|(_, one)| one.name == "Team");
            let team = team.map(|(id, _)| id.clone()).unwrap();
            assert!(account.destroy_mailbox(&team));
        });
        fixture.on_account(|account| account.destroy_email(&fixture.uid));

        let account = fixture.restart(directory);
        let tree = account.jmap().folders(0).expect("the folder tree");
        let shared = tree.iter().find(|one| one.display_name == "Bob's Inbox");
        open(&account, &shared.expect("no shared Inbox").path).refresh();
        let inbox = open(&account, "Inbox");
        inbox.refresh();
        assert_eq!(inbox.subjects(), ["offline"], "{moves}");
        inbox.synchronize();

        assert_eq!(fixture.places(), in_folder("Inbox"), "{moves}");
    }
}

/// The user deletes the folder and what is in it. Camel removes the rows of an
/// open folder only.
#[test]
fn an_offline_message_goes_with_a_folder_that_the_user_deletes() {
    for is_open in [false, true] {
        let fixture = Fixture::start();
        let directory = fixture.session(|work| {
            append_source(work.0, DRAFT);
        });
        // The server refuses to delete a folder with a message.
        fixture.on_account(|account| account.destroy_email(&fixture.uid));
        let account = fixture.restart(directory);
        let work = is_open.then(|| open(&account, "Work"));
        delete_folder(&account, "Work");
        drop(work);

        let inbox = open(&account, "Inbox");
        inbox.refresh();
        assert_eq!(inbox.subjects(), Vec::<String>::new(), "{is_open}");
        let bytes = std::path::Path::new(&account.cache_dir()).join("pending-append");
        assert_eq!(files_below(&bytes), 0, "{is_open}");
    }
}

fn delete_folder(account: &Account, path: &str) {
    let path = CString::new(path).unwrap();
    // SAFETY: a live store and a NUL-terminated path; NULL is a valid
    // cancellable and error.
    let deleted = unsafe {
        camel_store_delete_folder_sync(
            account.store,
            path.as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    assert_ne!(deleted, GFALSE, "the folder is still there");
}

fn files_below(directory: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    let count = |entry: std::io::Result<std::fs::DirEntry>| match entry.unwrap().path() {
        path if path.is_dir() => files_below(&path),
        _ => 1,
    };
    entries.map(count).sum()
}

/// The user moves the message out of the folder, and then deletes the folder.
#[test]
fn an_offline_message_that_left_a_folder_does_not_go_with_it() {
    let fixture = Fixture::start();
    fixture.on_account(|account| {
        account.create_mailbox("Archive", None, None);
        account.destroy_email(&fixture.uid);
    });
    let account = fixture.restart(fixture.session(|_| {})).keep_directory();
    {
        let (work, archive) = (open(&account, "Work"), open(&account, "Archive"));
        go_offline(&account);
        let uid = append_source(work.0, DRAFT);
        work.move_to(&uid, &archive);
        work.synchronize();
    }
    let directory = account.directory();
    drop(account);

    let account = fixture.restart(directory);
    delete_folder(&account, "Work");
    let inbox = open(&account, "Inbox");
    inbox.refresh();
    inbox.synchronize();

    assert_eq!(fixture.places(), in_folder("Archive"));
}

/// The message goes to the new folder with the old path, not to the Inbox. If the
/// user deletes the new folder unseen, the message is not in it yet.
#[test]
fn an_offline_message_waits_for_the_new_folder_with_the_old_path() {
    for user_deletes_it in [false, true] {
        let fixture = Fixture::start();
        let directory = fixture.session(|work| {
            append_source(work.0, DRAFT);
        });
        fixture.delete_work();
        fixture.on_account(|account| account.create_mailbox("Work", None, None));
        let account = fixture.restart(directory);
        let inbox = open(&account, "Inbox");
        inbox.refresh();
        inbox.synchronize();
        assert_eq!(fixture.places(), []);

        let place = if user_deletes_it {
            delete_folder(&account, "Work");
            inbox.refresh();
            inbox.synchronize();
            "Inbox"
        } else {
            open(&account, "Work").synchronize();
            "Work"
        };
        assert_eq!(fixture.places(), in_folder(place));
    }
}

/// The rows of an open folder are still at the old path.
#[test]
fn an_offline_message_stays_in_an_open_folder_that_is_renamed() {
    let fixture = Fixture::start();
    let account = fixture.restart(fixture.session(|_| {}));
    let (work, inbox) = (open(&account, "Work"), open(&account, "Inbox"));
    go_offline(&account);
    append_source(work.0, DRAFT);
    fixture.on_account(|account| account.destroy_email(&fixture.uid));
    fixture.rename("Plans");

    account.connect(sync_against(&fixture.server));
    account
        .jmap()
        .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
        .expect("the folder tree");
    inbox.refresh();
    inbox.synchronize();
    work.synchronize();

    assert_eq!(fixture.places(), in_folder("Plans"));
}

/// The delete of the old row fails, as after a crash between the two steps.
#[test]
fn an_offline_message_of_a_deleted_folder_goes_to_the_server_one_time() {
    for (upload, restart) in [(false, true), (true, true), (false, false)] {
        let context = Context::push();
        let fixture = Fixture::start();
        let directory = fixture.session(|work| {
            append_source(work.0, DRAFT);
        });
        fixture.delete_work();
        let account = fixture.restart(directory.clone()).keep_directory();
        let db = std::path::Path::new(&account.cache_dir()).join("folders.db");
        let rows = |count: usize| {
            let count = format!(
                "SELECT CASE count(*) WHEN {count} THEN 1 ELSE abs(-9223372036854775808) END \
                 FROM {{work}} WHERE uid LIKE 'jmap-local-%'"
            );
            sql(&db, &count);
        };
        {
            sql(
                &db,
                "CREATE TRIGGER refuse BEFORE DELETE ON {work} \
                 BEGIN SELECT RAISE(ABORT, 'the disk refuses'); END",
            );
            let inbox = open(&account, "Inbox");
            inbox.refresh();
            if upload {
                inbox.synchronize();
            }
            sql(&db, "DROP TRIGGER refuse");
            rows(1);
            if !restart {
                inbox.refresh();
                rows(0);
            }
        }
        drop(account);

        let account = fixture.restart(directory);
        watch_alerts(account.store);
        let inbox = open(&account, "Inbox");
        inbox.refresh();
        inbox.synchronize();
        inbox.refresh();
        rows(0);
        assert_eq!(inbox.subjects(), ["offline"], "{upload} {restart}");
        assert_eq!(fixture.places(), in_folder("Inbox"), "{upload} {restart}");
        assert_eq!(alerts(&context), [""; 0], "{upload} {restart}");
    }
}

/// The database can still have leftovers of the deleted folder.
#[test]
fn a_renamed_folder_can_have_the_name_of_a_folder_that_the_user_deleted() {
    // The second name needs a quote in the SQL statements.
    for name in ["Plans", "Bob's plans"] {
        let context = Context::push();
        let fixture = Fixture::start();
        fixture.on_account(|account| account.create_mailbox(name, None, None));
        let directory = fixture.session(|work| work.star(&fixture.uid));
        let account = Account::open_at(directory.clone()).keep_directory();
        account.connect(sync_against(&fixture.server));
        let deleted = ManuallyDrop::new(open(&account, name));
        deleted.refresh();
        delete_folder(&account, name);
        close(&context, deleted.0);
        drop(account);
        fixture.rename(name);

        let account = fixture.restart(directory);
        let renamed = open(&account, name);
        assert_eq!(renamed.subjects(), ["listed"]);
        renamed.synchronize();

        assert_eq!(fixture.on_server(), [("listed".to_owned(), true)]);
    }
}

/// The folder that is open has the new path. A new folder has the old one.
#[test]
fn a_new_folder_does_not_remove_rows_that_wait_for_an_open_folder() {
    let context = Context::push();
    let fixture = Fixture::start();
    let other = fixture.on_account(|account| account.create_mailbox("Plans", None, None));
    let directory = fixture.session(|work| work.star(&fixture.uid));
    let account = Account::open_at(directory);
    account.connect(sync_against(&fixture.server));
    let plans = ManuallyDrop::new(open(&account, "Plans"));
    fixture.on_account(|account| {
        assert!(account.rename_mailbox(&other, "Else"));
        assert!(account.rename_mailbox(&fixture.work, "Plans"));
        account.create_mailbox("Work", None, None);
    });
    account
        .jmap()
        .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
        .expect("the folder tree");
    let work = open(&account, "Work");
    assert_eq!(work.subjects(), Vec::<String>::new());
    work.synchronize();
    close(&context, plans.0);

    open(&account, "Plans").synchronize();

    assert_eq!(fixture.on_server(), [("listed".to_owned(), true)]);
}

/// Runs `statement` on the summary database of `account`.
#[cfg(camel_summary_records)]
fn change_database(account: &Account, statement: String) {
    let statement = CString::new(statement).unwrap();
    // SAFETY: a live store, which has a database, and a statement that lives
    // across the call.
    let result = unsafe {
        let db = eds_sys::camel_store_get_db(account.store);
        eds_sys::camel_db_command(db, statement.as_ptr(), ptr::null_mut())
    };
    assert_eq!(result, 0, "{statement:?}");
}

/// An earlier version wrote the header, so it does not name the mailbox.
#[cfg(camel_summary_records)]
#[test]
fn an_old_header_of_a_deleted_folder_does_not_hold_its_name() {
    let context = Context::push();
    let fixture = Fixture::start();
    let other = fixture.on_account(|account| account.create_mailbox("Plans", None, None));
    let directory = fixture.session(|work| work.star(&fixture.uid));
    let account = Account::open_at(directory.clone()).keep_directory();
    account.connect(sync_against(&fixture.server));
    let deleted = ManuallyDrop::new(open(&account, "Plans"));
    deleted.refresh();
    delete_folder(&account, "Plans");
    close(&context, deleted.0);
    let mailbox = format!(" {}-/{other}", other.as_str().len() + 1);
    change_database(
        &account,
        format!("UPDATE folders SET bdata = replace(bdata, '{mailbox}', '')"),
    );
    drop(account);
    fixture.rename("Plans");

    let account = fixture.restart(directory);
    open(&account, "Plans").synchronize();

    assert_eq!(fixture.on_server(), [("listed".to_owned(), true)]);
}

/// The leftovers of a deleted folder "Plans" can have the name of this other folder.
#[test]
fn a_folder_with_the_name_of_a_version_table_keeps_its_offline_changes() {
    let fixture = Fixture::start();
    let other = fixture.on_account(|account| {
        let folder = account.create_mailbox("Plans_version", None, None);
        account.seed_email(EmailSeed::new(
            folder,
            ("Eve", "eve@example.com"),
            "other",
            "Body.",
            "2026-01-15T09:30:00Z",
        ))
    });
    let directory = fixture.session(|_| {});
    let account = fixture.restart(directory.clone()).keep_directory();
    let folder = open(&account, "Plans_version");
    go_offline(&account);
    folder.star(&other);
    folder.synchronize();
    drop((folder, account));
    fixture.rename("Plans");

    let account = fixture.restart(directory);
    drop(open(&account, "Plans"));
    open(&account, "Plans_version").synchronize();

    let starred = ("other".to_owned(), true);
    assert!(fixture.on_server().contains(&starred));
}

/// Reads the folder tree again, as a push of the server makes it.
fn read_tree(account: &Account) {
    account
        .jmap()
        .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
        .expect("the folder tree");
}

/// Evolution still has the folder open under its old name. The user then clicks the
/// new name, which has no rows on this computer yet.
#[test]
fn an_offline_message_arrives_after_the_new_name_was_opened_beside_the_old_one() {
    for (online, starred) in [(false, false), (true, false), (true, true)] {
        let fixture = Fixture::start();
        let account = fixture.restart(fixture.session(|_| {})).keep_directory();
        let work = open(&account, "Work");
        fixture.rename("Plans");
        read_tree(&account);
        if online {
            open(&account, "Plans").refresh();
        }
        go_offline(&account);
        drop(try_open(&account, "Plans"));
        append_source(work.0, DRAFT);
        if starred {
            work.star(&fixture.uid);
        }
        work.synchronize();
        let directory = account.directory();
        drop((work, account));

        let account = fixture.restart(directory);
        let plans = open(&account, "Plans");
        plans.refresh();
        plans.synchronize();

        assert_eq!(
            fixture.on_server(),
            [
                ("listed".to_owned(), starred),
                ("offline".to_owned(), false)
            ],
            "{online} {starred}"
        );
    }
}

/// The user sees the message in the folder that is open under its old name. A walk of
/// the Inbox must settle that row, else it sends the move a second time.
#[test]
fn a_move_into_an_open_folder_that_is_renamed_goes_out_one_time() {
    let fixture = Fixture::start();
    let (inbox_id, mail) = fixture.on_account(|account| {
        let inbox = account.mailboxes.iter().find(|(_, m)| m.name == "Inbox");
        let inbox = inbox.unwrap().0.clone();
        let mail = account.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Eve", "eve@example.com"),
            "moved",
            "Body.",
            "2026-01-15T09:30:00Z",
        ));
        (inbox, mail)
    });
    let account = fixture.restart(fixture.session(|_| {}));
    let (work, inbox) = (open(&account, "Work"), open(&account, "Inbox"));
    inbox.refresh();
    work.refresh();
    fixture.rename("Plans");
    read_tree(&account);
    go_offline(&account);
    inbox.move_to(&mail, &work);

    account.connect(sync_against(&fixture.server));
    inbox.synchronize();
    // Another client puts it back.
    fixture.on_account(|account| {
        account.emails.transaction(|emails| {
            let mut email = emails.get(&mail).unwrap().clone();
            email.mailbox_ids = Some([(inbox_id.clone(), true)].into_iter().collect());
            emails.update(&mail, email);
        });
    });
    work.synchronize();

    let places = fixture.places();
    let moved = places.iter().find(|(subject, _)| subject == "moved");
    assert_eq!(moved.unwrap().1, BTreeSet::from(["Inbox".to_owned()]));
}

/// Both names of the folder have rows. A change that waits under the new name stays,
/// also when the folder with the old name closes first.
#[test]
fn an_offline_change_under_the_new_name_stays_beside_one_under_the_old_name() {
    let context = Context::push();
    let fixture = Fixture::start();
    fixture.on_account(|account| {
        account.seed_email(EmailSeed::new(
            fixture.work.clone(),
            ("Eve", "eve@example.com"),
            "unchanged",
            "Body.",
            "2026-01-15T09:30:00Z",
        ))
    });
    let account = fixture.restart(fixture.session(|_| {})).keep_directory();
    let work = ManuallyDrop::new(open(&account, "Work"));
    let inbox = ManuallyDrop::new(open(&account, "Inbox"));
    inbox.refresh();
    close(&context, inbox.0);
    fixture.rename("Plans");
    read_tree(&account);
    let plans = open(&account, "Plans");
    plans.refresh();
    go_offline(&account);
    append_source(work.0, DRAFT);
    work.synchronize();
    close(&context, work.0);
    // This open looks at the rows of all folders again.
    drop(open(&account, "Inbox"));
    plans.star(&fixture.uid);
    plans.synchronize();
    let directory = account.directory();
    drop((plans, account));

    let account = fixture.restart(directory);
    let plans = open(&account, "Plans");
    plans.refresh();
    plans.synchronize();

    let subjects = plans.subjects();
    assert!(subjects.contains(&"unchanged".to_owned()), "{subjects:?}");
    let starred = ("listed".to_owned(), true);
    assert!(fixture.on_server().contains(&starred));
}

/// The first move waits on a row of the folder that is open under its old name. The
/// second move must find that row, else the first one puts the message back.
#[test]
fn a_later_move_finds_the_waiting_move_of_an_open_folder_that_is_renamed() {
    let fixture = Fixture::start();
    fixture.on_account(|account| {
        let archive = account.create_mailbox("Archive", None, None);
        account.emails.transaction(|emails| {
            let mut email = emails.get(&fixture.uid).unwrap().clone();
            let mailboxes = email.mailbox_ids.get_or_insert_default();
            mailboxes.insert(archive, true);
            emails.update(&fixture.uid, email);
        });
    });
    let account = fixture.restart(fixture.session(|_| {}));
    let [work, archive, inbox] = ["Work", "Archive", "Inbox"].map(|name| open(&account, name));
    for folder in [&work, &archive, &inbox] {
        folder.refresh();
    }
    fixture.rename("Plans");
    read_tree(&account);
    go_offline(&account);
    work.move_to(&fixture.uid, &archive);
    archive.move_to(&fixture.uid, &inbox);

    account.connect(sync_against(&fixture.server));
    archive.synchronize();
    work.synchronize();

    let inbox = BTreeSet::from(["Inbox".to_owned()]);
    assert_eq!(fixture.places(), [("listed".to_owned(), inbox)]);
}

/// The folder-list half of a push of the server.
fn push(account: &Account) {
    // SAFETY: a live store of ours.
    unsafe { jmap_mail::push::refresh_folder_list_if_structural(account.store) };
}

impl Fixture {
    /// Adds a top folder with one message.
    fn add_folder(&self, name: &str, subject: &str) -> (Id, Id) {
        self.on_account(|account| {
            let folder = account.create_mailbox(name, None, None);
            let uid = account.seed_email(EmailSeed::new(
                folder.clone(),
                ("Eve", "eve@example.com"),
                subject,
                "Body.",
                "2026-01-15T09:30:00Z",
            ));
            (folder, uid)
        })
    }

    /// Another client exchanges the names of "Work" and `other`.
    fn exchange(&self, other: &Id, name: &str) {
        self.on_account(|account| {
            assert!(account.rename_mailbox(&self.work, "Between"));
            assert!(account.rename_mailbox(other, "Work"));
            assert!(account.rename_mailbox(&self.work, name));
        });
    }
}

/// A click on a name shows the folder that has the name now.
#[test]
fn two_open_folders_that_exchange_their_names_follow_their_names() {
    for (work_open, home_open, pushed) in [
        (true, true, true),
        (true, true, false),
        (true, false, true),
        (false, true, true),
    ] {
        let context = Context::push();
        let case = format!("{work_open} {home_open} {pushed}");
        let fixture = Fixture::start();
        let (home_id, _) = fixture.add_folder("Home", "other");
        let account = fixture.restart(fixture.session(|_| {})).keep_directory();
        let mut opened = Vec::new();
        for (path, stays) in [("Work", work_open), ("Home", home_open)] {
            let folder = ManuallyDrop::new(open(&account, path));
            folder.refresh();
            folder.synchronize();
            match stays {
                true => opened.push(ManuallyDrop::into_inner(folder)),
                false => close(&context, folder.0),
            }
        }
        fixture.exchange(&home_id, "Home");
        match pushed {
            true => push(&account),
            false => folder_list(&account),
        }

        let (work, home) = (open(&account, "Work"), open(&account, "Home"));
        assert_eq!(work.subjects(), ["other"], "{case}");
        assert_eq!(home.subjects(), ["listed"], "{case}");
        for folder in &opened {
            assert!([work.0, home.0].contains(&folder.0), "{case}: opened again");
        }

        go_offline(&account);
        home.star(&fixture.uid);
        home.synchronize();
        append_source(work.0, DRAFT);
        work.synchronize();
        let directory = account.directory();
        drop((opened, work, home, account));

        let account = fixture.restart(directory);
        for path in ["Home", "Work"] {
            open(&account, path).synchronize();
        }
        let place = |name: &str| BTreeSet::from([name.to_owned()]);
        let mut places = fixture.places();
        places.sort();
        assert_eq!(
            places,
            [
                ("listed".to_owned(), place("Home")),
                ("offline".to_owned(), place("Work")),
                ("other".to_owned(), place("Work")),
            ],
            "{case}"
        );
        assert!(
            fixture.on_server().contains(&("listed".to_owned(), true)),
            "{case}"
        );
    }
}

/// Reads the folder list as Evolution does.
fn folder_list(account: &Account) {
    list_folders(account.store);
}

fn list_folders(store: *mut CamelStore) {
    // SAFETY: a live store; NULL is a valid top, cancellable and error. The
    // caller owns the chain.
    unsafe {
        let list = eds_sys::camel_store_get_folder_info_sync(
            store,
            ptr::null(),
            CAMEL_STORE_FOLDER_INFO_REFRESH | eds_sys::CAMEL_STORE_FOLDER_INFO_RECURSIVE,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        assert!(!list.is_null(), "no folder list");
        eds_sys::camel_folder_info_free(list);
    }
}

/// Three names go round, and one folder takes the name that another one left.
#[test]
fn open_folders_follow_a_chain_and_a_circle_of_names() {
    let fixture = Fixture::start();
    let names = ["B", "C", "D", "E"];
    let ids = names.map(|name| fixture.add_folder(name, name).0);
    let account = fixture.restart(fixture.session(|_| {}));
    let folders = names.map(|name| open(&account, name));
    fixture.on_account(|account| {
        for id in &ids {
            assert!(account.rename_mailbox(id, &format!("free {id}")));
        }
        for (id, name) in ids.iter().zip(["C", "D", "B", "F"]) {
            assert!(account.rename_mailbox(id, name));
        }
        assert!(account.rename_mailbox(&fixture.work, "E"));
    });
    push(&account);

    for (path, folder) in ["C", "D", "B", "F"].into_iter().zip(&folders) {
        assert_eq!(open(&account, path).0, folder.0, "{path}");
    }
    assert_eq!(open(&account, "B").subjects(), ["D"]);
    assert_eq!(open(&account, "E").subjects(), ["listed"]);
}

/// The user still has the deleted folder open. Its name now belongs to another folder.
#[test]
fn a_folder_with_the_name_of_an_open_deleted_folder_shows_its_own_messages() {
    for home_open in [true, false] {
        let fixture = Fixture::start();
        let (home_id, _) = fixture.add_folder("Home", "other");
        let account = fixture.restart(fixture.session(|_| {}));
        let (work, inbox) = (open(&account, "Work"), open(&account, "Inbox"));
        let home = home_open.then(|| open(&account, "Home"));
        go_offline(&account);
        append_source(work.0, DRAFT);
        fixture.delete_work();
        fixture.on_account(|account| assert!(account.rename_mailbox(&home_id, "Work")));
        account.connect(sync_against(&fixture.server));
        folder_list(&account);

        let new = open(&account, "Work");
        assert_ne!(new.0, work.0);
        assert!(home.is_none_or(|home| home.0 == new.0));
        assert_eq!(new.subjects(), ["other"]);

        // The message that was saved in the deleted folder goes to the inbox.
        inbox.refresh();
        inbox.synchronize();
        assert!(
            fixture
                .places()
                .contains(&("offline".to_owned(), BTreeSet::from(["Inbox".to_owned()])))
        );
    }
}

/// The user opened the new name of "Work" before Evolution had the new list, so the
/// folder is open two times. The first one does not hold the name "Work", each time.
#[test]
fn a_folder_that_is_open_two_times_does_not_hold_the_name_of_another() {
    let context = Context::push();
    let fixture = Fixture::start();
    let (home_id, _) = fixture.add_folder("Home", "other");
    let account = fixture.restart(fixture.session(|_| {})).keep_directory();
    let mut still_open = Vec::new();
    for round in 0..12 {
        let (ours, theirs) = match round % 2 {
            0 => ("Work", "Home"),
            _ => ("Home", "Work"),
        };
        let first = ManuallyDrop::new(open(&account, ours));
        fixture.on_account(|account| {
            assert!(account.rename_mailbox(&fixture.work, "Between"));
            assert!(account.rename_mailbox(&home_id, ours));
            assert!(account.rename_mailbox(&fixture.work, theirs));
        });
        read_tree(&account);
        let second = ManuallyDrop::new(open(&account, theirs));
        folder_list(&account);

        assert_eq!(second.subjects(), ["listed"], "{round}");
        let now = ManuallyDrop::new(open(&account, ours));
        assert_eq!(now.subjects(), ["other"], "{round}");
        close(&context, now.0);
        close(&context, second.0);
        still_open.push(first);
        if round % 4 == 3 {
            // The path of the folder is free now.
            folder_list(&account);
            let again = ManuallyDrop::new(open(&account, theirs));
            assert!(
                still_open.iter().any(|open| open.0 == again.0),
                "{round}: opened again"
            );
            still_open.push(again);
            for folder in still_open.drain(..) {
                // SAFETY: the reference that `open` took.
                unsafe { g_object_unref(folder.0.cast()) };
            }
            context.pump();
        }
    }

    // The first one is still usable, also when it closes offline.
    let first = open(&account, "Work");
    fixture.exchange(&home_id, "Home");
    read_tree(&account);
    let second = open(&account, "Home");
    folder_list(&account);
    go_offline(&account);
    first.star(&fixture.uid);
    first.synchronize();
    let directory = account.directory();
    drop((first, second, account));
    let account = fixture.restart(directory);
    open(&account, "Home").synchronize();
    let server = fixture.on_server();
    assert!(server.contains(&("listed".to_owned(), true)), "{server:?}");
}

/// The rows at the new path have a change that waits, so an open folder that has the
/// path too does not replace them.
#[test]
fn an_open_folder_does_not_replace_rows_with_a_change_that_waits() {
    let context = Context::push();
    let fixture = Fixture::start();
    let (home_id, _) = fixture.add_folder("Home", "other");
    let account = fixture.restart(fixture.session(|_| {})).keep_directory();
    let first = open(&account, "Work");
    fixture.exchange(&home_id, "Home");
    read_tree(&account);
    let second = ManuallyDrop::new(open(&account, "Home"));
    folder_list(&account);
    go_offline(&account);
    append_source(second.0, DRAFT);
    second.synchronize();
    close(&context, second.0);
    folder_list(&account);
    assert_eq!(open(&account, "Home").subjects(), ["listed", "offline"]);
    first.star(&fixture.uid);
    first.synchronize();
    let directory = account.directory();
    drop((first, account));

    let account = fixture.restart(directory);
    open(&account, "Home").synchronize();
    let place = BTreeSet::from(["Home".to_owned()]);
    assert!(fixture.places().contains(&("offline".to_owned(), place)));
}

/// The rows of a deleted folder do not hold its name.
#[test]
fn an_open_folder_gets_the_name_of_a_closed_deleted_folder() {
    let context = Context::push();
    let fixture = Fixture::start();
    let (home_id, other) = fixture.add_folder("Home", "other");
    let account = fixture.restart(fixture.session(|_| {}));
    let home = ManuallyDrop::new(open(&account, "Home"));
    home.refresh();
    close(&context, home.0);
    let work = open(&account, "Work");
    fixture.on_account(|account| {
        account.destroy_email(&other);
        assert!(account.destroy_mailbox(&home_id));
    });
    fixture.rename("Home");
    push(&account);

    let home = open(&account, "Home");
    assert_eq!(home.0, work.0);
    assert_eq!(home.subjects(), ["listed"]);
}

/// The ids of an open folder are of the old server, so they name no folder here.
#[test]
fn an_open_folder_keeps_its_name_when_the_account_moves_to_another_server() {
    let fixture = Fixture::start();
    let account = fixture.restart(fixture.session(|_| {}));
    let work = open(&account, "Work");
    let elsewhere = Fixture::start();
    elsewhere.rename("Plans");
    elsewhere.add_folder("Work", "new");
    account.connect(sync_against(&elsewhere.server));
    folder_list(&account);

    assert_eq!(open(&account, "Work").0, work.0);
    work.refresh();
    assert_eq!(work.subjects(), ["new"]);
}

/// The name in the folder tree can have a `/`, the path cannot.
#[test]
fn an_open_folder_that_is_renamed_has_the_display_name_of_the_list() {
    let fixture = Fixture::start();
    let account = fixture.restart(fixture.session(|_| {}));
    let work = open(&account, "Work");
    fixture.rename("a/b");
    push(&account);

    // SAFETY: a live folder, which owns the string.
    let name = unsafe {
        std::ffi::CStr::from_ptr(eds_sys::camel_folder_get_display_name(work.0)).to_owned()
    };
    assert_eq!(name.as_c_str(), c"a/b");
}

/// A store that a second thread uses. The test waits for the thread.
#[derive(Clone, Copy)]
struct Shared(*mut CamelStore);

// SAFETY: `CamelStore` permits calls from more than one thread.
unsafe impl Send for Shared {}

/// Runs `job` on a second thread, and gives it time to wait for a lock.
fn beside(account: &Account, job: fn(*mut CamelStore)) -> mpsc::Receiver<()> {
    let (done, ended) = mpsc::channel();
    let store = Shared(account.store);
    thread::spawn(move || {
        let store = store;
        job(store.0);
        let _ = done.send(());
    });
    thread::sleep(Duration::from_millis(300));
    ended
}

/// A folder list waits for a refresh of the folder. Then a push tells of a newer name.
#[test]
fn an_older_folder_list_does_not_take_back_a_newer_name() {
    let fixture = Fixture::start();
    let account = fixture.restart(fixture.session(|_| {}));
    let work = open(&account, "Work");
    // SAFETY: a live folder. The lock is recursive.
    unsafe { camel_folder_lock(work.0) };
    fixture.rename("First");
    let listed = beside(&account, list_folders);
    fixture.rename("Second");
    push(&account);
    // SAFETY: this thread has the lock.
    unsafe { camel_folder_unlock(work.0) };
    listed.recv_timeout(Duration::from_secs(20)).expect("ends");

    assert_eq!(open(&account, "Second").0, work.0);
}

/// Camel locks the open folders below the renamed one, in the order of its table.
#[test]
fn a_rename_by_the_user_and_an_exchange_of_names_do_not_wait_for_each_other() {
    let fixture = Fixture::start();
    let names: Vec<String> = (0..12).map(|index| format!("Sub{index}")).collect();
    let ids: Vec<Id> = fixture.on_account(|account| {
        (names.iter())
            .map(|name| account.create_mailbox(name, None, Some(&fixture.work)))
            .collect()
    });
    let account = fixture.restart(fixture.session(|_| {}));
    let folders: Vec<Folder> = (names.iter())
        .map(|name| open(&account, &format!("Work/{name}")))
        .collect();
    // SAFETY: a live store. The caller owns the array and a reference to each folder.
    let order: Vec<usize> = unsafe {
        let open = eds_sys::camel_store_dup_opened_folders(account.store);
        let order = (0..(*open).len as usize)
            .filter_map(|index| {
                let folder = (*open).pdata.add(index).read();
                g_object_unref(folder.cast());
                folders.iter().position(|open| open.0 == folder.cast())
            })
            .collect();
        glib_sys::g_ptr_array_free(open, GTRUE);
        order
    };
    // The rename has `first`, waits for `between`, and then wants `last`.
    let (first, between, last) = (0..order.len() - 2)
        .flat_map(|first| (first + 2..order.len()).map(move |last| (first, last)))
        .find(|&(first, last)| folders[order[first]].0 > folders[order[last]].0)
        .map(|(first, last)| (order[first], order[first + 1], order[last]))
        .expect("two folders");
    fixture.on_account(|account| {
        assert!(account.rename_mailbox(&ids[first], "Between"));
        assert!(account.rename_mailbox(&ids[last], &names[first]));
        assert!(account.rename_mailbox(&ids[first], &names[last]));
    });

    // SAFETY: a live folder.
    unsafe { camel_folder_lock(folders[between].0) };
    let renamed = beside(&account, |store| {
        // SAFETY: a live store; NULL is a valid cancellable and error.
        unsafe {
            camel_store_rename_folder_sync(
                store,
                c"Work".as_ptr(),
                c"Plans".as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
    });
    let listed = beside(&account, list_folders);
    // SAFETY: this thread has the lock.
    unsafe { camel_folder_unlock(folders[between].0) };
    for ended in [renamed, listed] {
        if ended.recv_timeout(Duration::from_secs(20)).is_err() {
            // The threads hold locks that the end of the account needs.
            std::mem::forget((folders, account));
            panic!("two threads wait for each other");
        }
    }

    folder_list(&account);
    for (index, name) in names.iter().enumerate() {
        let now = match index {
            _ if index == first => &names[last],
            _ if index == last => &names[first],
            _ => name,
        };
        let path = format!("Plans/{now}");
        assert_eq!(open(&account, &path).0, folders[index].0, "{name}");
    }
}
