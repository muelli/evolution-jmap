// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An undelete that lands while an expunge walk is in flight.
//!
//! The walk reads the deleted rows once, then sends one request for each row.
//! The user can undelete a row during an earlier request. That row must stay.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::ptr;
use std::sync::Arc;
use std::thread;

use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_STORE_FOLDER_NONE, CamelFolder, camel_folder_expunge_sync,
    camel_folder_get_folder_summary, camel_folder_refresh_info_sync, camel_folder_summary_get,
    camel_message_info_set_flags, camel_store_get_folder_sync,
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

/// Sets or clears the deleted mark of the row of `uid`.
fn set_deleted(folder: *mut CamelFolder, uid: &Id, deleted: bool) {
    let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
    let value = if deleted { CAMEL_MESSAGE_DELETED } else { 0 };
    // SAFETY: a live folder that has a summary, and a NUL-terminated uid
    // alive across the call. The row reference is released after the change.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        assert!(!summary.is_null(), "the folder has no summary");
        let info = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the inbox has no row for the message");
        camel_message_info_set_flags(info, CAMEL_MESSAGE_DELETED, value);
        g_object_unref(info.cast());
    }
}

/// The user undeletes two messages while the walk destroys the first of them.
/// The message whose request did not start yet must stay on the server.
///
/// The walk sent a destroy for each row it read as deleted at the start,
/// whatever the row held by then. On an account with no trash, the undeleted
/// message was lost.
#[test]
fn an_undelete_during_the_expunge_walk_keeps_the_message() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let uids: Vec<Id> = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        [
            ("Lunch?", "2026-01-15T09:30:00Z"),
            ("Dinner?", "2026-01-15T10:30:00Z"),
        ]
        .into_iter()
        .map(|(subject, received_at)| {
            account.seed_email(EmailSeed::new(
                inbox.clone(),
                ("Bob", "bob@example.com"),
                subject,
                "Soon.",
                received_at,
            ))
        })
        .collect()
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
    // SAFETY: as above.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
            GFALSE,
            "the inbox would not refresh"
        );
    }
    for uid in &uids {
        set_deleted(inbox, uid, true);
    }

    let walked = FolderPtr(inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is
        // writable and currently NULL.
        unsafe {
            let ok = camel_folder_expunge_sync(walked.0, ptr::null_mut(), &mut error);
            g_clear_error(&mut error);
            ok != GFALSE
        }
    });

    // The first destroy is on the server, its answer is held. The user
    // undeletes both messages now; only the second one can still stay.
    gate.wait_for_start();
    for uid in &uids {
        set_deleted(inbox, uid, false);
    }
    gate.release();
    assert!(
        walk.join().expect("the walking thread panicked"),
        "the walk failed"
    );

    let on_server: BTreeSet<Id> = {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        uids.iter()
            .filter(|uid| account.emails.get(uid).is_some())
            .cloned()
            .collect()
    };
    // SAFETY: the one reference `camel_store_get_folder_sync` gave back.
    unsafe { g_object_unref(inbox.cast()) };

    assert_eq!(
        on_server.len(),
        1,
        "the walk destroyed a message the user undeleted during it: {on_server:?}"
    );
}
