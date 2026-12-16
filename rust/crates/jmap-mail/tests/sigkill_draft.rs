// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An offline draft save that a `SIGKILL` stops before Evolution quits.
//!
//! Offline, Save Draft appends the message to Drafts, and the append waits on
//! a local row until Work Online. Evolution does not save the summary after
//! the append: only Camel's store-changes timer does, some seconds later. A
//! crash in that time must not lose the draft. The child process is this test
//! binary again ([`child_saves_a_draft_offline_until_killed`]).

mod common;

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::time::{Duration, Instant};

use common::Account;
use eds_sys::{
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelDataWrapper, CamelFolder,
    CamelOfflineStore, camel_data_wrapper_construct_from_data_sync,
    camel_folder_append_message_sync, camel_folder_info_free, camel_folder_refresh_info_sync,
    camel_folder_synchronize_sync, camel_mime_message_new, camel_offline_store_set_online_sync,
    camel_store_get_folder_info_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, g_free, gchar, gssize};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::mail::role;

const DIRECTORY: &str = "JMAP_SIGKILL_DRAFT_DIRECTORY";
const ORIGIN: &str = "JMAP_SIGKILL_DRAFT_ORIGIN";
const ACCOUNT: &str = "JMAP_SIGKILL_DRAFT_ACCOUNT";

const SUBJECT: &str = "Draft written offline";
const DRAFT: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Subject: Draft written offline\r\n\
Date: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
Message-ID: <offline-draft@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Not sent yet.\r\n";

/// The child half. It does nothing in a normal test run, because the parent
/// alone sets the variables.
#[test]
fn child_saves_a_draft_offline_until_killed() {
    let (Ok(directory), Ok(origin), Ok(account_id)) = (
        std::env::var(DIRECTORY),
        std::env::var(ORIGIN),
        std::env::var(ACCOUNT),
    ) else {
        return;
    };
    // The user starts Evolution online, then selects Work Offline.
    let account = Account::open_at(PathBuf::from(&directory)).keep_directory();
    let client = Client::connect(&origin, Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, Id::from(account_id)));
    let drafts = open(&account, "Drafts");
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

    // Save Draft: `e_mail_folder_append_message_sync` in Evolution.
    let mut uid: *mut gchar = ptr::null_mut();
    // SAFETY: a fresh message, a live buffer of the length given, a live
    // folder of ours, and out-parameters that are writable and NULL.
    unsafe {
        let message = camel_mime_message_new();
        let parsed = camel_data_wrapper_construct_from_data_sync(
            message.cast::<CamelDataWrapper>(),
            DRAFT.as_ptr().cast(),
            DRAFT.len() as gssize,
            ptr::null_mut(),
            &mut error,
        );
        assert_ne!(parsed, GFALSE, "the draft would not parse");
        let saved = camel_folder_append_message_sync(
            drafts,
            message,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        );
        assert!(
            saved == GTRUE && error.is_null(),
            "the offline draft save failed"
        );
        g_free(uid.cast());
        g_object_unref(message.cast());
    }

    std::fs::write(marker(Path::new(&directory)), b"").expect("the marker file");
    // The composer is closed, and the user sees the draft. Wait for the kill.
    std::thread::sleep(Duration::from_secs(120));
    panic!("the parent did not kill the child");
}

#[test]
fn an_offline_draft_killed_before_a_quit_reaches_the_server_after_a_restart() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let drafts = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Drafts", Some(role::DRAFTS))
    };

    let scratch = std::env::temp_dir().join(format!("jmap-sigkill-draft-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    // Online first, so the folder list and the Drafts summary exist.
    {
        let account = Account::open_at(scratch.clone()).keep_directory();
        connect(&account, &server);
        list_folders(&account);
        let folder = open(&account, "Drafts");
        refresh(folder);
        // SAFETY: the reference `open` gave. A last unref saves the summary.
        unsafe { g_object_unref(folder.cast()) };
    }

    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "child_saves_a_draft_offline_until_killed",
            "--test-threads=1",
            "--nocapture",
        ])
        .env(DIRECTORY, &scratch)
        .env(ORIGIN, server.origin())
        .env(ACCOUNT, account_id.as_str())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the child starts");
    let start = Instant::now();
    while !marker(&scratch).exists() {
        if let Some(status) = child.try_wait().expect("the child status") {
            panic!("the child stopped before the draft was saved: {status}");
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the child saved no draft"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // `Child::kill` sends SIGKILL on Unix.
    child.kill().expect("SIGKILL to the child");
    child.wait().expect("the killed child");
    assert!(
        subjects_in(&server, &drafts).is_empty(),
        "the child sent the draft, so it was not offline"
    );

    // The next start, online. Work Online sends the queued work of the folder.
    let account = Account::open_at(scratch);
    connect(&account, &server);
    let folder = open(&account, "Drafts");
    // SAFETY: a live folder of this process, and a writable, NULL out-parameter.
    unsafe {
        let mut error: *mut GError = ptr::null_mut();
        camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error);
        g_clear_error(&mut error);
        g_object_unref(folder.cast());
    }
    assert_eq!(
        subjects_in(&server, &drafts),
        vec![SUBJECT.to_owned()],
        "the offline draft is lost"
    );
}

/// The subjects of the messages in one mailbox on the server.
fn subjects_in(server: &MockServer, mailbox: &Id) -> Vec<String> {
    let account_id = server.account_id();
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    account
        .emails
        .iter()
        .filter(|(_, email)| {
            email
                .mailbox_ids
                .as_ref()
                .is_some_and(|ids| ids.contains_key(mailbox))
        })
        .map(|(_, email)| email.subject.clone().unwrap_or_default())
        .collect()
}

/// The file the child writes when its draft is saved.
fn marker(directory: &Path) -> PathBuf {
    directory.join("draft-saved")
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
