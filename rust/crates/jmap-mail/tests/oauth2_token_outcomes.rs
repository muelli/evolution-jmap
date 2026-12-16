// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests what `oauth2::access_token` makes of each answer that the session can
// give for a token fetch. A plain `CamelSession` has no token vfunc. Thus a
// subclass sets one, and the uid of the store chooses the answer.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eds_sys::{
    CAMEL_AUTHENTICATION_ERROR, CamelService, CamelSession, CamelSessionClass,
    camel_service_get_uid, camel_session_get_type,
};
use gio_sys::{
    G_IO_ERROR_CONNECTION_REFUSED, G_IO_ERROR_TIMED_OUT, GCancellable, g_cancellable_cancel,
    g_cancellable_new, g_cancellable_set_error_if_cancelled, g_initable_new, g_io_error_quark,
};
use glib_sys::{GError, GFALSE, GTRUE, gboolean, gchar, gpointer};
use gobject_sys::{GObject, g_object_new, g_object_unref, g_type_register_static_simple};
use jmap_mail::connect::StoreError;
use jmap_mail::oauth2::access_token;
use jmap_mail::provider::register;
use jmap_mail::store::store_type;

/// The answer of the overridden vfunc for a service whose uid is the key.
fn answer(
    uid: &str,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    let succeed = |value: &CStr| {
        // SAFETY: `token` and `expires_in` are the caller's out-parameters.
        // The token is a GLib allocation that the caller frees.
        unsafe {
            *token = glib_sys::g_strdup(value.as_ptr());
            *expires_in = 3600;
        }
        GTRUE
    };
    match uid.split_once(':').map_or(uid, |(key, _)| key) {
        "token" => succeed(c"token-from-eds"),
        "empty" => succeed(c""),
        "null-token" => GTRUE,
        "silent-failure" => GFALSE,
        "rejected" => {
            // SAFETY: `error` is the caller's out-parameter, and the call
            // copies the message.
            unsafe {
                glib_sys::g_set_error_literal(
                    error,
                    g_io_error_quark(),
                    G_IO_ERROR_CONNECTION_REFUSED,
                    c"invalid_grant".as_ptr(),
                );
            }
            GFALSE
        }
        // A token endpoint that sends a byte now and then: only a cancel ends the fetch early.
        "slow" => {
            let start = Instant::now();
            while start.elapsed() < SLOW_FETCH {
                // SAFETY: NULL or the live cancellable of the caller, and the
                // caller's error out-parameter.
                if !cancellable.is_null()
                    && unsafe { g_cancellable_set_error_if_cancelled(cancellable, error) } != GFALSE
                {
                    return GFALSE;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            // SAFETY: `error` is the caller's out-parameter, and the call
            // copies the message.
            unsafe {
                glib_sys::g_set_error_literal(
                    error,
                    g_io_error_quark(),
                    G_IO_ERROR_TIMED_OUT,
                    c"the slow token fetch ended by itself".as_ptr(),
                );
            }
            GFALSE
        }
        other => panic!("no scripted answer for {other}"),
    }
}

/// The time that the "slow" token fetch takes when nothing cancels it.
const SLOW_FETCH: Duration = Duration::from_secs(8);

unsafe extern "C" fn scripted_token(
    _session: *mut CamelSession,
    service: *mut CamelService,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: the test passes a live service, whose uid it owns.
    let uid = unsafe { CStr::from_ptr(camel_service_get_uid(service)) };
    answer(
        &uid.to_string_lossy(),
        token,
        expires_in,
        cancellable,
        error,
    )
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib calls this with the class struct of the type below, whose
    // size is `CamelSessionClass`.
    let class = unsafe { &mut *class.cast::<CamelSessionClass>() };
    class.get_oauth2_access_token_sync = Some(scripted_token);
}

/// The `CamelSession` subclass with the scripted token vfunc, registered once.
fn scripted_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: a new type name, and the sizes of the structs that the
        // parent type uses. GLib copies the name.
        let gtype = unsafe {
            g_type_register_static_simple(
                camel_session_get_type(),
                c"JmapTestScriptedTokenSession".as_ptr(),
                size_of::<CamelSessionClass>() as u32,
                Some(class_init),
                size_of::<CamelSession>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "registering the scripted session type failed");
        gtype
    })
}

/// Tells the directory of one account from the next.
static ACCOUNTS: AtomicUsize = AtomicUsize::new(0);

/// A scripted session and a store on it, released on drop.
struct ScriptedAccount {
    session: *mut GObject,
    store: *mut GObject,
    directory: PathBuf,
}

impl ScriptedAccount {
    fn new(uid: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "jmap-mail-oauth2-{}-{}",
            std::process::id(),
            ACCOUNTS.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("a directory for the account");
        let dir = CString::new(directory.to_string_lossy().as_ref()).expect("no NUL in the path");
        let uid = CString::new(uid).expect("no NUL in a test uid");
        let provider = register();
        // SAFETY: variadic construct calls with properties that `CamelSession`
        // and `CamelService` declare, each with the type of its property, and
        // a NULL that ends each list. The strings outlive the calls.
        unsafe {
            let session = g_object_new(
                scripted_type(),
                c"user-data-dir".as_ptr(),
                dir.as_ptr(),
                c"user-cache-dir".as_ptr(),
                dir.as_ptr(),
                ptr::null::<gchar>(),
            );
            assert!(!session.is_null(), "g_object_new returned no session");
            let mut error: *mut GError = ptr::null_mut();
            let store = g_initable_new(
                store_type(),
                ptr::null_mut(),
                &mut error,
                c"session".as_ptr(),
                session,
                c"provider".as_ptr(),
                provider,
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<gchar>(),
            );
            assert!(
                !store.is_null() && error.is_null(),
                "the store would not initialise"
            );
            Self {
                session,
                store: store.cast(),
                directory,
            }
        }
    }

    fn token(&self) -> Result<String, StoreError> {
        // SAFETY: a live session, a live store on it, and no cancellable.
        unsafe {
            access_token(
                self.session.cast(),
                self.store.cast::<CamelService>(),
                ptr::null_mut(),
            )
        }
    }

    /// [`Self::token`] with a cancellable of the caller, cancelled first if `cancelled`.
    fn token_with_cancellable(&self, cancelled: bool) -> Result<String, StoreError> {
        // SAFETY: a constructor with no arguments. This function releases the result.
        let cancellable = unsafe { g_cancellable_new() };
        if cancelled {
            // SAFETY: a live cancellable from the line above.
            unsafe { g_cancellable_cancel(cancellable) };
        }
        // SAFETY: a live session, a live store on it, and a live cancellable.
        let result = unsafe {
            access_token(
                self.session.cast(),
                self.store.cast::<CamelService>(),
                cancellable,
            )
        };
        // SAFETY: the reference from `g_cancellable_new`, released one time.
        unsafe { g_object_unref(cancellable.cast()) };
        result
    }
}

impl Drop for ScriptedAccount {
    fn drop(&mut self) {
        // SAFETY: the one reference of each object that `new` took. The store
        // goes first, because it holds only a weak reference to the session.
        unsafe {
            g_object_unref(self.store);
            g_object_unref(self.session);
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn a_token_from_the_session_is_returned_as_it_is() {
    let account = ScriptedAccount::new("token:a");
    assert_eq!(account.token().expect("a token"), "token-from-eds");
}

/// An empty token would become `Authorization: Bearer ` on every request, and
/// a refresh would report success. The EDS side refuses it in the same way.
#[test]
fn an_empty_token_is_an_oauth2_error() {
    let error = ScriptedAccount::new("empty:a")
        .token()
        .expect_err("an empty token is no token");
    assert!(
        matches!(&error, StoreError::OAuth2(message) if message.contains("empty access token")),
        "{error:?}"
    );
    assert_eq!(error.authentication_result(), CAMEL_AUTHENTICATION_ERROR);
}

/// A success with no token, or a failure with no `GError`: both must give a
/// message, not a panic.
#[test]
fn an_answer_with_neither_token_nor_error_says_that_no_token_is_available() {
    for uid in ["null-token:a", "silent-failure:a"] {
        let error = ScriptedAccount::new(uid).token().expect_err("no token");
        assert!(
            matches!(&error, StoreError::OAuth2(message)
                if message == "no OAuth 2.0 access token could be obtained"),
            "{uid}: {error:?}"
        );
    }
}

/// A rejected refresh is an OAuth 2.0 error with the reason from the session,
/// and `ERROR`, not `REJECTED`, so no password prompt opens.
#[test]
fn a_rejected_refresh_keeps_the_reason_from_the_session() {
    let error = ScriptedAccount::new("rejected:a")
        .token()
        .expect_err("no token");
    assert!(
        matches!(&error, StoreError::OAuth2(message) if message == "invalid_grant"),
        "{error:?}"
    );
    assert_eq!(error.authentication_result(), CAMEL_AUTHENTICATION_ERROR);
}

/// A caller with a cancellable that it never cancels still gets an answer: the
/// fetch ends at its longest time.
#[test]
fn a_fetch_with_a_cancellable_that_gets_no_answer_ends_at_the_longest_time() {
    jmap_backend_core::oauth2::set_token_fetch_longest(Duration::from_millis(300));
    let account = ScriptedAccount::new("slow:a");

    let start = Instant::now();
    let error = account.token_with_cancellable(false).expect_err("no token");
    let took = start.elapsed();

    assert!(
        took < SLOW_FETCH / 2,
        "the token fetch did not stop at its longest time: it took {took:?}"
    );
    assert!(
        matches!(&error, StoreError::OAuth2(message)
            if message == "the sign-in service did not answer in time"),
        "{error:?}"
    );
}

/// The caller's own cancel still ends the fetch, and it is not a time-out.
#[test]
fn a_cancel_of_the_caller_ends_the_fetch_and_is_not_a_time_out() {
    let account = ScriptedAccount::new("slow:b");

    let start = Instant::now();
    let error = account.token_with_cancellable(true).expect_err("no token");
    let took = start.elapsed();

    assert!(
        took < SLOW_FETCH / 2,
        "the cancel did not stop the fetch: it took {took:?}"
    );
    assert!(
        !matches!(&error, StoreError::OAuth2(message) if message.contains("in time")),
        "{error:?}"
    );
}
