// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Functional tests for `EBackendClass::get_destination_address` and
//! `EBookBackendClass::impl_get_backend_property` on a real `JmapBookBackend`.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_SECURITY, EBackend, EBookMetaBackend, e_source_authentication_set_host,
    e_source_authentication_set_port, e_source_get_extension, e_source_security_set_secure,
};
use glib_sys::{GFALSE, GTRUE, g_free, gchar};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_peek};
use jmap_backend_book::backend::{JmapBookBackend, JmapBookBackendClass};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;

struct RealBookBackend {
    raw: *mut EBookMetaBackend,
    _source: OwnedSource,
}

impl RealBookBackend {
    fn new(host: Option<&str>, port: Option<u16>, secure: Option<bool>) -> Self {
        let source = OwnedSource::new("jmap-book-backend-properties");
        // SAFETY: live source; extensions are owned by the source and setters copy their inputs.
        unsafe {
            let _ =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_ADDRESS_BOOK.as_ptr());
            if host.is_some() || port.is_some() {
                let auth = e_source_get_extension(
                    source.as_ptr(),
                    E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr(),
                );
                if let Some(host) = host {
                    let c_host = CString::new(host).unwrap();
                    e_source_authentication_set_host(auth.cast(), c_host.as_ptr());
                }
                if let Some(port) = port {
                    e_source_authentication_set_port(auth.cast(), port);
                }
            }
            if let Some(secure) = secure {
                let sec =
                    e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
                e_source_security_set_secure(sec.cast(), if secure { GTRUE } else { GFALSE });
            }
        }

        let gtype = register_static::<JmapBookBackend>();
        assert_ne!(gtype, 0, "JmapBookBackend failed to register");
        // SAFETY: registered type, valid `source` construct property, NULL terminator.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<EBookMetaBackend>();
        assert!(!raw.is_null(), "g_object_new returned NULL");
        Self {
            raw,
            _source: source,
        }
    }

    fn class(&self) -> &JmapBookBackendClass {
        let gtype = register_static::<JmapBookBackend>();
        // SAFETY: the live instance keeps its class referenced.
        unsafe { &*g_type_class_peek(gtype).cast::<JmapBookBackendClass>() }
    }

    fn destination_address(&self) -> Option<(String, u16)> {
        let get_dest = self
            .class()
            .parent_class
            .parent_class
            .parent_class
            .parent_class
            .get_destination_address
            .expect("get_destination_address");
        let mut host: *mut gchar = ptr::null_mut();
        let mut port: u16 = 0;
        // SAFETY: live backend and writable out-parameters; returned host is owned GLib string.
        unsafe {
            let ok = get_dest(self.raw.cast::<EBackend>(), &mut host, &mut port);
            if ok == GFALSE {
                assert!(host.is_null(), "host out-parameter must stay NULL on FALSE");
                assert_eq!(port, 0, "port out-parameter must stay untouched on FALSE");
                return None;
            }
            let text = read_string(host).expect("TRUE must write a non-NULL host");
            g_free(host.cast());
            Some((text, port))
        }
    }

    fn property(&self, name: Option<&CStr>) -> Option<String> {
        let get_prop = self
            .class()
            .parent_class
            .parent_class
            .parent_class
            .impl_get_backend_property
            .expect("impl_get_backend_property");
        // SAFETY: live backend and valid NUL-terminated or NULL property name; result is freed.
        unsafe {
            let raw = get_prop(
                self.raw.cast(),
                name.map_or(ptr::null(), |prop| prop.as_ptr()),
            );
            let value = read_string(raw);
            g_free(raw.cast());
            value
        }
    }
}

impl Drop for RealBookBackend {
    fn drop(&mut self) {
        // SAFETY: releases the single reference from `g_object_new`.
        unsafe { g_object_unref(self.raw.cast()) };
    }
}

#[test]
fn get_destination_address_resolves_configured_host_and_port() {
    let explicit = RealBookBackend::new(Some("jmap.example.test"), Some(8443), Some(false));
    assert_eq!(
        explicit.destination_address(),
        Some(("jmap.example.test".to_owned(), 8443))
    );

    let default_https = RealBookBackend::new(Some("secure.example.test"), None, Some(true));
    assert_eq!(
        default_https.destination_address(),
        Some(("secure.example.test".to_owned(), 443))
    );
}

#[test]
fn get_destination_address_returns_false_when_source_has_no_host() {
    let no_host = RealBookBackend::new(None, None, None);
    assert_eq!(no_host.destination_address(), None);
}

#[test]
fn get_backend_property_handles_null_name_unknown_property_and_capabilities() {
    let backend = RealBookBackend::new(Some("127.0.0.1"), Some(8080), Some(false));

    let caps = backend
        .property(Some(c"capabilities"))
        .expect("capabilities property must be returned");
    assert_eq!(
        jmap_backend_core::version::from_capabilities(&caps),
        Some(jmap_backend_core::version::STRING),
        "{caps:?}"
    );
    assert!(
        caps.split(',').any(|cap| cap == "contact-lists"),
        "{caps:?}"
    );

    // Non-special property chains up to the parent class without altering it.
    assert_eq!(backend.property(Some(c"jmap-unknown-test-property")), None);

    // Passing a NULL property name must not dereference NULL or panic.
    assert_eq!(backend.property(None), None);
}
