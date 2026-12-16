// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Camel authenticates a real store with the method the account names.
//!
//! The other tests check each part alone: the method of the settings, the
//! token fetch of the session, and the credentials on the wire. These tests
//! call `camel_service_authenticate_sync` on a store, so the store selects
//! the credentials itself. A mock server accepts only the expected header.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use eds_sys::{
    CAMEL_AUTHENTICATION_ACCEPTED, CAMEL_AUTHENTICATION_ERROR, CAMEL_AUTHENTICATION_REJECTED,
    CAMEL_NETWORK_SECURITY_METHOD_NONE, CamelAuthenticationResult, CamelNetworkSettings,
    CamelService, CamelSession, CamelSessionClass, camel_network_settings_set_auth_mechanism,
    camel_network_settings_set_host, camel_network_settings_set_port,
    camel_network_settings_set_security_method, camel_network_settings_set_user,
    camel_service_authenticate_sync, camel_service_get_uid, camel_service_ref_settings,
    camel_service_set_password, camel_session_get_type,
};
use gio_sys::{G_IO_ERROR_CONNECTION_REFUSED, GCancellable, g_initable_new, g_io_error_quark};
use glib_sys::{GError, GFALSE, GTRUE, g_error_free, gboolean, gchar, gpointer};
use gobject_sys::{GObject, g_object_new, g_object_unref, g_type_register_static_simple};
use jmap_mail::provider::register;
use jmap_mail::store::store_type;
use jmap_mock::MockServer;

/// The generic OAuth 2.0 method of EDS. The name of a registered service
/// counts too, but a test process registers none.
const OAUTH2: &CStr = c"OAuth2";

/// The token that the session gives to a store whose uid starts with `token`.
const SESSION_TOKEN: &CStr = c"token-from-eds";

/// The token fetch of the session: the uid of the store selects the answer.
unsafe extern "C" fn scripted_token(
    _session: *mut CamelSession,
    service: *mut CamelService,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    _cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Camel passes the live service, and the uid is its own string.
    let uid = unsafe { CStr::from_ptr(camel_service_get_uid(service)) };
    if uid.to_bytes().starts_with(b"token") {
        // SAFETY: the out-parameters of the vfunc. The caller frees the token.
        unsafe {
            *token = glib_sys::g_strdup(SESSION_TOKEN.as_ptr());
            *expires_in = 3600;
        }
        return GTRUE;
    }
    // SAFETY: the out-parameter of the vfunc; the call copies the message.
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

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib calls this with the class struct of the type below.
    let class = unsafe { &mut *class.cast::<CamelSessionClass>() };
    class.get_oauth2_access_token_sync = Some(scripted_token);
}

/// A `CamelSession` subclass with a token fetch. A plain session has none.
fn session_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: a new type name and the struct sizes of the parent type.
        let gtype = unsafe {
            g_type_register_static_simple(
                camel_session_get_type(),
                c"JmapTestAuthenticationMethodSession".as_ptr(),
                size_of::<CamelSessionClass>() as u32,
                Some(class_init),
                size_of::<CamelSession>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "the session type was not registered");
        gtype
    })
}

static ACCOUNTS: AtomicUsize = AtomicUsize::new(0);

/// A session and a store on it that points at a mock server.
struct Account {
    session: *mut GObject,
    service: *mut CamelService,
    directory: PathBuf,
}

impl Account {
    /// A store with the uid `uid` and the method `mechanism`, user `vera`.
    fn new(server: &MockServer, uid: &str, mechanism: Option<&CStr>) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "jmap-mail-auth-method-{}-{}",
            std::process::id(),
            ACCOUNTS.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("a directory for the account");
        let dir = CString::new(directory.to_string_lossy().as_ref()).expect("no NUL in the path");
        let uid = CString::new(uid).expect("no NUL in the uid");
        let port: u16 = server
            .origin()
            .rsplit(':')
            .next()
            .and_then(|port| port.parse().ok())
            .expect("a port in the origin of the mock");
        // SAFETY: construct calls with properties of `CamelSession` and
        // `CamelService`, each with its type, and a NULL at the end. The
        // setters copy their strings. Each reference taken here is released
        // here or in `drop`.
        unsafe {
            let session = g_object_new(
                session_type(),
                c"user-data-dir".as_ptr(),
                dir.as_ptr(),
                c"user-cache-dir".as_ptr(),
                dir.as_ptr(),
                ptr::null::<gchar>(),
            );
            assert!(!session.is_null(), "no session");
            let mut error: *mut GError = ptr::null_mut();
            let store = g_initable_new(
                store_type(),
                ptr::null_mut(),
                &mut error,
                c"session".as_ptr(),
                session,
                c"provider".as_ptr(),
                register(),
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<gchar>(),
            );
            assert!(!store.is_null() && error.is_null(), "no store");
            let service = store.cast::<CamelService>();

            let settings = camel_service_ref_settings(service);
            let network = settings.cast::<CamelNetworkSettings>();
            camel_network_settings_set_host(network, c"127.0.0.1".as_ptr());
            camel_network_settings_set_port(network, port);
            camel_network_settings_set_security_method(network, CAMEL_NETWORK_SECURITY_METHOD_NONE);
            camel_network_settings_set_user(network, c"vera".as_ptr());
            if let Some(mechanism) = mechanism {
                camel_network_settings_set_auth_mechanism(network, mechanism.as_ptr());
            }
            g_object_unref(settings.cast());
            Self {
                session,
                service,
                directory,
            }
        }
    }

    /// Puts `password` on the service, as the session does after a prompt.
    fn set_password(&self, password: &CStr) {
        // SAFETY: a live service; the call copies the string.
        unsafe { camel_service_set_password(self.service, password.as_ptr()) };
    }

    /// The verdict of one attempt and the message of its error, if any.
    fn authenticate(&self) -> (CamelAuthenticationResult, Option<String>) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live service, no mechanism and no cancellable, as the
        // prompt loop of a session calls it. This test owns the error.
        unsafe {
            let result = camel_service_authenticate_sync(
                self.service,
                ptr::null(),
                ptr::null_mut(),
                &mut error,
            );
            let message = (!error.is_null()).then(|| {
                let text = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                text
            });
            (result, message)
        }
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        // SAFETY: the one reference of each object. The store goes first,
        // because it holds only a weak reference to the session.
        unsafe {
            g_object_unref(self.service.cast());
            g_object_unref(self.session);
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// A mock that accepts the bearer token `token` and the password `hunter2`
/// of `vera`.
fn server_with_token(token: &str) -> MockServer {
    MockServer::builder()
        .bearer_token(token)
        .basic_auth("vera", "hunter2")
        .start()
}

/// The session token reaches the server as `Bearer`. The password on the
/// service is not used, though the server would accept it.
#[test]
fn an_oauth2_account_sends_the_token_of_the_session() {
    let server = MockServer::builder()
        .bearer_token(SESSION_TOKEN.to_str().unwrap())
        .start();
    let account = Account::new(&server, "token", Some(OAUTH2));

    assert_eq!(
        account.authenticate(),
        (CAMEL_AUTHENTICATION_ACCEPTED, None)
    );

    let password_only = server_with_token("another-token");
    let account = Account::new(&password_only, "token", Some(OAUTH2));
    account.set_password(c"hunter2");
    let (result, message) = account.authenticate();
    assert_eq!(
        result, CAMEL_AUTHENTICATION_ERROR,
        "an OAuth 2.0 account sent its password ({message:?})"
    );
}

/// A failed token fetch is an error with the reason of the session, not
/// `REJECTED`. `REJECTED` would open a password prompt that cannot help.
#[test]
fn a_failed_token_fetch_is_an_error_with_its_reason() {
    let server = server_with_token("unused");
    let account = Account::new(&server, "refused", Some(OAUTH2));
    account.set_password(c"hunter2");

    let (result, message) = account.authenticate();
    assert_eq!(result, CAMEL_AUTHENTICATION_ERROR);
    assert_eq!(message.as_deref(), Some("invalid_grant"));
}

/// The server refuses the session token: an error, not a password prompt.
#[test]
fn a_token_the_server_refuses_is_an_error_not_a_password_prompt() {
    let server = server_with_token("another-token");
    let account = Account::new(&server, "token", Some(OAUTH2));

    let (result, message) = account.authenticate();
    assert_eq!(result, CAMEL_AUTHENTICATION_ERROR);
    assert!(message.is_some(), "an error with no message");
}

/// The value of the password field reaches the server as `Bearer`, not as
/// Basic with the user name.
#[test]
fn an_api_token_account_sends_the_password_field_as_a_bearer_token() {
    let server = server_with_token("hunter2");
    let account = Account::new(&server, "api", Some(c"bearer"));
    account.set_password(c"hunter2");
    assert_eq!(
        account.authenticate(),
        (CAMEL_AUTHENTICATION_ACCEPTED, None)
    );

    let basic_only = MockServer::builder().basic_auth("vera", "hunter2").start();
    let account = Account::new(&basic_only, "api", Some(c"bearer"));
    account.set_password(c"hunter2");
    assert_eq!(
        account.authenticate(),
        (CAMEL_AUTHENTICATION_REJECTED, None),
        "an API token account sent Basic credentials"
    );
}

/// A wrong API token gives `REJECTED`, so Camel asks for the token again.
#[test]
fn a_wrong_api_token_is_rejected_so_camel_asks_again() {
    let server = server_with_token("right-token");
    let account = Account::new(&server, "api", Some(c"bearer"));
    account.set_password(c"wrong-token");

    assert_eq!(
        account.authenticate(),
        (CAMEL_AUTHENTICATION_REJECTED, None)
    );
}

/// The control: with no method set, the password goes as Basic.
#[test]
fn a_password_account_sends_basic_credentials() {
    let server = MockServer::builder()
        .bearer_token("hunter2")
        .basic_auth("vera", "hunter2")
        .start();
    let account = Account::new(&server, "password", None);
    account.set_password(c"hunter2");
    assert_eq!(
        account.authenticate(),
        (CAMEL_AUTHENTICATION_ACCEPTED, None)
    );

    let bearer_only = MockServer::builder().bearer_token("hunter2").start();
    let account = Account::new(&bearer_only, "password", None);
    account.set_password(c"hunter2");
    assert_eq!(
        account.authenticate(),
        (CAMEL_AUTHENTICATION_REJECTED, None),
        "a password account sent a bearer token"
    );
}
