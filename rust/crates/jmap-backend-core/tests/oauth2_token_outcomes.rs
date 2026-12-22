// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests what `access_token` makes of each answer that EDS can give for a token
// fetch. An `ESource` subclass overrides the token vfunc, so each test chooses
// the answer. A bare `ESource` gives only "not supported".

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::Path;
use std::process::Command;
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ERROR, E_SOURCE_AUTHENTICATION_REQUIRED, ESource, ESourceClass,
    e_source_get_type, e_source_get_uid, e_source_set_parent,
};
use gio_sys::{
    G_DBUS_ERROR_SERVICE_UNKNOWN, G_DBUS_ERROR_TIMEOUT, G_IO_ERROR_CONNECTION_REFUSED,
    G_IO_ERROR_TIMED_OUT, GCancellable, g_cancellable_cancel, g_cancellable_new,
    g_cancellable_set_error_if_cancelled, g_dbus_error_quark, g_initable_new, g_io_error_quark,
};
use glib_sys::{GError, GFALSE, GTRUE, gboolean, gpointer};
use gobject_sys::{GObject, g_object_unref, g_type_register_static_simple};
use jmap_backend_core::connect::ConnectError;
use jmap_backend_core::oauth2::access_token;

/// The bus's own text for a dead peer, as `is_service_gone` documents it.
const DEAD_PEER: &CStr = c"The name :1.4 was not provided by any .service files";

/// The answer of the overridden vfunc for a source whose uid starts with the
/// key. The vfunc reads the uid, so parallel tests do not share state.
fn answer(
    uid: &str,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    let fail = |domain, code, message: &CStr| {
        // SAFETY: `error` is the caller's out-parameter, and the call copies
        // the message.
        unsafe { glib_sys::g_set_error_literal(error, domain, code, message.as_ptr()) };
        GFALSE
    };
    let succeed = |value: &CStr| {
        // SAFETY: `token` and `expires_in` are the caller's out-parameters.
        // The token is a GLib allocation that the caller frees.
        unsafe {
            *token = glib_sys::g_strdup(value.as_ptr());
            *expires_in = 3600;
        }
        GTRUE
    };
    // SAFETY: the two quark functions take no arguments.
    let (dbus, io) = unsafe { (g_dbus_error_quark(), g_io_error_quark()) };
    match uid.split_once(':').map_or(uid, |(key, _)| key) {
        "token" => succeed(c"token-from-eds"),
        "empty" => succeed(c""),
        "null-token" => GTRUE,
        "silent-failure" => GFALSE,
        "dbus-timeout" => fail(dbus, G_DBUS_ERROR_TIMEOUT, c"Timeout was reached"),
        "dead-peer" => fail(dbus, G_DBUS_ERROR_SERVICE_UNKNOWN, DEAD_PEER),
        "rejected" => fail(io, G_IO_ERROR_CONNECTION_REFUSED, c"invalid_grant"),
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
            fail(
                io,
                G_IO_ERROR_TIMED_OUT,
                c"the slow token fetch ended by itself",
            )
        }
        other => panic!("no scripted answer for {other}"),
    }
}

/// The time that the "slow" token fetch takes when nothing cancels it.
const SLOW_FETCH: Duration = Duration::from_secs(8);

unsafe extern "C" fn scripted_token(
    source: *mut ESource,
    cancellable: *mut GCancellable,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS calls the vfunc with a live source, whose uid it owns.
    let uid = unsafe { CStr::from_ptr(e_source_get_uid(source)) };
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
    // size is `ESourceClass`.
    let class = unsafe { &mut *class.cast::<ESourceClass>() };
    class.get_oauth2_access_token_sync = Some(scripted_token);
}

/// The `ESource` subclass with the scripted token vfunc, registered once.
fn scripted_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: a new type name, and the sizes of the structs that the
        // parent type uses. GLib copies the name.
        let gtype = unsafe {
            g_type_register_static_simple(
                e_source_get_type(),
                c"JmapTestScriptedTokenSource".as_ptr(),
                size_of::<ESourceClass>() as u32,
                Some(class_init),
                size_of::<ESource>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "registering the scripted source type failed");
        gtype
    })
}

/// A scripted source, released on drop.
struct ScriptedSource(*mut ESource);

impl ScriptedSource {
    fn new(uid: &str) -> Self {
        let uid = CString::new(uid).expect("no NUL in a test uid");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the property list is NUL-terminated, the uid outlives the
        // call, and `ESource` is a `GInitable`, as `e_source_new_with_uid`
        // uses it.
        let object = unsafe {
            g_initable_new(
                scripted_type(),
                ptr::null_mut(),
                &mut error,
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<c_char>(),
            )
        };
        assert!(error.is_null(), "initialising the scripted source failed");
        assert!(!object.is_null());
        Self(object.cast())
    }

    fn token(&self) -> Result<String, ConnectError> {
        // SAFETY: a live source and a NULL cancellable.
        unsafe { access_token(self.0, ptr::null_mut()) }
    }

    /// [`Self::token`] with a cancellable of the caller, cancelled first if `cancelled`.
    fn token_with_cancellable(&self, cancelled: bool) -> Result<String, ConnectError> {
        // SAFETY: a constructor with no arguments. This function releases the result.
        let cancellable = unsafe { g_cancellable_new() };
        if cancelled {
            // SAFETY: a live cancellable from the line above.
            unsafe { g_cancellable_cancel(cancellable) };
        }
        // SAFETY: a live source and a live cancellable.
        let result = unsafe { access_token(self.0, cancellable) };
        // SAFETY: the reference from `g_cancellable_new`, released one time.
        unsafe { g_object_unref(cancellable.cast::<GObject>()) };
        result
    }
}

impl Drop for ScriptedSource {
    fn drop(&mut self) {
        // SAFETY: the one reference that `new` took.
        unsafe { g_object_unref(self.0.cast::<GObject>()) };
    }
}

#[test]
fn a_token_from_eds_is_returned_as_it_is() {
    let source = ScriptedSource::new("token:a");
    assert_eq!(source.token().expect("a token"), "token-from-eds");
}

/// An empty token would become `Authorization: Bearer ` on every request.
#[test]
fn an_empty_token_is_an_error_that_asks_for_consent() {
    let source = ScriptedSource::new("empty:a");
    let error = source.token().expect_err("an empty token is no token");
    assert!(
        matches!(&error, ConnectError::OAuth2(message) if message.contains("empty access token")),
        "{error:?}"
    );
    assert_eq!(error.auth_result(), E_SOURCE_AUTHENTICATION_REQUIRED);
}

/// A success with no token, or a failure with no `GError`: both must give a
/// message, not a panic.
#[test]
fn an_answer_with_neither_token_nor_error_says_that_no_token_is_available() {
    for uid in ["null-token:a", "silent-failure:a"] {
        let error = ScriptedSource::new(uid).token().expect_err("no token");
        assert!(
            matches!(&error, ConnectError::OAuth2(message)
                if message == "the account has no OAuth 2.0 access token"),
            "{uid}: {error:?}"
        );
    }
}

/// A D-Bus failure below EDS's OAuth 2.0 logic is the keyring's, and a new
/// sign-in cannot fix it.
#[test]
fn a_dbus_timeout_is_a_secret_store_error_that_never_asks_for_consent() {
    let error = ScriptedSource::new("dbus-timeout:a")
        .token()
        .expect_err("no token");
    assert!(
        matches!(&error, ConnectError::SecretStore(message)
            if message.contains("secret store") && message.contains("Timeout was reached")),
        "{error:?}"
    );
    assert_eq!(error.auth_result(), E_SOURCE_AUTHENTICATION_ERROR);
}

/// A dead peer is not the keyring's failure. The message names the peer.
#[test]
fn a_dead_peer_is_service_gone_and_names_the_peer() {
    let error = ScriptedSource::new("dead-peer:a")
        .token()
        .expect_err("no token");
    assert!(
        matches!(&error, ConnectError::ServiceGone(message) if message.contains(DEAD_PEER.to_str().unwrap())),
        "{error:?}"
    );
    assert_eq!(error.auth_result(), E_SOURCE_AUTHENTICATION_ERROR);
}

/// A rejected refresh asks for consent and keeps the stored refresh token
/// (`REQUIRED`, not `REJECTED`). The user sees EDS's own reason.
#[test]
fn a_rejected_refresh_asks_for_consent_with_the_reason_from_eds() {
    let error = ScriptedSource::new("rejected:a")
        .token()
        .expect_err("no token");
    assert!(
        matches!(&error, ConnectError::OAuth2(message) if message == "invalid_grant"),
        "{error:?}"
    );
    assert_eq!(error.auth_result(), E_SOURCE_AUTHENTICATION_REQUIRED);
}

/// A caller with a cancellable that it never cancels still gets an answer: the
/// fetch ends at its longest time, with an error that never asks for consent.
#[test]
fn a_fetch_with_a_cancellable_that_gets_no_answer_ends_at_the_longest_time() {
    jmap_backend_core::oauth2::set_token_fetch_longest(Duration::from_millis(300));
    let source = ScriptedSource::new("slow:a");

    let start = Instant::now();
    let error = source.token_with_cancellable(false).expect_err("no token");
    let took = start.elapsed();

    assert!(
        took < SLOW_FETCH / 2,
        "the token fetch did not stop at its longest time: it took {took:?}"
    );
    assert!(
        matches!(&error, ConnectError::SecretStore(message)
            if message == "the sign-in service did not answer in time"),
        "{error:?}"
    );
    assert_eq!(error.auth_result(), E_SOURCE_AUTHENTICATION_ERROR);
}

/// The caller's own cancel still ends the fetch, and it is not a time-out.
#[test]
fn a_cancel_of_the_caller_ends_the_fetch_and_is_not_a_time_out() {
    let source = ScriptedSource::new("slow:a");

    let start = Instant::now();
    let error = source.token_with_cancellable(true).expect_err("no token");
    let took = start.elapsed();

    assert!(
        took < SLOW_FETCH / 2,
        "the cancel did not stop the fetch: it took {took:?}"
    );
    assert!(
        !matches!(&error, ConnectError::SecretStore(message) if message.contains("in time")),
        "{error:?}"
    );
}

/// The parent uid for [`token_of_a_child`]. Only a child process has it.
const PARENT: &str = "JMAP_TEST_PARENT_UID";

/// The line that [`token_of_a_child`] prints.
const CHILD_TOKEN: &str = "child-token=";

/// The child part of the tests below: the fetch for a source with a parent.
/// The source has a token of its own, so its token shows that EDS got the child.
#[test]
#[ignore = "the tests below run it in a process with its own session bus"]
fn token_of_a_child() {
    let Ok(parent) = std::env::var(PARENT) else {
        return;
    };
    let parent = CString::new(parent).expect("no NUL in a test uid");
    let source = ScriptedSource::new("token:child");
    // SAFETY: a live source, and a string that EDS copies.
    unsafe { e_source_set_parent(source.0, parent.as_ptr()) };
    println!("{CHILD_TOKEN}{:?}", source.token());
}

/// Runs [`token_of_a_child`] with `command` and gives the line that it prints.
fn child_token(command: &mut Command, parent: &str) -> String {
    let output = command
        .args(["--exact", "token_of_a_child", "--ignored", "--nocapture"])
        .env(PARENT, parent)
        // A NULL that goes to EDS gives only a CRITICAL. This stops the process.
        .env("G_DEBUG", "fatal-criticals")
        .output()
        .expect("run the child process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.split_once(CHILD_TOKEN))
        .unwrap_or_else(|| {
            panic!(
                "no answer: {}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
        })
        .1
        .to_owned()
}

const OWN_TOKEN: &str = r#"Ok("token-from-eds")"#;

/// With no source registry, the fetch goes to the child.
#[test]
fn a_child_with_no_registry_to_ask_uses_its_own_token() {
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    command.env("DBUS_SESSION_BUS_ADDRESS", "disabled:");
    assert_eq!(child_token(&mut command, "collection"), OWN_TOKEN);
}

/// The children of a collection must not refresh the token each on their own:
/// a server that rotates refresh tokens then revokes the grant.
#[test]
#[ignore = "needs dbus-run-session and evolution-source-registry"]
fn a_child_of_a_collection_uses_the_token_of_the_collection() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("credentials-source");
    let sources = root.join("config/evolution/sources");
    std::fs::create_dir_all(&sources).expect("create the sources directory");
    for (uid, group) in [
        ("collection", "[Collection]\nBackendName=none\n"),
        ("plain", ""),
    ] {
        std::fs::write(
            sources.join(format!("{uid}.source")),
            format!("[Data Source]\nDisplayName={uid}\nEnabled=true\nParent=\n\n{group}"),
        )
        .expect("write a source");
    }
    let run = |parent| {
        let mut command = Command::new("dbus-run-session");
        command
            .arg("--")
            .arg(std::env::current_exe().expect("this test binary"))
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"));
        child_token(&mut command, parent)
    };

    // The collection in this test has no OAuth 2.0 service, so its fetch fails.
    let shared = run("collection");
    assert!(shared.starts_with("Err(OAuth2("), "{shared}");
    // A parent that is not a collection holds no credentials.
    assert_eq!(run("plain"), OWN_TOKEN);
}
