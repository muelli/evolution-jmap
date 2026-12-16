// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `ECalBackendClass::impl_get_backend_property` on a real
//! `ECalMetaBackend`: static capabilities and `cal-email-address`.

use std::collections::BTreeMap;
use std::env;
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_SOURCE_CREDENTIAL_PASSWORD, E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY,
    EBackend, ECalBackendSync, ECalMetaBackend, I_CAL_VEVENT_COMPONENT, e_named_parameters_free,
    e_named_parameters_new, e_named_parameters_set, e_source_authentication_set_host,
    e_source_authentication_set_method, e_source_authentication_set_port,
    e_source_authentication_set_user, e_source_get_extension, e_source_security_set_secure,
};
use glib_sys::{GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free_full, gchar};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_cal::marshal::take_string;
use jmap_backend_core::api_token::API_TOKEN_METHOD;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_mock::MockServer;
use jmap_proto::calendars::ParticipantIdentity;

/// A real `JmapCalBackend` instance backed by a configured `ESource`.
struct Backend {
    raw: *mut ECalMetaBackend,
    _source: OwnedSource,
}

impl Backend {
    fn for_origin(origin: &str, user: Option<&str>, method: Option<&str>) -> Self {
        let (secure, rest) = if let Some(rest) = origin.strip_prefix("https://") {
            (1, rest)
        } else if let Some(rest) = origin.strip_prefix("http://") {
            (0, rest)
        } else {
            panic!("unexpected origin scheme: {origin}");
        };
        let rest = rest.trim_end_matches('/');
        let (host, port) = if let Some(after_open) = rest.strip_prefix('[') {
            let (addr, tail) = after_open
                .split_once(']')
                .expect("IPv6 origin has closing bracket");
            let port: u16 = tail
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(if secure != 0 { 443 } else { 80 });
            (addr.to_owned(), port)
        } else if let Some((h, p)) = rest.rsplit_once(':') {
            (h.to_owned(), p.parse().expect("origin port"))
        } else {
            (rest.to_owned(), if secure != 0 { 443 } else { 80 })
        };

        let source = OwnedSource::new("jmap-cal-backend-properties");
        // SAFETY: live source; extensions are owned by the source and setters copy their inputs.
        unsafe {
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            let host_c = CString::new(host).unwrap();
            e_source_authentication_set_host(auth.cast(), host_c.as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            if let Some(user) = user {
                let user_c = CString::new(user).unwrap();
                e_source_authentication_set_user(auth.cast(), user_c.as_ptr());
            }
            if let Some(method) = method {
                let method_c = CString::new(method).unwrap();
                e_source_authentication_set_method(auth.cast(), method_c.as_ptr());
            }
            let security =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(security.cast(), secure);
        }
        Self::from_source(source)
    }

    fn offline(user: Option<&str>) -> Self {
        let source = OwnedSource::new("jmap-cal-backend-properties-offline");
        if let Some(user) = user {
            // SAFETY: live source; extension is owned by the source and setter copies the string.
            unsafe {
                let auth = e_source_get_extension(
                    source.as_ptr(),
                    E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr(),
                );
                let user_c = CString::new(user).unwrap();
                e_source_authentication_set_user(auth.cast(), user_c.as_ptr());
            }
        }
        Self::from_source(source)
    }

    fn from_source(source: OwnedSource) -> Self {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: registered type, construct properties of `ECalBackend`, NULL terminator.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                c"kind".as_ptr(),
                I_CAL_VEVENT_COMPONENT,
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<ECalMetaBackend>();
        assert!(!raw.is_null(), "g_object_new returned NULL");
        Self {
            raw,
            _source: source,
        }
    }

    fn class(&self) -> &JmapCalBackendClass {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: the instance holds a reference to its class.
        unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() }
    }

    fn connect_with_password(&self, password: Option<&str>) {
        let connect = self
            .class()
            .parent_class
            .connect_sync
            .expect("connect_sync");
        let creds = password.map(|pw| {
            // SAFETY: allocated with EDS and freed below.
            unsafe {
                let params = e_named_parameters_new();
                let value = CString::new(pw).unwrap();
                e_named_parameters_set(
                    params,
                    E_SOURCE_CREDENTIAL_PASSWORD.as_ptr(),
                    value.as_ptr(),
                );
                params
            }
        });
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, valid or NULL credentials, writable error out-parameter.
        let ok = unsafe {
            connect(
                self.raw,
                creds.map_or(ptr::null(), |p| p.cast_const()),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            )
        };
        if let Some(params) = creds {
            // SAFETY: allocated above with `e_named_parameters_new`.
            unsafe { e_named_parameters_free(params) };
        }
        if !error.is_null() {
            // SAFETY: GError set by `connect_sync`.
            let message = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            panic!("connect_sync failed: {message}");
        }
        assert_eq!(ok, GTRUE, "connect_sync returned FALSE");
    }

    fn connect(&self) {
        self.connect_with_password(Some("secret"));
    }

    fn disconnect(&self) {
        let disconnect = self
            .class()
            .parent_class
            .disconnect_sync
            .expect("disconnect_sync");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, NULL cancellable, writable error out-parameter.
        let ok = unsafe { disconnect(self.raw, ptr::null_mut(), &mut error) };
        assert!(error.is_null(), "disconnect_sync set an error");
        assert_eq!(ok, GTRUE, "disconnect_sync returned FALSE");
    }

    fn property(&self, name: &CStr) -> Option<String> {
        let get_prop = self
            .class()
            .parent_class
            .parent_class
            .parent_class
            .impl_get_backend_property
            .expect("impl_get_backend_property");
        // SAFETY: live backend and NUL-terminated property name; returned GLib string is freed by `take_string`.
        unsafe { take_string(get_prop(self.raw.cast(), name.as_ptr())) }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: reference returned by `g_object_new`.
        unsafe { g_object_unref(self.raw.cast()) };
    }
}

fn server_with_calendar() -> MockServer {
    let server = MockServer::builder().start();
    server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Personal", true);
    });
    server
}

/// The GUI reads the version of the calendar service from the capabilities.
#[test]
fn the_capabilities_hold_the_version_of_this_build() {
    let backend = Backend::offline(None);
    let caps = backend
        .property(c"capabilities")
        .expect("capabilities property must be returned");
    assert_eq!(
        jmap_backend_core::version::from_capabilities(&caps),
        Some(jmap_backend_core::version::STRING),
        "{caps:?}"
    );
    assert!(
        caps.split(',').any(|cap| cap == "create-messages"),
        "{caps:?}"
    );
}

#[test]
fn capabilities_advertise_unsupported_alarms_and_this_and_prior() {
    let backend = Backend::offline(None);
    let raw = backend
        .property(c"capabilities")
        .expect("capabilities property must be returned");
    let caps: Vec<&str> = raw.split(',').filter(|c| !c.is_empty()).collect();

    for expected in [
        "create-messages",
        "save-schedules",
        "itip-suppress-on-remove-supported",
        "no-alarm-repeat",
        "no-procedure-alarms",
        "no-thisandprior",
    ] {
        assert!(
            caps.contains(&expected),
            "expected capability {expected:?} in {caps:?}"
        );
    }
    // A reminder that plays a sound or sends a mail goes to the server and comes
    // back, so the event editor offers both.
    for offered in ["no-audio-alarms", "no-email-alarms"] {
        assert!(!caps.contains(&offered), "{offered:?} in {caps:?}");
    }

    // ECalMetaBackend handles THIS_AND_FUTURE by splitting the series into two events,
    // and JSCalendar supports display alerts and positive trigger offsets.
    for forbidden in [
        "no-thisandfuture",
        "no-display-alarms",
        "no-alarm-after-start",
    ] {
        assert!(
            !caps.contains(&forbidden),
            "must not advertise {forbidden:?} in {caps:?}"
        );
    }

    let mut deduped = caps.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(
        deduped.len(),
        caps.len(),
        "duplicate capabilities: {caps:?}"
    );
}

/// Evolution shows the colour of one event in its editor only with this capability.
#[test]
fn capabilities_offer_a_colour_for_each_event() {
    let backend = Backend::offline(None);
    let caps = backend
        .property(c"capabilities")
        .expect("capabilities property must be returned");
    assert!(
        caps.split(',').any(|cap| cap == "component-color"),
        "{caps:?}"
    );
}

#[test]
fn cal_email_address_resolves_default_participant_identity_on_connect() {
    let server = server_with_calendar();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "plain-login".to_owned();
        account.seed_participant_identity("Alias", "mailto:alias@example.com", false);
        account.seed_participant_identity(
            "Alice Work",
            "  MAILTO:Alice.Work@example.com?subject=ignored  ",
            true,
        );
    });

    let backend = Backend::for_origin(server.origin(), Some("plain-login"), None);
    backend.connect();

    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("Alice.Work@example.com")
    );
}

#[test]
fn cal_email_address_falls_back_to_first_participant_identity_send_to() {
    let server = server_with_calendar();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "plain-login".to_owned();
        let id = account.participant_identities.alloc_id();
        let mut identity = ParticipantIdentity::new("Alice IMIP")
            .with_id(id.clone())
            .is_default(false);
        identity.send_to = Some(BTreeMap::from([(
            "imip".to_owned(),
            "mailto:imip-only@example.com".to_owned(),
        )]));
        account.participant_identities.seed_with_id(id, identity);
    });

    let backend = Backend::for_origin(server.origin(), Some("plain-login"), None);
    backend.connect();

    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("imip-only@example.com")
    );
}

#[test]
fn cal_email_address_falls_back_to_session_username_when_no_identities_exist() {
    let server = server_with_calendar();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "session.user@example.com".to_owned();
    });

    let backend = Backend::for_origin(server.origin(), Some("plain-login"), None);
    backend.connect();

    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("session.user@example.com")
    );
}

#[test]
fn cal_email_address_falls_back_to_source_user_before_connect_and_ignores_non_email_login() {
    let with_email = Backend::offline(Some("offline@example.com"));
    assert_eq!(
        with_email.property(c"cal-email-address").as_deref(),
        Some("offline@example.com")
    );

    let with_login = Backend::offline(Some("plain-login"));
    assert_eq!(with_login.property(c"cal-email-address"), None);

    let without_user = Backend::offline(None);
    assert_eq!(without_user.property(c"cal-email-address"), None);
}

#[test]
fn cal_email_address_survives_disconnect_for_offline_use() {
    let server = server_with_calendar();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "plain-login".to_owned();
        account.seed_participant_identity("Alice", "mailto:cached@example.com", true);
    });

    let backend = Backend::for_origin(server.origin(), Some("plain-login"), None);
    backend.connect();
    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("cached@example.com")
    );

    backend.disconnect();
    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("cached@example.com")
    );
}

#[test]
fn participant_identity_failure_does_not_fail_connect_sync() {
    let server = MockServer::builder().bearer_token("tok123").start();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "plain-login".to_owned();
        account.seed_calendar("Personal", true);
    });
    // Allow GET /.well-known/jmap (1st) and Calendar/get (2nd), then reject ParticipantIdentity/get (3rd).
    server.expire_bearer_token_after(2);

    let backend = Backend::for_origin(
        server.origin(),
        Some("fallback@example.com"),
        Some(API_TOKEN_METHOD.to_str().unwrap()),
    );
    backend.connect_with_password(Some("tok123"));

    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("fallback@example.com")
    );
}

#[test]
fn get_backend_property_handles_null_name_unknown_property_and_auth_without_user() {
    // Source with an [Authentication] extension (host+port) but no user set.
    let no_user = Backend::for_origin("http://127.0.0.1:8080", None, None);
    assert_eq!(no_user.property(c"cal-email-address"), None);

    // Non-special property chains up to parent without altering it.
    assert_eq!(no_user.property(c"jmap-unknown-test-property"), None);

    // Passing a NULL property name must not dereference NULL or panic.
    let get_prop = no_user
        .class()
        .parent_class
        .parent_class
        .parent_class
        .impl_get_backend_property
        .expect("impl_get_backend_property");
    // SAFETY: live backend, testing NULL `prop_name` guard.
    let raw = unsafe { get_prop(no_user.raw.cast(), ptr::null()) };
    assert!(raw.is_null(), "NULL property name should return NULL");
}

#[test]
fn get_destination_address_returns_false_when_source_has_no_host() {
    let backend = Backend::offline(None);
    let get_dest = backend
        .class()
        .parent_class
        .parent_class
        .parent_class
        .parent_class
        .get_destination_address
        .expect("get_destination_address");

    let mut host: *mut gchar = ptr::null_mut();
    let mut port: u16 = 0;
    // SAFETY: live backend and writable out-parameters.
    let ok = unsafe { get_dest(backend.raw.cast::<EBackend>(), &mut host, &mut port) };
    assert_eq!(
        ok, GFALSE,
        "source without a configured host must return FALSE"
    );
    assert!(host.is_null(), "host out-parameter must stay NULL");
    assert_eq!(port, 0, "port out-parameter must stay untouched");
}

#[test]
fn get_free_busy_when_disconnected_chains_up_to_parent() {
    let backend = Backend::offline(None);
    let get_fb = backend
        .class()
        .parent_class
        .parent_class
        .get_free_busy_sync
        .expect("get_free_busy_sync");
    let mut out_freebusy: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live backend, NULL users list, writable out-parameters.
    unsafe {
        get_fb(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
            1_788_220_800,
            1_788_307_200,
            &mut out_freebusy,
            &mut error,
        );
        if !out_freebusy.is_null() {
            g_slist_free_full(out_freebusy, Some(g_free));
        }
        if !error.is_null() {
            g_error_free(error);
        }
    }
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn live_server_resolves_cal_email_address_and_static_capabilities() {
    let Ok(origin) = env::var("JMAP_LIVE_SERVER_URL") else {
        eprintln!("JMAP_LIVE_SERVER_URL not set: skipping live backend properties test");
        return;
    };
    let Ok(user) = env::var("JMAP_LIVE_SERVER_WRITE_USER") else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER not set: skipping live backend properties test");
        return;
    };
    let password = env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD")
        .expect("JMAP_LIVE_SERVER_WRITE_PASSWORD must be set with JMAP_LIVE_SERVER_WRITE_USER");

    let backend = Backend::for_origin(&origin, Some(&user), None);
    backend.connect_with_password(Some(&password));

    let caps = backend
        .property(c"capabilities")
        .expect("capabilities property");
    let cap_list: Vec<&str> = caps.split(',').filter(|c| !c.is_empty()).collect();
    for expected in [
        "create-messages",
        "save-schedules",
        "itip-suppress-on-remove-supported",
        "no-alarm-repeat",
        "no-procedure-alarms",
        "no-thisandprior",
    ] {
        assert!(
            cap_list.contains(&expected),
            "expected capability {expected:?} in {cap_list:?}"
        );
    }
    // A reminder that plays a sound or sends a mail goes to the server and comes
    // back, so the event editor offers both.
    for offered in ["no-audio-alarms", "no-email-alarms"] {
        assert!(!cap_list.contains(&offered), "{offered:?} in {cap_list:?}");
    }

    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some(user.as_str()),
        "live JMAP server should resolve ParticipantIdentity email address"
    );
    // Confirm the value came from connect_sync (ParticipantIdentity/get), not only source fallback.
    let cached = unsafe {
        (*backend.raw.cast::<JmapCalBackend>())
            .cal_email_address()
            .expect("cal_email_address slot initialized")
            .read()
            .unwrap()
            .clone()
    };
    assert_eq!(cached.as_deref(), Some(user.as_str()));
    backend.disconnect();
    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some(user.as_str()),
        "resolved cal-email-address must survive disconnect"
    );
}
