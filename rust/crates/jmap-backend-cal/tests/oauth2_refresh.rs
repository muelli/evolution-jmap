// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Functional tests for `JmapCalBackend`'s OAuth 2.0 `refresh_credentials` path
//! through a real `ECalMetaBackend` backed by a scripted `ESource` subclass.
//!
//! Covers:
//! - a non-OAuth 2.0 real `ESource` hitting 401 (no retry)
//! - a successful OAuth 2.0 refresh updating connection credentials and push
//!   headers and retrying the vfunc
//! - a rejected OAuth 2.0 refresh failing once without retrying

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{
    E_CLIENT_ERROR_AUTHENTICATION_FAILED, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY, ECalMetaBackend, ESource,
    ESourceClass, I_CAL_VEVENT_COMPONENT, e_cal_meta_backend_info_free, e_client_error_quark,
    e_source_authentication_set_host, e_source_authentication_set_method,
    e_source_authentication_set_port, e_source_get_extension, e_source_get_type, e_source_get_uid,
    e_source_security_set_secure,
};
use gio_sys::{G_IO_ERROR_CONNECTION_REFUSED, GCancellable, g_initable_new, g_io_error_quark};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_set_error_literal, g_slist_free_full,
    g_slist_length, g_strdup, gboolean, gchar, gpointer,
};
use gobject_sys::{
    GObject, g_object_new, g_object_unref, g_type_class_peek, g_type_register_static_simple,
};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::push::PushRefresh;
use jmap_backend_core::subclass::register_static;
use jmap_client::eventsource::expand_url;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::calendars::CalendarEvent;

const OLD_TOKEN: &str = "cal-oauth2-old-token";
const FRESH_TOKEN: &str = "cal-oauth2-fresh-token";

unsafe extern "C" fn scripted_token(
    source: *mut ESource,
    _cancellable: *mut GCancellable,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS invokes the vfunc on a live source whose uid it owns.
    let uid = unsafe { CStr::from_ptr(e_source_get_uid(source)) }
        .to_string_lossy()
        .into_owned();
    match uid.split_once(':').map_or(uid.as_str(), |(key, _)| key) {
        "fresh" => {
            // SAFETY: caller owns out-parameters; `g_strdup` allocates a GLib string.
            unsafe {
                *token = g_strdup(c"cal-oauth2-fresh-token".as_ptr());
                *expires_in = 3600;
            }
            GTRUE
        }
        "rejected" => {
            // SAFETY: `error` is writable; GLib copies the message literal.
            unsafe {
                g_set_error_literal(
                    error,
                    g_io_error_quark(),
                    G_IO_ERROR_CONNECTION_REFUSED,
                    c"invalid_grant".as_ptr(),
                );
            }
            GFALSE
        }
        other => panic!("unexpected scripted source uid: {other}"),
    }
}

unsafe extern "C" fn scripted_source_class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib passes the class struct for our `ESource` subclass.
    let class = unsafe { &mut *class.cast::<ESourceClass>() };
    class.get_oauth2_access_token_sync = Some(scripted_token);
}

fn scripted_source_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: unique static type name and exact `ESourceClass`/`ESource` sizes.
        let gtype = unsafe {
            g_type_register_static_simple(
                e_source_get_type(),
                c"JmapCalTestScriptedOAuth2Source".as_ptr(),
                size_of::<ESourceClass>() as u32,
                Some(scripted_source_class_init),
                size_of::<ESource>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "registering scripted source type failed");
        gtype
    })
}

struct ScriptedBackend {
    raw: *mut ECalMetaBackend,
    source: *mut ESource,
}

impl ScriptedBackend {
    fn new(uid: &str, method: &str, server: &MockServer, calendar_id: &jmap_proto::Id) -> Self {
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .expect("origin has port")
            .1
            .parse()
            .expect("numeric port");
        let c_uid = CString::new(uid).unwrap();
        let c_method = CString::new(method).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: `ESource` subclass is `GInitable`, property list is NUL-terminated.
        let source = unsafe {
            g_initable_new(
                scripted_source_type(),
                ptr::null_mut(),
                &mut error,
                c"uid".as_ptr(),
                c_uid.as_ptr(),
                ptr::null::<c_char>(),
            )
        }
        .cast::<ESource>();
        assert!(error.is_null(), "creating scripted source failed");
        assert!(!source.is_null());

        // SAFETY: live source; extensions are owned by the source.
        unsafe {
            let _ = e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            e_source_authentication_set_method(auth.cast(), c_method.as_ptr());
            let sec = e_source_get_extension(source, E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), GFALSE);
        }

        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: registered type and valid construct properties.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source,
                c"kind".as_ptr(),
                I_CAL_VEVENT_COMPONENT,
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<ECalMetaBackend>();
        assert!(!raw.is_null());

        let client =
            Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN)).expect("connect");
        let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar_id.clone());
        // SAFETY: `raw` is a live `JmapCalBackend`.
        unsafe { (*raw.cast::<JmapCalBackend>()).store_connection(sync) };

        Self { raw, source }
    }

    fn list_existing(&self) -> (gboolean, u32, *mut GError) {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class
            .parent_class
            .list_existing_sync
            .expect("list_existing_sync");
        let mut tag: *mut gchar = ptr::null_mut();
        let mut objects: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend and writable out-parameters.
        unsafe {
            let ok = vfunc(
                self.raw,
                &mut tag,
                &mut objects,
                ptr::null_mut(),
                &mut error,
            );
            let count = g_slist_length(objects);
            g_free(tag.cast());
            g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
            (ok, count, error)
        }
    }
}

impl Drop for ScriptedBackend {
    fn drop(&mut self) {
        // SAFETY: each holds one owned reference.
        unsafe {
            g_object_unref(self.raw.cast::<GObject>());
            g_object_unref(self.source.cast::<GObject>());
        }
    }
}

fn start_server_with_event() -> (MockServer, jmap_proto::Id) {
    let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Work", true)
    });
    Client::connect(server.origin(), Credentials::bearer(OLD_TOKEN))
        .expect("connect")
        .event_create(
            &server.account_id(),
            &CalendarEvent::simple(calendar.clone(), "Standup", "2026-08-10T07:00:00Z", "PT1H"),
        )
        .expect("seed event");
    (server, calendar)
}

#[test]
fn a_non_oauth2_source_does_not_retry_on_401() {
    let (server, calendar) = start_server_with_event();
    let backend = ScriptedBackend::new("fresh:plain", "plain", &server, &calendar);

    server.set_bearer_token(FRESH_TOKEN);
    let before = server.unauthorized_responses();
    let (ok, count, error) = backend.list_existing();

    assert_eq!(ok, GFALSE);
    assert_eq!(count, 0);
    assert!(!error.is_null());
    // SAFETY: owned `GError` returned by `list_existing_sync`.
    unsafe {
        assert_eq!((*error).domain, e_client_error_quark());
        assert_eq!((*error).code, E_CLIENT_ERROR_AUTHENTICATION_FAILED as i32);
        g_error_free(error);
    }
    assert_eq!(
        server.unauthorized_responses() - before,
        1,
        "a non-OAuth2 source must not attempt a token refresh retry"
    );
}

#[test]
fn a_successful_oauth2_refresh_retries_the_vfunc_and_updates_push_headers() {
    let (server, calendar) = start_server_with_event();
    let backend = ScriptedBackend::new("fresh:oauth2", "OAuth2", &server, &calendar);

    // Rotate the token on the server before starting the push subscription so
    // the stale token cannot slip in with 200 OK before rotation takes effect.
    server.set_bearer_token(FRESH_TOKEN);

    // Attach a push subscription carrying the stale token; refreshing credentials
    // must propagate the new Authorization header so the push reconnects.
    let push_url = expand_url(
        &format!("{}/eventsource", server.origin()),
        &["CalendarEvent"],
        false,
        0,
    );
    // SAFETY: `backend.raw` is a live `JmapCalBackend`.
    unsafe {
        (*backend.raw.cast::<JmapCalBackend>()).store_push(PushRefresh::start(
            push_url,
            vec![("Authorization".to_owned(), format!("Bearer {OLD_TOKEN}"))],
            server.account_id(),
            vec!["CalendarEvent".to_owned()],
            |_types: &[String]| {},
        ));
    }

    // Wait until the push sees 401 so we know only a pushed header refresh can
    // let it connect.
    let deadline = Instant::now() + Duration::from_secs(20);
    while server.unauthorized_responses() == 0 {
        assert!(
            Instant::now() < deadline,
            "the stale push token was never refused"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let (ok, count, error) = backend.list_existing();
    assert!(error.is_null(), "refreshed OAuth2 call must not set error");
    assert_eq!(ok, GTRUE, "refreshed OAuth2 call must succeed");
    assert_eq!(count, 1, "refreshed OAuth2 call must return seeded event");

    // The push subscription must reconnect using the refreshed bearer header.
    server.wait_for_event_source_subscriber(Duration::from_secs(20));
}

#[test]
fn a_rejected_oauth2_refresh_reports_authentication_failed_without_retrying() {
    let (server, calendar) = start_server_with_event();
    let backend = ScriptedBackend::new("rejected:oauth2", "OAuth2", &server, &calendar);

    server.set_bearer_token(FRESH_TOKEN);
    let before = server.unauthorized_responses();
    let (ok, count, error) = backend.list_existing();

    assert_eq!(ok, GFALSE);
    assert_eq!(count, 0);
    assert!(!error.is_null());
    // SAFETY: owned `GError` returned by `list_existing_sync`.
    unsafe {
        assert_eq!((*error).domain, e_client_error_quark());
        assert_eq!((*error).code, E_CLIENT_ERROR_AUTHENTICATION_FAILED as i32);
        g_error_free(error);
    }
    assert_eq!(
        server.unauthorized_responses() - before,
        1,
        "a rejected OAuth2 refresh must not retry the request"
    );
}
