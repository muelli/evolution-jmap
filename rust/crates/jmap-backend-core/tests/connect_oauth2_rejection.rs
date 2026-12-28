// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests what `connect_with` reports when the server rejects the OAuth 2.0 token it fetched.

use std::ffi::{c_char, c_int};
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{
    E_CLIENT_ERROR_AUTHENTICATION_REQUIRED, E_SOURCE_AUTHENTICATION_ACCEPTED,
    E_SOURCE_AUTHENTICATION_REQUIRED, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_SECURITY, ESource, ESourceAuthenticationResult, ESourceClass,
    e_client_error_quark, e_source_authentication_set_host, e_source_authentication_set_method,
    e_source_authentication_set_port, e_source_get_extension, e_source_get_type,
    e_source_security_set_secure,
};
use gio_sys::{GCancellable, g_initable_new};
use glib_sys::{GError, GTRUE, g_error_free, g_strdup, gboolean, gpointer};
use gobject_sys::{g_object_unref, g_type_register_static_simple};
use jmap_backend_core::connect::{Collection, ConnectError, connect_with};
use jmap_client::{Credentials, Error};

const TOKEN: &str = "connect-oauth2-token";

/// Gives the same access token on each fetch, as EDS does for a live grant.
unsafe extern "C" fn fetched_token(
    _source: *mut ESource,
    _cancellable: *mut GCancellable,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    _error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS gives writable out-parameters. `g_strdup` makes a GLib string that the caller frees.
    unsafe {
        *token = g_strdup(c"connect-oauth2-token".as_ptr());
        *expires_in = 3600;
    }
    GTRUE
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib gives the class struct of the `ESource` subclass below.
    let class = unsafe { &mut *class.cast::<ESourceClass>() };
    class.get_oauth2_access_token_sync = Some(fetched_token);
}

fn token_source_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: a unique type name and the exact sizes of `ESourceClass` and `ESource`.
        let gtype = unsafe {
            g_type_register_static_simple(
                e_source_get_type(),
                c"JmapCoreTestTokenSource".as_ptr(),
                size_of::<ESourceClass>() as u32,
                Some(class_init),
                size_of::<ESource>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "the token source type did not register");
        gtype
    })
}

/// An OAuth 2.0 `ESource` at a loopback HTTP origin. Its token fetch always succeeds.
struct TokenSource(*mut ESource);

impl TokenSource {
    fn new() -> Self {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: `ESource` is a `GInitable`. The property list ends with NULL.
        let source = unsafe {
            g_initable_new(
                token_source_type(),
                ptr::null_mut(),
                &mut error,
                c"uid".as_ptr(),
                c"jmap-connect-oauth2-rejection".as_ptr(),
                ptr::null::<c_char>(),
            )
        }
        .cast::<ESource>();
        assert!(error.is_null(), "the token source did not initialise");
        assert!(!source.is_null());
        // SAFETY: a live source. The source owns its extensions, and the setters copy the strings.
        unsafe {
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), 1);
            e_source_authentication_set_method(auth.cast(), c"OAuth2".as_ptr());
            let security = e_source_get_extension(source, E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(security.cast(), 0);
        }
        Self(source)
    }
}

impl Drop for TokenSource {
    fn drop(&mut self) {
        // SAFETY: this struct owns the one reference that `g_initable_new` gave.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// A 401 on the token that this connect fetched opens a new consent, not a password prompt.
#[test]
fn a_401_on_the_fetched_token_asks_for_consent_not_a_new_password() {
    let source = TokenSource::new();
    let mut auth_result: ESourceAuthenticationResult = E_SOURCE_AUTHENTICATION_ACCEPTED;
    let mut error: *mut GError = ptr::null_mut();
    let mut sent = None;

    // SAFETY: a live source, NULL credentials and cancellable, and two writable out-parameters.
    let opened = unsafe {
        connect_with(
            Collection::Calendar,
            source.0,
            ptr::null(),
            ptr::null_mut(),
            &mut auth_result,
            &mut error,
            |_config, credentials| -> Result<(), ConnectError> {
                sent = Some(credentials);
                Err(ConnectError::Client(Error::Http {
                    status: 401,
                    problem: None,
                }))
            },
        )
    };

    assert!(opened.is_none());
    assert!(
        matches!(sent, Some(Credentials::Bearer(ref token)) if token == TOKEN),
        "the fetched token goes to the server as Bearer"
    );
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_REQUIRED);
    assert!(!error.is_null(), "the failed connect sets no error");
    // SAFETY: the failed connect gave a valid error, which this test owns and frees.
    unsafe {
        assert_eq!((*error).domain, e_client_error_quark());
        assert_eq!((*error).code, E_CLIENT_ERROR_AUTHENTICATION_REQUIRED as i32);
        g_error_free(error);
    }
}
