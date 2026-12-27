// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A move, a copy, a delete and "Empty Trash" of many messages.
//!
//! One request carries the filing of many messages, and a removal needs one
//! read and one write for many messages. Each promise of the single request
//! stays: one refusal does not stop the other messages, a message that is in
//! a second mailbox is not destroyed, and an undelete before the write counts.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    CamelMessageInfo, camel_folder_expunge_sync, camel_folder_get_folder_summary,
    camel_folder_refresh_info_sync, camel_folder_summary_check_uid, camel_folder_summary_get,
    camel_folder_transfer_messages_to_sync, camel_message_info_set_flags,
    camel_store_get_folder_sync,
};
use glib_sys::{
    GError, GFALSE, GPtrArray, g_clear_error, g_ptr_array_add, g_ptr_array_free, g_ptr_array_new,
    gboolean,
};
use gobject_sys::g_object_unref;
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{AccountState, EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::{Email, role};

mod common;
use common::Account;
use common::race::{DelayedDeliveryTransport, Gate};

/// An open, refreshed inbox with some messages, and an open archive. The server sends no
/// push, so no refresh runs beside the test.
struct Fixture {
    server: MockServer,
    _account: Account,
    inbox: *mut CamelFolder,
    archive: *mut CamelFolder,
    inbox_id: Id,
    archive_id: Id,
    trash_id: Option<Id>,
    uids: Vec<Id>,
}

impl Fixture {
    /// An account with no trash, so a delete destroys.
    fn start(messages: usize) -> Self {
        Self::with_client(messages, false, |origin| {
            Client::connect(origin, Credentials::none()).expect("connected")
        })
    }

    fn with_trash(messages: usize) -> Self {
        Self::with_client(messages, true, |origin| {
            Client::connect(origin, Credentials::none()).expect("connected")
        })
    }

    fn with_client(messages: usize, trash: bool, connect: impl FnOnce(&str) -> Client) -> Self {
        let server = MockServer::builder().without_event_source().start();
        let account_id = server.account_id();
        let (inbox_id, archive_id, trash_id, uids) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let mailbox = account.seed_mailbox("Inbox", Some(role::INBOX));
            let archive = account.seed_mailbox("Archive", Some(role::ARCHIVE));
            let trash = trash.then(|| account.seed_mailbox("Trash", Some(role::TRASH)));
            let uids = (0..messages)
                .map(|_| {
                    account.seed_email(EmailSeed::new(
                        mailbox.clone(),
                        ("Bob", "bob@example.com"),
                        "Lunch?",
                        "One o'clock.",
                        "2026-01-15T09:30:00Z",
                    ))
                })
                .collect();
            (mailbox, archive, trash, uids)
        };
        let account = Account::open();
        account.connect(MailSync::new(connect(server.origin()), account_id));

        let inbox = open(&account, c"Inbox");
        let archive = open(&account, c"Archive");
        Self {
            server,
            _account: account,
            inbox,
            archive,
            inbox_id,
            archive_id,
            trash_id,
            uids,
        }
    }

    /// Calls `f` with the summary row of `uid`, then releases the row.
    fn with_row<T>(&self, uid: &Id, f: impl FnOnce(*mut CamelMessageInfo) -> T) -> T {
        let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
        // SAFETY: a live folder that has a summary, and a NUL-terminated uid
        // alive across the call. The row reference is released after `f`.
        unsafe {
            let summary = camel_folder_get_folder_summary(self.inbox);
            let info = camel_folder_summary_get(summary, uid.as_ptr());
            assert!(!info.is_null(), "the inbox has no row for the message");
            let result = f(info);
            g_object_unref(info.cast());
            result
        }
    }

    fn set_flag(&self, uid: &Id, flag: u32) {
        self.write_flag(uid, flag, flag);
    }

    fn clear_flag(&self, uid: &Id, flag: u32) {
        self.write_flag(uid, flag, 0);
    }

    fn write_flag(&self, uid: &Id, flag: u32, value: u32) {
        // SAFETY: a live row that `with_row` holds a reference to.
        self.with_row(uid, |info| unsafe {
            camel_message_info_set_flags(info, flag, value);
        });
    }

    fn mark_all(&self, flag: u32) {
        for uid in &self.uids {
            self.set_flag(uid, flag);
        }
    }

    /// The messages that have a row in the inbox.
    fn rows(&self) -> Vec<Id> {
        let has_row = |uid: &&Id| {
            let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
            // SAFETY: a live folder that has a summary, and a NUL-terminated uid.
            unsafe {
                let summary = camel_folder_get_folder_summary(self.inbox);
                camel_folder_summary_check_uid(summary, uid.as_ptr()) != GFALSE
            }
        };
        self.uids.iter().filter(has_row).cloned().collect()
    }

    /// Calls `f` with the account on the server.
    fn on_server<T>(&self, f: impl FnOnce(&mut AccountState) -> T) -> T {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        f(state.account_mut(&self.server.account_id()).unwrap())
    }

    /// The messages that `mailbox` holds on the server.
    fn filed_in(&self, mailbox: &Id) -> Vec<Id> {
        self.on_server(|account| {
            let filed = |uid: &&Id| {
                let email = account.emails.get(uid);
                let mailboxes = email.and_then(|email| email.mailbox_ids.as_ref());
                mailboxes.is_some_and(|mailboxes| mailboxes.contains_key(mailbox))
            };
            self.uids.iter().filter(filed).cloned().collect()
        })
    }

    /// The number of messages that the server holds as read.
    fn read_on_server(&self) -> usize {
        self.on_server(|account| {
            let read = |email: &Email| {
                let keywords = email.keywords.as_ref();
                keywords.is_some_and(|keywords| keywords.contains_key("$seen"))
            };
            account
                .emails
                .iter()
                .filter(|(_, email)| read(email))
                .count()
        })
    }

    fn file_in_archive_too(&self, uid: &Id) {
        self.on_server(|account| {
            let mut email = account.emails.get(uid).unwrap().clone();
            let mailboxes = email.mailbox_ids.get_or_insert_default();
            mailboxes.insert(self.archive_id.clone(), true);
            account
                .emails
                .transaction(|emails| emails.update(uid, email));
        });
    }

    fn all_but(&self, index: usize) -> Vec<Id> {
        let mut rest = self.uids.clone();
        rest.remove(index);
        rest
    }

    /// The method calls that `f` causes, without the listing of the folders.
    fn calls(&self, f: impl FnOnce()) -> Vec<String> {
        let before = self.server.method_calls().len();
        f();
        let mut calls = self.server.method_calls().split_off(before);
        calls.retain(|call| call != "Mailbox/get");
        calls
    }

    /// Moves or copies all messages from the inbox into the archive.
    fn transfer(&self, moving: bool) -> Result<(), String> {
        let uids: Vec<CString> = self
            .uids
            .iter()
            .map(|uid| CString::new(uid.as_str()).expect("a uid with no NUL"))
            .collect();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: two live folders of one store, an array of NUL-terminated
        // uids alive across the call, and a writable, NULL out-parameter.
        unsafe {
            let array: *mut GPtrArray = g_ptr_array_new();
            for uid in &uids {
                g_ptr_array_add(array, uid.as_ptr().cast_mut().cast());
            }
            let ok = camel_folder_transfer_messages_to_sync(
                self.inbox,
                array,
                self.archive,
                gboolean::from(moving),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            );
            g_ptr_array_free(array, glib_sys::GTRUE);
            answer(ok, error)
        }
    }

    fn expunge(&self) -> Result<(), String> {
        expunge(self.inbox)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the two references that `with_client` took.
        unsafe {
            g_object_unref(self.archive.cast());
            g_object_unref(self.inbox.cast());
        }
    }
}

/// The folder at `path`, opened and refreshed.
fn open(account: &Account, path: &CStr) -> *mut CamelFolder {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path, a live folder
    // from it, and an out-parameter that is writable and currently NULL.
    unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!folder.is_null(), "{path:?} would not open");
        let ok = camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error);
        assert_ne!(ok, GFALSE, "{path:?} would not refresh");
        folder
    }
}

fn expunge(folder: *mut CamelFolder) -> Result<(), String> {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        let ok = camel_folder_expunge_sync(folder, ptr::null_mut(), &mut error);
        answer(ok, error)
    }
}

/// The answer of a Camel call, with the text of its error.
///
/// # Safety
///
/// If `ok` is `FALSE`, `error` must be an owned `GError`.
unsafe fn answer(ok: gboolean, mut error: *mut GError) -> Result<(), String> {
    if ok != GFALSE {
        return Ok(());
    }
    // SAFETY: the contract above. The message is NUL-terminated.
    unsafe {
        let text = CStr::from_ptr((*error).message).to_string_lossy();
        let text = text.into_owned();
        g_clear_error(&mut error);
        Err(text)
    }
}

#[test]
fn a_move_of_many_messages_takes_a_few_requests() {
    let fixture = Fixture::start(250);

    let calls = fixture.calls(|| fixture.transfer(true).expect("moved"));

    assert_eq!(calls, ["Email/set"; 3], "100 messages go in one request");
    assert_eq!(fixture.filed_in(&fixture.archive_id), fixture.uids);
    assert_eq!(fixture.filed_in(&fixture.inbox_id), []);
    assert_eq!(fixture.rows(), []);
}

#[test]
fn a_copy_of_many_messages_takes_a_few_requests() {
    let fixture = Fixture::start(120);

    let calls = fixture.calls(|| fixture.transfer(false).expect("copied"));

    assert_eq!(calls, ["Email/set"; 2]);
    assert_eq!(fixture.filed_in(&fixture.archive_id), fixture.uids);
    assert_eq!(fixture.filed_in(&fixture.inbox_id), fixture.uids);
    assert_eq!(fixture.rows(), fixture.uids);
}

/// The row is the only record of a click, so the click goes to the server
/// before the move takes the row away.
#[test]
fn a_move_of_many_messages_sends_their_flags_first() {
    let fixture = Fixture::start(120);
    fixture.mark_all(CAMEL_MESSAGE_SEEN);

    let calls = fixture.calls(|| fixture.transfer(true).expect("moved"));

    assert_eq!(calls, ["Email/set"; 4]);
    assert_eq!(fixture.filed_in(&fixture.inbox_id), []);
    assert_eq!(fixture.read_on_server(), 120);
}

/// The message whose flag the server refuses keeps its row, and stays.
#[test]
fn a_refused_flag_keeps_only_its_own_message_from_the_move() {
    let fixture = Fixture::start(3);
    fixture.set_flag(&fixture.uids[1], CAMEL_MESSAGE_SEEN);
    for _ in 0..2 {
        fixture
            .server
            .fail_next_email_set_update(fixture.uids[1].clone(), "tooManyKeywords");
    }

    let message = fixture.transfer(true).expect_err("a refused flag");

    assert!(message.contains("tooManyKeywords"), "{message}");
    assert_eq!(fixture.filed_in(&fixture.archive_id), fixture.all_but(1));
    assert_eq!(fixture.rows(), [fixture.uids[1].clone()]);
}

/// The server refuses the flag one time. The move must not go without it,
/// because the row is the only record of the click.
#[test]
fn a_flag_refused_one_time_goes_again_before_the_move() {
    let fixture = Fixture::start(3);
    fixture.set_flag(&fixture.uids[1], CAMEL_MESSAGE_SEEN);
    fixture
        .server
        .fail_next_email_set_update(fixture.uids[1].clone(), "tooManyKeywords");

    fixture.transfer(true).expect("moved");

    assert_eq!(fixture.filed_in(&fixture.archive_id), fixture.uids);
    assert_eq!(fixture.read_on_server(), 1, "the move lost the click");
}

#[test]
fn a_refused_move_does_not_stop_the_others_in_its_request() {
    let fixture = Fixture::start(3);
    fixture
        .server
        .fail_next_email_set_update(fixture.uids[1].clone(), "forbidden");

    let mut outcome = Ok(());
    let calls = fixture.calls(|| outcome = fixture.transfer(true));

    assert_eq!(calls, ["Email/set"]);
    let message = outcome.expect_err("the user must know about the refusal");
    assert!(message.contains("forbidden"), "{message}");
    assert_eq!(fixture.filed_in(&fixture.archive_id), fixture.all_but(1));
    assert_eq!(fixture.rows(), [fixture.uids[1].clone()]);
}

#[test]
fn a_refused_request_moves_each_message_alone() {
    let fixture = Fixture::start(3);
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);

    fixture.transfer(true).expect("the single moves landed");

    assert_eq!(fixture.filed_in(&fixture.archive_id), fixture.uids);
    assert_eq!(fixture.rows(), []);
}

#[test]
fn a_busy_server_gets_no_single_moves() {
    let fixture = Fixture::start(3);
    fixture
        .server
        .fail_next_method_with_status("Email/set", 503);

    let calls = fixture.calls(|| {
        fixture.transfer(true).expect_err("the server was busy");
    });

    assert_eq!(calls, ["Email/set"]);
    assert_eq!(fixture.rows(), fixture.uids, "no message moved");
}

#[test]
fn a_delete_of_many_messages_takes_a_few_requests() {
    let fixture = Fixture::start(250);
    fixture.mark_all(CAMEL_MESSAGE_DELETED);

    let calls = fixture.calls(|| fixture.expunge().expect("expunged"));

    assert_eq!(calls, ["Email/get", "Email/set"].repeat(3));
    assert_eq!(fixture.on_server(|account| account.emails.len()), 0);
    assert_eq!(fixture.rows(), []);
}

#[test]
fn many_deleted_messages_move_into_the_trash_in_a_few_requests() {
    let fixture = Fixture::with_trash(120);
    fixture.mark_all(CAMEL_MESSAGE_DELETED);
    let trash = fixture.trash_id.clone().expect("a trash");
    let shared = &fixture.uids[7];
    fixture.file_in_archive_too(shared);

    let calls = fixture.calls(|| fixture.expunge().expect("expunged"));

    assert_eq!(calls, ["Email/get", "Email/set"].repeat(2));
    assert_eq!(fixture.filed_in(&trash), fixture.all_but(7));
    assert_eq!(
        fixture.filed_in(&fixture.archive_id),
        std::slice::from_ref(shared)
    );
    assert_eq!(fixture.filed_in(&fixture.inbox_id), []);
    assert_eq!(fixture.rows(), []);
}

/// One request holds each kind of row. Only the message whose last mailbox is
/// this one is destroyed.
#[test]
fn an_expunge_destroys_no_message_of_a_second_mailbox() {
    let fixture = Fixture::start(4);
    fixture.mark_all(CAMEL_MESSAGE_DELETED);
    let [shared, gone, refused, last] = &fixture.uids[..] else {
        panic!("four messages");
    };
    fixture.file_in_archive_too(shared);
    fixture.on_server(|account| assert!(account.destroy_email(gone)));
    fixture
        .server
        .fail_next_email_set_destroy(refused.clone(), "forbidden");

    let mut outcome = Ok(());
    let calls = fixture.calls(|| outcome = fixture.expunge());

    assert_eq!(calls, ["Email/get", "Email/set"]);
    let message = outcome.expect_err("the user must know about the refusal");
    assert!(message.contains("forbidden"), "{message}");
    assert_eq!(
        fixture.filed_in(&fixture.archive_id),
        std::slice::from_ref(shared)
    );
    assert_eq!(
        fixture.filed_in(&fixture.inbox_id),
        std::slice::from_ref(refused)
    );
    assert!(fixture.on_server(|account| account.emails.get(last).is_none()));
    assert_eq!(fixture.rows(), std::slice::from_ref(refused));
}

#[test]
fn a_refused_request_removes_each_message_alone() {
    let fixture = Fixture::start(3);
    fixture.mark_all(CAMEL_MESSAGE_DELETED);
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);

    fixture.expunge().expect("the single removals landed");

    assert_eq!(fixture.on_server(|account| account.emails.len()), 0);
    assert_eq!(fixture.rows(), []);
}

#[test]
fn a_busy_server_gets_no_single_removals() {
    let fixture = Fixture::start(3);
    fixture.mark_all(CAMEL_MESSAGE_DELETED);
    fixture
        .server
        .fail_next_method_with_status("Email/set", 503);

    let calls = fixture.calls(|| {
        fixture.expunge().expect_err("the server was busy");
    });

    assert_eq!(calls, ["Email/get", "Email/set"]);
    assert_eq!(fixture.rows(), fixture.uids);
}

/// A raw folder pointer, sent to the walking thread.
struct FolderPtr(*mut CamelFolder);
// SAFETY: the test joins the thread before it releases the folder, and every
// use goes through the thread-safe vfunc dispatch of Camel.
unsafe impl Send for FolderPtr {}

/// The fixture and the answer of an expunge of `messages` rows, with
/// `meanwhile` run while the answer to the first `method` is held.
fn expunge_while(
    messages: usize,
    method: &'static str,
    meanwhile: impl FnOnce(&Fixture),
) -> (Fixture, Result<(), String>) {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let refreshed = Arc::new(AtomicBool::new(false));
    let armed = Arc::clone(&refreshed);
    let fixture = Fixture::with_client(messages, false, |origin| {
        Client::builder()
            .transport(ArmedTransport {
                armed,
                gated: DelayedDeliveryTransport::new(held, method),
                plain: UreqTransport::default(),
            })
            .connect(origin, Credentials::none())
            .expect("connected")
    });
    fixture.mark_all(CAMEL_MESSAGE_DELETED);
    refreshed.store(true, Ordering::SeqCst);

    let walked = FolderPtr(fixture.inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        expunge(walked.0)
    });
    gate.wait_for_start();
    meanwhile(&fixture);
    gate.release();
    let answer = walk.join().expect("the walking thread panicked");
    (fixture, answer)
}

/// Uses the gate only after the test armed it: the listing also reads.
struct ArmedTransport {
    armed: Arc<AtomicBool>,
    gated: DelayedDeliveryTransport,
    plain: UreqTransport,
}

impl Transport for ArmedTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        match self.armed.load(Ordering::SeqCst) {
            true => self.gated.execute(request),
            false => self.plain.execute(request),
        }
    }
}

#[test]
fn an_undelete_between_the_read_and_the_write_keeps_the_message() {
    let (fixture, answer) = expunge_while(3, "Email/get", |fixture| {
        fixture.clear_flag(&fixture.uids[1], CAMEL_MESSAGE_DELETED);
    });

    answer.expect("expunged");
    assert_eq!(
        fixture.filed_in(&fixture.inbox_id),
        [fixture.uids[1].clone()]
    );
    assert_eq!(fixture.rows(), [fixture.uids[1].clone()]);
}

/// A different client files a message into a second mailbox after the read.
/// The server refuses the request, and the next read sees both mailboxes.
#[test]
fn a_mailbox_that_another_client_adds_after_the_read_keeps_the_message() {
    let (fixture, answer) = expunge_while(3, "Email/get", |fixture| {
        fixture.file_in_archive_too(&fixture.uids[1]);
    });

    answer.expect("expunged");
    assert_eq!(
        fixture.filed_in(&fixture.archive_id),
        [fixture.uids[1].clone()]
    );
    assert_eq!(fixture.on_server(|account| account.emails.len()), 1);
    assert_eq!(fixture.rows(), []);
}
