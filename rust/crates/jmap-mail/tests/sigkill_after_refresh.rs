// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A `SIGKILL` after a refresh, before Camel saves the summary on its own.
//!
//! A refresh that changes rows removes the state from the disk first (see
//! `refresh.rs`). If the state of the finished refresh stays in memory only,
//! a crash at any later time makes the next start list the mailbox in full.
//! On a large mailbox that is a long resync. The child is this test binary
//! again ([`child_refreshes_until_killed`]).

mod common;

use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::time::{Duration, Instant};

use common::Account;
use eds_sys::{
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    camel_folder_get_folder_summary, camel_folder_info_free, camel_folder_refresh_info_sync,
    camel_folder_summary_save, camel_store_get_folder_info_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mail::summary::summary_state;
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

const DIRECTORY: &str = "JMAP_SIGKILL_AFTER_REFRESH_DIRECTORY";
const ORIGIN: &str = "JMAP_SIGKILL_AFTER_REFRESH_ORIGIN";
const ACCOUNT: &str = "JMAP_SIGKILL_AFTER_REFRESH_ACCOUNT";

/// The child half. It does nothing in a normal test run, because the parent
/// alone sets the variables.
#[test]
fn child_refreshes_until_killed() {
    let (Ok(directory), Ok(origin), Ok(account_id)) = (
        std::env::var(DIRECTORY),
        std::env::var(ORIGIN),
        std::env::var(ACCOUNT),
    ) else {
        return;
    };
    let account = Account::open_at(PathBuf::from(&directory)).keep_directory();
    let client = Client::connect(&origin, Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, Id::from(account_id)));
    list_folders(&account);
    let inbox = open(&account, "Inbox");
    refresh(inbox);
    // SAFETY: a live folder of this process.
    let state = unsafe { summary_state(camel_folder_get_folder_summary(inbox)) }
        .expect("the refresh recorded a state");
    // Write under another name, then rename. The parent waits for the marker
    // name, so it never reads a file that is created but not yet written.
    let done = marker(Path::new(&directory));
    let partial = done.with_extension("partial");
    std::fs::write(&partial, state.as_str()).expect("the marker file");
    std::fs::rename(&partial, &done).expect("the marker file");
    // The user reads mail for a while. Wait for the kill.
    std::thread::sleep(Duration::from_secs(120));
    panic!("the parent did not kill the child");
}

#[test]
fn a_kill_after_a_first_listing_keeps_the_state_of_the_listing_on_disk() {
    kill_after_refresh(false);
}

#[test]
fn a_kill_after_a_refresh_keeps_the_state_of_the_refresh_on_disk() {
    kill_after_refresh(true);
}

/// Kills a child after its refresh, then reads the state that the disk holds.
/// With `quit_before`, a first session lists and quits, so the child gets a delta.
fn kill_after_refresh(quit_before: bool) {
    let server = MockServer::builder().start();
    // The first connect of a push stream refreshes the open folders. A late
    // one in the last session lists "Third" before the test reads the state.
    let _no_push = server.hold_event_source();
    let account_id = server.account_id();
    let inbox = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(seed(&inbox, "First"));
        inbox
    };
    let scratch = std::env::temp_dir().join(format!(
        "jmap-sigkill-after-refresh-{}-{quit_before}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&scratch);

    // A first session that ends with a quit, so the disk has a state.
    if quit_before {
        let account = Account::open_at(scratch.clone()).keep_directory();
        connect(&account, &server);
        list_folders(&account);
        let folder = open(&account, "Inbox");
        refresh(folder);
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the reference `open` gave, saved first as Evolution does at a quit.
        unsafe {
            camel_folder_summary_save(camel_folder_get_folder_summary(folder), &mut error);
            assert!(error.is_null(), "the summary would not save");
            g_object_unref(folder.cast());
        }
    }
    // New mail, so the refresh of the child is a delta that changes rows.
    if quit_before {
        deliver(&server, &inbox, "Second");
    }

    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "child_refreshes_until_killed",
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
            panic!("the child stopped before its refresh was done: {status}");
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the child did not refresh"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // `Child::kill` sends SIGKILL on Unix.
    child.kill().expect("SIGKILL to the child");
    child.wait().expect("the killed child");
    let refreshed = std::fs::read_to_string(marker(&scratch)).expect("the marker file");

    // More mail. An open lists the mailbox only if the disk has no state, and
    // a listing then gives a newer state than the one of the child.
    deliver(&server, &inbox, "Third");
    let account = Account::open_at(scratch);
    connect(&account, &server);
    let folder = open(&account, "Inbox");
    // SAFETY: a live folder of this process.
    let on_disk = unsafe { summary_state(camel_folder_get_folder_summary(folder)) };
    // SAFETY: the reference `open` gave.
    unsafe { g_object_unref(folder.cast()) };
    assert_eq!(
        on_disk.as_ref().map(|state| state.as_str()),
        Some(refreshed.as_str()),
        "the disk has no state of the last refresh, so the next start lists in full"
    );
}

/// New mail on the server. Unlike a seed, a delivery moves the `Email` state on.
fn deliver(server: &MockServer, inbox: &Id, subject: &str) {
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&server.account_id()).unwrap();
    account.deliver_email(seed(inbox, subject));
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

/// The file the child writes when its refresh is done.
fn marker(directory: &Path) -> PathBuf {
    directory.join("refresh-done")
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
