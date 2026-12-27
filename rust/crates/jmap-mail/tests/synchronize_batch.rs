// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `synchronize_sync` with many changed rows.
//!
//! One request carries the keyword changes of many messages. Each promise of
//! the single write stays: one refusal does not stop the other rows, a
//! message that is gone is no failure, and a click during the request stays
//! on the work list.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::thread;

use eds_sys::{
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    CamelMessageInfo, camel_folder_get_folder_summary, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_folder_synchronize_sync, camel_message_info_get_folder_flagged,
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

/// An open, refreshed inbox with some unread messages. The server sends no
/// push, so no refresh runs beside the test.
struct Fixture {
    server: MockServer,
    _account: Account,
    inbox: *mut CamelFolder,
    uids: Vec<Id>,
}

impl Fixture {
    fn start(messages: usize) -> Self {
        Self::with_client(messages, |origin| {
            Client::connect(origin, Credentials::none()).expect("connected")
        })
    }

    fn with_client(messages: usize, connect: impl FnOnce(&str) -> Client) -> Self {
        let server = MockServer::builder().without_event_source().start();
        let account_id = server.account_id();
        let uids = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let mailbox = account.seed_mailbox("Inbox", Some(role::INBOX));
            (0..messages)
                .map(|_| {
                    account.seed_email(EmailSeed::new(
                        mailbox.clone(),
                        ("Bob", "bob@example.com"),
                        "Lunch?",
                        "One o'clock.",
                        "2026-01-15T09:30:00Z",
                    ))
                })
                .collect()
        };
        let account = Account::open();
        account.connect(MailSync::new(connect(server.origin()), account_id));

        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live store of ours, a NUL-terminated path, a live folder
        // from it, and an out-parameter that is writable and currently NULL.
        let inbox = unsafe {
            let inbox = camel_store_get_folder_sync(
                account.store,
                c"Inbox".as_ptr(),
                CAMEL_STORE_FOLDER_NONE,
                ptr::null_mut(),
                &mut error,
            );
            assert!(!inbox.is_null(), "the inbox would not open");
            assert_ne!(
                camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
                GFALSE,
                "the inbox would not refresh"
            );
            inbox
        };
        Self {
            server,
            _account: account,
            inbox,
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
        // SAFETY: a live row that `with_row` holds a reference to.
        self.with_row(uid, |info| unsafe {
            camel_message_info_set_flags(info, flag, flag);
        });
    }

    fn mark_all_read(&self) {
        for uid in &self.uids {
            self.set_flag(uid, CAMEL_MESSAGE_SEEN);
        }
    }

    /// The rows that still wait for the server.
    fn waiting(&self) -> Vec<Id> {
        let waits = |uid: &&Id| {
            // SAFETY: a live row that `with_row` holds a reference to.
            self.with_row(uid, |info| unsafe {
                camel_message_info_get_folder_flagged(info) != GFALSE
            })
        };
        self.uids.iter().filter(waits).cloned().collect()
    }

    /// The messages that the server holds as read.
    fn read_on_server(&self) -> Vec<Id> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let read = |uid: &&Id| {
            let email = account.emails.get(uid);
            email.is_some_and(|email| {
                let keywords = email.keywords.as_ref();
                keywords.is_some_and(|keywords| keywords.contains_key("$seen"))
            })
        };
        self.uids.iter().filter(read).cloned().collect()
    }

    fn all_but(&self, index: usize) -> Vec<Id> {
        let mut rest = self.uids.clone();
        rest.remove(index);
        rest
    }

    /// The number of `Email/set` calls that `f` causes.
    fn writes(&self, f: impl FnOnce()) -> usize {
        let before = self.server.method_calls().len();
        f();
        let calls = self.server.method_calls();
        let writes = calls[before..].iter().filter(|call| *call == "Email/set");
        writes.count()
    }

    fn synchronize(&self) -> Result<(), String> {
        synchronize(self.inbox)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the one reference that `with_client` took.
        unsafe { g_object_unref(self.inbox.cast()) };
    }
}

fn synchronize(folder: *mut CamelFolder) -> Result<(), String> {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL. A failed call sets an error with a message.
    unsafe {
        if camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error) != GFALSE {
            return Ok(());
        }
        let text = CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned();
        g_clear_error(&mut error);
        Err(text)
    }
}

#[test]
fn many_changed_rows_go_to_the_server_in_a_few_requests() {
    let fixture = Fixture::start(250);
    fixture.mark_all_read();

    let writes = fixture.writes(|| fixture.synchronize().expect("synchronised"));

    assert_eq!(writes, 3, "100 changes go in one request");
    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), []);
}

/// The refresh sends the queued changes first, by the same path.
#[test]
fn a_refresh_sends_many_queued_changes_in_a_few_requests() {
    let fixture = Fixture::start(120);
    fixture.mark_all_read();

    let writes = fixture.writes(|| {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is
        // writable and currently NULL.
        let ok = unsafe {
            camel_folder_refresh_info_sync(fixture.inbox, ptr::null_mut(), &mut error) != GFALSE
        };
        assert!(ok, "the inbox would not refresh");
    });

    assert_eq!(writes, 2);
    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), []);
}

#[test]
fn a_refused_change_does_not_stop_the_others_in_its_request() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    fixture
        .server
        .fail_next_email_set_update(fixture.uids[1].clone(), "tooManyKeywords");

    let mut outcome = Ok(());
    let writes = fixture.writes(|| outcome = fixture.synchronize());

    assert_eq!(writes, 1);
    let message = outcome.expect_err("the user must know about the refusal");
    assert!(message.contains("tooManyKeywords"), "{message}");
    assert_eq!(fixture.read_on_server(), fixture.all_but(1));
    assert_eq!(fixture.waiting(), [fixture.uids[1].clone()]);
}

#[test]
fn a_message_that_is_gone_does_not_fail_the_others_in_its_request() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&fixture.server.account_id()).unwrap();
        assert!(account.destroy_email(&fixture.uids[1]));
    }

    let writes = fixture.writes(|| fixture.synchronize().expect("synchronised"));

    assert_eq!(writes, 1);
    assert_eq!(fixture.read_on_server(), fixture.all_but(1));
    assert_eq!(fixture.waiting(), []);
}

/// A server can refuse a full request because of one object in it. Then each
/// change goes alone, so that only the bad one waits.
#[test]
fn a_refused_request_is_sent_again_as_single_changes() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);

    fixture.synchronize().expect("the single changes landed");

    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), []);
}

/// A busy server must not get one request for each message.
#[test]
fn a_busy_server_gets_no_single_changes() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    fixture
        .server
        .fail_next_method_with_status("Email/set", 503);

    let writes = fixture.writes(|| {
        fixture.synchronize().expect_err("the server was busy");
    });

    assert_eq!(writes, 1, "the server gets one request");
    assert_eq!(fixture.waiting(), fixture.uids, "each change waits");

    fixture.synchronize().expect("synchronised");
    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), []);
}

/// A raw folder pointer, sent to the walking thread.
struct FolderPtr(*mut CamelFolder);
// SAFETY: the test joins the thread before it releases the folder, and every
// use goes through the thread-safe vfunc dispatch of Camel.
unsafe impl Send for FolderPtr {}

/// Only the row that the user changed during the request keeps its mark.
#[test]
fn a_click_during_the_request_keeps_only_its_own_row_waiting() {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let fixture = Fixture::with_client(3, |origin| {
        Client::builder()
            .transport(DelayedDeliveryTransport::new(held, "Email/set"))
            .connect(origin, Credentials::none())
            .expect("connected")
    });
    fixture.mark_all_read();

    let walked = FolderPtr(fixture.inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        synchronize(walked.0)
    });
    gate.wait_for_start();
    fixture.set_flag(&fixture.uids[1], CAMEL_MESSAGE_FLAGGED);
    gate.release();
    walk.join()
        .expect("the walking thread panicked")
        .expect("synchronised");

    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), [fixture.uids[1].clone()]);
}
