// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Timing and token-expiry tests for `JmapCalBackend`.
//!
//! Covers:
//! - `get_free_busy_sync` refreshing an expired OAuth 2.0 access token on 401
//! - `source_changed` (calendar colour push) refreshing an expired OAuth 2.0
//!   access token on 401
//! - `receive_objects_sync` (declining an uncached invitation) when the OAuth
//!   2.0 access token expires between creating the declined event and removing
//!   the temporary server copy

use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use eds_sys::{
    E_CLIENT_ERROR_AUTHENTICATION_FAILED, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY, ECalMetaBackend, ESource,
    ESourceClass, ESourceSelectable, I_CAL_VEVENT_COMPONENT, e_client_error_quark,
    e_source_authentication_set_host, e_source_authentication_set_method,
    e_source_authentication_set_port, e_source_get_extension, e_source_get_type, e_source_get_uid,
    e_source_security_set_secure, e_source_selectable_set_color,
};
use gio_sys::{G_IO_ERROR_CONNECTION_REFUSED, GCancellable, g_initable_new, g_io_error_quark};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_set_error_literal, g_slist_free_full,
    g_slist_length, g_slist_prepend, g_strdup, gboolean, gpointer,
};
use gobject_sys::{
    GObject, g_object_new, g_object_unref, g_type_class_peek, g_type_register_static_simple,
};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::principals::Principal;

const OLD_TOKEN: &str = "cal-timing-old-token";
const FRESH_TOKEN: &str = "cal-timing-fresh-token";

unsafe extern "C" fn scripted_token(
    source: *mut ESource,
    _cancellable: *mut GCancellable,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: EDS passes a live source whose uid it owns.
    let uid = unsafe { CStr::from_ptr(e_source_get_uid(source)) }
        .to_string_lossy()
        .into_owned();
    match uid.split_once(':').map_or(uid.as_str(), |(key, _)| key) {
        "fresh" => {
            // SAFETY: caller owns out-parameters; `g_strdup` allocates a GLib string.
            unsafe {
                *token = g_strdup(c"cal-timing-fresh-token".as_ptr());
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
                c"JmapCalTimingScriptedOAuth2Source".as_ptr(),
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
    fn with_client(
        uid: &str,
        method: &str,
        server: &MockServer,
        calendar_id: &Id,
        initial_color: Option<&str>,
        client: Client,
    ) -> Self {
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
        // SAFETY: `ESource` subclass is `GInitable`; property list is NUL-terminated.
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
        assert!(
            error.is_null() && !source.is_null(),
            "creating scripted source failed"
        );

        // SAFETY: live source; extensions are owned by the source.
        unsafe {
            let cal_ext = e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            if let Some(color) = initial_color {
                let c_color = CString::new(color).unwrap();
                e_source_selectable_set_color(
                    cal_ext.cast::<ESourceSelectable>(),
                    c_color.as_ptr(),
                );
            }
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

        let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar_id.clone())
            .with_server_scheduling(true);
        // SAFETY: `raw` is a live `JmapCalBackend`.
        unsafe { (*raw.cast::<JmapCalBackend>()).store_connection(sync) };

        Self { raw, source }
    }

    fn new(
        uid: &str,
        method: &str,
        server: &MockServer,
        calendar_id: &Id,
        initial_color: Option<&str>,
    ) -> Self {
        let client = Client::builder()
            .use_websocket(false)
            .connect(server.origin(), Credentials::bearer(OLD_TOKEN))
            .expect("connect");
        Self::with_client(uid, method, server, calendar_id, initial_color, client)
    }

    fn class(&self) -> &JmapCalBackendClass {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() }
    }

    fn set_color(&self, color: &str) {
        let c_color = CString::new(color).unwrap();
        // SAFETY: live source with calendar extension.
        unsafe {
            let cal_ext = e_source_get_extension(self.source, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            e_source_selectable_set_color(cal_ext.cast::<ESourceSelectable>(), c_color.as_ptr());
        }
    }

    fn source_changed(&self) {
        let vfunc = self
            .class()
            .parent_class
            .source_changed
            .expect("source_changed");
        // SAFETY: live `ECalMetaBackend`.
        unsafe { vfunc(self.raw) };
    }

    fn get_free_busy(&self, user: &str, start: i64, end: i64) -> (u32, *mut GError) {
        let vfunc = self
            .class()
            .parent_class
            .parent_class
            .get_free_busy_sync
            .expect("get_free_busy_sync");
        let c_user = CString::new(user).unwrap();
        let mut out_freebusy: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, NUL-terminated user string in a 1-element GSList,
        // and writable out-parameters.
        unsafe {
            let users = g_slist_prepend(ptr::null_mut(), c_user.as_ptr().cast_mut().cast());
            vfunc(
                self.raw.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                users,
                start,
                end,
                &mut out_freebusy,
                &mut error,
            );
            glib_sys::g_slist_free(users);
            let count = g_slist_length(out_freebusy);
            g_slist_free_full(out_freebusy, Some(g_free));
            (count, error)
        }
    }
}

impl Drop for ScriptedBackend {
    fn drop(&mut self) {
        // SAFETY: each field holds one owned reference.
        unsafe {
            g_object_unref(self.raw.cast::<GObject>());
            g_object_unref(self.source.cast::<GObject>());
        }
    }
}

fn server_with_busy_event() -> (MockServer, Id) {
    let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_principal(
            Principal::new("bob@example.com")
                .with_type("individual")
                .with_email("bob@example.com"),
        );
        account.seed_calendar("Work", true)
    });
    let event = CalendarEvent::simple(calendar.clone(), "Busy slot", "2026-08-10T09:00:00", "PT1H");
    Client::builder()
        .use_websocket(false)
        .connect(server.origin(), Credentials::bearer(OLD_TOKEN))
        .expect("connect")
        .event_create(&server.account_id(), &event)
        .expect("seed busy event");
    (server, calendar)
}

#[test]
fn free_busy_refreshes_expired_oauth2_token_and_retries() {
    let (server, calendar) = server_with_busy_event();
    let backend = ScriptedBackend::new("fresh:fb-oauth2", "OAuth2", &server, &calendar, None);

    // Expire the old access token on the server.
    server.set_bearer_token(FRESH_TOKEN);
    let before = server.unauthorized_responses();

    // 2026-08-10T00:00:00Z .. 2026-08-11T00:00:00Z
    let (count, error) = backend.get_free_busy("bob@example.com", 1_786_320_000, 1_786_406_400);

    if !error.is_null() {
        // SAFETY: owned `GError` from `get_free_busy_sync`.
        let message = unsafe { CStr::from_ptr((*error).message) }
            .to_string_lossy()
            .into_owned();
        unsafe { g_error_free(error) };
        panic!("get_free_busy_sync failed instead of refreshing OAuth 2.0 token: {message}");
    }
    assert_eq!(count, 1, "free/busy query must return Bob's busy interval");
    assert_eq!(
        server.unauthorized_responses() - before,
        1,
        "exactly one 401 before refreshing credentials"
    );
}

#[test]
fn free_busy_with_non_oauth2_source_does_not_retry_on_401() {
    let (server, calendar) = server_with_busy_event();
    let backend = ScriptedBackend::new("fresh:fb-plain", "plain", &server, &calendar, None);

    server.set_bearer_token(FRESH_TOKEN);
    let before = server.unauthorized_responses();

    let (count, error) = backend.get_free_busy("bob@example.com", 1_786_320_000, 1_786_406_400);
    assert_eq!(count, 0);
    assert!(!error.is_null(), "non-OAuth2 401 must surface an error");
    // SAFETY: owned `GError`.
    unsafe {
        assert_eq!((*error).domain, e_client_error_quark());
        assert_eq!((*error).code, E_CLIENT_ERROR_AUTHENTICATION_FAILED as i32);
        g_error_free(error);
    }
    assert_eq!(
        server.unauthorized_responses() - before,
        1,
        "non-OAuth2 source must not retry on 401"
    );
}

#[test]
fn source_changed_color_refreshes_expired_oauth2_token_and_pushes_immediately() {
    let server = MockServer::builder().bearer_token(OLD_TOKEN).start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Work", true);
        account.calendars.get_mut(&id).unwrap().color = Some("#112233".to_owned());
        id
    });
    let backend = ScriptedBackend::new(
        "fresh:color-oauth2",
        "OAuth2",
        &server,
        &calendar,
        Some("#112233"),
    );

    // Expire the old access token before changing the calendar colour.
    server.set_bearer_token(FRESH_TOKEN);
    backend.set_color("#33d17a");
    backend.source_changed();

    let server_color = server.with_account(server.account_id(), |account| {
        account.calendars.get(&calendar).unwrap().color.clone()
    });
    assert_eq!(
        server_color.as_deref(),
        Some("#33d17a"),
        "source_changed must refresh an expired OAuth 2.0 token and push the colour immediately"
    );
}

/// Rotates the server's bearer token once right after the first `CalendarEvent/set`
/// returns HTTP 200, so the cleanup `CalendarEvent/set` destroy hits HTTP 401.
struct RotateAfterFirstEventSet {
    inner: UreqTransport,
    rotate: Arc<dyn Fn() + Send + Sync>,
    rotated: AtomicBool,
}

impl Transport for RotateAfterFirstEventSet {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let is_event_set = request
            .body
            .and_then(|body| std::str::from_utf8(body).ok())
            .is_some_and(|text| text.contains("\"CalendarEvent/set\""));
        let response = self.inner.execute(request)?;
        if is_event_set && response.status == 200 && !self.rotated.swap(true, Ordering::SeqCst) {
            (self.rotate)();
        }
        Ok(response)
    }
}

#[test]
fn decline_invitation_token_expiry_before_cleanup_removes_event_and_sends_one_reply() {
    let server = Arc::new(
        MockServer::builder()
            .bearer_token(OLD_TOKEN)
            .itip_writer(jmap_ical::scheduling_ical)
            .start(),
    );
    let calendar = server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Work", true);
        account.seed_participant_identity("Alice", "mailto:alice@example.com", true);
        id
    });

    let server_for_rotate = Arc::clone(&server);
    let transport = RotateAfterFirstEventSet {
        inner: UreqTransport::default(),
        rotate: Arc::new(move || server_for_rotate.set_bearer_token(FRESH_TOKEN)),
        rotated: AtomicBool::new(false),
    };
    let client = Client::builder()
        .use_websocket(false)
        .transport(transport)
        .connect(server.origin(), Credentials::bearer(OLD_TOKEN))
        .expect("connect");

    let sync = jmap_cal_sync::CalSync::new(client, server.account_id(), calendar.clone())
        .with_server_scheduling(true);

    let declined_invite = "\
BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Test//Test//EN\r\n\
METHOD:REQUEST\r\n\
BEGIN:VEVENT\r\n\
UID:decline-401-step2@example.com\r\n\
DTSTAMP:20260810T080000Z\r\n\
DTSTART:20260810T100000Z\r\n\
DTEND:20260810T110000Z\r\n\
SUMMARY:Status Sync\r\n\
ORGANIZER;CN=Bob:mailto:bob@example.com\r\n\
ATTENDEE;CN=Alice;PARTSTAT=DECLINED:mailto:alice@example.com\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    // Exercise the same 401 retry wrapper `receive_objects_sync` uses via `with_connection`.
    let mut pending = None;
    let result = jmap_backend_core::retry::retry_once_after(
        || {
            pending = None;
            jmap_backend_cal::ops::answer_outcome(&sync, declined_invite, false, &mut pending)
        },
        jmap_cal_sync::SyncError::is_unauthorized,
        || {
            sync.client()
                .set_credentials(Credentials::bearer(FRESH_TOKEN));
            true
        },
    );
    assert!(
        result.is_ok(),
        "answer_outcome retry failed after token expiry: {result:?}"
    );
    assert!(
        pending.is_none(),
        "cleanup removal succeeded on retry, so nothing should remain pending"
    );

    let (event_count, replies) = server.with_account(server.account_id(), |account| {
        (
            account.calendar_events.len(),
            account.scheduling_outbox.len(),
        )
    });
    assert_eq!(
        event_count, 0,
        "temporary declined event must be removed after refreshing the expired token"
    );
    assert_eq!(
        replies, 1,
        "refreshing an expired token before cleanup destroy must not send a second scheduling reply"
    );
}
