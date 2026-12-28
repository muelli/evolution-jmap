// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Offline work that a `SIGKILL` stops before Evolution quits.
//!
//! Offline, a flag change and a move wait in the summary rows until Work
//! Online. Evolution can stop at any time after the user sees the change: a
//! crash, the OOM killer, a session that ends. The next start must still send
//! the change. This test runs the offline work in a child process, which is
//! this test binary again ([`child_works_offline_until_killed`]). The child
//! calls Camel in the order that Evolution uses, then waits to be killed.

mod common;

use std::collections::BTreeMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::time::{Duration, Instant};

use common::Account;
use common::array::StringArray;
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_SEEN,
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelOfflineStore,
    camel_folder_info_free, camel_folder_refresh_info_sync, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_offline_store_set_online_sync,
    camel_store_get_folder_info_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, gboolean, gchar};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

// Camel calls that the `eds-sys` bindings leave out. Evolution makes them
// around a transfer and for a flag change from the message list.
unsafe extern "C" {
    fn camel_folder_freeze(folder: *mut CamelFolder);
    fn camel_folder_thaw(folder: *mut CamelFolder);
    fn camel_folder_set_message_flags(
        folder: *mut CamelFolder,
        uid: *const gchar,
        mask: u32,
        set: u32,
    ) -> gboolean;
}

const DIRECTORY: &str = "JMAP_SIGKILL_OFFLINE_DIRECTORY";
const WORK: &str = "JMAP_SIGKILL_OFFLINE_WORK";
const UID: &str = "JMAP_SIGKILL_OFFLINE_UID";
const ORIGIN: &str = "JMAP_SIGKILL_OFFLINE_ORIGIN";
const ACCOUNT: &str = "JMAP_SIGKILL_OFFLINE_ACCOUNT";

/// The offline work of one child.
#[derive(Clone, Copy)]
enum Work {
    /// Mark as read and flag, from the message list.
    Flag,
    /// A drag from the inbox to Archive.
    Move,
    /// A drag of a message that the user has read before.
    MoveRead,
    /// Copy to Archive.
    Copy,
    /// Delete with no freeze of the folder, in an account with a trash.
    Delete,
}

impl Work {
    fn name(self) -> &'static str {
        match self {
            Self::Flag => "flag",
            Self::Move => "move",
            Self::MoveRead => "move-read",
            Self::Copy => "copy",
            Self::Delete => "delete",
        }
    }
}

/// The child half. It does nothing in a normal test run, because the parent
/// alone sets the variables.
#[test]
fn child_works_offline_until_killed() {
    let (Ok(directory), Ok(work), Ok(uid), Ok(origin), Ok(account_id)) = (
        std::env::var(DIRECTORY),
        std::env::var(WORK),
        std::env::var(UID),
        std::env::var(ORIGIN),
        std::env::var(ACCOUNT),
    ) else {
        return;
    };
    // The user starts Evolution online, then selects Work Offline.
    let account = Account::open_at(PathBuf::from(&directory)).keep_directory();
    let client = Client::connect(&origin, Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, Id::from(account_id)));
    let inbox = open(&account, "Inbox");
    let archive = open(&account, "Archive");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, which is a `CamelOfflineStore`, and an
    // out-parameter that is writable and NULL.
    let offline = unsafe {
        camel_offline_store_set_online_sync(
            account.store.cast::<CamelOfflineStore>(),
            GFALSE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert_eq!(offline, GTRUE, "the store did not go offline");
    account.jmap().drop_connection();
    let c_uid = CString::new(uid.as_str()).expect("a uid with no NUL");

    // SAFETY: two live folders of this process, uids alive across each call,
    // and out-parameters that are writable and NULL.
    unsafe {
        if work == Work::Flag.name() {
            // Camel's store-changes timer then calls
            // `camel_folder_synchronize_sync` on the folder.
            let both = CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_FLAGGED;
            camel_folder_set_message_flags(inbox, c_uid.as_ptr(), both, both);
            synchronize(inbox);
        } else if work == Work::Delete.name() {
            // Evolution deletes the old version of a draft this way, with no
            // freeze of the folder (`e_mail_session_handle_draft_headers_sync`).
            let both = CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_DELETED;
            camel_folder_set_message_flags(inbox, c_uid.as_ptr(), both, both);
            synchronize(inbox);
        } else {
            let moves = work != Work::Copy.name();
            // The calls of `mail_transfer_messages` in Evolution.
            camel_folder_freeze(inbox);
            camel_folder_freeze(archive);
            let uids = StringArray::of(&[uid.as_str()]);
            camel_folder_transfer_messages_to_sync(
                inbox,
                uids.as_ptr(),
                archive,
                gboolean::from(moves),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            );
            assert!(error.is_null(), "the offline move failed");
            if moves {
                camel_folder_set_message_flags(
                    inbox,
                    c_uid.as_ptr(),
                    CAMEL_MESSAGE_SEEN,
                    CAMEL_MESSAGE_SEEN,
                );
            }
            camel_folder_thaw(inbox);
            camel_folder_thaw(archive);
            synchronize(archive);
        }
    }

    std::fs::write(marker(Path::new(&directory)), b"").expect("the marker file");
    // The user now sees the change. Wait for the kill.
    std::thread::sleep(Duration::from_secs(120));
    panic!("the parent did not kill the child");
}

#[test]
fn an_offline_flag_change_killed_before_a_quit_reaches_the_server_after_a_restart() {
    let run = Run::killed_after(Work::Flag);
    let (keywords, _) = on_server(&run.server, &run.uid);
    assert!(
        keywords.contains_key("$seen") && keywords.contains_key("$flagged"),
        "the offline flag change is lost: the server has {keywords:?}"
    );
}

#[test]
fn an_offline_move_killed_before_a_quit_reaches_the_server_after_a_restart() {
    let run = Run::killed_after(Work::Move);
    let (_, mailboxes) = on_server(&run.server, &run.uid);
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&run.archive],
        "the offline move is lost"
    );
}

#[test]
fn an_offline_move_of_a_read_message_killed_before_a_quit_reaches_the_server() {
    let run = Run::killed_after(Work::MoveRead);
    let (_, mailboxes) = on_server(&run.server, &run.uid);
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&run.archive],
        "the offline move is lost"
    );
}

#[test]
fn an_offline_copy_killed_before_a_quit_reaches_the_server() {
    let run = Run::killed_after(Work::Copy);
    let (_, mailboxes) = on_server(&run.server, &run.uid);
    assert!(
        mailboxes.contains_key(&run.archive) && mailboxes.len() == 2,
        "the offline copy is lost: {mailboxes:?}"
    );
}

#[test]
fn an_offline_delete_killed_before_a_quit_reaches_the_server() {
    let run = Run::killed_after(Work::Delete);
    let (_, mailboxes) = on_server(&run.server, &run.uid);
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&run.trash],
        "the offline delete is lost"
    );
}

/// One child killed after its offline work, and one restart that goes online.
struct Run {
    server: MockServer,
    archive: Id,
    trash: Id,
    uid: Id,
}

impl Run {
    fn killed_after(work: Work) -> Self {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (inbox, archive, trash, uid) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
            let archive = account.seed_mailbox("Archive", Some(role::ARCHIVE));
            let trash = account.seed_mailbox("Trash", Some(role::TRASH));
            let seed = EmailSeed::new(
                inbox.clone(),
                ("Bob", "bob@example.com"),
                "Offline",
                "Body.",
                "2026-01-15T09:30:00Z",
            );
            // With no unsaved flag beside it, only the move itself waits.
            let read = matches!(work, Work::MoveRead | Work::Copy | Work::Delete);
            let uid = account.seed_email(if read { seed.keyword("$seen") } else { seed });
            (inbox, archive, trash, uid)
        };

        let scratch = std::env::temp_dir().join(format!(
            "jmap-sigkill-offline-{}-{}",
            std::process::id(),
            work.name()
        ));
        let _ = std::fs::remove_dir_all(&scratch);

        // Online first, so the summaries hold the message.
        {
            let account = Account::open_at(scratch.clone()).keep_directory();
            connect(&account, &server);
            list_folders(&account);
            let inbox = open(&account, "Inbox");
            let archive = open(&account, "Archive");
            refresh(inbox);
            refresh(archive);
            // SAFETY: the references `open` gave. A last unref saves the summary.
            unsafe {
                g_object_unref(inbox.cast());
                g_object_unref(archive.cast());
            }
        }

        let mut child = Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "child_works_offline_until_killed",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(DIRECTORY, &scratch)
            .env(WORK, work.name())
            .env(UID, uid.as_str())
            .env(ORIGIN, server.origin())
            .env(ACCOUNT, account_id.as_str())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the child starts");
        let start = Instant::now();
        while !marker(&scratch).exists() {
            if let Some(status) = child.try_wait().expect("the child status") {
                panic!("the child stopped before the offline work was done: {status}");
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "the child did no offline work"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // `Child::kill` sends SIGKILL on Unix.
        child.kill().expect("SIGKILL to the child");
        child.wait().expect("the killed child");
        let (keywords, mailboxes) = on_server(&server, &uid);
        assert!(
            !keywords.contains_key("$flagged") && mailboxes.keys().eq([&inbox]),
            "the child sent its work, so it was not offline"
        );

        // The next start, online. Work Online sends the queued work of each folder.
        let account = Account::open_at(scratch);
        connect(&account, &server);
        let inbox = open(&account, "Inbox");
        let archive_folder = open(&account, "Archive");
        // SAFETY: two live folders of this process.
        unsafe {
            synchronize(inbox);
            synchronize(archive_folder);
            g_object_unref(inbox.cast());
            g_object_unref(archive_folder.cast());
        }
        Self {
            server,
            archive,
            trash,
            uid,
        }
    }
}

/// The keywords and mailboxes of one message on the server.
fn on_server(server: &MockServer, id: &Id) -> (BTreeMap<String, bool>, BTreeMap<Id, bool>) {
    let account_id = server.account_id();
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    let email = account
        .emails
        .get(id)
        .expect("the message is on the server");
    (
        email.keywords.clone().unwrap_or_default(),
        email.mailbox_ids.clone().unwrap_or_default(),
    )
}

/// The file the child writes when its offline work is done.
fn marker(directory: &Path) -> PathBuf {
    directory.join("offline-work-done")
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
    assert_ne!(ok, GFALSE, "the folder would not refresh");
}

/// # Safety
///
/// `folder` must be a live folder of this provider.
unsafe fn synchronize(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the contract above, and a writable, NULL out-parameter.
    unsafe {
        camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error);
        g_clear_error(&mut error);
    }
}
