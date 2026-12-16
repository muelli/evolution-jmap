// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A click that lands while the keyword write of the same row is in flight.
//!
//! `synchronize_sync` reads the row's keywords, sends the difference, and
//! takes the row off the work list when the server answers. It does not lock
//! the row during the request. The user can change the row again in that
//! time. That second change must stay on the work list.

use std::ffi::CString;
use std::ptr;
use std::sync::Arc;
use std::thread;

use eds_sys::{
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    camel_folder_get_folder_summary, camel_folder_refresh_info_sync, camel_folder_summary_get,
    camel_folder_synchronize_sync, camel_message_info_get_flags,
    camel_message_info_get_folder_flagged, camel_message_info_set_flags,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, g_clear_error};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

mod common;
use common::Account;
use common::race::{DelayedDeliveryTransport, Gate};

/// A raw folder pointer, sent to the walking thread.
///
/// The folder is a real `CamelFolder` GObject. The test keeps its reference
/// until after it joins that thread.
#[derive(Clone, Copy)]
struct FolderPtr(*mut CamelFolder);
// SAFETY: the folder outlives every use of this wrapper, and every use goes
// through Camel's thread-safe vfunc dispatch.
unsafe impl Send for FolderPtr {}

/// Runs `camel_folder_synchronize_sync` and returns whether it succeeded.
fn synchronize(folder: *mut CamelFolder) -> bool {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        let ok = camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error);
        g_clear_error(&mut error);
        ok != GFALSE
    }
}

/// Runs `camel_folder_refresh_info_sync` and fails the test if it fails.
fn refresh(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error),
            GFALSE,
            "the inbox would not refresh"
        );
    }
}

/// Calls `f` with the summary row of `uid`, then releases the row.
fn with_row<T>(
    folder: *mut CamelFolder,
    uid: &Id,
    f: impl FnOnce(*mut eds_sys::CamelMessageInfo) -> T,
) -> T {
    let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder that has a summary, and a NUL-terminated uid
    // alive across the call. The row reference is released after `f`.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        assert!(!summary.is_null(), "the folder has no summary");
        let info = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the inbox has no row for the message");
        let result = f(info);
        g_object_unref(info.cast());
        result
    }
}

/// The user flags the message while the write of an earlier read mark is in
/// flight. The flag must still reach the server.
///
/// The walk cleared the row's mark when the server answered the first write,
/// whatever the row held by then. The flag then had no mark, and the next
/// listing replaced it with the server's keywords.
#[test]
fn a_click_during_the_write_stays_on_the_work_list() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let uid = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ))
    };

    let account = Account::open();
    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "Email/set",
        ))
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    account.connect(MailSync::new(gated, account_id.clone()));

    let path = CString::new("Inbox").expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path alive across the
    // call, and an out-parameter that is writable and currently NULL.
    let inbox = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(
        !inbox.is_null() && error.is_null(),
        "the inbox would not open"
    );
    refresh(inbox);

    // The first click: mark the message read.
    // SAFETY: a live row that `with_row` holds a reference to.
    with_row(inbox, &uid, |info| unsafe {
        camel_message_info_set_flags(info, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    });

    let walked = FolderPtr(inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        synchronize(walked.0)
    });

    // The second click lands while the server answer of the first is held.
    gate.wait_for_start();
    // SAFETY: as above.
    with_row(inbox, &uid, |info| unsafe {
        camel_message_info_set_flags(info, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FLAGGED);
    });
    gate.release();
    assert!(
        walk.join().expect("the walking thread panicked"),
        "the walk failed"
    );

    // SAFETY: as above.
    let still_queued = with_row(inbox, &uid, |info| unsafe {
        camel_message_info_get_folder_flagged(info) != GFALSE
    });

    // A listing now, and then the next walk.
    refresh(inbox);
    // SAFETY: as above.
    let flagged_after_listing = with_row(inbox, &uid, |info| unsafe {
        camel_message_info_get_flags(info) & CAMEL_MESSAGE_FLAGGED != 0
    });
    assert!(synchronize(inbox), "the second walk failed");

    let on_server = {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        account
            .emails
            .get(&uid)
            .expect("the seeded message")
            .keywords
            .clone()
            .unwrap_or_default()
    };
    // SAFETY: the one reference `camel_store_get_folder_sync` gave back.
    unsafe { g_object_unref(inbox.cast()) };

    assert!(still_queued, "the second click left the work list unsent");
    assert!(
        flagged_after_listing,
        "the listing removed the flag the user set"
    );
    assert_eq!(
        on_server.get("$flagged"),
        Some(&true),
        "the flag did not reach the server: {on_server:?}"
    );
    assert_eq!(on_server.get("$seen"), Some(&true), "{on_server:?}");
}
