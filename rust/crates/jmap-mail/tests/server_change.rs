// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A folder whose account moves to a different server.
//!
//! The summary and the message cache use the `Email` id as the key. Two servers
//! can give the same id to different messages: the mock and Stalwart both count
//! up from one. After a change of host, a row or a cached body from the old
//! server must not show under the id of a message on the new server, and a
//! change that waits on such a row must not go to that message.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;

use common::Account;
use common::array::StringArray;
use common::sync_against;
use eds_sys::{
    CAMEL_FOLDER_ERROR_INVALID_UID, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_SEEN,
    CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelFolderClass,
    camel_data_wrapper_construct_from_data_sync, camel_folder_expunge_sync,
    camel_folder_get_folder_summary, camel_folder_get_message_sync, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_message_info_get_subject,
    camel_message_info_set_flags, camel_mime_message_get_subject, camel_mime_message_new,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error, g_error_free, g_free, gssize};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_mail::folder::folder_type;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

/// A server with one inbox that holds one message. Each new server gives the
/// same ids, so the message id of two servers is the same.
fn server_with(subject: &str, body: &str) -> (MockServer, Id) {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let state = server.state();
    let uid = {
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Archive", None);
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            subject,
            body,
            "2026-01-01T09:00:00Z",
        ))
    };
    (server, uid)
}

fn open_inbox(account: &Account) -> *mut CamelFolder {
    open_folder(account, c"Inbox")
}

fn open_folder(account: &Account, path: &CStr) -> *mut CamelFolder {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a NUL-terminated path, and an out-parameter that
    // is writable and NULL.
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
        "{path:?} did not open"
    );
    folder
}

fn refresh(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder and an out-parameter that is writable and NULL.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    if !error.is_null() {
        // SAFETY: an owned error from the call above.
        let message = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: as above, freed once.
        unsafe { g_error_free(error) };
        panic!("the refresh failed: {message}");
    }
    assert!(ok != 0, "the refresh failed with no error");
}

/// The subject in the summary row of `uid`.
fn row_subject(folder: *mut CamelFolder, uid: &Id) -> Option<String> {
    let key = CString::new(uid.as_str()).unwrap();
    // SAFETY: a live folder; the row is a new reference that this function
    // releases, and the subject is copied before the release.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, key.as_ptr());
        if info.is_null() {
            return None;
        }
        let subject = camel_message_info_get_subject(info);
        let subject =
            (!subject.is_null()).then(|| CStr::from_ptr(subject).to_string_lossy().into_owned());
        g_object_unref(info.cast());
        subject
    }
}

/// The subject of the message that the folder opens for `uid`.
fn opened_subject(folder: *mut CamelFolder, uid: &Id) -> String {
    let key = CString::new(uid.as_str()).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder, a NUL-terminated uid, and an out-parameter that
    // is writable and NULL. The message is a new reference that this function
    // releases after it copies the subject.
    unsafe {
        let message =
            camel_folder_get_message_sync(folder, key.as_ptr(), ptr::null_mut(), &mut error);
        assert!(
            !message.is_null() && error.is_null(),
            "the message did not open"
        );
        let subject = camel_mime_message_get_subject(message);
        let subject = CStr::from_ptr(subject).to_string_lossy().into_owned();
        g_object_unref(message.cast());
        subject
    }
}

#[test]
fn a_refresh_from_another_server_replaces_a_row_that_shares_its_uid() {
    let (old, old_uid) = server_with("From the old server", "old");
    let (new, new_uid) = server_with("From the new server", "new");
    assert_eq!(old_uid, new_uid, "the two servers must reuse the id");

    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);
    assert_eq!(
        row_subject(folder, &old_uid).as_deref(),
        Some("From the old server")
    );

    account.connect(sync_against(&new));
    refresh(folder);
    assert_eq!(
        row_subject(folder, &new_uid).as_deref(),
        Some("From the new server"),
        "the row of the old server stayed under the id of the new message"
    );

    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

#[test]
fn a_body_cached_from_another_server_is_not_served_for_a_new_message() {
    // The old body is longer, so the size check of the cache cannot catch it.
    let (old, uid) = server_with("Old", "a long body from the old server, much longer");
    let (new, _) = server_with("New", "short");

    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);
    assert_eq!(opened_subject(folder, &uid), "Old");

    account.connect(sync_against(&new));
    refresh(folder);
    assert_eq!(
        opened_subject(folder, &uid),
        "New",
        "the cached body of the old server opened under the id of the new message"
    );

    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

/// Puts the message `uid` into the Archive too.
fn file_into_the_archive(server: &MockServer, uid: &Id) {
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&server.account_id()).unwrap();
    let archive = account
        .mailboxes
        .iter()
        .find(|(_, mailbox)| mailbox.name == "Archive")
        .map(|(id, _)| id.clone())
        .expect("the server has an archive");
    let mut email = account.emails.get(uid).cloned().expect("the message");
    email
        .mailbox_ids
        .get_or_insert_default()
        .insert(archive, true);
    account.emails.seed_with_id(uid.clone(), email);
}

/// Checks that the row of `uid` gives no message.
fn assert_does_not_open(folder: *mut CamelFolder, uid: &Id) {
    let key = CString::new(uid.as_str()).unwrap();
    // SAFETY: a live folder, a NUL-terminated uid, and an out-parameter that is
    // writable and NULL. This function owns the error.
    unsafe {
        let mut error: *mut GError = ptr::null_mut();
        let message =
            camel_folder_get_message_sync(folder, key.as_ptr(), ptr::null_mut(), &mut error);
        assert!(
            message.is_null(),
            "a row of the old server opened a message of the new one"
        );
        assert!(!error.is_null(), "the refusal has no error");
        assert_eq!((*error).code, CAMEL_FOLDER_ERROR_INVALID_UID as i32);
        g_clear_error(&mut error);
    }
}

/// Checks that the row of `uid` gives no path to a cached file.
fn assert_has_no_file(folder: *mut CamelFolder, uid: &Id) {
    let key = CString::new(uid.as_str()).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: as in `assert_does_not_open`.
    unsafe {
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let get_filename = (*class).get_filename.expect("the vfunc is installed");
        let path = get_filename(folder, key.as_ptr(), &mut error);
        g_type_class_unref(class.cast());
        assert!(path.is_null(), "a row of the old server gave a cached file");
        assert!(!error.is_null(), "the refusal has no error");
        g_clear_error(&mut error);
    }
}

#[test]
fn an_old_row_does_not_open_the_message_of_another_server() {
    let (old, uid) = server_with("Old", "old");
    let (new, _) = server_with("New", "new");
    // A push connect refreshes the folder.
    let _no_push = new.hold_event_source();

    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);

    account.connect(sync_against(&new));
    assert_eq!(row_subject(folder, &uid).as_deref(), Some("Old"));
    let asked = new.method_calls().len();
    assert_does_not_open(folder, &uid);
    assert_eq!(
        new.method_calls().split_off(asked),
        Vec::<String>::new(),
        "an id of the old server went to the new one"
    );

    refresh(folder);
    assert_eq!(opened_subject(folder, &uid), "New");
    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

#[test]
fn an_old_row_does_not_open_a_message_that_another_folder_cached() {
    let (old, uid) = server_with("Old", "old");
    let (new, _) = server_with("New", "new, and longer than the old one");
    file_into_the_archive(&new, &uid);
    let _no_push = new.hold_event_source();

    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);

    // The folders of an account share one cache. The Archive fills it.
    account.connect(sync_against(&new));
    let archive = open_folder(&account, c"Archive");
    refresh(archive);
    assert_eq!(opened_subject(archive, &uid), "New");
    assert_eq!(row_subject(folder, &uid).as_deref(), Some("Old"));
    assert_does_not_open(folder, &uid);
    assert_has_no_file(folder, &uid);

    // SAFETY: the references that the opens took.
    unsafe {
        g_object_unref(archive.cast());
        g_object_unref(folder.cast());
    }
}

#[test]
fn a_cached_message_of_an_old_row_opens_before_the_refresh() {
    let (old, uid) = server_with("Old", "old");
    let (new, _) = server_with("New", "new");
    let _no_push = new.hold_event_source();

    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);
    assert_eq!(opened_subject(folder, &uid), "Old");

    account.connect(sync_against(&new));
    assert_eq!(opened_subject(folder, &uid), "Old");

    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

/// Marks the row of `uid` as seen, the way the message list does. The change
/// waits in the row until the folder is synchronised.
fn mark_seen(folder: *mut CamelFolder, uid: &Id) {
    set_flag(folder, uid, CAMEL_MESSAGE_SEEN);
}

fn set_flag(folder: *mut CamelFolder, uid: &Id, flag: u32) {
    let key = CString::new(uid.as_str()).unwrap();
    // SAFETY: a live folder; the row is a new reference that this function
    // releases.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, key.as_ptr());
        assert!(!info.is_null(), "the refresh left no row for the message");
        camel_message_info_set_flags(info, flag, flag);
        g_object_unref(info.cast());
    }
}

/// Whether the server holds `$seen` on the message `uid`.
fn seen_on_server(server: &MockServer, uid: &Id) -> bool {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    account
        .emails
        .get(uid)
        .and_then(|email| email.keywords.as_ref())
        .and_then(|keywords| keywords.get("$seen").copied())
        .unwrap_or(false)
}

/// The files of the message cache under `directory`, without the origin file.
fn cached_files(directory: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .map(|path| match path.is_dir() {
            true => cached_files(&path),
            false => usize::from(!path.ends_with("jmap-origin")),
        })
        .sum()
}

#[test]
fn a_session_whose_api_url_spelling_changes_keeps_the_rows_and_the_cache() {
    let (server, uid) = server_with("Kept", "a body that stays cached");
    // A push connect refreshes the folder, and a save adds a journal file for a moment.
    let _no_push = server.hold_event_source();

    let account = Account::open();
    account.connect(sync_against(&server));
    let folder = open_inbox(&account);
    refresh(folder);
    assert_eq!(opened_subject(folder, &uid), "Kept");
    let cache = std::path::PathBuf::from(account.cache_dir());
    let cached = cached_files(&cache);
    assert!(cached > 0, "the opened message was not cached");
    mark_seen(folder, &uid);

    // The same endpoint under a different spelling: the next session
    // document gives `HTTP://host:port/jmap` as its `apiUrl`.
    let upper = server.origin().replacen("http://", "HTTP://", 1);
    server.state().lock().unwrap().advertise_origin = Some(upper);
    let sync = sync_against(&server);
    assert_ne!(
        sync.client().session().api_url,
        format!("{}/jmap", server.origin()),
        "the second session must spell its apiUrl differently"
    );
    account.connect(sync);
    let listed = server.method_calls().len();
    refresh(folder);
    let second = server.method_calls().split_off(listed);
    assert!(
        !second.iter().any(|call| call == "Email/query"),
        "a different spelling of the same apiUrl listed the mailbox again: {second:?}"
    );
    assert!(
        seen_on_server(&server, &uid),
        "a different spelling of the same apiUrl dropped a change not yet sent"
    );
    assert_eq!(
        cached_files(&cache),
        cached,
        "a different spelling of the same apiUrl cleared the message cache"
    );

    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

/// Whether the message `uid` is in the inbox of the server, and nowhere else.
fn only_in_the_inbox(server: &MockServer, uid: &Id) -> bool {
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&server.account_id()).unwrap();
    let inbox = account
        .mailboxes
        .iter()
        .find(|(_, mailbox)| mailbox.role.as_deref() == Some(role::INBOX))
        .map(|(id, _)| id.clone())
        .expect("the server has an inbox");
    account.emails.get(uid).is_some_and(|email| {
        email
            .mailbox_ids
            .as_ref()
            .is_some_and(|ids| ids.len() == 1 && ids.contains_key(&inbox))
    })
}

/// The change that the user makes on the old server, not sent there.
#[derive(Clone, Copy, Debug)]
enum Queued {
    Seen,
    Deleted,
    Move,
}

/// The first call that reaches the new server.
#[derive(Clone, Copy, Debug)]
enum First {
    Synchronize,
    Expunge,
    /// A refresh, and then a synchronise.
    Refresh,
}

/// Queues a change with the old server, connects the new one, and checks that
/// the message there with the same id does not get the change.
fn a_queued_change_meets_another_server(queued: Queued, first: First) {
    let (old, uid) = server_with("Old", "old");
    let (new, new_uid) = server_with("New", "new");
    // A push connect refreshes the folder at a time the test does not control.
    let _no_push = new.hold_event_source();
    assert_eq!(uid, new_uid, "the two servers must reuse the id");

    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);
    match queued {
        Queued::Seen => mark_seen(folder, &uid),
        Queued::Deleted => set_flag(folder, &uid, CAMEL_MESSAGE_DELETED),
        Queued::Move => {
            let archive = open_folder(&account, c"Archive");
            assert!(account.jmap().drop_connection());
            let uids = StringArray::of(&[uid.as_str()]);
            // SAFETY: two live folders, a uid array that outlives the call,
            // and no out-parameters.
            let ok = unsafe {
                camel_folder_transfer_messages_to_sync(
                    folder,
                    uids.as_ptr(),
                    archive,
                    GTRUE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            assert_ne!(ok, GFALSE, "the offline move was refused");
            // SAFETY: the reference that `open_folder` took.
            unsafe { g_object_unref(archive.cast()) };
        }
    }

    account.connect(sync_against(&new));
    // The result does not matter here: only the message on the new server does.
    // SAFETY: a live folder, and no out-parameter.
    unsafe {
        match first {
            First::Synchronize => {
                camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), ptr::null_mut());
            }
            First::Expunge => {
                camel_folder_expunge_sync(folder, ptr::null_mut(), ptr::null_mut());
            }
            First::Refresh => {
                refresh(folder);
                camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), ptr::null_mut());
            }
        }
    }
    assert!(
        !seen_on_server(&new, &uid),
        "{queued:?}, {first:?}: the new server got the keyword of the old message"
    );
    assert!(
        only_in_the_inbox(&new, &uid),
        "{queued:?}, {first:?}: a message of the new server left its inbox"
    );
    refresh(folder);
    assert_eq!(
        row_subject(folder, &uid).as_deref(),
        Some("New"),
        "{queued:?}, {first:?}: the folder does not show the message of the new server"
    );

    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

#[test]
fn a_keyword_queued_for_another_server_is_not_synchronised() {
    a_queued_change_meets_another_server(Queued::Seen, First::Synchronize);
}

#[test]
fn an_expunge_after_a_server_change_keeps_the_messages_of_the_new_server() {
    a_queued_change_meets_another_server(Queued::Deleted, First::Expunge);
}

#[test]
fn a_move_queued_for_another_server_is_not_synchronised() {
    a_queued_change_meets_another_server(Queued::Move, First::Synchronize);
}

#[test]
fn a_move_queued_for_another_server_is_gone_after_a_refresh() {
    a_queued_change_meets_another_server(Queued::Move, First::Refresh);
}

#[test]
fn a_move_after_a_server_change_keeps_the_message_of_the_new_server() {
    let (old, uid) = server_with("Old", "old");
    let (new, _) = server_with("New", "new");
    // A push connect refreshes the folder at a time the test does not control.
    let _no_push = new.hold_event_source();
    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    let archive = open_folder(&account, c"Archive");
    refresh(folder);

    // The message list still shows the uid of the old server.
    account.connect(sync_against(&new));
    let uids = StringArray::of(&[uid.as_str()]);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders, a uid array that outlives the call, and an
    // out-parameter that is writable and NULL. The error is freed once.
    let ok = unsafe {
        let ok = camel_folder_transfer_messages_to_sync(
            folder,
            uids.as_ptr(),
            archive,
            GTRUE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        g_clear_error(&mut error);
        ok
    };
    assert_eq!(ok, GFALSE, "the move of a message of the old server passed");
    assert!(only_in_the_inbox(&new, &uid), "the new message moved");

    // SAFETY: the references that the two opens took.
    unsafe {
        g_object_unref(archive.cast());
        g_object_unref(folder.cast());
    }
}

/// The rows of the old server do not leave the cache at the change of server.
/// Nothing of them may go to the new server, and a later refresh removes them.
#[test]
fn a_row_of_another_server_that_the_cache_keeps_sends_nothing() {
    let (old, uid) = server_with("Old", "old");
    let (new, _) = server_with("New", "new");
    // A push connect refreshes the folder at a time the test does not control.
    let _no_push = new.hold_event_source();
    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);
    mark_seen(folder, &uid);
    set_flag(folder, &uid, CAMEL_MESSAGE_DELETED);

    let db = std::path::Path::new(&account.cache_dir()).join("folders.db");
    sql(
        &db,
        "CREATE TRIGGER refuse BEFORE DELETE ON Inbox \
         BEGIN SELECT RAISE(ABORT, 'the disk refuses'); END",
    );
    account.connect(sync_against(&new));
    // SAFETY: a live folder, and no out-parameter.
    unsafe {
        camel_folder_synchronize_sync(folder, GTRUE, ptr::null_mut(), ptr::null_mut());
        camel_folder_expunge_sync(folder, ptr::null_mut(), ptr::null_mut());
    }
    refresh(folder);
    assert!(
        !seen_on_server(&new, &uid),
        "the keyword reached the server"
    );
    assert!(only_in_the_inbox(&new, &uid), "the new message is gone");

    sql(&db, "DROP TRIGGER refuse");
    refresh(folder);
    assert_eq!(row_subject(folder, &uid).as_deref(), Some("New"));

    // SAFETY: the reference that `open_inbox` took.
    unsafe { g_object_unref(folder.cast()) };
}

/// Runs `statement` on `db` through a second connection, as another process would.
fn sql(db: &std::path::Path, statement: &str) {
    let status = std::process::Command::new("python3")
        .args([
            "-c",
            "import sqlite3,sys\n\
             c=sqlite3.connect(sys.argv[1],isolation_level=None)\n\
             c.execute(sys.argv[2])",
        ])
        .arg(db)
        .arg(statement)
        .status()
        .expect("python3 starts");
    assert!(status.success(), "{statement} failed");
}

/// No server has a message that waits for its upload, so a change of server
/// must not take it away.
#[test]
fn a_message_that_waits_for_its_upload_survives_a_server_change() {
    a_waiting_upload_survives(false);
}

/// The queued move names mailboxes of the old server, so only the upload stays.
#[test]
fn a_message_that_waits_for_its_upload_and_a_move_survives_a_server_change() {
    a_waiting_upload_survives(true);
}

fn a_waiting_upload_survives(moved: bool) {
    let (old, _) = server_with("Old", "old");
    let (new, _) = server_with("New", "new");
    // A push connect refreshes the folder at a time the test does not control.
    let _no_push = new.hold_event_source();
    let account = Account::open();
    account.connect(sync_against(&old));
    let folder = open_inbox(&account);
    refresh(folder);
    let archive = open_folder(&account, c"Archive");
    assert!(account.jmap().drop_connection());
    let waiting = append(folder);
    if moved {
        let uids = StringArray::of(&[waiting.as_str()]);
        // SAFETY: two live folders, a uid array that outlives the call, and no
        // out-parameters.
        let ok = unsafe {
            camel_folder_transfer_messages_to_sync(
                folder,
                uids.as_ptr(),
                archive,
                GTRUE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert_ne!(ok, GFALSE, "the offline move was refused");
    }

    account.connect(sync_against(&new));
    // SAFETY: a live folder, and no out-parameter.
    let ok =
        unsafe { camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), ptr::null_mut()) };
    assert_ne!(ok, GFALSE, "the synchronise failed");
    let state = new.state();
    let state = state.lock().unwrap();
    let emails = &state.account(&new.account_id()).unwrap().emails;
    let arrived: Vec<Id> = emails.iter().map(|(id, _)| id.clone()).collect();
    assert_eq!(arrived.len(), 2, "the message did not land: {arrived:?}");
    drop(state);
    for uid in &arrived {
        assert!(only_in_the_inbox(&new, uid), "{uid} is not in the inbox");
    }

    // SAFETY: the references that the two opens took.
    unsafe {
        g_object_unref(archive.cast());
        g_object_unref(folder.cast());
    }
}

/// Appends a message while the store has no connection, and returns its uid.
fn append(folder: *mut CamelFolder) -> Id {
    const MESSAGE: &[u8] = b"From: Alice <alice@example.com>\r\n\
Subject: Draft\r\n\
Message-ID: <draft@example.com>\r\n\
\r\n\
A draft.\r\n";
    let mut uid = ptr::null_mut();
    // SAFETY: a fresh message that this function owns, a live buffer of the
    // length given, and a writable uid that is freed after the copy. The class reference runs class_init, which installs the
    // vfunc; the wrapper would try to connect first and fail.
    unsafe {
        let mime = camel_mime_message_new();
        let parsed = camel_data_wrapper_construct_from_data_sync(
            mime.cast(),
            MESSAGE.as_ptr().cast(),
            MESSAGE.len() as gssize,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        assert_ne!(parsed, GFALSE, "the message would not parse");
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let append = (*class).append_message_sync.expect("the append vfunc");
        let ok = append(
            folder,
            mime,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        g_type_class_unref(class.cast());
        g_object_unref(mime.cast());
        assert_ne!(ok, GFALSE, "the offline append failed");
        let text = CStr::from_ptr(uid).to_string_lossy().into_owned();
        g_free(uid.cast());
        Id::new(text)
    }
}
