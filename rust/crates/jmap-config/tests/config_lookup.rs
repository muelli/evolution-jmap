// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests that lookup results built by `config_lookup` configure a real
//! `ESource` with the expected connection settings, including explicit vs
//! default (zero) ports.

use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::Mutex;

use eds_sys::{ESource, e_source_registry_get_type};
use evo_sys::{
    E_CONFIG_LOOKUP_RESULT_COLLECTION, EConfigLookup, EConfigLookupResult, EConfigLookupResultKind,
};
use glib_sys::{GFALSE, GSList, g_slist_free_full, gboolean};
use gobject_sys::{g_object_new, g_object_unref};
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_collection_sync::Parts;
use jmap_collection_sync::child_source::Connection;
use jmap_config::account::{self, Account};
use jmap_config::config_lookup::{Target, add_password_result};
use jmap_config::lookup_result::JmapLookupResult;

jmap_backend_core::initialise_parents_before_main!(JmapLookupResult);

unsafe extern "C" {
    fn e_config_lookup_new(registry: *mut c_void) -> *mut EConfigLookup;
    fn e_config_lookup_dup_results(
        config_lookup: *mut EConfigLookup,
        kind: EConfigLookupResultKind,
        protocol: *const c_char,
    ) -> *mut GSList;
    fn e_config_lookup_result_configure_source(
        lookup_result: *mut EConfigLookupResult,
        config_lookup: *mut EConfigLookup,
        source: *mut ESource,
    ) -> gboolean;
}

/// `JmapLookupResult::configure_source` schedules its hold release on the
/// default GLib main context. Serialise tests that iterate it so each release
/// runs on the thread that created the hold.
static DEFAULT_CONTEXT: Mutex<()> = Mutex::new(());

/// Runs the pending idles of the default main context so `JmapLookupResult`
/// releases its hold before the objects are unreffed.
fn drain_default_context() {
    // SAFETY: NULL is the default main context. The caller holds `DEFAULT_CONTEXT`.
    while unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GFALSE) } != GFALSE {}
}

/// Builds a password lookup result for `target` and applies it to `source`.
fn configure_with_password_result(email: &str, target: &Target, source: &OwnedSource) {
    let _guard = DEFAULT_CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
    let gtype = register_static::<JmapLookupResult>();
    assert_ne!(gtype, 0, "JmapLookupResult did not register");

    // SAFETY: a plain `ESourceRegistry` with no `g_initable_init` needs no
    // D-Bus connection; `e_config_lookup_new` takes its own reference.
    let registry = unsafe { g_object_new(e_source_registry_get_type(), ptr::null()) };
    assert!(!registry.is_null(), "g_object_new(ESourceRegistry) failed");

    // SAFETY: `registry` is a live `ESourceRegistry`.
    let lookup = unsafe { e_config_lookup_new(registry.cast()) };
    assert!(!lookup.is_null(), "e_config_lookup_new failed");

    // SAFETY: `lookup` is a live `EConfigLookup`.
    unsafe { add_password_result(lookup, email, target) };

    // SAFETY: `lookup` is live and `c"jmap"` is NUL-terminated. The returned
    // list and its elements are `(transfer full)`.
    let list = unsafe {
        e_config_lookup_dup_results(lookup, E_CONFIG_LOOKUP_RESULT_COLLECTION, c"jmap".as_ptr())
    };
    assert!(!list.is_null(), "expected a JMAP lookup result");
    // SAFETY: `list` is non-NULL and holds one `EConfigLookupResult *`.
    let result = unsafe { (*list).data.cast::<EConfigLookupResult>() };
    assert!(!result.is_null(), "lookup result pointer was NULL");

    // SAFETY: `result`, `lookup`, and `source` are all live objects.
    let configured =
        unsafe { e_config_lookup_result_configure_source(result, lookup, source.as_ptr()) };
    assert_ne!(configured, GFALSE, "configure_source returned FALSE");

    drain_default_context();

    unsafe extern "C" fn unref_object(ptr: *mut c_void) {
        // SAFETY: each element of `list` is an owned GObject pointer.
        unsafe { g_object_unref(ptr.cast()) };
    }

    // SAFETY: `list` is `(transfer full)` of GObjects; `lookup` and `registry`
    // each hold one owned reference from above.
    unsafe {
        g_slist_free_full(list, Some(unref_object));
        g_object_unref(lookup.cast());
        g_object_unref(registry.cast());
    }
}

#[test]
fn an_explicit_port_is_written_to_the_configured_source() {
    let source = OwnedSource::new("jmap-config-lookup-explicit-port");
    let target = Target {
        host: "jmap.example.net".into(),
        port: 8443,
        secure: true,
    };

    configure_with_password_result("alice@example.com", &target, &source);

    // SAFETY: `source` is a live `ESource`.
    let account = unsafe { account::read(source.as_ptr()) };
    assert_eq!(account.identity, "alice@example.com");
    assert_eq!(account.connection.host, "jmap.example.net");
    assert_eq!(account.connection.port, Some(8443));
    assert!(account.connection.secure);
}

#[test]
fn a_zero_port_does_not_queue_an_authentication_port_property() {
    let source = OwnedSource::new("jmap-config-lookup-default-port");
    // Seed an existing port on the source. A bare-domain lookup result
    // (`port == 0`) must omit the `port` property instead of writing `0` over
    // the source.
    let seeded = Account {
        identity: "alice@example.com".into(),
        connection: Connection {
            host: "old.example.net".into(),
            port: Some(8443),
            user: Some("alice@example.com".into()),
            auth_method: None,
            secure: true,
        },
        parts: Parts {
            mail: true,
            contacts: true,
            calendars: true,
        },
        oauth2_registered: false,
    };
    // SAFETY: `source` is a live `ESource`.
    unsafe { account::apply(source.as_ptr(), &seeded) };

    let target = Target {
        host: "example.com".into(),
        port: 0,
        secure: true,
    };
    configure_with_password_result("alice@example.com", &target, &source);

    // SAFETY: `source` is a live `ESource`.
    let account = unsafe { account::read(source.as_ptr()) };
    assert_eq!(account.connection.host, "example.com");
    assert_eq!(
        account.connection.port,
        Some(8443),
        "a zero target port must not overwrite the source port with 0"
    );
}
