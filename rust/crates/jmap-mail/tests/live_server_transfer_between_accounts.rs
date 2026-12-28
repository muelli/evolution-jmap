// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `transfer_messages_to_sync` between a shared account and the own account,
//! against a real JMAP server.
//!
//! `tests/transfer_between_accounts.rs` has the same transfers on the mock.
//! This test shows which path a real server takes in each direction.
//!
//! ## Running it
//!
//! Same environment as the other live-server tests, with the second account
//! (`JMAP_LIVE_SERVER_RECIPIENT_USER`/`_PASSWORD`). See
//! `docs/manual-test-live-server.md`:
//!
//! ```console
//! $ cargo test -p jmap-mail --test live_server_transfer_between_accounts -- --ignored --nocapture
//! ```
//!
//! Skipped, not failed, when one of the two accounts is not set.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;

use common::Account;
use common::array::StringArray;
use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CamelFolder, camel_folder_refresh_info_sync,
    camel_folder_transfer_messages_to_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GPtrArray, g_error_free, gboolean};
use gobject_sys::g_object_unref;
use jmap_mail_sync::{Filing, MailSync, OtherAccount};
use jmap_proto::Id;
use jmap_proto::mail::{EmailImport, Mailbox};
use jmap_proto::session::{CAPABILITY_MAIL, CAPABILITY_PRINCIPALS};
use jmap_test_support::{connect_owner, connect_recipient, unique_suffix};
use jmap_tracing_capture::{Captured, capture, has};
use tracing::Level;

/// Opens the folder of `mailbox` in the account `owner`, the way Camel does.
fn open(account: &Account, mailbox: &Id, owner: Option<&Id>) -> *mut CamelFolder {
    let path = account
        .jmap()
        .folder_path(mailbox, owner)
        .expect("the folder tree does not have the mailbox");
    let path = CString::new(path).expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path alive across the
    // call, and an out-parameter that is writable and currently NULL.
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
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    assert_ne!(ok, GFALSE, "the folder would not refresh");
}

/// One transfer through the wrapper of Camel. Gives the error text of a
/// failed transfer.
fn transfer(
    source: *mut CamelFolder,
    destination: *mut CamelFolder,
    uid: &Id,
    delete_originals: bool,
) -> Result<(), String> {
    let list = StringArray::of(&[uid]);
    let mut uids: *mut GPtrArray = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of one store, an array of one NUL-terminated
    // uid alive across the call, and two out-parameters that are writable
    // and currently NULL. The test leaks the small array of the answer.
    let ok = unsafe {
        camel_folder_transfer_messages_to_sync(
            source,
            list.as_ptr(),
            destination,
            gboolean::from(delete_originals),
            &mut uids,
            ptr::null_mut(),
            &mut error,
        )
    };
    if ok != GFALSE {
        return Ok(());
    }
    assert!(!error.is_null(), "a failed transfer set no error");
    // SAFETY: a live GError whose message is NUL-terminated; one allocation.
    unsafe {
        let text = CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned();
        g_error_free(error);
        Err(text)
    }
}

/// The path that the transfer in `log` used: `EmailCopy`, `BlobCopy` or
/// `DownloadUploadFallback`.
fn path(log: &Captured) -> &'static str {
    ["EmailCopy", "BlobCopy", "DownloadUploadFallback"]
        .into_iter()
        .find(|name| has(log, Level::DEBUG, "path", name))
        .unwrap_or("none")
}

/// A message of about 16 KiB.
fn message(user: &str, tag: &str) -> Vec<u8> {
    format!(
        "From: {user}\r\n\
         To: {user}\r\n\
         Subject: agent-xacct-{tag}\r\n\
         Date: Thu, 03 Dec 2026 12:00:00 +0000\r\n\
         Message-ID: <agent-xacct-{tag}@example.invalid>\r\n\
         \r\n\
         {}\r\n",
        "X".repeat(16 * 1024)
    )
    .into_bytes()
}

/// The ids and sizes of the messages in `mailbox` of the account of `sync`.
fn sizes(sync: &MailSync, mailbox: &Id) -> Vec<(Id, Option<u64>)> {
    let (_, messages) = sync.messages(mailbox).expect("listing the mailbox failed");
    let ids: Vec<Id> = messages.into_iter().map(|message| message.uid).collect();
    sync.client()
        .email_get(sync.account_id(), &ids, Some(&["id", "size"]))
        .expect("Email/get failed")
        .into_iter()
        .map(|email| (email.id.expect("an id"), email.size))
        .collect()
}

/// The owner shares a mailbox with the recipient. The store of the recipient
/// moves a message out of the shared mailbox into an own mailbox, and then
/// copies it back into the shared mailbox.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn transfer_messages_to_sync_moves_between_a_shared_and_the_own_account_on_the_real_server() {
    let (Some((owner, owner_user)), Some(recipient)) = (connect_owner(), connect_recipient())
    else {
        eprintln!("the write-test or the recipient account is not set; skipping");
        return;
    };
    let owner_account = owner
        .primary_account(CAPABILITY_MAIL)
        .expect("the owner needs the mail capability");
    let principals = recipient
        .primary_account(CAPABILITY_PRINCIPALS)
        .expect("the recipient needs the principals capability");
    let recipient_principal = recipient
        .current_user_principal_id(&principals)
        .expect("currentUserPrincipalId")
        .expect("the recipient has no principal id");

    let suffix = unique_suffix();
    let shared_id = owner
        .mailbox_create(
            &owner_account,
            &Mailbox::new(format!("agent-xacct-shared-{suffix}")),
        )
        .expect("the shared mailbox")
        .id
        .expect("its id");
    owner
        .mailbox_update(
            &owner_account,
            &shared_id,
            serde_json::json!({
                format!("shareWith/{recipient_principal}"): {
                    "mayReadItems": true,
                    "mayAddItems": true,
                    "mayRemoveItems": true,
                    "maySetSeen": true,
                    "maySetKeywords": true,
                    "mayCreateChild": false,
                    "mayRename": false,
                    "mayDelete": false,
                    "maySubmit": false
                }
            }),
        )
        .expect("the share");

    let payload = message(&owner_user, &suffix.to_string());
    let size = payload.len() as u64;
    let blob = owner
        .upload_blob(&owner_account, "message/rfc822", payload)
        .expect("the upload of the owner");
    let seeded = owner
        .email_import(
            &owner_account,
            &EmailImport::new(blob.blob_id, shared_id.clone()).keyword("$seen"),
        )
        .expect("the import of the owner")
        .id
        .expect("the id of the seeded message");

    // A new session of the recipient lists the shared account.
    let recipient = connect_recipient().expect("the recipient account is still there");
    let recipient_account = recipient
        .primary_account(CAPABILITY_MAIL)
        .expect("the recipient needs the mail capability");
    let own_id = recipient
        .mailbox_create(
            &recipient_account,
            &Mailbox::new(format!("agent-xacct-own-{suffix}")),
        )
        .expect("the own mailbox")
        .id
        .expect("its id");

    // The checks use connections that the store does not have.
    let owner = MailSync::new(owner, owner_account.clone());
    let store_client = connect_recipient().expect("the recipient account is still there");
    let recipient = MailSync::new(recipient, recipient_account.clone());

    let account = Account::open();
    account.connect(MailSync::new(store_client, recipient_account.clone()));
    let shared = open(&account, &shared_id, Some(&owner_account));
    let own = open(&account, &own_id, None);
    refresh(shared);

    // Direction 1: a move out of the shared mailbox into the own account.
    let (moved, log) = capture(|| transfer(shared, own, &seeded, true));
    moved.expect("the move out of the shared mailbox failed");
    let used = path(&log);
    eprintln!("LIVE shared to own, move: path {used}");
    assert_ne!(
        used, "DownloadUploadFallback",
        "the server must copy the message"
    );
    assert!(
        sizes(&owner, &shared_id).is_empty(),
        "the move must take the original out of the shared mailbox"
    );
    let arrived = sizes(&recipient, &own_id);
    assert_eq!(arrived.len(), 1, "the own mailbox must have the message");
    assert_eq!(arrived[0].1, Some(size), "the message must keep its size");

    // Direction 2: a move of a second message out of the own account into
    // the shared mailbox.
    let second = message(&owner_user, &format!("{suffix}-second"));
    let second_size = second.len() as u64;
    let blob = recipient
        .client()
        .upload_blob(&recipient_account, "message/rfc822", second)
        .expect("the upload of the recipient");
    let second = recipient
        .client()
        .email_import(
            &recipient_account,
            &EmailImport::new(blob.blob_id, own_id.clone()).keyword("$flagged"),
        )
        .expect("the import of the recipient")
        .id
        .expect("the id of the second message");
    refresh(own);
    let (moved, log) = capture(|| transfer(own, shared, &second, true));
    let used = path(&log);
    eprintln!("LIVE own to shared, move: {moved:?}, path {used}");
    moved.expect("the move into the shared mailbox failed");
    assert_ne!(
        used, "DownloadUploadFallback",
        "the server must copy the message"
    );
    let back = sizes(&owner, &shared_id);
    assert_eq!(back.len(), 1, "the shared mailbox must have the message");
    assert_eq!(
        back[0].1,
        Some(second_size),
        "the message must keep its size"
    );
    let flagged = owner
        .client()
        .email_get(&owner_account, &[back[0].0.clone()], Some(&["keywords"]))
        .expect("Email/get failed")
        .pop()
        .and_then(|email| email.keywords)
        .is_some_and(|keywords| keywords.contains_key("$flagged"));
    assert!(flagged, "the message must keep its keyword");
    assert_eq!(
        sizes(&recipient, &own_id).len(),
        1,
        "the move must take the second message out of the own mailbox"
    );

    // A second try of a transfer that landed finds its copy by the date, the
    // size and the bytes, and makes no other one.
    let copy = Filing::copied_into(shared_id.clone())
        .into_other_account(OtherAccount::Shared(owner_account.clone()));
    let third = message(&owner_user, &format!("{suffix}-third"));
    let blob = recipient
        .client()
        .upload_blob(&recipient_account, "message/rfc822", third)
        .expect("the upload of the third message");
    let third = recipient
        .client()
        .email_import(
            &recipient_account,
            &EmailImport::new(blob.blob_id, own_id.clone()),
        )
        .expect("the import of the third message")
        .id
        .expect("the id of the third message");
    let landed = recipient
        .transfer_as(&recipient_account, &third, &copy)
        .expect("the copy of the third message");
    let (again, log) = capture(|| recipient.resume_transfer_as(&recipient_account, &third, &copy));
    assert_eq!(again.expect("the second try"), landed);
    assert_eq!(path(&log), "none", "the second try must not copy");
    owner
        .client()
        .email_destroy(&owner_account, &landed)
        .expect("the third message goes");
    recipient
        .client()
        .email_destroy(&recipient_account, &third)
        .expect("the original of the third message goes");

    // Not asserted: the first message back into the mailbox that it came
    // from. Stalwart 1.2 refuses this copy with `alreadyExists` for the
    // message that the move destroyed there.
    let (returned, log) = capture(|| transfer(own, shared, &arrived[0].0, false));
    eprintln!(
        "LIVE own to shared, copy back of a moved message: {returned:?}, path {}",
        path(&log)
    );
    let back = sizes(&owner, &shared_id);
    eprintln!("LIVE the shared mailbox then has {} messages", back.len());
    if returned.is_ok() {
        assert_eq!(back.len(), 2, "a copy that worked must be in the mailbox");
    }

    // SAFETY: the two references that `open` gave this test.
    unsafe {
        g_object_unref(shared.cast());
        g_object_unref(own.cast());
    }
    for (id, _) in back {
        let _ = owner.client().email_destroy(&owner_account, &id);
    }
    let _ = recipient
        .client()
        .email_destroy(&recipient_account, &arrived[0].0);
    let _ = owner.client().mailbox_destroy(&owner_account, &shared_id);
    let _ = recipient
        .client()
        .mailbox_destroy(&recipient_account, &own_id);
}
