// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The reconnect walk must not discard a filing that another thread queued
//! on the row while the walk's own request was in flight.
//!
//! `replay_filing` reads the row's filing, sends it, and clears it when the
//! server answers. The row is not locked across that request. A move out of
//! the folder the message only passes through rechains the two filings and
//! writes the joined one on this same row (`rewrite_origin_row`). The
//! connection can go at any moment, so the user can queue that second move
//! while the first request is still in flight.
//!
//! The test reproduces the sequence with the gated transport of the other
//! race tests: the server answers the replay's `Email/set` for real, and the
//! answer is held back until the second move has rechained onto the row.

use std::ffi::CString;
use std::ptr;
use std::sync::Arc;
use std::thread;

use eds_sys::{
    CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelDataWrapper,
    CamelFolder, CamelFolderClass, CamelStoreClass, camel_data_wrapper_construct_from_data_sync,
    camel_folder_get_folder_summary, camel_folder_info_free, camel_folder_refresh_info_sync,
    camel_folder_summary_check_uid, camel_folder_summary_count, camel_folder_summary_get,
    camel_folder_synchronize_sync, camel_message_info_get_folder_flagged,
    camel_message_info_set_flags, camel_mime_message_new, camel_store_get_folder_sync,
};
use glib_sys::{
    GError, GFALSE, GPtrArray, GTRUE, g_clear_error, g_free, g_ptr_array_free, gboolean, gchar,
    gssize,
};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::store::store_type;
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

mod common;
use common::Account;
use common::array::StringArray;
use common::race::{DelayedDeliveryTransport, Gate};

/// A raw folder pointer, sent to the walking thread.
///
/// Sound for the same reason as `transfer_race.rs`'s own copy: the folder is
/// a real `CamelFolder` GObject, referenced for the rest of this test and
/// freed only after that thread has been joined.
#[derive(Clone, Copy)]
struct FolderPtr(*mut CamelFolder);
// SAFETY: the folder outlives every use of this wrapper, and every use goes
// through Camel's own thread-safe vfunc dispatch.
unsafe impl Send for FolderPtr {}

/// One of the account's folders, opened the way Camel opens one.
fn open(account: &Account, path: &str) -> *mut CamelFolder {
    let path = CString::new(path).expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path alive across the
    // call, and an out-parameter that is writable and currently NULL.
    unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(
            !folder.is_null() && error.is_null(),
            "the folder would not open"
        );
        folder
    }
}

/// Asks the store for its folder tree, the way Evolution does when it shows
/// the folder list. The rechain below needs it: it names the folder of a
/// mailbox id, and the store answers that from the held tree.
fn list_folders(account: &Account) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: referencing the class runs the class_init that installs the
    // vfunc. A NULL `top` asks for the whole tree, as Camel does, and the
    // out-parameter is writable and currently NULL. The tree comes back
    // owned, and is freed with the function Camel documents for it.
    unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let vfunc = (*class).get_folder_info_sync.expect("a listing vfunc");
        let tree = vfunc(
            account.store,
            ptr::null(),
            CAMEL_STORE_FOLDER_INFO_REFRESH,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        assert!(!tree.is_null() && error.is_null(), "the listing failed");
        camel_folder_info_free(tree);
    }
}

/// Moves `uid` through the pointer in the class, skipping the reconnect that
/// Camel's own wrapper makes before it calls a provider offline.
fn move_straight(source: *mut CamelFolder, destination: *mut CamelFolder, uid: &Id) {
    transfer_straight(source, destination, uid, true);
}

/// Moves or copies `uid` through the pointer in the class, as
/// [`move_straight`] does.
fn transfer_straight(
    source: *mut CamelFolder,
    destination: *mut CamelFolder,
    uid: &Id,
    delete_originals: bool,
) {
    let list = StringArray::of(&[uid]);
    let mut transferred: *mut GPtrArray = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: referencing the class runs the class_init that installs the
    // vfunc. Both folders are instances of that class, the uid array is
    // alive across the call, and the two out-parameters are writable and
    // currently NULL.
    let ok = unsafe {
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class)
            .transfer_messages_to_sync
            .expect("the folder cannot transfer messages");
        let ok = vfunc(
            source,
            list.as_ptr(),
            destination,
            gboolean::from(delete_originals),
            &mut transferred,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        // Before EDS 3.58, Camel's own callers free the members with
        // `g_free`, then the array; from 3.58, the array carries its own
        // `g_free` and one call frees everything (see
        // `jmap_mail::transfer::Reported`'s own doc).
        if !transferred.is_null() {
            #[cfg(camel_folder_get_uids)]
            for index in 0..(*transferred).len {
                g_free(*(*transferred).pdata.add(index as usize));
            }
            g_ptr_array_free(transferred, GTRUE);
        }
        g_clear_error(&mut error);
        ok
    };
    assert_ne!(ok, GFALSE, "the offline transfer failed");
}

/// Through Camel's own wrapper, the way Evolution's reconnect flush reaches
/// every open folder.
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

/// The names of the mailboxes the server has the message in now.
fn mailboxes_on_server(server: &MockServer, uid: &Id) -> Vec<String> {
    let account_id = server.account_id();
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    let mailboxes = account
        .emails
        .get(uid)
        .expect("the seeded message")
        .mailbox_ids
        .clone()
        .unwrap_or_default();
    mailboxes
        .iter()
        .filter(|(_, member)| **member)
        .map(|(id, _)| {
            account
                .mailboxes
                .get(id)
                .map(|mailbox| mailbox.name.clone())
                .unwrap_or_else(|| id.as_str().to_owned())
        })
        .collect()
}

/// A move queued while the replay of the earlier move is in flight must
/// still land the message in one mailbox.
///
/// The user moves the message from the inbox to the archive while offline,
/// and from the archive to the projects folder while the replay of the first
/// move is in flight. The message belongs in the projects folder alone: the
/// archive is a waypoint of the chain.
///
/// `replay_filing` cleared the row's filing whatever the row held by then,
/// so the rechained move went with it. The chain's own row then had no
/// record that the first move had landed, and the message stayed in the
/// waypoint as well as in the folder the user chose.
#[test]
fn a_move_queued_during_a_replay_lands_the_message_once() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let uid = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox_id = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Archive", None);
        account.seed_mailbox("Projects", None);
        account.seed_email(EmailSeed::new(
            inbox_id,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ))
    };

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));

    let inbox = open(&account, "Inbox");
    let archive = open(&account, "Archive");
    let projects = open(&account, "Projects");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
            GFALSE,
            "the inbox would not refresh"
        );
    }
    // The rechain below names the folder of a mailbox id, and the store
    // answers that from the tree it holds.
    list_folders(&account);

    // The first move, with no connection: it stays on the inbox row.
    assert!(account.jmap().drop_connection());
    move_straight(inbox, archive, &uid);

    // Back online, with a transport that holds back the answer to the
    // replay's own request.
    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "Email/set",
        ))
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    account.connect(MailSync::new(gated, account_id.clone()));
    // A reconnect forgets the tree. The rechain below reads it again while
    // this connection still answers.
    list_folders(&account);

    let walked = FolderPtr(inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper
        // rather than the raw pointer field inside it.
        let walked = walked;
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is
        // writable and currently NULL.
        let ok = unsafe {
            let ok = camel_folder_synchronize_sync(walked.0, GFALSE, ptr::null_mut(), &mut error);
            g_clear_error(&mut error);
            ok
        };
        ok != GFALSE
    });

    gate.wait_for_start();
    // The connection goes while the request is in flight: the user asked to
    // work offline, or the socket died. The second move is queued, and it
    // rechains onto the row the walk is working on.
    assert!(account.jmap().drop_connection());
    move_straight(archive, projects, &uid);
    gate.release();
    assert!(walk.join().expect("the walking thread panicked"));

    // Online again, and both folders of the chain walked. The order of the
    // two walks must not change where the message ends up.
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id));
    assert!(synchronize(inbox), "the inbox would not synchronize");
    assert!(
        synchronize(projects),
        "the projects folder would not synchronize"
    );

    let landed = mailboxes_on_server(&server, &uid);
    // SAFETY: the one reference each `open` handed back.
    unsafe {
        g_object_unref(inbox.cast());
        g_object_unref(archive.cast());
        g_object_unref(projects.cast());
    }
    assert_eq!(
        landed,
        vec!["Projects".to_owned()],
        "the message must land in the folder the user chose and nowhere else"
    );
}

/// Runs `body` on the summary row of `uid` in `folder`.
fn with_row<T>(
    folder: *mut CamelFolder,
    uid: &Id,
    body: impl FnOnce(*mut eds_sys::CamelMessageInfo) -> T,
) -> T {
    let key = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder of ours, and a uid that outlives the call. The
    // row reference that `summary_get` gives back is released below.
    unsafe {
        let info = camel_folder_summary_get(camel_folder_get_folder_summary(folder), key.as_ptr());
        assert!(!info.is_null(), "the folder has no row for the message");
        let result = body(info);
        g_object_unref(info.cast());
        result
    }
}

/// A click on the queued row while the replay of its move is in flight must
/// stay on the work list.
///
/// The user moves the message into the archive while offline. The archive
/// shows the moved message at once, so the user can read it there while the
/// walk of the archive sends the move. `replay_filing` cleared the mark of
/// the row when the server answered, also after that click. The next walk
/// then did not send the click.
#[test]
fn a_click_during_the_filing_replay_stays_on_the_work_list() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let uid = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox_id = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Archive", None);
        account.seed_email(EmailSeed::new(
            inbox_id,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ))
    };

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));

    let inbox = open(&account, "Inbox");
    let archive = open(&account, "Archive");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
            GFALSE,
            "the inbox would not refresh"
        );
    }

    assert!(account.jmap().drop_connection());
    move_straight(inbox, archive, &uid);

    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "Email/set",
        ))
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    account.connect(MailSync::new(gated, account_id.clone()));

    let walked = FolderPtr(archive);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        synchronize(walked.0)
    });

    // The click lands while the server answer to the move is held.
    gate.wait_for_start();
    // SAFETY: a live row that `with_row` holds a reference to.
    with_row(archive, &uid, |info| unsafe {
        camel_message_info_set_flags(info, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    });
    gate.release();
    assert!(walk.join().expect("the walking thread panicked"));

    // SAFETY: as above.
    let still_queued = with_row(archive, &uid, |info| unsafe {
        camel_message_info_get_folder_flagged(info) != GFALSE
    });
    assert!(synchronize(archive), "the second walk failed");

    let seen_on_server = {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        let email = account.emails.get(&uid).expect("the seeded message");
        email
            .keywords
            .as_ref()
            .is_some_and(|keywords| keywords.get("$seen").copied().unwrap_or(false))
    };
    let landed = mailboxes_on_server(&server, &uid);
    // SAFETY: the one reference each `open` handed back.
    unsafe {
        g_object_unref(inbox.cast());
        g_object_unref(archive.cast());
    }
    assert_eq!(landed, vec!["Archive".to_owned()], "the move did not land");
    assert!(still_queued, "the click left the work list unsent");
    assert!(seen_on_server, "the click never reached the server");
}

/// True if the server has `keyword` on the message `uid`.
fn keyword_on_server(server: &MockServer, uid: &Id, keyword: &str) -> bool {
    let account_id = server.account_id();
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    let email = account
        .emails
        .get(uid)
        .expect("the message is on the server");
    email
        .keywords
        .as_ref()
        .is_some_and(|keywords| keywords.get(keyword).copied().unwrap_or(false))
}

/// Destroys the mailbox `id` on the server, as another client would.
fn destroy_mailbox(server: &MockServer, id: &Id) {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&account_id).unwrap();
    account.mailboxes.transaction(|mailboxes| {
        assert!(mailboxes.destroy(id), "the seeded mailbox was not there");
    });
}

/// A click on the source row of a copy, while the server refuses the copy,
/// must stay on the work list.
///
/// The user copies the message into the archive while offline. Another
/// client deletes the archive, so the server refuses the copy for good.
/// `replay_filing` then cleared the mark of the row, also after a click
/// during the request. The next walk did not send the click.
#[test]
fn a_click_during_a_refused_filing_replay_stays_on_the_work_list() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (uid, archive_id) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox_id = account.seed_mailbox("Inbox", Some(role::INBOX));
        let archive_id = account.seed_mailbox("Archive", None);
        let uid = account.seed_email(EmailSeed::new(
            inbox_id,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (uid, archive_id)
    };

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));

    let inbox = open(&account, "Inbox");
    let archive = open(&account, "Archive");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
            GFALSE,
            "the inbox would not refresh"
        );
    }

    assert!(account.jmap().drop_connection());
    transfer_straight(inbox, archive, &uid, false);
    destroy_mailbox(&server, &archive_id);

    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "Email/set",
        ))
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    account.connect(MailSync::new(gated, account_id.clone()));

    let walked = FolderPtr(inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        synchronize(walked.0)
    });

    // The click lands while the refusal of the server is held.
    gate.wait_for_start();
    // SAFETY: a live row that `with_row` holds a reference to.
    with_row(inbox, &uid, |info| unsafe {
        camel_message_info_set_flags(info, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    });
    gate.release();
    assert!(
        !walk.join().expect("the walking thread panicked"),
        "the refusal must be reported"
    );

    // SAFETY: as above.
    let still_queued = with_row(inbox, &uid, |info| unsafe {
        camel_message_info_get_folder_flagged(info) != GFALSE
    });
    synchronize(inbox);
    let seen_on_server = keyword_on_server(&server, &uid, "$seen");
    // SAFETY: the one reference each `open` handed back.
    unsafe {
        g_object_unref(inbox.cast());
        g_object_unref(archive.cast());
    }
    assert!(still_queued, "the click left the work list unsent");
    assert!(seen_on_server, "the click never reached the server");
}

/// Appends a small message to `folder` through the pointer in the class,
/// and gives back the uid of the new row.
fn append_straight(folder: *mut CamelFolder) -> Id {
    append_source(folder, b"Subject: An offline draft\r\n\r\nBody.\r\n")
}

/// Appends `source` to `folder` through the pointer in the class, and gives
/// back the uid of the new row.
fn append_source(folder: *mut CamelFolder, source: &[u8]) -> Id {
    let mut uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a fresh message is a valid `CamelDataWrapper`, the buffer is
    // live for the call, referencing the class runs the class_init that
    // installs the vfunc, and both out-parameters are writable and NULL.
    let appended = unsafe {
        let message = camel_mime_message_new();
        assert_ne!(
            camel_data_wrapper_construct_from_data_sync(
                message.cast::<CamelDataWrapper>(),
                source.as_ptr().cast(),
                source.len() as gssize,
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE,
            "the fixture message would not parse"
        );
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class)
            .append_message_sync
            .expect("the folder cannot append messages");
        let ok = vfunc(
            folder,
            message,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        g_object_unref(message.cast());
        ok
    };
    assert_ne!(appended, GFALSE, "the offline append failed");
    // SAFETY: a NUL-terminated string the vfunc gives to the caller.
    let text = unsafe { std::ffi::CStr::from_ptr(uid).to_string_lossy().into_owned() };
    // SAFETY: the same string, released the way Camel's own callers do.
    unsafe { g_free(uid.cast()) };
    Id::new(&text)
}

/// A click on an offline draft while its upload is in flight must stay on
/// the work list of the row that replaces it.
///
/// `replay_append` builds the replacement row after the request, with the
/// keywords it read before the request as the server copy. The click is
/// sent because `camel_folder_summary_add` puts the new row on the work list.
#[test]
fn a_click_during_the_append_replay_stays_on_the_work_list() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
    }

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let inbox = open(&account, "Inbox");

    assert!(account.jmap().drop_connection());
    let synthetic = append_straight(inbox);

    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "Email/import",
        ))
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    account.connect(MailSync::new(gated, account_id.clone()));

    let walked = FolderPtr(inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        synchronize(walked.0)
    });

    // The click lands while the answer to the import is held.
    gate.wait_for_start();
    // SAFETY: a live row that `with_row` holds a reference to.
    with_row(inbox, &synthetic, |info| unsafe {
        camel_message_info_set_flags(info, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    });
    gate.release();
    assert!(walk.join().expect("the walking thread panicked"));

    let landed = {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        let ids: Vec<Id> = account.emails.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(ids.len(), 1, "the append did not land once");
        ids[0].clone()
    };
    // SAFETY: as above.
    let still_queued = with_row(inbox, &landed, |info| unsafe {
        camel_message_info_get_folder_flagged(info) != GFALSE
    });
    assert!(synchronize(inbox), "the second walk failed");
    let seen_on_server = keyword_on_server(&server, &landed, "$seen");
    // SAFETY: the one reference `open` handed back.
    unsafe { g_object_unref(inbox.cast()) };
    assert!(still_queued, "the click left the work list unsent");
    assert!(seen_on_server, "the click never reached the server");
}

/// The answer to the `Email/import` of a queued append is lost after the
/// server ran it. The next walk must not import the message a second time.
#[test]
fn an_append_whose_answer_is_lost_lands_the_message_once() {
    lost_answer_lands_once(b"Subject: An offline draft\r\n\r\nBody.\r\n");
}

/// The same as the test above, for a message with a `Message-ID` header.
#[test]
fn an_append_with_a_message_id_whose_answer_is_lost_lands_once() {
    lost_answer_lands_once(
        b"Message-ID: <draft-1@agent.test>\r\nSubject: An offline draft\r\n\r\nBody.\r\n",
    );
}

/// A refresh lists the message of the lost import before the next walk. The
/// walk then drops the queued row and keeps the listed one.
#[test]
fn a_refresh_before_the_next_walk_keeps_one_row_for_the_lost_append() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
    }

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let inbox = open(&account, "Inbox");

    assert!(account.jmap().drop_connection());
    let synthetic = append_source(
        inbox,
        b"Message-ID: <draft-2@agent.test>\r\nSubject: An offline draft\r\n\r\nBody.\r\n",
    );

    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    server.drop_next_websocket_after_dispatch();
    synchronize(inbox);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and a writable error slot.
    let refreshed = unsafe { camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error) };
    // SAFETY: the error slot is NULL or holds an error this test owns.
    unsafe { g_clear_error(&mut error) };
    let second = synchronize(inbox);
    let ids = email_ids_on_server(&server, &account_id);
    let synthetic_left = row_exists(inbox, &synthetic);
    let listed = ids.iter().all(|id| row_exists(inbox, id));
    // SAFETY: a live folder of ours, and the summary it holds.
    let rows = unsafe { camel_folder_summary_count(camel_folder_get_folder_summary(inbox)) };
    // SAFETY: the one reference `open` handed back.
    unsafe { g_object_unref(inbox.cast()) };

    assert_ne!(refreshed, GFALSE, "the refresh failed");
    assert!(second, "the second walk failed");
    assert_eq!(ids.len(), 1, "the second walk imported the message again");
    assert!(
        !synthetic_left,
        "the queued row stayed after the second walk"
    );
    assert!(listed, "the folder lost the row of the listed message");
    assert_eq!(rows, 1, "the folder has a row too many");
}

/// Two queued appends of the same size with a different `Message-ID` both
/// land. The look for an earlier import must not take one for the other.
#[test]
fn two_queued_appends_of_the_same_size_both_land() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
    }

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let inbox = open(&account, "Inbox");

    assert!(account.jmap().drop_connection());
    append_source(
        inbox,
        b"Message-ID: <draft-3@agent.test>\r\nSubject: An offline draft\r\n\r\nBody.\r\n",
    );
    append_source(
        inbox,
        b"Message-ID: <draft-4@agent.test>\r\nSubject: An offline draft\r\n\r\nBody.\r\n",
    );

    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let walked = synchronize(inbox);
    let on_server = emails_on_server(&server, &account_id);
    // SAFETY: the one reference `open` handed back.
    unsafe { g_object_unref(inbox.cast()) };

    assert!(walked, "the walk failed");
    assert_eq!(on_server, 2, "one queued append took the other for its own");
}

fn lost_answer_lands_once(source: &[u8]) {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
    }

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let inbox = open(&account, "Inbox");

    assert!(account.jmap().drop_connection());
    let synthetic = append_source(inbox, source);

    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    server.drop_next_websocket_after_dispatch();
    let first = synchronize(inbox);
    let after_first = emails_on_server(&server, &account_id);
    let second = synchronize(inbox);
    let after_second = emails_on_server(&server, &account_id);
    let synthetic_left = row_exists(inbox, &synthetic);
    // SAFETY: the one reference `open` handed back.
    unsafe { g_object_unref(inbox.cast()) };

    assert_eq!(
        after_first, 1,
        "the server ran the import of the first walk"
    );
    assert_eq!(
        after_second, 1,
        "the second walk imported the message again (first walk ok: {first}, second: {second})"
    );
    assert!(second, "the second walk failed");
    assert!(
        !synthetic_left,
        "the queued row stayed after the second walk"
    );
}

fn emails_on_server(server: &MockServer, account_id: &Id) -> usize {
    let state = server.state();
    let state = state.lock().unwrap();
    state.account(account_id).unwrap().emails.iter().count()
}

fn row_exists(folder: *mut CamelFolder, uid: &Id) -> bool {
    let key = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder of ours, and a uid that outlives the call.
    unsafe {
        camel_folder_summary_check_uid(camel_folder_get_folder_summary(folder), key.as_ptr())
            != GFALSE
    }
}

fn email_ids_on_server(server: &MockServer, account_id: &Id) -> Vec<Id> {
    let state = server.state();
    let state = state.lock().unwrap();
    state
        .account(account_id)
        .unwrap()
        .emails
        .iter()
        .map(|(id, _)| id.clone())
        .collect()
}
