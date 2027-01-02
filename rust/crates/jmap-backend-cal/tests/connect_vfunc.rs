// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Functional tests for `ECalMetaBackend::connect_sync` through the GObject
//! vfunc surface: success, read-only rights, authentication errors, missing
//! collection, offline/unreachable server, cancellation and null instance.
//!
//! `jmap-backend-book` has the same cases in `tests/connect_vfunc.rs`.

use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_CLIENT_ERROR_AUTHENTICATION_FAILED, E_CLIENT_ERROR_AUTHENTICATION_REQUIRED,
    E_CLIENT_ERROR_INVALID_ARG, E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_AUTHENTICATION_ERROR,
    E_SOURCE_AUTHENTICATION_REJECTED, E_SOURCE_AUTHENTICATION_REQUIRED,
    E_SOURCE_AUTHENTICATION_UNKNOWN, E_SOURCE_CREDENTIAL_PASSWORD,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_RESOURCE,
    E_SOURCE_EXTENSION_SECURITY, ECalBackend, ECalMetaBackend, ESourceAuthenticationResult,
    I_CAL_VEVENT_COMPONENT, e_cal_backend_get_writable, e_cal_meta_backend_info_free,
    e_client_error_quark, e_named_parameters_free, e_named_parameters_new, e_named_parameters_set,
    e_source_authentication_set_host, e_source_authentication_set_port,
    e_source_authentication_set_user, e_source_get_extension, e_source_resource_set_identity,
    e_source_security_set_secure,
};
use gio_sys::{
    G_IO_ERROR_CANCELLED, G_IO_ERROR_HOST_NOT_FOUND, GCancellable, g_cancellable_cancel,
    g_cancellable_new, g_io_error_quark,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free_full, g_slist_length,
    gboolean, gchar,
};
use gobject_sys::{
    g_object_new, g_object_unref, g_type_class_peek, g_type_class_ref, g_type_class_unref,
};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_mock::MockServer;
use jmap_proto::calendars::CalendarRights;

mod common;
use common::{Fixture, assert_offline};

/// A real `JmapCalBackend` GObject with an `ESource` configured for one endpoint.
struct RealCalBackend {
    raw: *mut ECalMetaBackend,
    _source: OwnedSource,
}

impl RealCalBackend {
    fn new(host: &str, port: u16, user: Option<&str>, resource_id: Option<&str>) -> Self {
        let source = OwnedSource::new("jmap-cal-connect-vfunc");
        let c_host = CString::new(host).unwrap();
        // SAFETY: live `ESource` and valid NUL-terminated strings copied by EDS setters.
        unsafe {
            let _ = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c_host.as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            if let Some(user) = user {
                let c_user = CString::new(user).unwrap();
                e_source_authentication_set_user(auth.cast(), c_user.as_ptr());
            }
            let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), GFALSE);
            if let Some(id) = resource_id {
                let c_id = CString::new(id).unwrap();
                let res =
                    e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_RESOURCE.as_ptr());
                e_source_resource_set_identity(res.cast(), c_id.as_ptr());
            }
        }

        let gtype = register_static::<JmapCalBackend>();
        assert_ne!(gtype, 0, "JmapCalBackend failed to register");
        // SAFETY: registered type, valid `source` and `kind` construct properties, NULL terminator.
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

    fn for_origin(origin: &str, user: Option<&str>, resource_id: Option<&str>) -> Self {
        let (host, port) = origin
            .trim_start_matches("http://")
            .split_once(':')
            .expect("origin has host:port");
        Self::new(host, port.parse().expect("numeric port"), user, resource_id)
    }

    fn class(&self) -> &JmapCalBackendClass {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: the live instance keeps its class referenced.
        unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() }
    }

    fn is_connected(&self) -> bool {
        // SAFETY: `self.raw` points to a live `JmapCalBackend` instance.
        unsafe { (*self.raw.cast::<JmapCalBackend>()).is_connected() }
    }

    fn is_writable(&self) -> bool {
        // SAFETY: `self.raw` is a live `ECalBackend`.
        unsafe { e_cal_backend_get_writable(self.raw.cast::<ECalBackend>()) != GFALSE }
    }

    fn connect(
        &self,
        password: Option<&str>,
        cancellable: *mut GCancellable,
    ) -> (gboolean, ESourceAuthenticationResult, *mut GError) {
        let vfunc = self
            .class()
            .parent_class
            .connect_sync
            .expect("connect_sync");
        let creds = password.map(|pw| {
            // SAFETY: allocated with EDS and freed after `connect_sync`.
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
        let mut auth_result = E_SOURCE_AUTHENTICATION_REJECTED;
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, valid optional credentials and cancellable, writable out-params.
        let ok = unsafe {
            vfunc(
                self.raw,
                creds.map_or(ptr::null(), |p| p.cast_const()),
                &mut auth_result,
                ptr::null_mut(),
                ptr::null_mut(),
                cancellable,
                &mut error,
            )
        };
        if let Some(params) = creds {
            // SAFETY: allocated above with `e_named_parameters_new`.
            unsafe { e_named_parameters_free(params) };
        }
        (ok, auth_result, error)
    }

    fn disconnect(&self) {
        let vfunc = self
            .class()
            .parent_class
            .disconnect_sync
            .expect("disconnect_sync");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend and writable error pointer.
        let ok = unsafe { vfunc(self.raw, ptr::null_mut(), &mut error) };
        assert_eq!(ok, GTRUE, "disconnect_sync failed");
        assert!(error.is_null(), "disconnect_sync set an error");
    }

    fn list_existing(&self) -> (gboolean, u32, *mut GError) {
        let vfunc = self
            .class()
            .parent_class
            .list_existing_sync
            .expect("list_existing_sync");
        let mut tag: *mut gchar = ptr::null_mut();
        let mut objects: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend and valid out-parameters.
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

    fn assert_list_reports_offline(&self) {
        let (ok, count, mut error) = self.list_existing();
        assert_eq!(ok, GFALSE, "disconnected backend must refuse list_existing");
        assert_eq!(count, 0);
        // SAFETY: `error` was set by `list_existing_sync` and is freed by `assert_offline`.
        unsafe { assert_offline(&mut error) };
    }
}

impl Drop for RealCalBackend {
    fn drop(&mut self) {
        // SAFETY: releases the single reference from `g_object_new`.
        unsafe { g_object_unref(self.raw.cast()) };
    }
}

/// A loopback port that refuses connections.
///
/// Port 1 is outside the ephemeral range, so no mock server of a test that
/// runs at the same time can take it. A port from a dropped listener on port
/// 0 is free again, and a mock server got it once: the connect then succeeded.
const CLOSED_LOOPBACK_PORT: u16 = 1;

/// Asserts that `error` matches `(domain, code)` and frees it.
///
/// # Safety
///
/// `error` must be non-NULL and point to an owned `GError`.
unsafe fn assert_gerror(error: *mut GError, domain: u32, code: i32) {
    assert!(!error.is_null(), "the call failed without setting a GError");
    // SAFETY: `error` is a non-NULL owned GError per caller contract.
    unsafe {
        assert_eq!((*error).domain, domain, "error domain");
        assert_eq!((*error).code, code, "error code");
        assert!(!(*error).message.is_null(), "error message must be set");
        g_error_free(error);
    }
}

#[test]
fn connect_sync_opens_a_writable_collection_and_serves_operations() {
    let fixture = Fixture::start();
    fixture.seed_default("Sprint review", "2026-03-04T09:00:00");
    let backend = RealCalBackend::for_origin(fixture.server.origin(), None, None);

    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GTRUE, "connect_sync must succeed");
    assert!(
        error.is_null(),
        "successful connect_sync must not set error"
    );
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ACCEPTED);
    assert!(backend.is_connected(), "connection must be stored");
    assert!(
        backend.is_writable(),
        "writable calendar must set backend writable"
    );

    let (listed, count, list_err) = backend.list_existing();
    assert_eq!(listed, GTRUE, "list_existing_sync must succeed");
    assert!(list_err.is_null());
    assert_eq!(count, 1, "list_existing_sync must see the seeded event");

    backend.disconnect();
    assert!(!backend.is_connected());
    backend.assert_list_reports_offline();
}

#[test]
fn connect_sync_marks_a_read_only_collection_not_writable() {
    let fixture = Fixture::start();
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&fixture.account_id).unwrap();
        account.calendars.get_mut(&fixture.ours).unwrap().my_rights =
            Some(CalendarRights::read_only());
    }
    let backend = RealCalBackend::for_origin(fixture.server.origin(), None, None);

    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GTRUE, "connect_sync on read-only calendar must succeed");
    assert!(error.is_null());
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ACCEPTED);
    assert!(
        !backend.is_writable(),
        "read-only calendar must mark backend not writable"
    );

    backend.disconnect();
}

#[test]
fn connect_sync_with_wrong_password_reports_rejected_and_stays_disconnected() {
    let fixture = Fixture::start_with(MockServer::builder().basic_auth("vera", "hunter2"));
    let backend = RealCalBackend::for_origin(fixture.server.origin(), Some("vera"), None);

    let (ok, auth_result, error) = backend.connect(Some("wrong"), ptr::null_mut());
    assert_eq!(ok, GFALSE);
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_REJECTED);
    // SAFETY: `connect` failed and returned an owned `GError`.
    unsafe {
        assert_gerror(
            error,
            e_client_error_quark(),
            E_CLIENT_ERROR_AUTHENTICATION_FAILED as i32,
        );
    }
    assert!(!backend.is_connected());
    backend.assert_list_reports_offline();
}

#[test]
fn connect_sync_without_a_password_asks_for_credentials_and_stays_disconnected() {
    let fixture = Fixture::start_with(MockServer::builder().basic_auth("vera", "hunter2"));
    let backend = RealCalBackend::for_origin(fixture.server.origin(), Some("vera"), None);

    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GFALSE);
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_REQUIRED);
    // SAFETY: `connect` failed and returned an owned `GError`.
    unsafe {
        assert_gerror(
            error,
            e_client_error_quark(),
            E_CLIENT_ERROR_AUTHENTICATION_REQUIRED as i32,
        );
    }
    assert!(!backend.is_connected());
    backend.assert_list_reports_offline();
}

#[test]
fn connect_sync_for_a_missing_collection_reports_error_and_stays_disconnected() {
    let fixture = Fixture::start();
    let backend =
        RealCalBackend::for_origin(fixture.server.origin(), None, Some("no-such-collection"));

    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GFALSE);
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ERROR);
    // SAFETY: `connect` failed and returned an owned `GError`.
    unsafe {
        assert_gerror(
            error,
            e_client_error_quark(),
            E_CLIENT_ERROR_INVALID_ARG as i32,
        );
    }
    assert!(!backend.is_connected());
    backend.assert_list_reports_offline();
}

#[test]
fn connect_sync_when_server_is_unreachable_reports_host_not_found_and_stays_disconnected() {
    let port = CLOSED_LOOPBACK_PORT;
    let backend = RealCalBackend::new("127.0.0.1", port, None, None);

    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GFALSE);
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ERROR);
    // SAFETY: `connect` failed and returned an owned `GError`.
    unsafe {
        assert_gerror(error, g_io_error_quark(), G_IO_ERROR_HOST_NOT_FOUND);
    }
    assert!(!backend.is_connected());
    backend.assert_list_reports_offline();
}

#[test]
fn connect_sync_when_cancelled_reports_cancelled_and_stays_disconnected() {
    let fixture = Fixture::start();
    let backend = RealCalBackend::for_origin(fixture.server.origin(), None, None);
    // SAFETY: creates a new cancellable and cancels it; freed below.
    let cancellable = unsafe {
        let c = g_cancellable_new();
        g_cancellable_cancel(c);
        c
    };

    let (ok, _auth_result, error) = backend.connect(None, cancellable);
    // SAFETY: releases the single reference from `g_cancellable_new`.
    unsafe { g_object_unref(cancellable.cast()) };

    assert_eq!(ok, GFALSE);
    // SAFETY: `connect` failed and returned an owned `GError`.
    unsafe {
        assert_gerror(error, g_io_error_quark(), G_IO_ERROR_CANCELLED);
    }
    assert!(!backend.is_connected());
    backend.assert_list_reports_offline();
}

#[test]
fn connect_sync_on_null_instance_reports_offline() {
    let gtype = register_static::<JmapCalBackend>();
    assert_ne!(gtype, 0);
    // SAFETY: class ref gives the initialized class struct, unreffed before return.
    unsafe {
        let class = g_type_class_ref(gtype).cast::<JmapCalBackendClass>();
        let vfunc = (*class).parent_class.connect_sync.expect("connect_sync");
        let mut auth_result = E_SOURCE_AUTHENTICATION_ACCEPTED;
        let mut error: *mut GError = ptr::null_mut();
        let ok = vfunc(
            ptr::null_mut(),
            ptr::null(),
            &mut auth_result,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        assert_eq!(ok, GFALSE);
        assert_offline(&mut error);
    }
}

#[test]
fn connect_sync_stays_offline_for_an_ended_share() {
    let fixture = Fixture::start();
    let backend = RealCalBackend::for_origin(fixture.server.origin(), None, None);

    // SAFETY: live `ESource` owned by `backend`.
    unsafe { jmap_config::ended_share::write(backend._source.as_ptr(), Some(1)) };
    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GFALSE, "ended share must not connect");
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_UNKNOWN);
    // SAFETY: `connect` failed and returned an owned `GError`.
    unsafe { assert_gerror(error, g_io_error_quark(), G_IO_ERROR_HOST_NOT_FOUND) };
    assert!(!backend.is_connected());
    assert_eq!(
        fixture.server.api_requests(),
        0,
        "ended share must send no request to the server"
    );

    // Clearing the mark lets a returning share connect again.
    // SAFETY: live `ESource` owned by `backend`.
    unsafe { jmap_config::ended_share::write(backend._source.as_ptr(), None) };
    let (ok, auth_result, error) = backend.connect(None, ptr::null_mut());
    assert_eq!(ok, GTRUE, "returning share must connect again");
    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ACCEPTED);
    assert!(error.is_null());
    assert!(backend.is_connected());
}
