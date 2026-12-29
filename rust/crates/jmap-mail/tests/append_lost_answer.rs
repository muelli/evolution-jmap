// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Keyword changes of a message that waits for its upload.
//!
//! The server can run the import and lose the answer. The user can then change
//! a keyword before the next walk finds the message. The change must reach the
//! server, and a change of a different client must stay.
//!
//! The process can also stop between two steps of the upload. [`Queued::crash`]
//! copies the files of the account and opens the copy as a new process does.

use std::ffi::{CStr, CString, OsStr};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_JUNK, CAMEL_MESSAGE_SEEN,
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelDataWrapper, CamelFolder,
    CamelFolderClass, CamelMessageInfo, CamelOfflineStore, CamelStoreClass,
    camel_data_wrapper_construct_from_data_sync, camel_folder_expunge_sync,
    camel_folder_get_folder_summary, camel_folder_info_free, camel_folder_refresh_info_sync,
    camel_folder_summary_check_uid, camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_message_info_get_flags,
    camel_message_info_set_flags, camel_mime_message_new, camel_offline_store_set_online_sync,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, g_free, gchar, gssize};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::store::store_type;
use jmap_mail_sync::{KeywordChange, Keywords, MailSync};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultHandle, FaultTransport, Gate, LateOutcome};

mod common;
use common::array::StringArray;
use common::summary_db::sql;
use common::{Account, calls_of};

const DRAFT: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <offline-draft-flag-1@example.com>\r\n\
Subject: Draft\r\n\
\r\n\
Offline draft body.\r\n";

fn fault_sync(server: &MockServer) -> (MailSync, FaultHandle) {
    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    (MailSync::new(client, server.account_id()), faults)
}

fn list_folders(account: &Account) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: valid store and out-parameter.
    unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let vfunc = (*class).get_folder_info_sync.expect("listing vfunc");
        let tree = vfunc(
            account.store,
            ptr::null(),
            CAMEL_STORE_FOLDER_INFO_REFRESH,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        assert!(!tree.is_null() && error.is_null(), "listing failed");
        camel_folder_info_free(tree);
    }
}

fn open(account: &Account, path: &str) -> *mut CamelFolder {
    let path = CString::new(path).expect("path");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: valid store, NUL-terminated path, writable error out-parameter.
    unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!folder.is_null() && error.is_null(), "open failed");
        folder
    }
}

fn append_straight(folder: *mut CamelFolder, bytes: &[u8]) -> String {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: valid CamelMimeMessage and live folder.
    unsafe {
        let message = camel_mime_message_new();
        assert!(!message.is_null());
        let ok = camel_data_wrapper_construct_from_data_sync(
            message.cast::<CamelDataWrapper>(),
            bytes.as_ptr().cast(),
            bytes.len() as gssize,
            ptr::null_mut(),
            &mut error,
        );
        assert!(ok != GFALSE && error.is_null());

        let mut appended: *mut gchar = ptr::null_mut();
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class).append_message_sync.expect("append vfunc");
        let ok = vfunc(
            folder,
            message,
            ptr::null_mut(),
            &mut appended,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        g_object_unref(message.cast());
        assert!(ok != GFALSE && !appended.is_null() && error.is_null());
        let uid = CStr::from_ptr(appended).to_string_lossy().into_owned();
        g_free(appended.cast());
        uid
    }
}

fn synchronize(folder: *mut CamelFolder) -> bool {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live folder and writable error out-parameter.
    unsafe {
        let ok = camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error);
        g_clear_error(&mut error);
        ok != GFALSE
    }
}

fn expunge(folder: *mut CamelFolder) -> bool {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live folder and writable error out-parameter.
    unsafe {
        let ok = camel_folder_expunge_sync(folder, ptr::null_mut(), &mut error);
        g_clear_error(&mut error);
        ok != GFALSE
    }
}

fn refresh(folder: *mut CamelFolder) -> bool {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live folder and writable error out-parameter.
    unsafe {
        let ok = camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error);
        g_clear_error(&mut error);
        ok != GFALSE
    }
}

/// Copies the files of an account. A background job of Camel can still write,
/// so SQLite copies its own databases, and a file that goes away is no error.
fn copy_directory(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory for the copy");
    for entry in std::fs::read_dir(from).expect("a directory to copy") {
        let entry = entry.expect("an entry");
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        match source.extension().and_then(OsStr::to_str) {
            Some("db") => sql(&source, &format!("VACUUM INTO '{}'", target.display())),
            Some("db-journal") => {}
            _ if source.is_dir() => copy_directory(&source, &target),
            _ => match std::fs::copy(&source, target) {
                Err(gone) if gone.kind() == ErrorKind::NotFound => {}
                copied => drop(copied.expect("a copied file")),
            },
        }
    }
}

/// A connected account whose Drafts folder has one message that waits for its
/// upload.
struct Queued {
    server: MockServer,
    account: Account,
    folder: *mut CamelFolder,
    local_uid: String,
    faults: FaultHandle,
}

impl Queued {
    fn new() -> Self {
        Self::on(MockServer::builder().start())
    }

    fn on(server: MockServer) -> Self {
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_mailbox("Drafts", Some(role::DRAFTS));
            account.seed_mailbox("Archive", None);
        }
        let account = Account::open();
        let (sync, _) = fault_sync(&server);
        account.connect(sync);
        list_folders(&account);
        let folder = open(&account, "Drafts");
        assert!(refresh(folder));

        account.jmap().drop_connection();
        let local_uid = append_straight(folder, DRAFT);

        let (sync, faults) = fault_sync(&server);
        account.connect(sync);
        Self {
            server,
            account,
            folder,
            local_uid,
            faults,
        }
    }

    /// Moves the message that waits for its upload into the Archive, offline.
    fn move_offline(&self) {
        self.file_offline(&self.local_uid, GTRUE);
    }

    fn file_offline(&self, uid: &str, moves: glib_sys::gboolean) {
        let archive = open(&self.account, "Archive");
        self.account.jmap().drop_connection();
        let store = self.account.store.cast::<CamelOfflineStore>();
        // After a request that failed, Camel tries to connect a store that is online.
        // SAFETY: a live store. NULL is a valid cancellable and error.
        unsafe {
            camel_offline_store_set_online_sync(store, GFALSE, ptr::null_mut(), ptr::null_mut());
        }
        assert!(self.file(uid, moves), "the filing is not queued");
        // SAFETY: the reference that `open` returned.
        unsafe { g_object_unref(archive.cast()) };
    }

    /// Moves or copies the message into the Archive.
    fn file(&self, uid: &str, moves: glib_sys::gboolean) -> bool {
        let archive = open(&self.account, "Archive");
        let uids = StringArray::of(&[uid]);
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: two live folders, a live array and a writable out-parameter.
        unsafe {
            let ok = camel_folder_transfer_messages_to_sync(
                self.folder,
                uids.as_ptr(),
                archive,
                moves,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            );
            g_clear_error(&mut error);
            g_object_unref(archive.cast());
            ok != GFALSE
        }
    }

    fn reconnect(&mut self) {
        let (sync, faults) = fault_sync(&self.server);
        self.account.connect(sync);
        self.faults = faults;
    }

    /// Opens the files that are on disk now, as the next process does after a
    /// crash. A normal close would save the folder first.
    fn crash(&mut self) {
        copy_directory(&self.account.directory(), &self.crash_directory());
        self.restart_from_copy();
    }

    /// Synchronises the folder, and the process stops while the server handles
    /// `method`: the next process gets the files of that moment.
    fn crash_during(&mut self, method: &str) {
        let gate = Arc::new(Gate::new());
        let parked = Fault::DelayResponse {
            gate: Arc::clone(&gate),
            outcome: LateOutcome::Timeout,
        };
        self.faults.on_next(method, parked);
        let (from, to) = (self.account.directory(), self.crash_directory());
        let copy = std::thread::spawn(move || {
            gate.wait_for_start();
            copy_directory(&from, &to);
            gate.release();
        });
        assert!(!synchronize(self.folder), "the answer is lost");
        copy.join().expect("the files are copied");
    }

    fn crash_directory(&self) -> PathBuf {
        let mut copy = self.account.directory().into_os_string();
        copy.push("-crash");
        copy.into()
    }

    /// Opens the files in [`Self::crash_directory`].
    fn restart_from_copy(&mut self) {
        let copy = self.crash_directory();
        self.account.jmap().drop_connection();
        // SAFETY: the reference that `open` returned.
        unsafe { g_object_unref(self.folder.cast()) };
        self.account = Account::open_at(copy);
        self.reconnect();
        list_folders(&self.account);
        self.folder = open(&self.account, "Drafts");
    }

    /// Uses the folder at `path` from now on.
    fn show(&mut self, path: &str) {
        let folder = open(&self.account, path);
        // SAFETY: the reference that `open` returned.
        unsafe { g_object_unref(self.folder.cast()) };
        self.folder = folder;
    }

    /// The names of the mailboxes that hold the only message on the server.
    fn mailboxes(&self) -> Vec<String> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        assert_eq!(account.emails.iter().count(), 1, "one copy on the server");
        let (_, email) = account.emails.iter().next().unwrap();
        let ids = email.mailbox_ids.iter().flatten();
        ids.map(|(id, _)| account.mailboxes.get(id).unwrap().name.clone())
            .collect()
    }

    /// Clicks the star of the row `uid`.
    fn star(&self, uid: &str, on: bool) {
        self.set_flag(uid, CAMEL_MESSAGE_FLAGGED, on);
    }

    fn set_flag(&self, uid: &str, flag: u32, on: bool) {
        // SAFETY: a live folder; the row reference is released here.
        unsafe {
            let info = self.row(uid);
            camel_message_info_set_flags(info, flag, if on { flag } else { 0 });
            g_object_unref(info.cast());
        }
    }

    fn row(&self, uid: &str) -> *mut CamelMessageInfo {
        let uid = CString::new(uid).unwrap();
        // SAFETY: a live folder and a NUL-terminated uid.
        let info = unsafe {
            camel_folder_summary_get(camel_folder_get_folder_summary(self.folder), uid.as_ptr())
        };
        assert!(!info.is_null(), "no row {uid:?}");
        info
    }

    /// The id and the keywords of the only message on the server.
    fn on_the_server(&self) -> (String, Vec<String>) {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        assert_eq!(account.emails.iter().count(), 1, "one copy on the server");
        let (id, email) = account.emails.iter().next().unwrap();
        let mut keywords: Vec<String> = email
            .keywords
            .iter()
            .flatten()
            .map(|(name, _)| name.clone())
            .collect();
        keywords.sort();
        (id.to_string(), keywords)
    }

    /// Whether the row of the server message has `flag`.
    fn shows(&self, flag: u32) -> bool {
        let (uid, _) = self.on_the_server();
        // SAFETY: `row` gives a live reference, released here.
        unsafe {
            let info = self.row(&uid);
            let flags = camel_message_info_get_flags(info);
            g_object_unref(info.cast());
            flags & flag != 0
        }
    }
}

impl Drop for Queued {
    fn drop(&mut self) {
        // SAFETY: the reference that `open` returned.
        unsafe { g_object_unref(self.folder.cast()) };
    }
}

#[test]
fn a_star_set_after_a_lost_import_answer_reaches_the_server() {
    let queued = Queued::new();
    queued.faults.on_next("Email/import", Fault::DropResponse);
    assert!(!synchronize(queued.folder), "the answer is lost");
    queued.star(&queued.local_uid, true);

    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, ["$flagged"]);
    assert!(refresh(queued.folder));
    assert!(queued.shows(CAMEL_MESSAGE_FLAGGED));
}

/// The import carried the star, so only the row knows that it is gone.
#[test]
fn a_star_removed_after_a_lost_import_answer_leaves_the_server() {
    let queued = Queued::new();
    queued.star(&queued.local_uid, true);
    queued.faults.on_next("Email/import", Fault::DropResponse);
    assert!(!synchronize(queued.folder), "the answer is lost");
    assert_eq!(queued.on_the_server().1, ["$flagged"]);
    queued.star(&queued.local_uid, false);

    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, [""; 0]);
    assert!(refresh(queued.folder));
    assert!(!queued.shows(CAMEL_MESSAGE_FLAGGED));
}

#[test]
fn a_keyword_of_a_different_client_stays_when_the_earlier_import_is_found() {
    let queued = Queued::new();
    queued.faults.on_next("Email/import", Fault::DropResponse);
    assert!(!synchronize(queued.folder), "the answer is lost");
    let (uid, _) = queued.on_the_server();
    let (other, _) = fault_sync(&queued.server);
    let seen: Keywords = ["$seen".to_owned()].into_iter().collect();
    let change = KeywordChange::between(&Keywords::default(), &seen);
    other.set_keywords(&Id::new(uid), &change).expect("written");
    queued.star(&queued.local_uid, true);

    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, ["$flagged", "$seen"]);
    assert!(refresh(queued.folder));
    assert!(queued.shows(CAMEL_MESSAGE_FLAGGED) && queued.shows(CAMEL_MESSAGE_SEEN));
}

/// The refusal is final, so the star must not wait on the uploaded message.
#[test]
fn a_star_that_the_server_refuses_after_the_upload_is_undone() {
    let queued = Queued::new();
    queued.faults.on_next("Email/import", Fault::DropResponse);
    assert!(!synchronize(queued.folder), "the answer is lost");
    queued.star(&queued.local_uid, true);
    let (uid, _) = queued.on_the_server();
    queued
        .server
        .fail_next_email_set_update(Id::new(uid), "tooManyKeywords");

    assert!(!synchronize(queued.folder), "the user must know");

    assert!(!queued.shows(CAMEL_MESSAGE_FLAGGED));
    assert!(synchronize(queued.folder), "nothing waits");
    assert_eq!(queued.on_the_server().1, [""; 0]);
}

/// With no change of the user, the upload needs no `Email/set`.
#[test]
fn an_upload_with_no_later_change_writes_no_keywords() {
    let queued = Queued::new();
    queued.star(&queued.local_uid, true);

    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, ["$flagged"]);
    assert_eq!(queued.faults.calls_seen("Email/set"), 0);
}

#[test]
fn a_move_that_waits_for_the_upload_survives_a_crash_after_the_upload() {
    let server = MockServer::builder().fail_next_method_with_status("Email/set", 503);
    let mut queued = Queued::on(server.start());
    queued.move_offline();
    queued.reconnect();
    queued.crash_during("Email/set");
    assert_eq!(queued.mailboxes(), ["Drafts"], "the move did not land");

    queued.restart_from_copy();
    assert!(refresh(queued.folder));
    assert!(synchronize(queued.folder));

    assert_eq!(queued.mailboxes(), ["Archive"]);
    let uid = CString::new(queued.local_uid.as_str()).unwrap();
    // SAFETY: a live folder and a NUL-terminated uid.
    let stays = unsafe {
        let summary = camel_folder_get_folder_summary(queued.folder);
        camel_folder_summary_check_uid(summary, uid.as_ptr()) != GFALSE
    };
    assert!(!stays, "the local row stays next to the uploaded message");
}

#[test]
fn a_star_set_offline_on_a_queued_message_survives_a_crash() {
    let mut queued = Queued::new();
    queued.account.jmap().drop_connection();
    queued.account.set_online(false);
    queued.star(&queued.local_uid, true);
    assert!(synchronize(queued.folder));

    queued.crash();
    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, ["$flagged"]);
}

/// The process stops while the import runs, and the import carries the star.
/// Only the files on disk can tell the next process so.
#[test]
fn a_star_removed_after_a_crash_during_the_import_leaves_the_server() {
    let mut queued = Queued::new();
    queued.star(&queued.local_uid, true);
    queued.crash_during("Email/import");
    assert_eq!(queued.on_the_server().1, ["$flagged"]);

    queued.restart_from_copy();
    queued.star(&queued.local_uid, false);
    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, [""; 0]);
}

/// A message in Drafts that is uploaded and saved, on a server with a trash and a junk folder.
fn uploaded() -> (Queued, String) {
    let server = MockServer::builder().without_event_source().start();
    server.with_account_mut(server.account_id(), |account| {
        account.seed_mailbox("Trash", Some(role::TRASH));
        account.seed_mailbox("Junk", Some(role::JUNK));
    });
    let queued = Queued::on(server);
    assert!(synchronize(queued.folder) && refresh(queued.folder));
    let (uid, _) = queued.on_the_server();
    (queued, uid)
}

/// The store is online, but the request of the change fails. A refresh reports no such failure.
#[test]
fn a_mark_that_does_not_reach_the_server_survives_a_crash() {
    for walk in [synchronize, refresh] {
        for flag in [CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_JUNK] {
            let (mut queued, uid) = uploaded();
            queued.set_flag(&uid, flag, true);
            queued.faults.on_next("Email/set", Fault::DropRequest);
            walk(queued.folder);
            assert_eq!(queued.on_the_server().1, [""; 0]);
            assert_eq!(queued.mailboxes(), ["Drafts"]);

            queued.crash();
            assert!(queued.shows(flag), "{flag}");
            assert!(synchronize(queued.folder));

            if flag == CAMEL_MESSAGE_JUNK {
                assert_eq!(queued.mailboxes(), ["Junk"]);
            } else {
                assert_eq!(queued.on_the_server().1, ["$flagged"]);
            }
        }
    }
}

/// The disk has a star that waits. The star reaches the server, and the process ends. The
/// next process must know that, because it sends only the differences.
#[test]
fn a_star_removed_after_a_crash_leaves_the_server() {
    for (walk, fails, copies) in [
        (synchronize as fn(_) -> _, false, false),
        (refresh, true, false),
        (refresh, true, true),
    ] {
        let (mut queued, uid) = uploaded();
        if copies {
            queued.file_offline(&uid, GFALSE);
        }
        queued.account.jmap().drop_connection();
        queued.star(&uid, true);
        synchronize(queued.folder);
        queued.reconnect();
        if fails {
            queued.faults.on_next("Email/changes", Fault::DropRequest);
        }
        assert_eq!(walk(queued.folder), !fails);
        assert_eq!(queued.on_the_server().1, ["$flagged"]);

        queued.crash();
        assert!(queued.shows(CAMEL_MESSAGE_FLAGGED));
        queued.star(&uid, false);
        assert!(synchronize(queued.folder));

        assert_eq!(
            queued.on_the_server().1,
            [""; 0],
            "refresh: {fails}, copy: {copies}"
        );
    }
}

#[test]
fn a_mark_that_the_user_takes_back_after_a_lost_answer_is_gone() {
    take_back_after_a_lost_answer(false);
}

#[test]
fn a_mark_that_the_user_takes_back_after_a_lost_answer_and_a_crash_is_gone() {
    take_back_after_a_lost_answer(true);
}

/// The server can have the change, although its answer was lost. The next click of the user
/// must go out, also if the row then shows what the last listing had.
fn take_back_after_a_lost_answer(crash: bool) {
    let steps = [synchronize as fn(_) -> _, refresh];
    for case in 0..32 {
        let bit = |bit: u32| case >> bit & 1 == 1;
        let (first, second) = (steps[usize::from(bit(0))], steps[usize::from(bit(1))]);
        let (was_set, copied) = (bit(2), bit(3));
        let lost = [Fault::DropResponse, Fault::DropRequest][usize::from(bit(4))].clone();
        let (mut queued, uid) = uploaded();
        if was_set {
            queued.star(&uid, true);
            assert!(synchronize(queued.folder));
        }
        // The disk has the star that waits, before the answer is lost.
        queued.account.jmap().drop_connection();
        queued.star(&uid, !was_set);
        synchronize(queued.folder);
        queued.reconnect();
        queued.faults.on_next("Email/set", lost);
        // Without the listing, the refresh would find the change.
        queued.faults.on_next("Email/changes", Fault::DropRequest);
        assert!(!first(queued.folder));
        if crash {
            queued.crash();
        }
        if copied {
            queued.file_offline(&uid, GFALSE);
        }
        queued.star(&uid, was_set);
        queued.reconnect();
        assert!(second(queued.folder));
        assert!(refresh(queued.folder) && synchronize(queued.folder));

        let stars: &[&str] = if was_set { &["$flagged"] } else { &[] };
        assert_eq!(queued.on_the_server().1, stars, "case {case:05b}");
        assert_eq!(
            queued.shows(CAMEL_MESSAGE_FLAGGED),
            was_set,
            "case {case:05b}"
        );
    }
}

/// A message whose star the user takes back after a lost answer.
fn taken_back() -> (Queued, String) {
    let (queued, uid) = uploaded();
    queued.star(&uid, true);
    queued.faults.on_next("Email/set", Fault::DropResponse);
    assert!(!synchronize(queued.folder));
    queued.star(&uid, false);
    (queued, uid)
}

/// The refresh cannot send the click, but it gets the star that the server has.
#[test]
fn a_listing_does_not_bring_back_a_star_that_the_user_took_back() {
    let (queued, _) = taken_back();
    queued.faults.on_next("Email/set", Fault::DropRequest);
    assert!(refresh(queued.folder));
    assert!(!queued.shows(CAMEL_MESSAGE_FLAGGED));

    assert!(synchronize(queued.folder));
    assert_eq!(queued.on_the_server().1, [""; 0]);
}

/// The request of the keywords fails, and the request of the move does not.
#[test]
fn a_star_that_the_user_takes_back_before_a_move_is_gone() {
    let (mut queued, uid) = taken_back();
    queued.file_offline(&uid, GTRUE);
    queued.reconnect();
    queued.faults.on_next("Email/set", Fault::DropRequest);
    synchronize(queued.folder);
    assert_eq!(queued.mailboxes(), ["Archive"]);
    assert_eq!(queued.on_the_server().1, ["$flagged"]);

    queued.crash();
    queued.show("Archive");
    assert!(synchronize(queued.folder));
    assert_eq!(queued.on_the_server().1, [""; 0]);
}

#[test]
fn a_new_star_on_the_copy_of_a_message_stays() {
    for first in ["Archive", "Drafts"] {
        let (mut queued, uid) = taken_back();
        queued.file_offline(&uid, GFALSE);
        queued.show("Archive");
        queued.star(&uid, true);
        queued.reconnect();
        queued.show(first);
        assert!(synchronize(queued.folder));
        queued.show(if first == "Drafts" {
            "Archive"
        } else {
            "Drafts"
        });
        assert!(synchronize(queued.folder));

        assert_eq!(queued.on_the_server().1, ["$flagged"], "{first} first");
    }
}

/// The answer tells what the server has, so the row does not send the star again.
#[test]
fn a_later_click_does_not_undo_the_star_of_another_client() {
    let (queued, uid) = taken_back();
    assert!(synchronize(queued.folder));
    let star: Keywords = ["$flagged".to_owned()].into_iter().collect();
    let (other, _) = fault_sync(&queued.server);
    let change = KeywordChange::between(&Keywords::default(), &star);
    other
        .set_keywords(&Id::new(&uid), &change)
        .expect("written");

    queued.set_flag(&uid, CAMEL_MESSAGE_SEEN, true);
    assert!(synchronize(queued.folder));

    assert_eq!(queued.on_the_server().1, ["$flagged", "$seen"]);
}

#[test]
fn a_star_that_the_user_takes_back_offline_makes_no_request() {
    let (mut queued, uid) = uploaded();
    queued.account.jmap().drop_connection();
    for on in [true, false] {
        queued.star(&uid, on);
        synchronize(queued.folder);
    }
    queued.reconnect();
    let before = calls_of(&queued.server, "Email/set");
    assert!(synchronize(queued.folder));
    assert_eq!(calls_of(&queued.server, "Email/set"), before);
}

/// The star goes out in one request with the move that the junk mark or the drag makes.
#[test]
fn a_star_that_the_user_takes_back_after_a_lost_move_is_gone() {
    for (drags, crash) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut queued, uid) = uploaded();
        queued.star(&uid, true);
        queued.set_flag(&uid, CAMEL_MESSAGE_JUNK, true);
        queued.faults.on_next("Email/set", Fault::DropResponse);
        if drags {
            assert!(!queued.file(&uid, GTRUE));
        } else {
            assert!(!synchronize(queued.folder));
        }
        assert_eq!(queued.on_the_server().1, ["$flagged", "$junk"]);
        if crash {
            synchronize_offline(&queued);
            queued.crash();
        }
        queued.star(&uid, false);
        queued.reconnect();
        assert!(synchronize(queued.folder));

        assert_eq!(queued.on_the_server().1, ["$junk"], "{drags} {crash}");
    }
}

/// Saves the rows, as the timer of Camel does.
fn synchronize_offline(queued: &Queued) {
    queued.account.jmap().drop_connection();
    synchronize(queued.folder);
}

/// The listing tells what the server has, so a later change of another client counts.
#[test]
fn another_client_changes_a_mark_after_a_lost_answer_and_a_listing() {
    for set in [true, false] {
        let (mut queued, uid) = uploaded();
        queued.star(&uid, true);
        queued.faults.on_next("Email/set", Fault::DropResponse);
        assert!(!synchronize(queued.folder));
        queued.star(&uid, set);
        assert!(refresh(queued.folder) && synchronize(queued.folder));
        queued.crash();

        let star: Keywords = ["$flagged".to_owned()].into_iter().collect();
        let none = Keywords::default();
        let (before, after) = if set { (&star, &none) } else { (&none, &star) };
        let (other, _) = fault_sync(&queued.server);
        let change = KeywordChange::between(before, after);
        other
            .set_keywords(&Id::new(&uid), &change)
            .expect("written");
        assert!(refresh(queued.folder) && synchronize(queued.folder));

        assert_eq!(queued.shows(CAMEL_MESSAGE_FLAGGED), !set);
        assert_eq!(queued.on_the_server().1.len(), usize::from(!set));
    }
}

#[test]
fn a_deletion_that_does_not_reach_the_server_survives_a_crash() {
    for walk in [synchronize, expunge] {
        let (mut queued, uid) = uploaded();
        queued.set_flag(&uid, CAMEL_MESSAGE_DELETED, true);
        queued.faults.on_next("Email/set", Fault::DropRequest);
        assert!(!walk(queued.folder));

        queued.crash();
        assert!(queued.shows(CAMEL_MESSAGE_DELETED));
        assert!(synchronize(queued.folder));

        assert_eq!(queued.mailboxes(), ["Trash"]);
    }
}

/// Offline, the user saves a message in Drafts on `server` with a trash, and deletes it.
fn deleted_before_the_upload(server: MockServer) -> Queued {
    server.with_account_mut(server.account_id(), |account| {
        account.seed_mailbox("Trash", Some(role::TRASH));
    });
    let queued = Queued::on(server);
    queued.set_flag(&queued.local_uid, CAMEL_MESSAGE_DELETED, true);
    queued
}

/// The bytes on this computer are the only copy, and the user can still want the message back.
#[test]
fn a_deleted_message_whose_upload_fails_goes_to_the_trash_later() {
    let busy = Fault::ProxyHtmlError {
        status: 503,
        forward_first: false,
    };
    for (name, fault) in [
        ("no request", Fault::DropRequest),
        ("no answer", Fault::DropResponse),
        ("busy", busy),
    ] {
        for crashes in [false, true] {
            let case = format!("{name}, crashes: {crashes}");
            let server = MockServer::builder().without_event_source().start();
            let mut queued = deleted_before_the_upload(server);
            queued.faults.on_next("Email/import", fault.clone());
            assert!(!synchronize(queued.folder), "{case}");
            if crashes {
                queued.crash();
            }

            assert!(synchronize(queued.folder), "{case}");

            assert_eq!(queued.mailboxes(), ["Trash"], "{case}");
        }
    }
}

/// "Expunge" does not upload. The next synchronise does.
#[test]
fn an_expunged_message_that_waits_for_its_upload_goes_to_the_trash() {
    let server = MockServer::builder().without_event_source().start();
    let mut queued = deleted_before_the_upload(server);
    assert!(expunge(queued.folder));

    queued.crash();
    assert!(synchronize(queued.folder));

    assert_eq!(queued.mailboxes(), ["Trash"]);
}

/// With no trash, an "Expunge" destroys the message, so an upload has no use.
#[test]
fn an_expunge_with_no_trash_removes_a_message_that_waits_for_its_upload() {
    let queued = Queued::on(MockServer::builder().without_event_source().start());
    queued.set_flag(&queued.local_uid, CAMEL_MESSAGE_DELETED, true);

    assert!(expunge(queued.folder));
    assert!(synchronize(queued.folder));

    assert_eq!(calls_of(&queued.server, "Email/import"), 0);
}

/// No later upload can land, so the deletion is the way out for the user.
#[test]
fn a_deleted_message_that_the_server_refuses_for_good_goes_away() {
    let server = MockServer::builder()
        .without_event_source()
        .reject_email_import("forbidden")
        .start();
    let queued = deleted_before_the_upload(server);

    assert!(!synchronize(queued.folder), "the refusal is reported");

    assert!(synchronize(queued.folder), "the message waits for ever");
}
