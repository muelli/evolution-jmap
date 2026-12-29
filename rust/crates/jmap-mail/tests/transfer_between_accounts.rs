// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transfer between a folder of the own account and a folder of a shared
//! account, through the Camel vfunc.
//!
//! The two folders are in one store, but in two JMAP accounts. `Email/set`
//! cannot file a message into a mailbox of a different account, so the
//! server copies the message. The mock refuses `Email/copy` here, so these
//! tests use the second path: `Blob/copy` (RFC 8620 Section 6.3) and
//! `Email/import` (RFC 8621 Section 4.8). The message bytes do not go
//! through the client. `jmap-mail-sync` `tests/transfer.rs` has the
//! `Email/copy` path.

mod common;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Account;
use common::array::StringArray;
use common::race::{DelayedDeliveryTransport, GATE_TIMEOUT, Gate};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_FLAGGED, CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelFolderClass,
    camel_folder_get_folder_summary, camel_folder_refresh_info_sync, camel_folder_summary_get,
    camel_folder_synchronize_sync, camel_folder_transfer_messages_to_sync,
    camel_message_info_set_flags, camel_store_get_folder_sync,
};
#[cfg(camel_folder_get_uids)]
use glib_sys::g_free;
use glib_sys::{GError, GFALSE, GPtrArray, g_error_free, g_ptr_array_unref, gboolean};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::message_info::pending_filing;
use jmap_mail::summary::clear_summary_state;
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::error::method::UNKNOWN_METHOD;
use jmap_proto::mail::{MailboxRights, role};
use jmap_test_support::FaultTransport;

/// The body is large, so that an upload of the message shows in the byte
/// count of the server.
const BODY_BYTES: usize = 64 * 1024;

/// The most request bytes that a transfer on the server can need: some
/// small JSON calls.
const SMALL_CALLS: u64 = 8 * 1024;

/// One store with an own account (Inbox, Archive) and a shared account of
/// Bob (Inbox, Archive). Each Inbox holds one large message.
struct Fixture {
    server: MockServer,
    account: Account,
    own_account: Id,
    shared_account: Id,
    own_inbox: *mut CamelFolder,
    own_archive: *mut CamelFolder,
    shared_inbox: *mut CamelFolder,
    shared_archive: *mut CamelFolder,
    own_archive_id: Id,
    shared_archive_id: Id,
    own_uid: Id,
    shared_uid: Id,
    own_raw: Vec<u8>,
    shared_raw: Vec<u8>,
}

fn raw_message(subject: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.com>\r\n\
         To: Bob <bob@example.com>\r\n\
         Subject: {subject}\r\n\
         Date: Thu, 15 Jan 2026 09:00:00 +0000\r\n\
         Message-ID: <{subject}@example.com>\r\n\
         \r\n\
         {}\r\n",
        "A".repeat(BODY_BYTES)
    )
    .into_bytes()
}

impl Fixture {
    fn start() -> Self {
        Self::start_with(MockServer::builder())
    }

    fn start_with(builder: MockServerBuilder) -> Self {
        Self::start_with_rights(builder, None)
    }

    /// `rights` are those of the user in the Inbox of Bob.
    fn start_with_rights(builder: MockServerBuilder, rights: Option<MailboxRights>) -> Self {
        let server = builder.refuse_email_copy(UNKNOWN_METHOD).start();
        let own_account = server.account_id();
        let shared_account = Id::new("agent-shared-owner");
        let own_raw = raw_message("own");
        let shared_raw = raw_message("shared");

        let (own_archive_id, shared_archive_id, own_uid, shared_uid) = {
            let state = server.state();
            let mut state = state.lock().unwrap();

            let own = state.account_mut(&own_account).unwrap();
            let own_inbox = own.seed_mailbox("Inbox", Some(role::INBOX));
            let own_archive = own.seed_mailbox("Archive", None);
            own.seed_mailbox("Later", None);
            let own_uid = own.seed_email(
                EmailSeed::new(
                    own_inbox,
                    ("Alice", "alice@example.com"),
                    "own",
                    "text",
                    "2026-01-15T09:00:00Z",
                )
                .keyword("$seen")
                .raw_source(own_raw.clone()),
            );

            let sharer = state.add_account(shared_account.clone(), "Bob");
            sharer.is_personal = false;
            let shared_inbox = sharer.seed_mailbox("Inbox", None);
            let shared_archive = sharer.seed_mailbox("Archive", None);
            if let Some(rights) = rights {
                sharer.mailboxes.transaction(|mailboxes| {
                    let inbox = mailboxes.get(&shared_inbox).expect("the Inbox").clone();
                    mailboxes.update(&shared_inbox, inbox.with_my_rights(rights));
                });
            }
            let shared_uid = sharer.seed_email(
                EmailSeed::new(
                    shared_inbox,
                    ("Alice", "alice@example.com"),
                    "shared",
                    "text",
                    "2026-01-15T09:30:00Z",
                )
                .keyword("$flagged")
                .raw_source(shared_raw.clone()),
            );
            (own_archive, shared_archive, own_uid, shared_uid)
        };

        let account = Account::open();
        let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
        account.connect(MailSync::new(client, own_account.clone()));

        let own_inbox = open(&account, "Inbox");
        let own_archive = open(&account, "Archive");
        let shared_inbox = open(&account, "Shared/Bob/Inbox");
        let shared_archive = open(&account, "Shared/Bob/Archive");
        refresh(own_inbox);
        refresh(shared_inbox);
        server.reset_request_bytes_received();

        Self {
            server,
            account,
            own_account,
            shared_account,
            own_inbox,
            own_archive,
            shared_inbox,
            shared_archive,
            own_archive_id,
            shared_archive_id,
            own_uid,
            shared_uid,
            own_raw,
            shared_raw,
        }
    }

    /// Through the wrapper of Camel, as Evolution calls it.
    fn transfer(
        &self,
        source: *mut CamelFolder,
        destination: *mut CamelFolder,
        uid: &Id,
        delete_originals: bool,
    ) -> Transferred {
        let list = StringArray::of(&[uid]);
        let mut uids: *mut GPtrArray = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: two live folders of one store, an array of NUL-terminated
        // uids alive across the call, and two out-parameters that are
        // writable and currently NULL.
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
        Transferred::new(ok, uids, error)
    }

    /// Straight to the vfunc. The wrapper of Camel connects the store first,
    /// which a test without a connection cannot do.
    fn transfer_straight(
        &self,
        source: *mut CamelFolder,
        destination: *mut CamelFolder,
        uid: &Id,
        delete_originals: bool,
    ) -> Transferred {
        let list = StringArray::of(&[uid]);
        let mut uids: *mut GPtrArray = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs the class_init that installs
        // the vfunc. Both folders are instances of that class, and the two
        // out-parameters are writable and currently NULL.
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
                &mut uids,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            ok
        };
        Transferred::new(ok, uids, error)
    }

    fn reconnect(&self) {
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        self.account
            .connect(MailSync::new(client, self.own_account.clone()));
    }

    /// Refuses the next keyword change of the own message for good. The
    /// refresh after a reconnect can send the change before the test does, so
    /// this refuses it two times.
    fn refuse_keyword_change(&self) {
        for _ in 0..2 {
            self.server
                .fail_next_email_set_update(self.own_uid.clone(), "tooManyKeywords");
        }
    }

    /// Makes the server too busy for the next keyword change, two times for the
    /// reason that [`Self::refuse_keyword_change`] gives.
    fn delay_keyword_change(&self) {
        for _ in 0..2 {
            self.server.fail_next_method_with_status("Email/set", 503);
        }
    }

    /// The [`print`] of the raw source of each message in `mailbox` of
    /// `account`, with its keywords.
    fn in_mailbox(&self, account: &Id, mailbox: &Id) -> Vec<(Print, Vec<String>)> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(account).unwrap();
        account
            .emails
            .iter()
            .map(|(_, email)| email)
            .filter(|email| {
                email
                    .mailbox_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains_key(mailbox))
            })
            .map(|email| {
                let blob = email.blob_id.as_ref().expect("a message with a blob");
                let raw = account.blobs.get(blob).expect("the blob").data.clone();
                let keywords = email
                    .keywords
                    .clone()
                    .unwrap_or_default()
                    .into_keys()
                    .collect();
                (print(&raw), keywords)
            })
            .collect()
    }

    /// The mailboxes of each message in the own account.
    fn own_mailboxes(&self) -> Vec<BTreeMap<Id, bool>> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let own = state.account(&self.own_account).unwrap();
        own.emails
            .iter()
            .map(|(_, email)| email.mailbox_ids.clone().unwrap_or_default())
            .collect()
    }

    fn has_message(&self, account: &Id, uid: &Id) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state.account(account).unwrap().emails.contains(uid)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the four references that `open` gave this fixture.
        unsafe {
            g_object_unref(self.own_inbox.cast());
            g_object_unref(self.own_archive.cast());
            g_object_unref(self.shared_inbox.cast());
            g_object_unref(self.shared_archive.cast());
        }
    }
}

/// The length and a checksum of a message. A failed assertion then prints
/// two numbers, not 64 KiB.
type Print = (usize, u64);

fn print(raw: &[u8]) -> Print {
    let sum = raw.iter().fold(0u64, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(u64::from(*byte))
    });
    (raw.len(), sum)
}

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

fn refresh(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    assert_ne!(ok, GFALSE, "the folder would not refresh");
}

fn synchronize(folder: *mut CamelFolder) -> bool {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL. The error, if set, is one allocation.
    unsafe {
        let ok = camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error);
        if !error.is_null() {
            g_error_free(error);
        }
        ok != GFALSE
    }
}

/// The uids that Camel draws a message list from.
fn listed(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder. The array comes back owned, holds
    // NUL-terminated strings, and is freed with the function Camel documents.
    unsafe {
        let array = folder_dup_uids(folder);
        let uids = (0..(*array).len)
            .map(|index| {
                let uid = *(*array).pdata.add(index as usize);
                CStr::from_ptr(uid.cast()).to_string_lossy().into_owned()
            })
            .collect();
        folder_free_uids(folder, array);
        uids
    }
}

/// One transfer and its results.
struct Transferred {
    ok: bool,
    uids: *mut GPtrArray,
    error: *mut GError,
}

impl Transferred {
    fn new(ok: gboolean, uids: *mut GPtrArray, error: *mut GError) -> Self {
        Self {
            ok: ok != GFALSE,
            uids,
            error,
        }
    }

    fn expect_ok(&self) {
        assert!(self.ok, "the transfer failed: {}", self.message());
        assert!(self.error.is_null(), "a transfer that worked set an error");
    }

    fn message(&self) -> String {
        if self.error.is_null() {
            return "no error".to_owned();
        }
        // SAFETY: a live GError whose message is NUL-terminated.
        unsafe {
            CStr::from_ptr((*self.error).message)
                .to_string_lossy()
                .into_owned()
        }
    }
}

impl Drop for Transferred {
    fn drop(&mut self) {
        // SAFETY: both are references that this value took from the call.
        // Before EDS 3.58 the array does not own its uid strings.
        unsafe {
            if !self.uids.is_null() {
                #[cfg(camel_folder_get_uids)]
                for index in 0..(*self.uids).len {
                    g_free(*(*self.uids).pdata.add(index as usize));
                }
                g_ptr_array_unref(self.uids);
            }
            if !self.error.is_null() {
                g_error_free(self.error);
            }
        }
    }
}

/// A move from the own Inbox into a shared mailbox: the message lands in the
/// account of Bob with the same bytes and keywords, the original goes, and
/// the client uploads nothing.
#[test]
fn a_move_into_a_shared_mailbox_copies_the_blob_on_the_server() {
    let fixture = Fixture::start();

    fixture
        .transfer(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
        "the message must land in the mailbox of Bob, byte for byte"
    );
    assert!(
        !fixture.has_message(&fixture.own_account, &fixture.own_uid),
        "a move must take the original out of the own account"
    );
    assert!(
        listed(fixture.own_inbox).is_empty(),
        "the row of the moved message must leave the Inbox"
    );
    let calls = fixture.server.method_calls();
    assert!(calls.contains(&"Blob/copy".to_owned()), "calls: {calls:?}");
    let sent = fixture.server.request_bytes_received();
    assert!(
        sent < SMALL_CALLS,
        "the client must not upload the message: sent {sent} bytes"
    );

    refresh(fixture.shared_archive);
    assert_eq!(
        listed(fixture.shared_archive).len(),
        1,
        "the shared folder must show the message"
    );
}

/// A copy from a shared mailbox into the own account: the same, in the
/// other direction, and the original stays.
#[test]
fn a_copy_out_of_a_shared_mailbox_copies_the_blob_on_the_server() {
    let fixture = Fixture::start();

    fixture
        .transfer(
            fixture.shared_inbox,
            fixture.own_archive,
            &fixture.shared_uid,
            false,
        )
        .expect_ok();

    assert_eq!(
        fixture.in_mailbox(&fixture.own_account, &fixture.own_archive_id),
        vec![(print(&fixture.shared_raw), vec!["$flagged".to_owned()])],
        "the copy must land in the own Archive, byte for byte"
    );
    assert!(
        fixture.has_message(&fixture.shared_account, &fixture.shared_uid),
        "a copy must keep the original"
    );
    assert_eq!(
        listed(fixture.shared_inbox),
        vec![fixture.shared_uid.to_string()],
        "the row of a copied message must stay"
    );
    let sent = fixture.server.request_bytes_received();
    assert!(
        sent < SMALL_CALLS,
        "the client must not upload the message: sent {sent} bytes"
    );
}

/// A server that refuses `Blob/copy` still gets the message: the provider
/// downloads and uploads it.
#[test]
fn a_move_into_a_shared_mailbox_uploads_when_the_server_refuses_blob_copy() {
    let fixture = Fixture::start_with(MockServer::builder().refuse_blob_copy("forbidden"));

    fixture
        .transfer(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
    );
    assert!(!fixture.has_message(&fixture.own_account, &fixture.own_uid));
    let sent = fixture.server.request_bytes_received();
    assert!(
        sent > BODY_BYTES as u64,
        "the fallback uploads the message: sent {sent} bytes"
    );
}

/// A move while the store has no connection waits on the row. The
/// synchronisation after the reconnect sends it, on the server.
#[test]
fn a_move_into_a_shared_mailbox_while_offline_lands_after_the_reconnect() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    assert!(
        fixture.has_message(&fixture.own_account, &fixture.own_uid),
        "nothing reaches the server without a connection"
    );

    fixture.reconnect();
    fixture.server.reset_request_bytes_received();
    assert!(synchronize(fixture.own_inbox), "the replay failed");

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
        "the queued move must land in the mailbox of Bob"
    );
    assert!(
        !fixture.has_message(&fixture.own_account, &fixture.own_uid),
        "the queued move must take the original out of the own account"
    );
    assert!(
        listed(fixture.own_inbox).is_empty(),
        "the row of the moved message must leave the Inbox"
    );
    let sent = fixture.server.request_bytes_received();
    assert!(
        sent < SMALL_CALLS,
        "the client must not upload the message: sent {sent} bytes"
    );

    refresh(fixture.shared_archive);
    assert_eq!(
        listed(fixture.shared_archive).len(),
        1,
        "the shared folder must show the message one time, with its server id"
    );
}

/// The two Inbox mailboxes have the same id, each in its own account. A
/// move between them is not a move into the same mailbox.
#[test]
fn a_move_between_two_mailboxes_with_the_same_id_is_not_empty() {
    let fixture = Fixture::start();

    fixture
        .transfer(
            fixture.own_inbox,
            fixture.shared_inbox,
            &fixture.own_uid,
            true,
        )
        .expect_ok();

    assert!(
        !fixture.has_message(&fixture.own_account, &fixture.own_uid),
        "the message must leave the own Inbox"
    );
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    assert_eq!(
        state.account(&fixture.shared_account).unwrap().emails.len(),
        2,
        "the Inbox of Bob must have its own message and the moved one"
    );
}

/// Only the source row carries a move that waits for the connection. A
/// second transfer of that row is refused while the first one waits, so
/// that it cannot write over the first one.
#[test]
fn a_second_transfer_of_a_row_that_waits_is_refused_while_offline() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            false,
        )
        .expect_ok();
    let second = fixture.transfer_straight(
        fixture.own_inbox,
        fixture.own_archive,
        &fixture.own_uid,
        true,
    );
    assert!(!second.ok, "the second transfer must wait for the first");

    fixture.reconnect();
    assert!(synchronize(fixture.own_inbox), "the replay failed");

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
        "the copy that waited must land in the mailbox of Bob"
    );
    assert!(
        fixture.has_message(&fixture.own_account, &fixture.own_uid),
        "a copy must keep the original"
    );
    assert_eq!(
        listed(fixture.own_inbox),
        vec![fixture.own_uid.to_string()],
        "the row of a copied message must stay"
    );
}

/// The server refuses the message in the other account, for example for its
/// quota. The move stops: the message stays in the own Inbox, on the server
/// and in the list, and the user sees the reason of the server.
#[test]
fn a_move_into_a_shared_mailbox_that_the_server_refuses_keeps_the_message() {
    let fixture = Fixture::start_with(MockServer::builder().reject_email_import("overQuota"));

    let moved = fixture.transfer(
        fixture.own_inbox,
        fixture.shared_archive,
        &fixture.own_uid,
        true,
    );

    assert!(!moved.ok, "a refused move worked");
    assert!(
        moved.message().contains("overQuota"),
        "the error must give the reason of the server: {}",
        moved.message()
    );
    assert!(
        fixture.has_message(&fixture.own_account, &fixture.own_uid),
        "a refused move must keep the original"
    );
    assert!(
        fixture
            .in_mailbox(&fixture.shared_account, &fixture.shared_archive_id)
            .is_empty(),
        "nothing may land in the mailbox of Bob"
    );
    assert_eq!(
        listed(fixture.own_inbox),
        vec![fixture.own_uid.to_string()],
        "the row must stay in the Inbox"
    );
}

/// The user may read the mailbox of Bob, but not remove a message from it. A
/// move must not leave a copy in the own account. A copy still works.
#[test]
fn a_move_out_of_a_mailbox_that_gives_no_message_away_makes_no_copy() {
    let read_only = MailboxRights::all().with_may_remove_items(false);
    let fixture = Fixture::start_with_rights(MockServer::builder(), Some(read_only));
    let copies = || {
        fixture
            .in_mailbox(&fixture.own_account, &fixture.own_archive_id)
            .len()
    };
    let transfer = |moving| {
        fixture.transfer(
            fixture.shared_inbox,
            fixture.own_archive,
            &fixture.shared_uid,
            moving,
        )
    };
    fixture
        .server
        .fail_next_email_set_destroy(fixture.shared_uid.clone(), "forbidden");

    let moved = transfer(true);

    assert!(!moved.ok, "a move without the right worked");
    assert_eq!(copies(), 0, "the move left the message in the two accounts");
    assert_eq!(
        moved.message(),
        "you do not have permission to move messages out of Inbox"
    );
    assert_eq!(listed(fixture.shared_inbox), [fixture.shared_uid.as_str()]);

    transfer(false).expect_ok();
    assert_eq!(copies(), 1);
}

/// The same with no connection: the move must not wait and then fail.
#[test]
fn an_offline_move_out_of_a_mailbox_that_gives_no_message_away_is_refused() {
    let read_only = MailboxRights::all().with_may_remove_items(false);
    let fixture = Fixture::start_with_rights(MockServer::builder(), Some(read_only));
    assert!(fixture.account.jmap().drop_connection());

    let moved = fixture.transfer_straight(
        fixture.shared_inbox,
        fixture.own_archive,
        &fixture.shared_uid,
        true,
    );

    assert!(!moved.ok, "a move without the right waits");
}

/// The same with a queued copy of the message in another folder: the copy
/// holds back a move, but not the reason of the refusal.
#[test]
fn an_offline_move_of_a_message_with_a_queued_copy_is_refused_without_the_right() {
    let read_only = MailboxRights::all().with_may_remove_items(false);
    let fixture = Fixture::start_with_rights(MockServer::builder(), Some(read_only));
    assert!(fixture.account.jmap().drop_connection());
    let file =
        |to, moves| fixture.transfer_straight(fixture.shared_inbox, to, &fixture.shared_uid, moves);
    file(fixture.shared_archive, false).expect_ok();

    assert!(!file(fixture.own_archive, true).ok, "the move waits");
}

/// The Archive refreshes while a move of the original into a shared mailbox
/// sends the queued copy. The answer of the refresh does not have the copy.
#[test]
fn a_queued_copy_that_a_move_sends_during_a_refresh_keeps_its_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    let file =
        |to, moves| fixture.transfer_straight(fixture.own_inbox, to, &fixture.own_uid, moves);
    file(fixture.own_archive, false).expect_ok();
    // SAFETY: the summary of a live folder. The refresh then lists.
    unsafe { clear_summary_state(camel_folder_get_folder_summary(fixture.own_archive)) };

    let _push = fixture.server.hold_event_source();
    let gate = Arc::new(Gate::default());
    let client = Client::builder()
        .transport(DelayedDeliveryTransport::new(gate.clone(), "Email/query"))
        .connect(fixture.server.origin(), Credentials::none())
        .expect("connected");
    fixture
        .account
        .connect(MailSync::new(client, fixture.own_account.clone()));
    // An address, because a raw pointer does not go to another thread.
    let archive = fixture.own_archive as usize;
    let refreshing = std::thread::spawn(move || refresh(archive as *mut CamelFolder));
    gate.wait_for_start();
    let moved = file(fixture.shared_archive, true);
    gate.release();
    refreshing.join().expect("the refresh");

    moved.expect_ok();
    assert_eq!(listed(fixture.own_archive), [fixture.own_uid.as_str()]);
}

/// The same with a refresh that starts when the copy is on its way, and gets its
/// answer before the server has the copy.
#[test]
fn a_refresh_that_starts_while_a_move_sends_the_queued_copy_keeps_its_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    let file =
        |to, moves| fixture.transfer_straight(fixture.own_inbox, to, &fixture.own_uid, moves);
    file(fixture.own_archive, false).expect_ok();
    // SAFETY: the summary of a live folder. The refresh then lists.
    unsafe { clear_summary_state(camel_folder_get_folder_summary(fixture.own_archive)) };

    let _push = fixture.server.hold_event_source();
    let transport = FaultTransport::new();
    let faults = transport.handle();
    let answers = faults.swap_answers("Email/query", "Email/set");
    let client = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .expect("connected");
    fixture
        .account
        .connect(MailSync::new(client, fixture.own_account.clone()));
    // An address, because a raw pointer does not go to another thread.
    let archive = fixture.own_archive as usize;
    let refreshing = std::thread::spawn(move || {
        let deadline = Instant::now() + GATE_TIMEOUT;
        while faults.calls_seen("Email/set") == 0 {
            assert!(Instant::now() < deadline, "the copy did not go out");
            std::thread::sleep(Duration::from_millis(1));
        }
        refresh(archive as *mut CamelFolder);
    });
    let moved = file(fixture.shared_archive, true);
    answers.release_first();
    refreshing.join().expect("the refresh");

    moved.expect_ok();
    assert_eq!(listed(fixture.own_archive), [fixture.own_uid.as_str()]);
}

/// The Archive refreshes while the server refuses the queued copy. The changes
/// do not name the message, so only a full listing takes the row away.
#[test]
fn a_queued_copy_refused_during_a_refresh_does_not_leave_its_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    let file =
        |to, moves| fixture.transfer_straight(fixture.own_inbox, to, &fixture.own_uid, moves);
    file(fixture.own_archive, false).expect_ok();

    let _push = fixture.server.hold_event_source();
    let gate = Arc::new(Gate::default());
    let client = Client::builder()
        .transport(DelayedDeliveryTransport::new(gate.clone(), "Email/changes"))
        .connect(fixture.server.origin(), Credentials::none())
        .expect("connected");
    fixture
        .account
        .connect(MailSync::new(client, fixture.own_account.clone()));
    // An address, because a raw pointer does not go to another thread.
    let archive = fixture.own_archive as usize;
    let refreshing = std::thread::spawn(move || refresh(archive as *mut CamelFolder));
    gate.wait_for_start();
    fixture
        .server
        .fail_next_email_set_update(fixture.own_uid.clone(), "forbidden");
    let moved = file(fixture.shared_archive, true);
    gate.release();
    refreshing.join().expect("the refresh");

    assert!(!moved.ok, "the move went out without the copy");
    refresh(fixture.own_archive);
    assert_eq!(listed(fixture.own_archive), [""; 0]);
}

/// Another client destroys the message, and a refresh comes before the queued
/// filing goes out. No later change names the message again.
#[test]
fn a_queued_filing_of_a_destroyed_message_leaves_no_row() {
    for moves in [false, true] {
        let fixture = Fixture::start();
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(
                fixture.own_inbox,
                fixture.own_archive,
                &fixture.own_uid,
                moves,
            )
            .expect_ok();
        let account = fixture.own_account.clone();
        fixture.server.with_account_mut(account, |account| {
            account.emails.transaction(|emails| {
                emails.destroy(&fixture.own_uid);
            });
        });
        fixture.reconnect();
        let folders = [fixture.own_inbox, fixture.own_archive];
        for folder in folders {
            refresh(folder);
        }
        for folder in folders {
            synchronize(folder);
        }

        for folder in folders {
            refresh(folder);
        }

        let expected: [Vec<String>; 2] = [vec![], vec![]];
        assert_eq!(folders.map(listed), expected, "moves: {moves}");
    }
}

/// Another client files the message, and a refresh comes before the server
/// refuses the queued filing. No later change names the message again.
#[test]
fn a_refused_filing_shows_the_message_where_another_client_filed_it() {
    for (moves, to_archive) in [(false, false), (true, false), (false, true), (true, true)] {
        let fixture = Fixture::start();
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(
                fixture.own_inbox,
                fixture.own_archive,
                &fixture.own_uid,
                moves,
            )
            .expect_ok();
        let account = fixture.own_account.clone();
        fixture.server.with_account_mut(account, |account| {
            let place = match to_archive {
                true => fixture.own_archive_id.clone(),
                false => account.seed_mailbox("Projects", None),
            };
            account.emails.transaction(|emails| {
                let mut email = emails.get(&fixture.own_uid).expect("the message").clone();
                email.mailbox_ids = Some(BTreeMap::from([(place, true)]));
                emails.update(&fixture.own_uid, email);
            });
        });
        fixture.reconnect();
        let folders = [fixture.own_inbox, fixture.own_archive];
        for folder in folders {
            refresh(folder);
        }
        for folder in folders {
            fixture
                .server
                .fail_next_email_set_update(fixture.own_uid.clone(), "forbidden");
            synchronize(folder);
        }

        for folder in folders {
            refresh(folder);
        }

        let there = match to_archive {
            true => vec![fixture.own_uid.to_string()],
            false => vec![],
        };
        let expected = [vec![], there];
        assert_eq!(folders.map(listed), expected, "moves: {moves}");
    }
}

/// Another client files the message, a refresh skips the waiting rows, and then
/// the user moves the message back offline. No later change names it again.
#[test]
fn a_move_taken_back_after_another_client_filed_the_message_leaves_no_row() {
    for to_archive in [false, true] {
        let fixture = Fixture::start();
        let file = |from, to| fixture.transfer_straight(from, to, &fixture.own_uid, true);
        assert!(fixture.account.jmap().drop_connection());
        file(fixture.own_inbox, fixture.own_archive).expect_ok();
        let account = fixture.own_account.clone();
        fixture.server.with_account_mut(account, |account| {
            let place = match to_archive {
                true => fixture.own_archive_id.clone(),
                false => account.seed_mailbox("Projects", None),
            };
            account.emails.transaction(|emails| {
                let mut email = emails.get(&fixture.own_uid).expect("the message").clone();
                email.mailbox_ids = Some(BTreeMap::from([(place, true)]));
                emails.update(&fixture.own_uid, email);
            });
        });
        let folders = [fixture.own_inbox, fixture.own_archive];
        fixture.reconnect();
        for folder in folders {
            refresh(folder);
        }
        assert!(fixture.account.jmap().drop_connection());
        file(fixture.own_archive, fixture.own_inbox).expect_ok();

        fixture.reconnect();
        for folder in folders {
            refresh(folder);
        }

        let there = match to_archive {
            true => vec![fixture.own_uid.to_string()],
            false => vec![],
        };
        assert_eq!(folders.map(listed), [vec![], there]);
    }
}

/// Another client files the message into the Archive, and a refresh skips the waiting
/// row there. The user then moves the message on, and the server refuses that.
#[test]
fn a_refused_chain_shows_the_message_in_the_folder_between() {
    for moves in [false, true] {
        let fixture = Fixture::start();
        let later = open(&fixture.account, "Later");
        let file = |from, to, moves| fixture.transfer_straight(from, to, &fixture.own_uid, moves);
        refresh(fixture.own_archive);
        assert!(fixture.account.jmap().drop_connection());
        file(fixture.own_inbox, fixture.own_archive, moves).expect_ok();
        let account = fixture.own_account.clone();
        fixture.server.with_account_mut(account, |account| {
            account.emails.transaction(|emails| {
                let mut email = emails.get(&fixture.own_uid).expect("the message").clone();
                email.mailbox_ids = Some(BTreeMap::from([(fixture.own_archive_id.clone(), true)]));
                emails.update(&fixture.own_uid, email);
            });
        });
        let folders = [fixture.own_inbox, fixture.own_archive, later];
        fixture.reconnect();
        for folder in folders {
            refresh(folder);
        }
        assert!(fixture.account.jmap().drop_connection());
        file(fixture.own_archive, later, true).expect_ok();

        fixture.reconnect();
        for folder in folders {
            fixture
                .server
                .fail_next_email_set_update(fixture.own_uid.clone(), "forbidden");
            synchronize(folder);
        }
        for folder in folders {
            refresh(folder);
        }

        let there = vec![fixture.own_uid.to_string()];
        assert_eq!(
            folders.map(listed),
            [vec![], there, vec![]],
            "moves: {moves}"
        );
        // SAFETY: the reference that `open` gave.
        unsafe { g_object_unref(later.cast()) };
    }
}

/// Another client moves the message to the Archive, and a refresh skips the waiting row
/// of the Inbox. The queued copy then changes nothing that a delta names.
#[test]
fn a_queued_copy_of_a_message_that_left_does_not_keep_its_row() {
    for shared in [true, false] {
        let fixture = Fixture::start();
        let target = if shared {
            fixture.shared_archive
        } else {
            fixture.own_archive
        };
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(fixture.own_inbox, target, &fixture.own_uid, false)
            .expect_ok();
        let account = fixture.own_account.clone();
        fixture.server.with_account_mut(account, |account| {
            account.emails.transaction(|emails| {
                let mut email = emails.get(&fixture.own_uid).expect("the message").clone();
                email.mailbox_ids = Some(BTreeMap::from([(fixture.own_archive_id.clone(), true)]));
                emails.update(&fixture.own_uid, email);
            });
        });
        fixture.reconnect();
        let folders = [fixture.own_inbox, fixture.own_archive];
        for folder in folders {
            refresh(folder);
        }
        for folder in folders {
            assert!(synchronize(folder));
        }

        for folder in folders {
            refresh(folder);
        }

        let there = vec![fixture.own_uid.to_string()];
        assert_eq!(folders.map(listed), [vec![], there], "shared: {shared}");
    }
}

/// A copy into a shared mailbox waits on the row while the store has no
/// connection. When the user files the same row again after the reconnect,
/// the copy that waits goes first, then the new filing.
#[test]
fn a_held_copy_into_a_shared_mailbox_goes_first_when_the_row_is_filed_again() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            false,
        )
        .expect_ok();
    fixture.reconnect();

    fixture
        .transfer(
            fixture.own_inbox,
            fixture.own_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
        "the copy that waited must land in the mailbox of Bob"
    );
    assert_eq!(
        fixture.in_mailbox(&fixture.own_account, &fixture.own_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
        "the new move must land in the own Archive"
    );
    assert!(
        listed(fixture.own_inbox).is_empty(),
        "the row of the moved message must leave the Inbox"
    );
}

/// A crash after that must not leave the copy on disk.
#[test]
fn a_held_copy_that_went_first_leaves_the_summary_database() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    assert!(fixture.account.jmap().drop_connection());
    let file = |into| {
        fixture
            .transfer_straight(fixture.own_inbox, into, &fixture.own_uid, false)
            .expect_ok();
    };
    file(fixture.shared_archive);
    fixture.reconnect();
    file(fixture.own_archive);

    // The first store is still open, so nothing else has saved the row.
    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    let inbox = open(&restarted, "Inbox");
    let uid = CString::new(fixture.own_uid.as_str()).unwrap();
    // SAFETY: a live folder with its summary, a NUL-terminated uid, and the references
    // that `open` and the get took.
    let waiting = unsafe {
        let summary = camel_folder_get_folder_summary(inbox);
        let row = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!row.is_null(), "the row of the message");
        let waiting = pending_filing(row);
        g_object_unref(row.cast());
        g_object_unref(inbox.cast());
        waiting
    };
    assert_eq!(waiting, None, "the next start would send the copy again");
}

/// The row in the Inbox is the only record of the filing for Bob. A move of
/// an earlier copy in the own account must not write over it.
#[test]
fn a_held_filing_into_a_shared_mailbox_stays_when_an_earlier_copy_moves_on() {
    for (moves_to_bob, back) in [(false, false), (false, true), (true, false), (true, true)] {
        let fixture = Fixture::start();
        let later = open(&fixture.account, "Later");
        let last = match back {
            false => later,
            true => fixture.own_inbox,
        };
        assert!(fixture.account.jmap().drop_connection());
        for (from, to, moves) in [
            (fixture.own_inbox, fixture.own_archive, false),
            (fixture.own_inbox, fixture.shared_archive, moves_to_bob),
            (fixture.own_archive, last, true),
        ] {
            fixture
                .transfer_straight(from, to, &fixture.own_uid, moves)
                .expect_ok();
        }

        fixture.reconnect();
        for folder in [fixture.own_inbox, fixture.own_archive, later] {
            assert!(synchronize(folder));
        }
        // SAFETY: the reference that `open` took.
        unsafe { g_object_unref(later.cast()) };

        assert_eq!(
            fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
            vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
            "for Bob: {moves_to_bob} {back}"
        );
        assert!(
            fixture
                .in_mailbox(&fixture.own_account, &fixture.own_archive_id)
                .is_empty()
        );
        let stays = usize::from(back || !moves_to_bob);
        assert_eq!(
            listed(fixture.own_inbox).len(),
            stays,
            "{moves_to_bob} {back}"
        );
    }
}

/// Offline, the user copies a message, moves the original to Bob, and puts the copy
/// back. The move to Bob must not remove the message from the Inbox again.
#[test]
fn a_held_move_into_a_shared_mailbox_becomes_a_copy_when_the_message_comes_back() {
    for archive_first in [false, true] {
        let fixture = Fixture::start();
        assert!(fixture.account.jmap().drop_connection());
        for (from, to, moves) in [
            (fixture.own_inbox, fixture.own_archive, false),
            (fixture.own_inbox, fixture.shared_archive, true),
            (fixture.own_archive, fixture.own_inbox, false),
        ] {
            fixture
                .transfer_straight(from, to, &fixture.own_uid, moves)
                .expect_ok();
        }

        fixture.reconnect();
        if archive_first {
            assert!(synchronize(fixture.own_archive));
        }
        assert!(synchronize(fixture.own_inbox));
        assert!(synchronize(fixture.own_archive));

        let own = fixture.own_mailboxes();
        assert_eq!(own.len(), 1, "{archive_first}");
        assert_eq!(own[0].len(), 2, "{archive_first}: {own:?}");
        assert_eq!(listed(fixture.own_inbox).len(), 1, "{archive_first}");
        assert_eq!(
            fixture
                .in_mailbox(&fixture.shared_account, &fixture.shared_archive_id)
                .len(),
            1,
            "{archive_first}"
        );
    }
}

/// A copy in a second folder waits on the row there. The move into the shared
/// mailbox must not remove the original from the server before that copy lands.
#[test]
fn a_held_move_into_a_shared_mailbox_keeps_a_queued_copy_of_the_message() {
    for moves_on in [false, true] {
        for first in 0..3 {
            let fixture = Fixture::start();
            let later = open(&fixture.account, "Later");
            assert!(fixture.account.jmap().drop_connection());
            let mut steps = vec![
                (fixture.own_inbox, fixture.own_archive, false),
                (fixture.own_inbox, fixture.shared_archive, true),
            ];
            if moves_on {
                steps.push((fixture.own_archive, later, true));
            }
            for (from, to, moves) in steps {
                fixture
                    .transfer_straight(from, to, &fixture.own_uid, moves)
                    .expect_ok();
            }

            fixture.reconnect();
            let folders = [fixture.own_inbox, fixture.own_archive, later];
            for index in 0..3 {
                assert!(synchronize(folders[(first + index) % 3]));
            }
            let kept: Vec<_> = {
                let state = fixture.server.state();
                let state = state.lock().unwrap();
                let own = state.account(&fixture.own_account).unwrap();
                own.emails
                    .iter()
                    .map(|(_, email)| email.mailbox_ids.clone().unwrap_or_default())
                    .collect()
            };
            let rows = folders.map(|folder| listed(folder).len());
            // SAFETY: the reference that `open` took.
            unsafe { g_object_unref(later.cast()) };

            let case = format!("moves on: {moves_on}, first: {first}");
            assert_eq!(kept.len(), 1, "{case}");
            assert_eq!(kept[0].len(), 1, "{case}");
            assert_eq!(
                kept[0].contains_key(&fixture.own_archive_id),
                !moves_on,
                "{case}"
            );
            assert_eq!(rows, [0, usize::from(!moves_on), usize::from(moves_on)]);
            assert_eq!(
                fixture
                    .in_mailbox(&fixture.shared_account, &fixture.shared_archive_id)
                    .len(),
                1,
                "{case}"
            );
        }
    }
}

/// The server fails while the queued copy goes out. The move into the shared
/// mailbox then waits too, and both land on the next try.
#[test]
fn a_held_move_into_a_shared_mailbox_waits_when_a_queued_copy_does_not_land() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    for (to, moves) in [(fixture.own_archive, false), (fixture.shared_archive, true)] {
        fixture
            .transfer_straight(fixture.own_inbox, to, &fixture.own_uid, moves)
            .expect_ok();
    }

    fixture.reconnect();
    let landed = || {
        let own = fixture.in_mailbox(&fixture.own_account, &fixture.own_archive_id);
        let shared = fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id);
        (own.len(), shared.len())
    };
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);
    assert!(!synchronize(fixture.own_inbox));
    assert_eq!(landed(), (0, 0));

    assert!(synchronize(fixture.own_inbox));
    assert_eq!(landed(), (1, 1));
}

/// The user moves the original online, before a queued copy goes out. One of
/// the two copies waits only on the row of its own folder.
#[test]
fn a_move_into_a_shared_mailbox_sends_the_queued_copies_first() {
    for copies in 1..=2 {
        let fixture = Fixture::start();
        let later = open(&fixture.account, "Later");
        assert!(fixture.account.jmap().drop_connection());
        for to in [fixture.own_archive, later].into_iter().take(copies) {
            fixture
                .transfer_straight(fixture.own_inbox, to, &fixture.own_uid, false)
                .expect_ok();
        }

        fixture.reconnect();
        fixture
            .transfer_straight(
                fixture.own_inbox,
                fixture.shared_archive,
                &fixture.own_uid,
                true,
            )
            .expect_ok();
        let kept = fixture.own_mailboxes();
        let rows = [fixture.own_inbox, fixture.own_archive, later].map(|f| listed(f).len());
        let shared = fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id);
        // SAFETY: the reference that `open` took.
        unsafe { g_object_unref(later.cast()) };

        assert_eq!(kept.len(), 1, "{copies} copies: the message is lost");
        assert!(kept[0].contains_key(&fixture.own_archive_id));
        assert_eq!(kept[0].len(), copies);
        assert_eq!(rows, [0, 1, copies - 1]);
        assert_eq!(shared.len(), 1);
    }
}

/// The server fails while the queued copy goes out. The move reports it and
/// changes nothing, and the next try does both.
#[test]
fn a_move_into_a_shared_mailbox_fails_when_a_queued_copy_does_not_land() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.own_archive,
            &fixture.own_uid,
            false,
        )
        .expect_ok();

    fixture.reconnect();
    let to_shared = || {
        fixture.transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
    };
    let landed = || {
        let own = fixture.in_mailbox(&fixture.own_account, &fixture.own_archive_id);
        let shared = fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id);
        (own.len(), shared.len())
    };
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);
    assert!(!to_shared().ok);
    assert_eq!(landed(), (0, 0));
    assert_eq!(listed(fixture.own_inbox).len(), 1);

    to_shared().expect_ok();
    assert_eq!(landed(), (1, 1));
}

/// The server refuses the queued copy for good. The move fails with that
/// reason and the message stays. The move after that has no copy to wait for.
#[test]
fn a_refused_queued_copy_stops_one_move_into_a_shared_mailbox() {
    let fixture = Fixture::start();
    let later = open(&fixture.account, "Later");
    assert!(fixture.account.jmap().drop_connection());
    for to in [fixture.own_archive, later] {
        fixture
            .transfer_straight(fixture.own_inbox, to, &fixture.own_uid, false)
            .expect_ok();
    }
    fixture.reconnect();
    let to_shared = || {
        fixture.transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
    };
    let shared = || {
        fixture
            .in_mailbox(&fixture.shared_account, &fixture.shared_archive_id)
            .len()
    };

    // One refusal for each of the two copies.
    for _ in 0..2 {
        fixture
            .server
            .fail_next_email_set_update(fixture.own_uid.clone(), "forbidden");
        let moved = to_shared();
        assert!(!moved.ok);
        assert!(moved.message().contains("forbidden"), "{}", moved.message());
        assert_eq!((shared(), fixture.own_mailboxes().len()), (0, 1));
    }
    to_shared().expect_ok();
    let own = fixture.own_mailboxes();
    // SAFETY: the reference that `open` took.
    unsafe { g_object_unref(later.cast()) };
    assert_eq!((shared(), own.len()), (1, 0));
}

/// The look at the other folders does not list a folder that was never open,
/// also for a move that waited for the connection.
#[test]
fn a_move_into_a_shared_mailbox_lists_no_other_folder() {
    for offline in [false, true] {
        let fixture = Fixture::start();
        if offline {
            assert!(fixture.account.jmap().drop_connection());
        }
        let listings = || {
            let calls = fixture.server.method_calls();
            calls.iter().filter(|call| *call == "Email/query").count()
        };
        let before = listings();
        fixture
            .transfer_straight(
                fixture.own_inbox,
                fixture.shared_archive,
                &fixture.own_uid,
                true,
            )
            .expect_ok();
        if offline {
            fixture.reconnect();
            assert!(synchronize(fixture.own_inbox));
        }
        let shared = fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id);
        assert_eq!(shared.len(), 1);
        // The held move looks one time for a copy that already landed.
        let own = usize::from(offline);
        assert_eq!(listings(), before + own, "offline: {offline}");
    }
}

/// The copy that waits on the row is refused after the reconnect. A new
/// filing of the row then fails with that reason, and does not go to the
/// server: the user sees why, and the message stays where it is.
#[test]
fn a_refused_held_copy_stops_the_next_filing_of_the_row() {
    let fixture = Fixture::start_with(MockServer::builder().reject_email_import("overQuota"));
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            false,
        )
        .expect_ok();
    fixture.reconnect();

    let moved = fixture.transfer(
        fixture.own_inbox,
        fixture.own_archive,
        &fixture.own_uid,
        true,
    );

    assert!(!moved.ok, "a filing behind a refused copy worked");
    assert!(
        moved.message().contains("overQuota"),
        "the error must give the reason of the server: {}",
        moved.message()
    );
    assert!(
        fixture
            .in_mailbox(&fixture.own_account, &fixture.own_archive_id)
            .is_empty(),
        "the new move must not reach the server"
    );
    assert_eq!(
        listed(fixture.own_inbox),
        vec![fixture.own_uid.to_string()],
        "the row must stay in the Inbox"
    );
}

/// A queued move puts a row in the destination folder before the server
/// has the message there. While the store has no connection, a move of that
/// row into a shared mailbox is refused: the message is not in that mailbox
/// on the server yet.
#[test]
fn an_offline_move_of_the_row_a_queued_move_placed_into_a_shared_mailbox_is_refused() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.own_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    assert_eq!(
        listed(fixture.own_archive),
        vec![fixture.own_uid.to_string()],
        "the queued move must show the row in the Archive"
    );

    let onward = fixture.transfer_straight(
        fixture.own_archive,
        fixture.shared_archive,
        &fixture.own_uid,
        true,
    );

    assert!(
        !onward.ok,
        "a move of a row the server has not filed worked"
    );
    fixture.reconnect();
    assert!(synchronize(fixture.own_archive), "the replay failed");
    assert_eq!(
        fixture.in_mailbox(&fixture.own_account, &fixture.own_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
        "the first move must still land in the own Archive"
    );
    assert!(
        fixture
            .in_mailbox(&fixture.shared_account, &fixture.shared_archive_id)
            .is_empty(),
        "the refused move must not reach the mailbox of Bob"
    );
}

/// The copy in the other account takes the keywords that the server has. Thus
/// the queued move waits when the keyword change of its row did not land.
#[test]
fn a_held_move_waits_for_the_keyword_change_of_its_row() {
    let fixture = Fixture::start();
    set_flagged(fixture.own_inbox, &fixture.own_uid);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    fixture.reconnect();
    fixture.delay_keyword_change();

    assert!(!synchronize(fixture.own_inbox), "the server was busy");
    assert!((0..2).any(|_| synchronize(fixture.own_inbox)));

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(
            print(&fixture.own_raw),
            vec!["$flagged".to_owned(), "$seen".to_owned()]
        )],
        "the moved message must keep the flag of the user"
    );
    assert!(!fixture.has_message(&fixture.own_account, &fixture.own_uid));
}

/// Sets the flag of the user on the row of `uid`.
fn set_flagged(folder: *mut CamelFolder, uid: &Id) {
    let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder that has a summary, a NUL-terminated uid alive
    // across the call, and a row reference that is released here.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the folder has no row for the message");
        camel_message_info_set_flags(info, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FLAGGED);
        g_object_unref(info.cast());
    }
}

/// A second filing of the row sends the held move first. The move must still
/// take the flag that the user set.
#[test]
fn a_held_move_that_a_second_filing_sends_keeps_the_flag() {
    let fixture = Fixture::start();
    set_flagged(fixture.own_inbox, &fixture.own_uid);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    fixture.reconnect();

    fixture.transfer(
        fixture.own_inbox,
        fixture.shared_inbox,
        &fixture.own_uid,
        true,
    );

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(
            print(&fixture.own_raw),
            vec!["$flagged".to_owned(), "$seen".to_owned()]
        )],
    );
}

/// The same for a copy in the account of the message, which needs no write of
/// the flag for itself.
#[test]
fn a_held_move_that_a_copy_in_the_same_account_sends_keeps_the_flag() {
    let fixture = Fixture::start();
    set_flagged(fixture.own_inbox, &fixture.own_uid);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    fixture.reconnect();

    fixture.transfer(
        fixture.own_inbox,
        fixture.own_archive,
        &fixture.own_uid,
        false,
    );

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(
            print(&fixture.own_raw),
            vec!["$flagged".to_owned(), "$seen".to_owned()]
        )],
    );
}

/// When the flag does not land, the held move must not go out without it.
#[test]
fn a_held_move_stays_when_the_flag_before_it_fails() {
    let fixture = Fixture::start();
    set_flagged(fixture.own_inbox, &fixture.own_uid);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    fixture.reconnect();
    fixture.delay_keyword_change();

    let second = fixture.transfer(
        fixture.own_inbox,
        fixture.shared_inbox,
        &fixture.own_uid,
        true,
    );

    assert!(!second.message().is_empty(), "the user sees the failure");
    assert!(fixture.has_message(&fixture.own_account, &fixture.own_uid));
    assert!((0..2).any(|_| synchronize(fixture.own_inbox)));
    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(
            print(&fixture.own_raw),
            vec!["$flagged".to_owned(), "$seen".to_owned()]
        )],
    );
}

/// The same when a second filing of the row sends the held move.
#[test]
fn a_second_filing_sends_the_held_move_after_a_refused_keyword_change() {
    let fixture = Fixture::start();
    set_flagged(fixture.own_inbox, &fixture.own_uid);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    fixture.reconnect();
    fixture.refuse_keyword_change();

    fixture.transfer(
        fixture.own_inbox,
        fixture.own_archive,
        &fixture.own_uid,
        false,
    );

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
    );
}

/// A keyword change that the server refuses for good must not hold the move.
#[test]
fn a_held_move_does_not_wait_for_a_refused_keyword_change() {
    let fixture = Fixture::start();
    set_flagged(fixture.own_inbox, &fixture.own_uid);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(
            fixture.own_inbox,
            fixture.shared_archive,
            &fixture.own_uid,
            true,
        )
        .expect_ok();
    fixture.reconnect();
    fixture.refuse_keyword_change();

    assert!(!synchronize(fixture.own_inbox), "the user sees the refusal");

    assert_eq!(
        fixture.in_mailbox(&fixture.shared_account, &fixture.shared_archive_id),
        vec![(print(&fixture.own_raw), vec!["$seen".to_owned()])],
    );
    assert!(!fixture.has_message(&fixture.own_account, &fixture.own_uid));
}
