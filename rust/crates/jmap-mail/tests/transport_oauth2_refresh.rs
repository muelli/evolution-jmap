// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// `JmapTransport::refresh_credentials`'s own GObject half: reading the
// account's settings and session from a real `CamelService`, not the
// `JmapTransport::detached` shortcut that `transport_stale_token.rs` uses.
//
// `tests/common` builds a real `CamelService` on a plain `CamelSession`, so
// this part does not need `EMailSession`. A subclass of that session scripts
// the answer of a token fetch, the way `oauth2_token_outcomes.rs` scripts one
// for a store.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eds_sys::{
    CamelNetworkSettings, CamelService, CamelSession, CamelSessionClass,
    camel_network_settings_set_auth_mechanism, camel_service_get_uid, camel_service_ref_settings,
    camel_session_get_type,
};
use gio_sys::{
    G_IO_ERROR_CONNECTION_REFUSED, G_IO_ERROR_TIMED_OUT, GCancellable,
    g_cancellable_set_error_if_cancelled, g_initable_new, g_io_error_quark,
};
use glib_sys::{GError, GFALSE, GTRUE, gboolean, gchar, gpointer};
use gobject_sys::{GObject, g_object_new, g_object_unref, g_type_register_static_simple};
use jmap_backend_core::oauth2::OAUTH2_METHOD;
use jmap_client::{Client, Credentials};
use jmap_mail::provider::register;
use jmap_mail::transport::{JmapTransport, transport_type};
use jmap_mail_sync::MailSync;
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::mail::{Envelope, EnvelopeAddress, role};

const GOOD: &str = "token-the-connection-was-built-with";
const FRESH: &str = "fresh-token-from-eds";

const MESSAGE: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Subject: Lunch?\r\n\
\r\n\
One o'clock at the usual place.\r\n";

/// The answer of the overridden vfunc for a service whose uid is the key.
fn answer(
    uid: &str,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    match uid {
        "refresh" => {
            // SAFETY: `token` and `expires_in` are the caller's
            // out-parameters. The token is a GLib allocation the caller frees.
            unsafe {
                *token = glib_sys::g_strdup(c"fresh-token-from-eds".as_ptr());
                *expires_in = 3600;
            }
            GTRUE
        }
        "reject" => {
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
        // A token endpoint that sends bytes with no end: the fetch ends only
        // when the caller cancels it.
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
        // SAFETY: a new type name, and the sizes of the structs the parent
        // type uses. GLib copies the name.
        let gtype = unsafe {
            g_type_register_static_simple(
                camel_session_get_type(),
                c"JmapTestTransportScriptedTokenSession".as_ptr(),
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

/// Tells one test's directory and transport uid from the next.
static ACCOUNTS: AtomicUsize = AtomicUsize::new(0);

/// A scripted session and a transport on it, released on drop. Unlike
/// `tests/common`'s `Account`/`Transport`, the session here answers an OAuth
/// 2.0 token fetch with a scripted result instead of Camel's default refusal.
struct ScriptedTransport {
    session: *mut GObject,
    service: *mut CamelService,
    directory: PathBuf,
}

impl ScriptedTransport {
    /// `uid` picks the transport's own answer through [`answer`].
    fn new(uid: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "jmap-mail-transport-oauth2-{}-{}",
            std::process::id(),
            ACCOUNTS.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("a directory for the test");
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
            let service = g_initable_new(
                transport_type(),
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
                !service.is_null() && error.is_null(),
                "the transport would not initialise"
            );
            Self {
                session,
                service: service.cast(),
                directory,
            }
        }
    }

    /// Marks the account's settings as using OAuth 2.0, the way
    /// `e_source_camel_configure_service` would from `[Authentication] Method
    /// = OAuth2`.
    fn use_oauth2(&self) -> &Self {
        // SAFETY: a live `CamelService`, whose settings are a
        // `CamelJmapSettings`, which is also a `CamelNetworkSettings`. The
        // setter copies the string. The code returns the reference.
        unsafe {
            let settings = camel_service_ref_settings(self.service);
            assert!(!settings.is_null(), "the transport has no settings");
            let method = CString::new(OAUTH2_METHOD).expect("no NUL in the method name");
            camel_network_settings_set_auth_mechanism(
                settings.cast::<CamelNetworkSettings>(),
                method.as_ptr(),
            );
            g_object_unref(settings.cast());
        }
        self
    }

    fn jmap(&self) -> &JmapTransport {
        // SAFETY: `self.service` is an instance of `JmapTransport`,
        // constructed above, and it lives as long as `self`.
        unsafe { JmapTransport::borrow(self.service.cast()) }.expect("a transport of ours")
    }
}

impl Drop for ScriptedTransport {
    fn drop(&mut self) {
        // SAFETY: the one reference of each object that `new` took. The
        // service goes first, because it holds only a weak reference to the
        // session.
        unsafe {
            g_object_unref(self.service.cast());
            g_object_unref(self.session);
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// A mock with one identity, enough for `identity_for` (the first lookup of
/// `send_message`) to need a connection.
struct Fixture {
    server: MockServer,
    account_id: Id,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().bearer_token(GOOD).start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_identity("Alice", "alice@example.com");
            account.seed_mailbox("Drafts", Some(role::DRAFTS));
        }
        Self { server, account_id }
    }

    fn client(&self, token: &str) -> Client {
        Client::connect(self.server.origin(), Credentials::bearer(token)).expect("connected")
    }

    fn send(&self, transport: &JmapTransport) -> Result<(), jmap_mail::connect::StoreError> {
        let envelope = Envelope::new(
            EnvelopeAddress::new("alice@example.com"),
            [EnvelopeAddress::new("bob@example.com")],
        );
        transport
            .send_message(MESSAGE.to_vec(), envelope, None)
            .map(|_| ())
    }
}

/// An account with no OAuth 2.0 mechanism gets nothing to refresh from, the
/// same answer as a detached transport, but by reading real settings instead
/// of finding no `CamelService` at all.
#[test]
fn an_account_that_does_not_use_oauth2_has_nothing_to_refresh() {
    let fixture = Fixture::start();
    let transport = ScriptedTransport::new("not-oauth2");
    transport.jmap().install_connection(MailSync::new(
        fixture.client(GOOD),
        fixture.account_id.clone(),
    ));

    fixture.server.set_bearer_token(FRESH);
    let before = fixture.server.unauthorized_responses();
    let result = fixture.send(transport.jmap());
    assert!(result.is_err(), "a stale token was accepted");

    assert_eq!(
        fixture.server.unauthorized_responses() - before,
        1,
        "a 401 with no OAuth 2.0 mechanism configured must not be retried"
    );
}

/// A refreshed token from the session fixes the connection, and the retry
/// that `send_message` already makes succeeds on the very same call.
#[test]
fn a_successful_refresh_installs_the_sessions_token_and_the_call_succeeds() {
    let fixture = Fixture::start();
    let transport = ScriptedTransport::new("refresh");
    transport.use_oauth2();
    transport.jmap().install_connection(MailSync::new(
        fixture.client(GOOD),
        fixture.account_id.clone(),
    ));

    // The server now accepts only the token the scripted session will hand
    // back, so a successful refresh followed by a retry is the only way the
    // call below can succeed.
    fixture.server.set_bearer_token(FRESH);

    let result = fixture.send(transport.jmap());
    assert!(
        result.is_ok(),
        "the refreshed token was not accepted: {result:?}"
    );
}

/// A rejected refresh is reported as the original failure, and the call is
/// not retried a second time.
#[test]
fn a_rejected_refresh_reports_the_original_failure_once() {
    let fixture = Fixture::start();
    let transport = ScriptedTransport::new("reject");
    transport.use_oauth2();
    transport.jmap().install_connection(MailSync::new(
        fixture.client(GOOD),
        fixture.account_id.clone(),
    ));

    fixture.server.set_bearer_token(FRESH);
    let before = fixture.server.unauthorized_responses();
    let result = fixture.send(transport.jmap());
    assert!(result.is_err(), "a rejected refresh was treated as success");

    assert_eq!(
        fixture.server.unauthorized_responses() - before,
        1,
        "a rejected refresh must not be retried again"
    );
}

/// Camel gives the refresh no cancellable, and EDS gives the token request no
/// total time. A token endpoint that sends a byte now and then must not hold
/// the send.
#[test]
fn a_refresh_that_gets_no_answer_ends_at_its_deadline() {
    let fixture = Fixture::start();
    let transport = ScriptedTransport::new("slow");
    transport.use_oauth2();
    transport.jmap().install_connection(MailSync::new(
        fixture.client(GOOD),
        fixture.account_id.clone(),
    ));
    jmap_mail::oauth2::set_token_fetch_total(Duration::from_millis(300));

    fixture.server.set_bearer_token(FRESH);
    let start = Instant::now();
    let result = fixture.send(transport.jmap());
    let took = start.elapsed();

    assert!(result.is_err(), "a send with no new token succeeded");
    assert!(
        took < SLOW_FETCH / 2,
        "the token refresh did not stop at its deadline: the send took {took:?}"
    );
}
