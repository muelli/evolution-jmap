// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A push refresh pass that starts after the session of its store is gone.
//!
//! The worker of a push refresh holds a strong reference to the store, but a
//! store holds only a weak reference to its session. When the last session
//! reference goes during a pass, each `camel_folder_changed` of that pass finds
//! no session. Camel then logs a critical, loses the change, and the pass
//! continues on a store whose owner has released it.
//!
//! This file is its own test binary, because the log handler below is global
//! to the process.

mod common;

use std::ffi::CString;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::Account;
use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelStore, camel_folder_refresh_info_sync,
    camel_service_ref_session, camel_store_get_folder_sync,
};
use glib_sys::{
    G_LOG_LEVEL_CRITICAL, GError, GFALSE, GLogLevelFlags, g_log_set_handler, gchar, gpointer,
};
use gobject_sys::{g_object_ref, g_object_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::push::{Work, run_pass};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::mail::role;

/// The number of criticals that Camel logged.
static CRITICALS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn count_critical(
    _domain: *const gchar,
    _level: GLogLevelFlags,
    _message: *const gchar,
    _data: gpointer,
) {
    CRITICALS.fetch_add(1, Ordering::SeqCst);
}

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

/// Tells if the session of `store` is gone within 10 seconds.
///
/// The first push connect starts a pass on a detached worker, and `stop_push`
/// does not join it. That pass holds the session until it ends, so the
/// session can outlive the account for a short time.
fn session_goes(store: *mut CamelStore) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        // SAFETY: a live store, held by the caller. A NULL return means the
        // session is gone; a session that remains is released at once.
        let session = unsafe { camel_service_ref_session(store.cast()) };
        if session.is_null() {
            return true;
        }
        // SAFETY: the reference that `camel_service_ref_session` gave.
        unsafe { g_object_unref(session.cast()) };
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_pass_after_the_session_is_gone_reports_no_change() {
    // SAFETY: the domain is a static string, and the handler has the
    // signature of a `GLogFunc`.
    unsafe {
        g_log_set_handler(
            c"camel".as_ptr(),
            G_LOG_LEVEL_CRITICAL,
            Some(count_critical),
            ptr::null_mut(),
        )
    };
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let inbox_id = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_mailbox("Inbox", Some(role::INBOX))
    };
    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let inbox = open(&account, "Inbox");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours and an out-parameter that is NULL.
    let refreshed = unsafe { camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error) };
    assert_ne!(refreshed, GFALSE, "the inbox would not refresh");
    // Only the pass below may refresh: no push worker runs at the same time.
    account.jmap().stop_push();

    // A message arrives, so the next pass has a change to report.
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .deliver_email(EmailSeed::new(
                inbox_id,
                ("Bob", "bob@example.com"),
                "Lunch?",
                "One o'clock.",
                "2026-01-15T09:30:00Z",
            ));
    }

    // The worker's reference: the store lives on, the session does not.
    let store = account.store;
    // SAFETY: a live store; the reference is released at the end.
    unsafe { g_object_ref(store.cast()) };
    drop(account);
    assert!(
        session_goes(store),
        "the session must be gone for this test"
    );

    // SAFETY: a live store, held by this test for the call.
    unsafe {
        run_pass(
            store,
            Work {
                refresh_messages: true,
                check_folder_list: true,
            },
        )
    };

    // SAFETY: the references this test took above.
    unsafe {
        g_object_unref(inbox.cast());
        g_object_unref(store.cast());
    }
    assert_eq!(
        CRITICALS.load(Ordering::SeqCst),
        0,
        "the pass reported changes to a store with no session"
    );
}
