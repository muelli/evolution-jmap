// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// A delete whose destroy got no answer goes to the server after the next login.
// The tests call the `authenticate_sync` vfunc on a real backend with a real
// registry server object, against the mock server. No D-Bus is necessary.

use std::time::{Duration, Instant};

use eds_sys::{ESource, e_source_get_enabled, e_source_ref_main_context, e_source_set_enabled};
use glib_sys::{
    GFALSE, g_main_context_acquire, g_main_context_iteration, g_main_context_release,
    g_main_context_unref,
};
use jmap_collection_sync::pending::Due;
use jmap_mock::MockServer;

mod common;
use common::with_timeout_duration;

#[path = "common/account.rs"]
mod account;
use account::{Account, port_of};

/// A delete of `child` whose undo window ended while the server gave no answer.
fn leave_pending(child: *mut ESource, login: &str) {
    // SAFETY: a live child source.
    unsafe {
        jmap_config::pending_delete_server::write(child, login);
        jmap_config::pending_delete::write(child, Due::from_stamp(1));
        e_source_set_enabled(child, GFALSE);
    }
}

/// Whether `child` is on, and waits for no delete. The worker changes both in the context of
/// the source, and EDS reads them with no lock, so the test holds that context for the read.
/// No other thread runs the context, so the test also runs what the worker left in its queue.
fn is_shown(child: *mut ESource) -> bool {
    // SAFETY: a live child source. The reference to its context ends after the last use, and
    // the release belongs to the acquire before it.
    unsafe {
        let context = e_source_ref_main_context(child);
        let mut shown = false;
        if g_main_context_acquire(context) != GFALSE {
            while g_main_context_iteration(context, GFALSE) != GFALSE {}
            shown = e_source_get_enabled(child) != GFALSE
                && jmap_config::pending_delete::read(child).is_none();
            g_main_context_release(context);
        }
        g_main_context_unref(context);
        shown
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn calendars(server: &MockServer) -> usize {
    let state = server.state();
    let mut state = state.lock().expect("the state of the mock");
    let account = state
        .account_mut(&server.account_id())
        .expect("the account of the mock");
    account.calendars.len()
}

fn mock_with_two_calendars() -> MockServer {
    let server = MockServer::builder().start();
    {
        let state = server.state();
        let mut state = state.lock().expect("the state of the mock");
        let account = state
            .account_mut(&server.account_id())
            .expect("the account of the mock");
        account.seed_calendar("Personal", true);
        account.seed_calendar("Work", false);
    }
    server
}

#[test]
fn a_login_sends_the_delete_that_got_no_answer() {
    with_timeout_duration(Duration::from_secs(30), || {
        let server = mock_with_two_calendars();
        let port = port_of(&server);
        let account = Account::new("jmap-pending-login", port);
        account.log_in();
        leave_pending(
            account.calendar("Work").as_ptr(),
            &format!("@127.0.0.1:{port}"),
        );

        account.log_in();

        wait_until("the calendar is still on the server", || {
            calendars(&server) == 1
        });
    });
}

/// The id of the deleted calendar is the id of a different calendar on the new
/// server.
#[test]
fn a_login_to_a_different_server_deletes_nothing_and_shows_the_calendar() {
    with_timeout_duration(Duration::from_secs(30), || {
        let server = mock_with_two_calendars();
        let account = Account::new("jmap-pending-moved", port_of(&server));
        account.log_in();
        let work = account.calendar("Work");
        leave_pending(work.as_ptr(), "@old.example.com:0");

        account.log_in();

        wait_until("the calendar stays hidden", || is_shown(work.as_ptr()));
        assert_eq!(calendars(&server), 2);
    });
}

/// The registry process starts, or the network is back, before the undo window
/// ends. The login must not end the window.
#[test]
fn a_login_in_the_undo_window_deletes_nothing() {
    with_timeout_duration(Duration::from_secs(30), || {
        let server = mock_with_two_calendars();
        let account = Account::new("jmap-pending-window", port_of(&server));
        account.log_in();
        let work = account.calendar("Work");
        account.delete(work.as_ptr());
        // SAFETY: a live child source.
        let login = unsafe { jmap_config::pending_delete_server::read(work.as_ptr()) };
        let expected = format!("@127.0.0.1:{}", port_of(&server));
        assert_eq!(login, Some(expected), "the login of the delete");

        account.log_in();

        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(calendars(&server), 2);
    });
}
