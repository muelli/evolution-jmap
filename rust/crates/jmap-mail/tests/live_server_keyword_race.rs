// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A refresh of a folder with a local change that is not on the server yet,
//! while another client changed the same message.
//!
//! The refresh sends the queued change first, and then reads the delta. Thus
//! both changes must be on the row and on the server.
//! `jmap-mail/tests/message_info.rs` tests the replay of a change that could
//! not go to the server.
//!
//! ## Running it
//!
//! This test needs the same environment as the other live-server tests. See
//! `docs/manual-test-live-server.md`.
//!
//! ```console
//! $ cargo test -p jmap-mail --features testing -- --ignored
//! ```
//!
//! The test skips, and does not fail, when `JMAP_LIVE_SERVER_WRITE_USER` or
//! `_PASSWORD` is unset.

mod common;

use std::ffi::CString;
use std::ptr;

use common::Account;
use eds_sys::{
    CAMEL_MESSAGE_FLAGGED, camel_folder_get_folder_summary, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_message_info_get_flags, camel_message_info_get_folder_flagged,
    camel_message_info_get_user_flag, camel_message_info_set_flags,
};
use glib_sys::{GError, GFALSE};
use gobject_sys::g_object_unref;
use jmap_mail::folder::new_folder;
use jmap_mail_sync::{KeywordChange, Keywords, MailSync};
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::{connect_for_write, unique_suffix};

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_refresh_sends_the_queued_change_and_keeps_the_change_of_another_client() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");

    let sync = MailSync::new(client, account_id.clone());
    let account = Account::open();
    account.connect(sync);

    let suffix = unique_suffix();
    let folder_name = format!("agent-keywordrace-{suffix}");
    let created = account
        .jmap()
        .create_folder(None, &folder_name)
        .expect("create_folder failed against the real server");

    let subject = format!("agent-keywordrace-{suffix}");
    let message = format!(
        "From: agent-keywordrace@example.invalid\r\n\
         To: agent-keywordrace@example.invalid\r\n\
         Subject: {subject}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         Body.\r\n"
    )
    .into_bytes();

    let uid = account
        .jmap()
        .import_message(&created.id, None, message, &Keywords::default(), None)
        .expect("import_message failed against the real server");

    // SAFETY: `account.store` is a live `CamelStore`.
    // `created` is a `FolderInfo` from a real discovery over that same
    // store's connection.
    let folder = unsafe { new_folder(account.store, &created) };
    assert!(!folder.is_null(), "the folder would not construct");

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder, never refreshed before, and a writable,
    // currently-NULL out-parameter.
    //
    // This call takes the full-listing branch, already proven live
    // elsewhere. It only builds the row that the second refresh meets.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error),
            GFALSE,
            "the first refresh failed against the real server"
        );
    }

    let uid_c = CString::new(uid.as_str()).expect("a uid with no NUL");

    // SAFETY: the refresh above built a row for the message.
    // Nothing else touches it yet.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, uid_c.as_ptr());
        assert!(
            !info.is_null(),
            "the first refresh left no row for the message"
        );

        assert_eq!(
            camel_message_info_get_folder_flagged(info),
            GFALSE,
            "a row a listing built should not start out queued for the server"
        );

        // The user flags the message locally.
        // Camel's own setter marks the row queued: the same call that
        // `jmap-mail/tests/message_info.rs`'s mock tests make, now on a row
        // that the real server built.
        camel_message_info_set_flags(info, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FLAGGED);
        assert_ne!(
            camel_message_info_get_folder_flagged(info),
            GFALSE,
            "Camel did not queue the row the user flagged"
        );
        g_object_unref(info.cast());
    }

    // From an independent connection, another client changes the same
    // message's keywords on the real server.
    // This test's own local change never mentioned that label.
    //
    // The label is already lowercase: RFC 8621 Section 4.1.1 specifies
    // keywords as lowercase, and a server may fold a mixed-case label to
    // lowercase on the wire (confirmed on the Cyrus oracle container). A
    // label that is already lowercase round-trips unchanged on any
    // compliant server.
    let mover_client = connect_for_write().expect("the write-test account is still there");
    let mover_sync = MailSync::new(mover_client, account_id.clone());
    let labelled = Keywords::from_iter([String::from("urgent")]);
    let change = KeywordChange::between(&Keywords::default(), &labelled);
    mover_sync
        .set_keywords(&uid, &change)
        .expect("the other client's keyword change failed against the real server");

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the folder's summary holds the first refresh's state, so this
    // call takes the delta branch (a real `Email/changes` request).
    //
    // The row it meets for this uid is the one just flagged and queued
    // above.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error),
            GFALSE,
            "the second refresh failed against the real server"
        );
    }
    assert!(error.is_null(), "a refresh that worked set an error");

    // SAFETY: as above.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, uid_c.as_ptr());
        assert!(!info.is_null(), "the delta removed the row this test needs");

        assert_ne!(
            camel_message_info_get_flags(info) & CAMEL_MESSAGE_FLAGGED,
            0,
            "the real delta overwrote the user's unsaved flag"
        );
        assert_ne!(
            camel_message_info_get_user_flag(info, c"urgent".as_ptr()),
            GFALSE,
            "the label the other client added over the real server never arrived"
        );
        assert_eq!(
            camel_message_info_get_folder_flagged(info),
            GFALSE,
            "the refresh sent the local change, but left the row queued"
        );
        g_object_unref(info.cast());
    }

    let keywords = connect_for_write()
        .expect("the write-test account is still there")
        .email_get(&account_id, std::slice::from_ref(&uid), Some(&["keywords"]))
        .expect("Email/get failed against the real server")
        .pop()
        .and_then(|email| email.keywords)
        .expect("the server has no keywords for the message");
    for keyword in ["$flagged", "urgent"] {
        assert!(
            keywords.contains_key(keyword),
            "{keyword} is not on the server: {keywords:?}"
        );
    }

    account
        .jmap()
        .expunge_message(&uid, &created.id, None)
        .expect("expunge_message failed against the real server");
    account
        .jmap()
        .delete_folder(&created.id, None)
        .expect("delete_folder failed against the real server");

    // SAFETY: the one reference `new_folder` returned.
    unsafe { g_object_unref(folder.cast()) };
}
