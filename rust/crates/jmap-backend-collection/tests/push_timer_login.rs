// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests for the push timer of `crate::follow_push` during a login.
//
// A timer that fires while a login runs must not cancel that login. It starts
// a new burst instead, and the timer of that burst logs in after the login.
// This binary has its own process, because the test runs the default main
// context, where the push timer fires.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ACCEPTED, EBackend, EBackendClass, ENamedParameters,
    ESourceAuthenticationResult, e_backend_get_type, e_backend_schedule_authenticate,
    e_backend_set_online, e_named_parameters_free, e_named_parameters_get, e_named_parameters_new,
    e_named_parameters_set, e_source_new_with_uid,
};
use gio_sys::{GCancellable, GTlsCertificateFlags, g_cancellable_is_cancelled};
use glib_sys::{GError, GFALSE, GTRUE, g_main_context_iteration, gchar, gpointer};
use gobject_sys::{g_object_new, g_object_unref, g_type_register_static_simple};
use jmap_backend_collection::follow_push::{DEBOUNCE, install, push_for_test};
use jmap_backend_collection::refresh::{login_runs, remember_login};

mod common;
use common::with_timeout_duration;

/// The user of the login that the user starts. It blocks until the test
/// releases it.
const TYPED_USER: &str = "typed-user";
/// The user of the last accepted login, which a refresh gives again.
const KEPT_USER: &str = "kept-user";

/// The user name of each `authenticate_sync` call, in order.
static LOGINS: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());

/// The state of the blocked login: started, released, and then whether EDS
/// cancelled it.
#[derive(Default)]
struct Blocked {
    started: bool,
    released: bool,
    cancelled: Option<bool>,
}

static BLOCKED: Mutex<Blocked> = Mutex::new(Blocked {
    started: false,
    released: false,
    cancelled: None,
});
static BLOCKED_CHANGED: Condvar = Condvar::new();

/// Records the user. The login of [`TYPED_USER`] marks itself as running, as
/// the `authenticate_sync` of the collection backend does, and blocks.
unsafe extern "C" fn record_login(
    backend: *mut EBackend,
    credentials: *const ENamedParameters,
    _out_certificate_pem: *mut *mut gchar,
    _out_certificate_errors: *mut GTlsCertificateFlags,
    cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) -> ESourceAuthenticationResult {
    // SAFETY: EDS gives a live backend and cancellable for the call.
    let _running = unsafe { login_runs(backend, cancellable) };
    // SAFETY: EDS gives a live `ENamedParameters` or NULL.
    let user = unsafe { user_of(credentials) };
    let blocks = user.as_deref() == Some(TYPED_USER);
    LOGINS.lock().unwrap().push(user);
    if blocks {
        let mut blocked = BLOCKED.lock().unwrap();
        blocked.started = true;
        BLOCKED_CHANGED.notify_all();
        while !blocked.released {
            blocked = BLOCKED_CHANGED.wait(blocked).unwrap();
        }
        // SAFETY: EDS gives a live cancellable for the call.
        blocked.cancelled = Some(unsafe { g_cancellable_is_cancelled(cancellable) } != GFALSE);
        BLOCKED_CHANGED.notify_all();
    }
    E_SOURCE_AUTHENTICATION_ACCEPTED
}

/// The `username` of `credentials`.
///
/// # Safety
///
/// `credentials` must be NULL or a live `ENamedParameters`.
unsafe fn user_of(credentials: *const ENamedParameters) -> Option<String> {
    if credentials.is_null() {
        return None;
    }
    // SAFETY: the contract above. The value is `(transfer none)`.
    let value = unsafe { e_named_parameters_get(credentials, c"username".as_ptr()) };
    // SAFETY: NULL or a NUL-terminated string that `credentials` owns.
    (!value.is_null()).then(|| {
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    })
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib gives the class struct of the type below.
    let class = unsafe { &mut *class.cast::<EBackendClass>() };
    class.authenticate_sync = Some(record_login);
}

fn recording_backend_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: a unique type name and the exact sizes of the parent structs.
        unsafe {
            g_type_register_static_simple(
                e_backend_get_type(),
                c"JmapCollectionTestPushTimerBackend".as_ptr(),
                size_of::<EBackendClass>() as u32,
                Some(class_init),
                size_of::<EBackend>() as u32,
                None,
                0,
            )
        }
    })
}

/// New credentials with `user`. Free them with `e_named_parameters_free`.
fn credentials(user: &str) -> *mut ENamedParameters {
    let user = CString::new(user).unwrap();
    // SAFETY: a new parameters object; the setter copies the string.
    unsafe {
        let credentials = e_named_parameters_new();
        e_named_parameters_set(credentials, c"username".as_ptr(), user.as_ptr());
        credentials
    }
}

/// Runs the default main context until `done` or until `limit` passes.
fn run_until(limit: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while !done() && Instant::now() < end {
        // SAFETY: the default main context; this test is its only user.
        unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) };
        thread::sleep(Duration::from_millis(20));
    }
}

fn logins() -> Vec<Option<String>> {
    LOGINS.lock().unwrap().clone()
}

#[test]
fn a_push_timer_during_a_login_does_not_cancel_it_and_logs_in_after_it() {
    with_timeout_duration(Duration::from_secs(30), || {
        // SAFETY: a new source with no backing file and no registry, and a
        // registered `EBackend` subclass with "source" as its construct-only
        // property. The list ends with NULL.
        let (source, backend) = unsafe {
            let source = e_source_new_with_uid(
                c"push-timer-login".as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let backend = g_object_new(
                recording_backend_type(),
                c"source".as_ptr(),
                source,
                ptr::null::<gchar>(),
            )
            .cast::<EBackend>();
            (source, backend)
        };
        assert!(!source.is_null() && !backend.is_null());
        // SAFETY: a live backend. EDS copies the credentials for its thread.
        unsafe {
            e_backend_set_online(backend, GTRUE);
            install(backend);
            let kept = credentials(KEPT_USER);
            remember_login(backend, kept, E_SOURCE_AUTHENTICATION_ACCEPTED);
            e_named_parameters_free(kept);
            let typed = credentials(TYPED_USER);
            e_backend_schedule_authenticate(backend, typed);
            e_named_parameters_free(typed);
        }
        let mut blocked = BLOCKED.lock().unwrap();
        while !blocked.started {
            blocked = BLOCKED_CHANGED.wait(blocked).unwrap();
        }
        drop(blocked);

        // The timer of this push fires during the login.
        // SAFETY: a live backend after `install`.
        unsafe { push_for_test(backend) };
        run_until(DEBOUNCE + Duration::from_millis(800), || false);
        assert_eq!(
            logins(),
            vec![Some(TYPED_USER.to_owned())],
            "the push timer logged in during the login"
        );

        let mut blocked = BLOCKED.lock().unwrap();
        blocked.released = true;
        BLOCKED_CHANGED.notify_all();
        while blocked.cancelled.is_none() {
            blocked = BLOCKED_CHANGED.wait(blocked).unwrap();
        }
        assert_eq!(
            blocked.cancelled,
            Some(false),
            "the push timer cancelled the login that the user started"
        );
        drop(blocked);

        // The new burst logs in with the kept credentials after the login.
        run_until(DEBOUNCE * 3, || logins().len() >= 2);
        // One burst gives one login, so no third one follows.
        run_until(DEBOUNCE + Duration::from_millis(800), || logins().len() > 2);
        assert_eq!(
            logins(),
            vec![Some(TYPED_USER.to_owned()), Some(KEPT_USER.to_owned())],
            "not exactly one login after the login that ran"
        );

        // SAFETY: the references of this test.
        unsafe {
            g_object_unref(backend.cast());
            g_object_unref(source.cast());
        }
    });
}
