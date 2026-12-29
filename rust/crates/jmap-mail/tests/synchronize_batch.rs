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
    camel_folder_summary_get, camel_folder_summary_get_unread_count, camel_folder_synchronize_sync,
    camel_message_info_get_flags, camel_message_info_get_folder_flagged,
    camel_message_info_get_user_flag, camel_message_info_set_flags,
    camel_message_info_set_user_flag, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_clear_error};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultTransport};

mod common;
use common::Account;
use common::race::{DelayedDeliveryTransport, Gate};
use common::signals::{Context, alerts, watch_alerts};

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

    /// The rows that Evolution shows with `flag`.
    fn shown_with(&self, flag: u32) -> Vec<Id> {
        let has = |uid: &&Id| {
            // SAFETY: a live row that `with_row` holds a reference to.
            self.with_row(uid, |info| unsafe {
                camel_message_info_get_flags(info) & flag != 0
            })
        };
        self.uids.iter().filter(has).cloned().collect()
    }

    /// The number of unread messages that Evolution shows for the folder.
    fn unread(&self) -> u32 {
        // SAFETY: a live folder that has a summary.
        unsafe {
            camel_folder_summary_get_unread_count(camel_folder_get_folder_summary(self.inbox))
        }
    }

    fn refuse_next_change(&self, uid: &Id, error_type: &str) {
        self.server
            .fail_next_email_set_update(uid.clone(), error_type);
    }

    fn refresh(&self) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is
        // writable and currently NULL.
        let ok = unsafe {
            camel_folder_refresh_info_sync(self.inbox, ptr::null_mut(), &mut error) != GFALSE
        };
        assert!(ok, "the inbox would not refresh");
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

    let writes = fixture.writes(|| fixture.refresh());

    assert_eq!(writes, 2);
    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), []);
}

#[test]
fn a_refused_change_does_not_stop_the_others_in_its_request() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[1], "tooManyKeywords");

    let mut outcome = Ok(());
    let writes = fixture.writes(|| outcome = fixture.synchronize());

    assert_eq!(writes, 1);
    let message = outcome.expect_err("the user must know about the refusal");
    assert!(message.contains("tooManyKeywords"), "{message}");
    assert_eq!(fixture.read_on_server(), fixture.all_but(1));
}

/// No retry changes such a refusal. The row shows what the server holds, and
/// the folder synchronises again.
#[test]
fn a_change_that_the_server_refuses_for_good_is_undone() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    // SAFETY: a live row that `with_row` holds a reference to, and a
    // NUL-terminated name.
    fixture.with_row(&fixture.uids[1], |info| unsafe {
        camel_message_info_set_user_flag(info, c"holiday".as_ptr(), GTRUE);
    });
    fixture.refuse_next_change(&fixture.uids[1], "tooManyKeywords");

    fixture
        .synchronize()
        .expect_err("the user must know about the refusal");

    assert_eq!(fixture.shown_with(CAMEL_MESSAGE_SEEN), fixture.all_but(1));
    assert_eq!(fixture.unread(), 1);
    // SAFETY: the same as above.
    let labelled = fixture.with_row(&fixture.uids[1], |info| unsafe {
        camel_message_info_get_user_flag(info, c"holiday".as_ptr()) != GFALSE
    });
    assert!(!labelled, "the refused label stays on the message");
    assert_eq!(fixture.waiting(), []);
    let writes = fixture.writes(|| fixture.synchronize().expect("nothing waits"));
    assert_eq!(writes, 0);
}

/// The error of the call holds one reason. The other changes are undone too, so
/// the user must know about them.
#[test]
fn each_reason_of_a_refusal_for_good_reaches_the_user() {
    let context = Context::push();
    let fixture = Fixture::start(5);
    watch_alerts(fixture._account.store);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[0], "tooManyKeywords");
    fixture.refuse_next_change(&fixture.uids[1], "forbidden");
    fixture.refuse_next_change(&fixture.uids[2], "forbidden");
    fixture.refuse_next_change(&fixture.uids[3], "tooManyKeywords");

    let message = fixture.synchronize().expect_err("a refusal");

    // The order of the rows is not fixed.
    let alerts = alerts(&context);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0].contains("“Inbox”"), "{alerts:?}");
    for reason in ["tooManyKeywords", "forbidden"] {
        let told = message.matches(reason).count() + alerts[0].matches(reason).count();
        assert_eq!(told, 1, "{reason} in {message:?} and {alerts:?}");
    }
}

/// A failure that a retry can fix must not hide a change that is undone.
#[test]
fn a_refusal_for_good_after_a_failure_for_now_reaches_the_user() {
    let context = Context::push();
    let fixture = Fixture::start(3);
    watch_alerts(fixture._account.store);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[0], "rateLimit");
    fixture.refuse_next_change(&fixture.uids[1], "tooManyKeywords");

    let message = fixture.synchronize().expect_err("a refusal");

    // The order of the rows is not fixed.
    let mut told = alerts(&context);
    told.push(message);
    assert!(
        told.iter().any(|text| text.contains("tooManyKeywords")),
        "{told:?}"
    );
}

/// A change that waits is not lost, so the first reason is enough.
#[test]
fn two_failures_for_now_give_no_alert() {
    let context = Context::push();
    let fixture = Fixture::start(3);
    watch_alerts(fixture._account.store);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[0], "rateLimit");
    fixture.refuse_next_change(&fixture.uids[1], "overQuota");

    fixture.synchronize().expect_err("a refusal");

    assert_eq!(alerts(&context), Vec::<String>::new());
}

#[test]
fn a_change_that_the_server_can_take_later_stays() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[1], "rateLimit");

    fixture
        .synchronize()
        .expect_err("the user must know about the refusal");

    assert_eq!(fixture.shown_with(CAMEL_MESSAGE_SEEN), fixture.uids);
    assert_eq!(fixture.waiting(), [fixture.uids[1].clone()]);
    fixture.synchronize().expect("synchronised");
    assert_eq!(fixture.read_on_server(), fixture.uids);
}

/// A refresh reports no refusal, so it must not undo the change silently.
#[test]
fn a_refresh_leaves_a_refused_change_to_the_synchronisation() {
    let fixture = Fixture::start(3);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[1], "forbidden");

    fixture.refresh();

    assert_eq!(fixture.shown_with(CAMEL_MESSAGE_SEEN), fixture.uids);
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

/// A fixture whose server answers the next `Email/set` only after the release
/// of the gate.
fn gated(messages: usize) -> (Fixture, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let fixture = Fixture::with_client(messages, |origin| {
        Client::builder()
            .transport(DelayedDeliveryTransport::new(held, "Email/set"))
            .connect(origin, Credentials::none())
            .expect("connected")
    });
    (fixture, gate)
}

/// Synchronises the inbox, and calls `click` during the request.
fn synchronize_with(fixture: &Fixture, gate: &Gate, click: impl FnOnce()) -> Result<(), String> {
    let walked = FolderPtr(fixture.inbox);
    let walk = thread::spawn(move || {
        // Named again so the closure captures the whole `Send` wrapper.
        let walked = walked;
        synchronize(walked.0)
    });
    gate.wait_for_start();
    click();
    gate.release();
    walk.join().expect("the walking thread panicked")
}

/// Only the row that the user changed during the request keeps its mark.
#[test]
fn a_click_during_the_request_keeps_only_its_own_row_waiting() {
    let (fixture, gate) = gated(3);
    fixture.mark_all_read();

    synchronize_with(&fixture, &gate, || {
        fixture.set_flag(&fixture.uids[1], CAMEL_MESSAGE_FLAGGED);
    })
    .expect("synchronised");

    assert_eq!(fixture.read_on_server(), fixture.uids);
    assert_eq!(fixture.waiting(), [fixture.uids[1].clone()]);
}

/// Only the refused change goes. The next synchronisation sends the click.
#[test]
fn a_click_during_a_refused_request_stays() {
    let (fixture, gate) = gated(3);
    fixture.mark_all_read();
    fixture.refuse_next_change(&fixture.uids[1], "tooManyKeywords");

    synchronize_with(&fixture, &gate, || {
        fixture.set_flag(&fixture.uids[1], CAMEL_MESSAGE_FLAGGED);
    })
    .expect_err("the user must know about the refusal");

    let clicked = [fixture.uids[1].clone()];
    assert_eq!(fixture.shown_with(CAMEL_MESSAGE_SEEN), fixture.all_but(1));
    assert_eq!(fixture.shown_with(CAMEL_MESSAGE_FLAGGED), clicked);
    assert_eq!(fixture.waiting(), clicked);

    fixture.synchronize().expect("synchronised");
    assert_eq!(fixture.read_on_server(), fixture.all_but(1));
    assert_eq!(fixture.waiting(), []);
}

/// One lost answer is for all rows of the request.
#[test]
fn marks_that_the_user_takes_back_after_a_lost_answer_are_gone() {
    let transport = FaultTransport::new();
    let faults = transport.handle();
    let fixture = Fixture::with_client(3, |origin| {
        (Client::builder().transport(transport))
            .connect(origin, Credentials::none())
            .expect("connected")
    });
    fixture.mark_all_read();
    faults.on_next("Email/set", Fault::DropResponse);
    assert!(fixture.synchronize().is_err());
    assert_eq!(fixture.read_on_server(), fixture.uids);

    for uid in &fixture.uids[1..] {
        // SAFETY: a live row that `with_row` holds a reference to.
        fixture.with_row(uid, |info| unsafe {
            camel_message_info_set_flags(info, CAMEL_MESSAGE_SEEN, 0);
        });
    }
    fixture.synchronize().expect("synchronized");

    assert_eq!(fixture.read_on_server(), fixture.uids[..1]);
    assert_eq!(fixture.waiting(), []);
}
