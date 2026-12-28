// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server pushes each append back to the client that made it. The refresh
//! for such a push holds the folder, so the next append waits for it. A run of
//! appends must share a few refreshes, and no message may get lost.

mod common;

use std::ffi::CStr;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use common::{Account, calls_of, connect_and_wait_for_push, sync_against, wait_for_calls};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CamelFolder, camel_data_wrapper_construct_from_data_sync,
    camel_folder_append_message_sync, camel_folder_refresh_info_sync, camel_mime_message_new,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE};
use gobject_sys::g_object_unref;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

const APPENDS: usize = 20;

/// Appends message `number` and gives the uid that the server chose.
fn append(folder: *mut CamelFolder, number: usize) -> String {
    let source = format!(
        "From: Bob <bob@example.com>\r\nSubject: Import {number}\r\n\
         Message-ID: <import-{number}@example.com>\r\n\
         Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\r\nHello.\r\n"
    );
    let mut error: *mut GError = ptr::null_mut();
    let mut uid = ptr::null_mut();
    // SAFETY: a live folder, a message that this function owns, a buffer that
    // is alive across the call, and writable out-parameters that are NULL.
    unsafe {
        let message = camel_mime_message_new();
        let parsed = camel_data_wrapper_construct_from_data_sync(
            message.cast(),
            source.as_ptr().cast(),
            source.len() as _,
            ptr::null_mut(),
            &mut error,
        );
        assert!(parsed != GFALSE && error.is_null(), "message {number}");
        let appended = camel_folder_append_message_sync(
            folder,
            message,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        );
        assert!(appended != GFALSE && error.is_null(), "append {number}");
        g_object_unref(message.cast());
        let text = CStr::from_ptr(uid).to_str().expect("a uid").to_owned();
        glib_sys::g_free(uid.cast());
        text
    }
}

/// Opens and lists a folder.
fn open(account: &Account, path: &CStr) -> *mut CamelFolder {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a path alive across the call, and an out-parameter
    // that is writable and NULL.
    unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!folder.is_null() && error.is_null(), "no {path:?}");
        let refreshed = camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error);
        assert!(refreshed != GFALSE && error.is_null(), "no first listing");
        folder
    }
}

fn uids(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder; the array is freed after the copy.
    unsafe {
        let array = folder_dup_uids(folder);
        let found = (0..(*array).len as usize)
            .map(|index| CStr::from_ptr((*(*array).pdata.add(index)).cast()))
            .map(|uid| uid.to_str().expect("a uid").to_owned())
            .collect();
        folder_free_uids(folder, array);
        found
    }
}

fn deliver(server: &MockServer, inbox: &Id) -> String {
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&server.account_id()).unwrap();
    account
        .deliver_email(EmailSeed::new(
            inbox.clone(),
            ("Carol", "carol@example.com"),
            "From another client",
            "Hello.",
            "2026-01-15T09:30:00Z",
        ))
        .as_str()
        .to_owned()
}

#[test]
fn a_run_of_appends_shares_its_refreshes_and_loses_no_message() {
    let server = MockServer::builder().start();
    let inbox_id = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX))
    };
    let account = Account::open();
    connect_and_wait_for_push(&account, &server, sync_against(&server));
    let inbox = open(&account, c"Inbox");

    let before = calls_of(&server, "Email/changes");
    let start = Instant::now();
    let mut wanted = Vec::new();
    for number in 0..APPENDS {
        wanted.push(append(inbox, number));
        if number == APPENDS / 2 {
            wanted.push(deliver(&server, &inbox_id));
        }
        // An import reads its next message here, and the push arrives.
        thread::sleep(Duration::from_millis(20));
    }
    let seconds = start.elapsed().as_secs() as usize;
    let refreshes = calls_of(&server, "Email/changes") - before;
    assert!(
        refreshes <= 1 + seconds,
        "{refreshes} refreshes during {APPENDS} appends in {seconds} s"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let shown = uids(inbox);
        if wanted.iter().all(|uid| shown.contains(uid)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pushes must show each message; {} of {} came",
            shown.len(),
            wanted.len()
        );
        thread::sleep(Duration::from_millis(20));
    }

    // SAFETY: the reference that this test took above.
    unsafe { g_object_unref(inbox.cast()) };
}

/// An upload can take longer than the quiet time between two appends. The push
/// is for the folder list only, because the append holds its folder: a pass
/// for messages could wait for that, not for the end of the append.
#[test]
fn a_push_during_a_slow_append_waits_for_its_end() {
    let server = MockServer::builder().start();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
    }
    let account = Account::open();
    connect_and_wait_for_push(&account, &server, sync_against(&server));
    let inbox = open(&account, c"Inbox");
    let other_client = sync_against(&server);

    let before = calls_of(&server, "Mailbox/changes");
    let hold = server.hold_next_method("Email/import");
    let folder = inbox as usize;
    thread::scope(|scope| {
        let appending = scope.spawn(move || append(folder as *mut CamelFolder, 0));
        hold.wait_until_held(Duration::from_secs(10));
        other_client
            .create_folder(None, "Receipts")
            .expect("the mailbox is new");
        thread::sleep(Duration::from_millis(500));
        let during = calls_of(&server, "Mailbox/changes") - before;
        hold.release();
        appending.join().expect("the append ends");
        assert_eq!(during, 0, "a pass started during the append");
    });
    wait_for_calls(&server, "Mailbox/changes", before + 1);

    // SAFETY: the reference that `open` took.
    unsafe { g_object_unref(inbox.cast()) };
}
