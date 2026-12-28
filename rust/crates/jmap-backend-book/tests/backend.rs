// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for the `EBookMetaBackend` subclass and vfunc dispatch over `JmapBookBackend`.

use std::ffi::{CStr, CString};
use std::mem::{MaybeUninit, size_of};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{
    E_CONFLICT_RESOLUTION_FAIL, E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_AUTHENTICATION_REJECTED,
    EBackendClass, EBookMetaBackend, EBookMetaBackendClass, EBookMetaBackendInfo, EContact,
    e_backend_get_type, e_book_meta_backend_get_type, e_book_meta_backend_info_free,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_free, g_slist_free_full, g_slist_length, g_slist_nth_data,
    gboolean, gchar,
};
use gobject_sys::{
    GTypeQuery, g_type_class_peek, g_type_class_ref, g_type_class_unref, g_type_name,
    g_type_parent, g_type_query,
};
use jmap_backend_book::backend::{JmapBookBackend, JmapBookBackendClass, parent_class};
use jmap_backend_book::marshal;
use jmap_backend_core::push::PushRefresh;
use jmap_backend_core::subclass::{ObjectSubclass, register_static};
use jmap_client::eventsource::expand_url;
use jmap_mock::MockServer;

/// The class EDS would dispatch through, kept referenced for the test's
/// duration so the vfunc pointers stay valid.
struct Class(*mut JmapBookBackendClass);

impl Class {
    fn get() -> Self {
        let gtype = register_static::<JmapBookBackend>();
        assert_ne!(gtype, 0, "the backend type did not register");
        // SAFETY: Referencing the registered class runs class_init, returning the class struct.
        Self(unsafe { g_type_class_ref(gtype) }.cast())
    }

    /// The `EBookMetaBackendClass` struct containing the overridden vfunc slots.
    fn vfuncs(&self) -> &EBookMetaBackendClass {
        // SAFETY: the class is referenced and leads with the parent's.
        unsafe { &(*self.0).parent_class }
    }

    /// The `EBookBackendClass` half where `impl_get_backend_property` lives.
    fn book_vfuncs(&self) -> &eds_sys::EBookBackendClass {
        &self.vfuncs().parent_class.parent_class
    }

    /// The `EBackendClass` half where `get_destination_address` lives.
    fn backend_vfuncs(&self) -> &EBackendClass {
        &self.vfuncs().parent_class.parent_class.parent_class
    }
}

impl Drop for Class {
    fn drop(&mut self) {
        // SAFETY: the reference taken in `get` is given back exactly once.
        unsafe { g_type_class_unref(self.0.cast()) };
    }
}

mod common;
use common::{Detached, Fixture, assert_offline};

// ---------------------------------------------------------------------------
// the type itself

#[test]
fn the_backend_registers_as_a_subclass_of_ebookmetabackend() {
    let gtype = register_static::<JmapBookBackend>();
    assert_ne!(gtype, 0);

    // SAFETY: `gtype` is a registered type.
    let name = unsafe { CStr::from_ptr(g_type_name(gtype)) };
    assert_eq!(name, JmapBookBackend::NAME);
    assert_eq!(
        unsafe { g_type_parent(gtype) },
        unsafe { e_book_meta_backend_get_type() },
        "the backend must derive from EBookMetaBackend, or it gets none of the cache"
    );
}

/// Verifies that registered sizes match Rust struct sizes.
#[test]
fn the_registered_sizes_are_the_rust_struct_sizes() {
    let gtype = register_static::<JmapBookBackend>();
    let mut query = MaybeUninit::<GTypeQuery>::zeroed();
    // SAFETY: `gtype` is registered and `query` is writable.
    let query = unsafe {
        g_type_query(gtype, query.as_mut_ptr());
        query.assume_init()
    };

    assert_eq!(query.instance_size as usize, size_of::<JmapBookBackend>());
    assert_eq!(query.class_size as usize, size_of::<JmapBookBackendClass>());
    assert!(
        size_of::<JmapBookBackend>() > size_of::<EBookMetaBackend>(),
        "the instance struct must have room for the session on top of the parent"
    );
}

/// Ensures all expected `EBookMetaBackend` vfuncs are registered.
#[test]
fn class_init_installs_every_vfunc_the_meta_backend_dispatches_on() {
    let class = Class::get();
    let vfuncs = class.vfuncs();

    assert!(vfuncs.connect_sync.is_some(), "connect_sync");
    assert!(vfuncs.disconnect_sync.is_some(), "disconnect_sync");
    assert!(vfuncs.list_existing_sync.is_some(), "list_existing_sync");
    assert!(vfuncs.get_changes_sync.is_some(), "get_changes_sync");
    assert!(vfuncs.load_contact_sync.is_some(), "load_contact_sync");
    assert!(vfuncs.save_contact_sync.is_some(), "save_contact_sync");
    assert!(vfuncs.remove_contact_sync.is_some(), "remove_contact_sync");
}

/// `get_changes_sync` falls back to parent class implementation for full cache diffing.
#[test]
fn the_parent_class_offers_a_get_changes_sync_to_chain_up_to() {
    let _class = Class::get();
    let parent = parent_class().expect("EBookMetaBackendClass is initialised");
    assert!(
        parent.get_changes_sync.is_some(),
        "EBookMetaBackend has no get_changes_sync of its own to fall back on"
    );
}

// ---------------------------------------------------------------------------
// dispatch without a connection

/// Operations without an active connection report offline.
#[test]
fn every_operation_without_a_connection_reports_offline_instead_of_crashing() {
    let class = Class::get();
    let vfuncs = class.vfuncs();
    let mut backend = Detached::new();
    let uid = CString::new("whatever").unwrap();

    unsafe {
        let this = backend.as_ptr();
        let mut error: *mut GError = ptr::null_mut();

        let list = vfuncs.list_existing_sync.unwrap();
        assert_eq!(
            list(
                this,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error
            ),
            GFALSE
        );
        assert_offline(&mut error);

        let load = vfuncs.load_contact_sync.unwrap();
        let mut contact: *mut EContact = ptr::null_mut();
        assert_eq!(
            load(
                this,
                uid.as_ptr(),
                ptr::null(),
                &mut contact,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert!(contact.is_null());
        assert_offline(&mut error);

        let save = vfuncs.save_contact_sync.unwrap();
        assert_eq!(
            save(
                this,
                GFALSE,
                0,
                ptr::null_mut(),
                ptr::null(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert_offline(&mut error);

        let remove = vfuncs.remove_contact_sync.unwrap();
        assert_eq!(
            remove(
                this,
                0,
                uid.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert_offline(&mut error);

        let changes = vfuncs.get_changes_sync.unwrap();
        assert_eq!(
            changes(
                this,
                uid.as_ptr(),
                GFALSE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert_offline(&mut error);
    }
}

// ---------------------------------------------------------------------------
// dispatch with one

#[test]
fn a_connected_backend_dispatches_list_existing_to_the_sync_layer() {
    let fixture = Fixture::start();
    let seeded = fixture.seed_default("Vera Oldenburg", "vera@example.com");

    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let list = class.vfuncs().list_existing_sync.unwrap();
        assert_eq!(
            list(
                backend.as_ptr(),
                &mut tag,
                &mut objects,
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
        assert_eq!(g_slist_length(objects), 1);
        assert!(!tag.is_null(), "no sync tag came back");

        let node = g_slist_nth_data(objects, 0).cast::<EBookMetaBackendInfo>();
        assert!(!node.is_null());
        let uid = CStr::from_ptr((*node).uid).to_string_lossy().into_owned();
        assert_eq!(uid, seeded.to_string());

        g_free(tag.cast());
        g_slist_free_full(objects, Some(e_book_meta_backend_info_free));
    }
}

#[test]
fn a_connected_backend_dispatches_load_contact_to_the_sync_layer() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Vera Oldenburg", "vera@example.com");
    let uid = CString::new(id.to_string()).unwrap();

    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut contact: *mut EContact = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let load = class.vfuncs().load_contact_sync.unwrap();
        assert_eq!(
            load(
                backend.as_ptr(),
                uid.as_ptr(),
                ptr::null(),
                &mut contact,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
        assert!(!contact.is_null());
        let vcard = marshal::vcard_from_contact(contact).expect("rendered");
        assert!(vcard.contains("FN:Vera Oldenburg"), "{vcard}");
        marshal::contact_unref(contact);
    }
}

#[test]
fn a_connected_backend_dispatches_save_contact_to_the_sync_layer() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Alice Smith\r\nEND:VCARD\r\n";
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let save = class.vfuncs().save_contact_sync.unwrap();
        assert_eq!(
            save(
                backend.as_ptr(),
                GFALSE,
                E_CONFLICT_RESOLUTION_FAIL,
                contact,
                ptr::null(),
                0,
                &mut new_uid,
                &mut new_extra,
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
        assert!(!new_uid.is_null());
        assert!(!new_extra.is_null());

        g_free(new_uid.cast());
        g_free(new_extra.cast());
        marshal::contact_unref(contact);
    }
}

#[test]
fn a_connected_backend_dispatches_remove_contact_to_the_sync_layer() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Vera Oldenburg", "vera@example.com");
    let uid = CString::new(id.to_string()).unwrap();

    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let remove = class.vfuncs().remove_contact_sync.unwrap();
        assert_eq!(
            remove(
                backend.as_ptr(),
                E_CONFLICT_RESOLUTION_FAIL,
                uid.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
    }
}

#[test]
fn a_connected_backend_dispatches_get_changes_to_the_sync_layer() {
    let fixture = Fixture::start();
    let (state, _) = fixture.sync().list_existing().unwrap();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let tag = CString::new(state.as_str()).unwrap();
    let mut new_tag: *mut gchar = ptr::null_mut();
    let mut repeat: gboolean = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let get_changes = class.vfuncs().get_changes_sync.unwrap();
        assert_eq!(
            get_changes(
                backend.as_ptr(),
                tag.as_ptr(),
                GFALSE,
                &mut new_tag,
                &mut repeat,
                &mut created,
                &mut modified,
                &mut removed,
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
        assert!(!new_tag.is_null());
        g_free(new_tag.cast());
    }
}

#[test]
fn connect_sync_on_already_connected_backend_reuses_connection() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());
    assert!(backend.0.is_connected());

    let mut auth_result = E_SOURCE_AUTHENTICATION_REJECTED;
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let connect = class.vfuncs().connect_sync.unwrap();
        assert_eq!(
            connect(
                backend.as_ptr(),
                ptr::null(),
                &mut auth_result,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
        assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ACCEPTED);
        assert!(backend.0.is_connected());
    }
}

/// Disconnecting twice succeeds and leaves operations reporting offline.
#[test]
fn disconnect_drops_the_connection_and_saying_it_twice_is_still_success() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());
    assert!(backend.0.is_connected());

    unsafe {
        let disconnect = class.vfuncs().disconnect_sync.unwrap();
        let mut error: *mut GError = ptr::null_mut();

        assert_eq!(
            disconnect(backend.as_ptr(), ptr::null_mut(), &mut error),
            GTRUE
        );
        assert!(error.is_null());
        assert!(!backend.0.is_connected(), "the connection was kept");

        assert_eq!(
            disconnect(backend.as_ptr(), ptr::null_mut(), &mut error),
            GTRUE
        );
        assert!(error.is_null(), "a second disconnect is not a failure");

        // And the operations are back to reporting offline.
        let list = class.vfuncs().list_existing_sync.unwrap();
        assert_eq!(
            list(
                backend.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert_offline(&mut error);
    }
}

/// Finalize drops any active connection held by the instance.
#[test]
fn finalize_drops_the_connection_the_instance_still_holds() {
    let fixture = Fixture::start();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    // SAFETY: nothing else can reach this instance, which is what GObject
    // guarantees the real finalize.
    unsafe { JmapBookBackend::finalize(ptr::from_mut(&mut *backend.0)) };

    assert!(!backend.0.is_connected(), "finalize kept the connection");
}

/// GObject frees the instance without a `Drop`, so a value that finalize keeps leaks.
#[test]
fn finalize_empties_each_slot_of_the_instance() {
    let mut backend = Detached::new();
    assert!(backend.0.owns_data());

    // SAFETY: nothing else can reach this instance, which is what GObject
    // guarantees the real finalize.
    unsafe { JmapBookBackend::finalize(ptr::from_mut(&mut *backend.0)) };

    assert!(!backend.0.owns_data(), "finalize kept a value");
}

// ---------------------------------------------------------------------------
// push subscriptions: teardown and stale-header reconnect

/// Live push subscription against the fixture mock server.
fn subscription(fixture: &Fixture) -> PushRefresh {
    let url = expand_url(
        &format!("{}/eventsource", fixture.server.origin()),
        &["ContactCard"],
        false,
        0,
    );
    PushRefresh::start(
        url,
        Vec::new(),
        fixture.account_id.clone(),
        vec!["ContactCard".to_owned()],
        |_types: &[String]| {},
    )
}

/// Disconnect stops the push subscription alongside the connection.
#[test]
fn disconnect_stops_the_push_subscription_with_the_connection() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());
    backend.0.store_push(subscription(&fixture));
    assert!(backend.0.is_pushing());

    unsafe {
        let disconnect = class.vfuncs().disconnect_sync.unwrap();
        let mut error: *mut GError = ptr::null_mut();
        assert_eq!(
            disconnect(backend.as_ptr(), ptr::null_mut(), &mut error),
            GTRUE
        );
        assert!(error.is_null());
    }

    assert!(
        !backend.0.is_pushing(),
        "disconnect left the push subscription running"
    );
    assert!(!backend.0.is_connected());
}

/// Finalize stops any push subscription that was not stopped by disconnect.
#[test]
fn finalize_stops_a_push_subscription_no_disconnect_ever_reached() {
    let fixture = Fixture::start();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());
    backend.0.store_push(subscription(&fixture));
    assert!(backend.0.is_pushing());

    // SAFETY: nothing else can reach this instance, which is what GObject
    // guarantees the real finalize.
    unsafe { JmapBookBackend::finalize(ptr::from_mut(&mut *backend.0)) };

    assert!(
        !backend.0.is_pushing(),
        "finalize kept the push subscription, and its thread"
    );
    assert!(!backend.0.is_connected());
}

/// A push subscription reconnects after credentials are refreshed.
#[test]
fn refresh_push_headers_lets_a_stalled_subscription_reconnect() {
    let server = MockServer::builder().bearer_token("fresh-token").start();
    let backend = Detached::new();
    let url = expand_url(
        &format!("{}/eventsource", server.origin()),
        &["ContactCard"],
        false,
        0,
    );
    backend.0.store_push(PushRefresh::start(
        url,
        vec![("Authorization".to_owned(), "Bearer stale-token".to_owned())],
        server.account_id(),
        vec!["ContactCard".to_owned()],
        |_types: &[String]| {},
    ));

    let deadline = Instant::now() + Duration::from_secs(20);
    while server.unauthorized_responses() == 0 {
        assert!(
            Instant::now() < deadline,
            "the stale token was never refused"
        );
        thread::sleep(Duration::from_millis(10));
    }

    backend.0.refresh_push_headers(vec![(
        "Authorization".to_owned(),
        "Bearer fresh-token".to_owned(),
    )]);

    server.wait_for_event_source_subscriber(Duration::from_secs(20));
}

// ---------------------------------------------------------------------------
// push subscription ordering on connect

/// Installing a connection sets the session lock before starting push listening.
#[test]
fn install_connection_installs_connection_before_starting_push() {
    let fixture = Fixture::start();
    let backend = Detached::new();
    let mut order = Vec::new();

    backend.0.install_connection(
        fixture.sync(),
        |_sync| {
            if backend.0.is_connected() {
                order.push("connected_before_push");
            } else {
                order.push("push_before_connected");
            }
            None
        },
        |_sync| Vec::new(),
    );

    assert_eq!(order, vec!["connected_before_push"]);
    assert!(backend.0.is_connected());
}

/// `install_connection` stores the push subscription returned by `start_push`.
#[test]
fn install_connection_stores_push_subscription() {
    let fixture = Fixture::start();
    let backend = Detached::new();
    let sub = subscription(&fixture);

    backend
        .0
        .install_connection(fixture.sync(), |_sync| Some(sub), |_sync| Vec::new());

    assert!(backend.0.is_connected());
    assert!(backend.0.is_pushing());
}

// ---------------------------------------------------------------------------
// get_destination_address

/// Grandparent `EBackendClass` reference from type system.
fn e_backend_class() -> *mut EBackendClass {
    // SAFETY: e_backend_get_type is valid; g_type_class_peek is safe for initialized classes.
    unsafe { g_type_class_peek(e_backend_get_type()) }.cast()
}

/// `class_init` overrides `get_destination_address` rather than leaving the parent default.
#[test]
fn class_init_replaces_the_default_get_destination_address_rather_than_leaving_it() {
    let class = Class::get();
    let parent = e_backend_class();
    assert!(
        !parent.is_null(),
        "the grandparent class was not referenced"
    );

    let ours = class
        .backend_vfuncs()
        .get_destination_address
        .expect("class_init installed no get_destination_address");
    // SAFETY: a live class struct.
    let inherited = unsafe { (*parent).get_destination_address }
        .expect("EDS installs a default that reads the connectable property");

    assert!(
        ours as usize != inherited as usize,
        "the slot still holds EDS's default, which never sees a host this crate never sets \
         as the backend's connectable"
    );
}

// ---------------------------------------------------------------------------
// get_backend_property

#[test]
fn class_init_installs_get_backend_property_over_the_meta_backends() {
    let class = Class::get();
    let ours = class
        .book_vfuncs()
        .impl_get_backend_property
        .expect("class_init installed no impl_get_backend_property");
    let theirs = parent_class()
        .expect("the parent class is registered")
        .parent_class
        .parent_class
        .impl_get_backend_property
        .expect("the meta backend answers properties, so there is one to chain up to");
    assert_ne!(ours as usize, theirs as usize);
}

/// The GUI reads the version of the address book service from the capabilities.
#[test]
fn the_capabilities_hold_the_version_of_this_build() {
    let class = Class::get();
    let vfuncs = class.book_vfuncs();
    let mut backend = Detached::new();

    // SAFETY: live backend and NUL-terminated property name; the GLib string is freed below.
    unsafe {
        let prop = vfuncs.impl_get_backend_property.unwrap()(
            backend.as_ptr().cast(),
            c"capabilities".as_ptr(),
        );
        assert!(!prop.is_null());
        let caps = CStr::from_ptr(prop).to_str().unwrap().to_owned();
        glib_sys::g_free(prop.cast());
        assert_eq!(
            jmap_backend_core::version::from_capabilities(&caps),
            Some(jmap_backend_core::version::STRING),
            "{caps:?}"
        );
        assert!(
            caps.split(',').any(|cap| cap == "contact-lists"),
            "{caps:?}"
        );
    }
}

#[test]
fn get_backend_property_returns_empty_string_for_required_fields() {
    let class = Class::get();
    let vfuncs = class.book_vfuncs();
    let mut backend = Detached::new();

    unsafe {
        let prop = vfuncs.impl_get_backend_property.unwrap()(
            backend.as_ptr().cast(),
            c"required-fields".as_ptr(),
        );
        assert!(!prop.is_null());
        let str_val = CStr::from_ptr(prop).to_str().unwrap();
        assert_eq!(str_val, "");
        glib_sys::g_free(prop.cast());
    }
}

#[test]
fn get_backend_property_returns_jscontact_fields_for_supported_fields() {
    let class = Class::get();
    let vfuncs = class.book_vfuncs();
    let mut backend = Detached::new();

    unsafe {
        let prop = vfuncs.impl_get_backend_property.unwrap()(
            backend.as_ptr().cast(),
            c"supported-fields".as_ptr(),
        );
        assert!(!prop.is_null());
        let str_val = CStr::from_ptr(prop).to_str().unwrap();
        let fields: Vec<&str> = str_val.split(',').collect();

        // Mapped fields must be included
        assert!(fields.contains(&"full_name"));
        assert!(fields.contains(&"given_name"));
        assert!(fields.contains(&"family_name"));
        assert!(fields.contains(&"nickname"));
        assert!(fields.contains(&"email_1"));
        assert!(fields.contains(&"email_2"));
        assert!(fields.contains(&"business_phone"));
        assert!(fields.contains(&"mobile_phone"));
        assert!(fields.contains(&"address_home"));
        assert!(fields.contains(&"address_work"));
        assert!(fields.contains(&"org"));
        assert!(fields.contains(&"title"));
        assert!(fields.contains(&"role"));
        assert!(fields.contains(&"note"));
        assert!(fields.contains(&"homepage_url"));
        assert!(fields.contains(&"birth_date"));
        assert!(fields.contains(&"anniversary"));
        assert!(fields.contains(&"categories"));
        assert!(fields.contains(&"photo"));
        assert!(fields.contains(&"im_aim_home_1"));
        assert!(fields.contains(&"im_matrix_work_1"));

        // Unmapped / dropped-by-design fields must be excluded
        assert!(!fields.contains(&"mailer"));
        assert!(!fields.contains(&"logo"));
        assert!(!fields.contains(&"x509_cert"));
        assert!(!fields.contains(&"pgp_cert"));
        assert!(!fields.contains(&"geo"));
        assert!(!fields.contains(&"wants_html"));
        assert!(!fields.contains(&"is_list"));
        assert!(!fields.contains(&"list_show_addresses"));
        assert!(!fields.contains(&"sip"));
        assert!(!fields.contains(&"im_twitter"));
        assert!(!fields.contains(&"ics_calendar"));
        assert!(!fields.contains(&"rev"));

        glib_sys::g_free(prop.cast());
    }
}

#[test]
fn e_contact_field_id_resolves_every_supported_field_name() {
    let class = Class::get();
    let vfuncs = class.book_vfuncs();
    let mut backend = Detached::new();

    unsafe {
        let prop = vfuncs.impl_get_backend_property.unwrap()(
            backend.as_ptr().cast(),
            c"supported-fields".as_ptr(),
        );
        assert!(!prop.is_null());
        let str_val = CStr::from_ptr(prop).to_str().unwrap();
        for name in str_val.split(',') {
            let c_name = CString::new(name).unwrap();
            let field_id = eds_sys::e_contact_field_id(c_name.as_ptr());
            assert!(
                (eds_sys::E_CONTACT_FIELD_FIRST..eds_sys::E_CONTACT_FIELD_LAST).contains(&field_id),
                "field name '{name}' must resolve to a valid EContactField"
            );
        }
        glib_sys::g_free(prop.cast());
    }
}

/// `JmapBookBackend` embeds and delegates its connection and push lifecycle to
/// `MetaState<BookSync>` from `jmap-backend-core`.
#[test]
fn jmap_book_backend_shares_core_meta_state() {
    let backend = JmapBookBackend::detached();
    let state: &jmap_backend_core::meta::MetaState<jmap_book_sync::BookSync> = &backend;
    assert!(!state.is_connected());
    assert!(!state.is_pushing());
}
