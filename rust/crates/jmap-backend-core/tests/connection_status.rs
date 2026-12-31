// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the connection status of a source after a connect that failed.

use std::ptr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ERROR, E_SOURCE_CONNECTION_STATUS_CONNECTED,
    E_SOURCE_CONNECTION_STATUS_CONNECTING, E_SOURCE_CONNECTION_STATUS_DISCONNECTED,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY, ESource,
    ESourceConnectionStatus, e_source_authentication_set_host, e_source_authentication_set_port,
    e_source_get_connection_status, e_source_get_extension, e_source_new_with_uid,
    e_source_security_set_secure, e_source_set_connection_status,
};
use glib_sys::{
    G_SOURCE_REMOVE, GFALSE, g_clear_error, g_idle_add, g_main_context_iteration, gboolean,
    gpointer,
};
use gobject_sys::g_object_unref;
use jmap_backend_core::connect::{Collection, ConnectError, connect_with};
use jmap_client::Error;

/// Longer than the wait of the product code.
const LONG_ENOUGH: Duration = Duration::from_millis(1500);

/// The tests use the default main context, and only one thread can run it.
fn main_context() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs the default main context for `time`, or until `done`.
fn run_main_context(time: Duration, done: impl Fn() -> bool) {
    let end = Instant::now() + time;
    while Instant::now() < end && !done() {
        // SAFETY: NULL is the default context.
        unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) };
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Source(*mut ESource);

impl Source {
    fn new() -> Self {
        // SAFETY: the source owns its extensions, and the setters copy the strings.
        unsafe {
            let source =
                e_source_new_with_uid(c"status".as_ptr(), ptr::null_mut(), ptr::null_mut());
            assert!(!source.is_null());
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), 1);
            let security = e_source_get_extension(source, E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(security.cast(), GFALSE);
            Self(source)
        }
    }

    fn status(&self) -> ESourceConnectionStatus {
        // SAFETY: a live source.
        unsafe { e_source_get_connection_status(self.0) }
    }

    fn set_status(&self, status: ESourceConnectionStatus) {
        // SAFETY: a live source.
        unsafe { e_source_set_connection_status(self.0, status) };
    }

    fn connect(&self, open: impl FnOnce() -> Result<(), ConnectError>) -> bool {
        let mut auth_result = E_SOURCE_AUTHENTICATION_ERROR;
        let mut error = ptr::null_mut();
        // SAFETY: a live source, NULL credentials and cancellable, and two writable out-parameters.
        unsafe {
            let opened = connect_with(
                Collection::Calendar,
                self.0,
                ptr::null(),
                ptr::null_mut(),
                &mut auth_result,
                &mut error,
                |_config, _credentials| open(),
            );
            g_clear_error(&mut error);
            opened.is_some()
        }
    }

    /// A connect that fails. Then the status of an earlier step comes back from the registry.
    fn fail_with_a_late_status(&self) {
        let refused = || Err(ConnectError::Client(Error::Transport("refused".to_owned())));
        assert!(!self.connect(refused));
        self.set_status(E_SOURCE_CONNECTION_STATUS_CONNECTING);
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: this struct owns one reference.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// The login of the account skips a source that is "connecting" for good.
#[test]
fn a_failed_connect_does_not_stay_connecting() {
    let _context = main_context();
    let source = Source::new();
    source.fail_with_a_late_status();
    run_main_context(LONG_ENOUGH, || {
        source.status() != E_SOURCE_CONNECTION_STATUS_CONNECTING
    });
    assert_eq!(source.status(), E_SOURCE_CONNECTION_STATUS_DISCONNECTED);
}

/// EDS copies the status from the registry in an idle callback.
unsafe extern "C" fn copy_connecting(source: gpointer) -> gboolean {
    // SAFETY: the test keeps the source alive while it runs the main loop.
    unsafe { e_source_set_connection_status(source.cast(), E_SOURCE_CONNECTION_STATUS_CONNECTING) };
    G_SOURCE_REMOVE
}

/// The main loop was busy, so the check and the late status are due together.
#[test]
fn a_status_that_waits_for_the_main_loop_comes_before_the_check() {
    let _context = main_context();
    let source = Source::new();
    assert!(!source.connect(|| Err(ConnectError::Client(Error::Transport("refused".to_owned())))));
    // SAFETY: `source` lives until the end of the test, after the main loop runs.
    unsafe { g_idle_add(Some(copy_connecting), source.0.cast()) };
    std::thread::sleep(LONG_ENOUGH);
    run_main_context(LONG_ENOUGH, || false);
    assert_eq!(source.status(), E_SOURCE_CONNECTION_STATUS_DISCONNECTED);
}

#[test]
fn a_connect_that_runs_stays_connecting() {
    let _context = main_context();
    let source = Source::new();
    source.fail_with_a_late_status();
    let opened = source.connect(|| {
        run_main_context(LONG_ENOUGH, || false);
        assert_eq!(source.status(), E_SOURCE_CONNECTION_STATUS_CONNECTING);
        Ok(())
    });
    assert!(opened);
    run_main_context(LONG_ENOUGH, || false);
    assert_eq!(source.status(), E_SOURCE_CONNECTION_STATUS_CONNECTING);
}

#[test]
fn a_status_that_is_not_connecting_stays() {
    let _context = main_context();
    let source = Source::new();
    source.fail_with_a_late_status();
    source.set_status(E_SOURCE_CONNECTION_STATUS_CONNECTED);
    run_main_context(LONG_ENOUGH, || false);
    assert_eq!(source.status(), E_SOURCE_CONNECTION_STATUS_CONNECTED);
}

#[test]
fn a_source_can_go_before_the_check() {
    let _context = main_context();
    let source = Source::new();
    source.fail_with_a_late_status();
    drop(source);
    run_main_context(LONG_ENOUGH, || false);
}
