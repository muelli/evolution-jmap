// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for the `ECalMetaBackend` subclass and installed vfuncs.

use std::ffi::{CStr, CString};
use std::mem::{MaybeUninit, size_of};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{
    E_CAL_OPERATION_FLAG_NONE, E_CONFLICT_RESOLUTION_FAIL, EBackendClass, ECalBackendSyncClass,
    ECalMetaBackend, ECalMetaBackendClass, ECalMetaBackendInfo, ICalComponent, e_backend_get_type,
    e_cal_component_new_from_string, e_cal_meta_backend_get_type, e_cal_meta_backend_info_free,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_free, g_slist_free, g_slist_free_full, g_slist_length,
    g_slist_nth_data, gboolean, gchar,
};
use gobject_sys::{
    GTypeQuery, g_type_class_peek, g_type_class_ref, g_type_class_unref, g_type_name,
    g_type_parent, g_type_query,
};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass, parent_class};
use jmap_backend_cal::marshal;
use jmap_backend_core::push::PushRefresh;
use jmap_backend_core::subclass::{ObjectSubclass, register_static};
use jmap_client::eventsource::expand_url;
use jmap_mock::MockServer;

/// The class EDS dispatches through, kept referenced for the test duration.
struct Class(*mut JmapCalBackendClass);

impl Class {
    fn get() -> Self {
        let gtype = register_static::<JmapCalBackend>();
        assert_ne!(gtype, 0, "the backend type did not register");
        // SAFETY: Referencing the registered class invokes class_init and returns the class struct.
        Self(unsafe { g_type_class_ref(gtype) }.cast())
    }

    /// The `ECalMetaBackendClass` half containing overridden slots.
    fn vfuncs(&self) -> &ECalMetaBackendClass {
        // SAFETY: the class is referenced and leads with the parent's.
        unsafe { &(*self.0).parent_class }
    }

    /// The `ECalBackendSyncClass` half where `get_free_busy_sync` is declared.
    fn sync_vfuncs(&self) -> &ECalBackendSyncClass {
        &self.vfuncs().parent_class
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
fn the_backend_registers_as_a_subclass_of_ecalmetabackend() {
    let gtype = register_static::<JmapCalBackend>();
    assert_ne!(gtype, 0);

    // SAFETY: `gtype` is a registered type.
    let name = unsafe { CStr::from_ptr(g_type_name(gtype)) };
    assert_eq!(name, JmapCalBackend::NAME);
    assert_eq!(
        unsafe { g_type_parent(gtype) },
        unsafe { e_cal_meta_backend_get_type() },
        "the backend must derive from ECalMetaBackend, or it gets none of the cache"
    );
}

/// Verifies instance and class struct sizes match registration sizes.
#[test]
fn the_registered_sizes_are_the_rust_struct_sizes() {
    let gtype = register_static::<JmapCalBackend>();
    let mut query = MaybeUninit::<GTypeQuery>::zeroed();
    // SAFETY: `gtype` is registered and `query` is writable.
    let query = unsafe {
        g_type_query(gtype, query.as_mut_ptr());
        query.assume_init()
    };

    assert_eq!(query.instance_size as usize, size_of::<JmapCalBackend>());
    assert_eq!(query.class_size as usize, size_of::<JmapCalBackendClass>());
    assert!(
        size_of::<JmapCalBackend>() > size_of::<ECalMetaBackend>(),
        "the instance struct must have room for the session on top of the parent"
    );
}

/// Verifies class_init installs all required vfuncs on the meta backend class.
#[test]
fn class_init_installs_every_vfunc_the_meta_backend_dispatches_on() {
    let class = Class::get();
    let vfuncs = class.vfuncs();

    assert!(vfuncs.connect_sync.is_some(), "connect_sync");
    assert!(vfuncs.disconnect_sync.is_some(), "disconnect_sync");
    assert!(vfuncs.list_existing_sync.is_some(), "list_existing_sync");
    assert!(vfuncs.get_changes_sync.is_some(), "get_changes_sync");
    assert!(vfuncs.load_component_sync.is_some(), "load_component_sync");
    assert!(vfuncs.save_component_sync.is_some(), "save_component_sync");
    assert!(
        vfuncs.remove_component_sync.is_some(),
        "remove_component_sync"
    );
    assert!(vfuncs.source_changed.is_some(), "source_changed");
}

/// Verifies the parent class leaves source_changed unset.
#[test]
fn the_parent_leaves_source_changed_unfilled_so_there_is_nothing_to_chain_up_to() {
    let parent = parent_class().expect("ECalMetaBackendClass is initialised");
    assert!(
        parent.source_changed.is_none(),
        "ECalMetaBackend fills this slot itself"
    );
}

/// Verifies search vfuncs remain inherited from the parent class.
#[test]
fn the_search_slots_are_left_to_the_meta_backend_cache() {
    let class = Class::get();
    let parent = parent_class().expect("ECalMetaBackendClass is initialised");

    assert_eq!(
        class.vfuncs().search_sync.map(|f| f as usize),
        parent.search_sync.map(|f| f as usize),
        "search_sync was overridden"
    );
    assert_eq!(
        class.vfuncs().search_components_sync.map(|f| f as usize),
        parent.search_components_sync.map(|f| f as usize),
        "search_components_sync was overridden"
    );
}

/// Verifies get_free_busy_sync is overridden on ECalBackendSyncClass.
#[test]
fn class_init_installs_get_free_busy_on_the_sync_class_where_it_is_dispatched() {
    let class = Class::get();
    let parent = parent_class().expect("ECalMetaBackendClass is initialised");

    let ours = class
        .sync_vfuncs()
        .get_free_busy_sync
        .expect("get_free_busy_sync is not installed");
    assert_ne!(
        ours as usize,
        parent
            .parent_class
            .get_free_busy_sync
            .expect("ECalMetaBackend installs one") as usize,
        "the slot still holds ECalMetaBackend's implementation",
    );
}

/// Verifies `class_init` overrides `discard_alarm_sync` on `ECalBackendSyncClass`.
#[test]
fn class_init_installs_discard_alarm_over_the_meta_backends() {
    let class = Class::get();
    let parent = parent_class().expect("ECalMetaBackendClass is initialised");

    let ours = class
        .sync_vfuncs()
        .discard_alarm_sync
        .expect("discard_alarm_sync is not installed");
    assert_ne!(
        ours as usize,
        parent
            .parent_class
            .discard_alarm_sync
            .expect("ECalMetaBackend installs one") as usize,
        "the slot still holds ECalMetaBackend's implementation",
    );
}

/// Verifies the parent class offers a get_free_busy_sync to chain up to.
#[test]
fn the_parent_class_offers_a_get_free_busy_sync_to_chain_up_to() {
    let _class = Class::get();
    let parent = parent_class().expect("ECalMetaBackendClass is initialised");
    assert!(
        parent.parent_class.get_free_busy_sync.is_some(),
        "ECalMetaBackend has no get_free_busy_sync of its own to fall back on"
    );
}

/// Verifies the parent class provides get_changes_sync for chain-up.
#[test]
fn the_parent_class_offers_a_get_changes_sync_to_chain_up_to() {
    let _class = Class::get();
    let parent = parent_class().expect("ECalMetaBackendClass is initialised");
    assert!(
        parent.get_changes_sync.is_some(),
        "ECalMetaBackend has no get_changes_sync of its own to fall back on"
    );
}

// ---------------------------------------------------------------------------
// dispatch without a connection

/// Verifies operations report offline when dispatched without a connection.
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

        let load = vfuncs.load_component_sync.unwrap();
        let mut component: *mut ICalComponent = ptr::null_mut();
        assert_eq!(
            load(
                this,
                uid.as_ptr(),
                ptr::null(),
                &mut component,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert!(component.is_null());
        assert_offline(&mut error);

        let save = vfuncs.save_component_sync.unwrap();
        assert_eq!(
            save(
                this,
                GFALSE,
                0,
                ptr::null(),
                ptr::null(),
                E_CAL_OPERATION_FLAG_NONE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE
        );
        assert_offline(&mut error);

        let remove = vfuncs.remove_component_sync.unwrap();
        assert_eq!(
            remove(
                this,
                0,
                uid.as_ptr(),
                ptr::null(),
                ptr::null(),
                E_CAL_OPERATION_FLAG_NONE,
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
    let seeded = fixture.seed_default("Sprint review", "2026-03-04T09:00:00");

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

        let node = g_slist_nth_data(objects, 0).cast::<ECalMetaBackendInfo>();
        assert!(!node.is_null());
        let uid = CStr::from_ptr((*node).uid).to_string_lossy().into_owned();
        assert_eq!(uid, seeded.to_string());

        g_free(tag.cast());
        g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
    }
}

#[test]
fn a_connected_backend_dispatches_load_component_to_the_sync_layer() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Sprint review", "2026-03-04T09:00:00");
    let uid = CString::new(id.to_string()).unwrap();

    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut component: *mut ICalComponent = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let load = class.vfuncs().load_component_sync.unwrap();
        assert_eq!(
            load(
                backend.as_ptr(),
                uid.as_ptr(),
                ptr::null(),
                &mut component,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GTRUE
        );
        assert!(error.is_null());
        assert!(!component.is_null());
        let icalendar = marshal::ical_from_component(component).expect("rendered");
        assert!(icalendar.contains("SUMMARY:Sprint review"), "{icalendar}");
        marshal::component_unref(component);
    }
}

#[test]
fn a_connected_backend_dispatches_save_component_to_the_sync_layer() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let vevent = "BEGIN:VEVENT\r\nUID:sprint-1@localhost\r\nSUMMARY:Sprint 1\r\nDTSTART:20260304T090000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n";
    let text = CString::new(vevent).unwrap();
    let comp = unsafe { e_cal_component_new_from_string(text.as_ptr()) };
    assert!(!comp.is_null());
    let instances = unsafe { glib_sys::g_slist_prepend(ptr::null_mut(), comp.cast()) };

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let save = class.vfuncs().save_component_sync.unwrap();
        assert_eq!(
            save(
                backend.as_ptr(),
                GFALSE,
                E_CONFLICT_RESOLUTION_FAIL,
                instances,
                ptr::null(),
                E_CAL_OPERATION_FLAG_NONE,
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
        g_slist_free(instances);
        gobject_sys::g_object_unref(comp.cast());
    }
}

#[test]
fn a_connected_backend_dispatches_remove_component_to_the_sync_layer() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Sprint review", "2026-03-04T09:00:00");
    let uid = CString::new(id.to_string()).unwrap();

    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let remove = class.vfuncs().remove_component_sync.unwrap();
        assert_eq!(
            remove(
                backend.as_ptr(),
                E_CONFLICT_RESOLUTION_FAIL,
                uid.as_ptr(),
                ptr::null(),
                ptr::null(),
                E_CAL_OPERATION_FLAG_NONE,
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
    let _id = fixture.seed_default("Sprint review", "2026-03-04T09:00:00");

    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut new_tag: *mut gchar = ptr::null_mut();
    let mut repeat: gboolean = GTRUE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (state, _) = fixture.sync().list_existing().unwrap();
    let tag = CString::new(state.as_str()).unwrap();

    unsafe {
        let changes = class.vfuncs().get_changes_sync.unwrap();
        assert_eq!(
            changes(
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
        assert_eq!(repeat, GFALSE);

        g_free(new_tag.cast());
        g_slist_free_full(created, Some(e_cal_meta_backend_info_free));
        g_slist_free_full(modified, Some(e_cal_meta_backend_info_free));
        g_slist_free_full(removed, Some(e_cal_meta_backend_info_free));
    }
}

#[test]
fn a_connected_backend_re_connect_reuses_existing_connection() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let mut auth_result = eds_sys::E_SOURCE_AUTHENTICATION_ERROR;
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
        assert_eq!(auth_result, eds_sys::E_SOURCE_AUTHENTICATION_ACCEPTED);
    }
}

#[test]
fn a_connected_backend_dispatches_get_free_busy_to_the_sync_layer() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    let user = CString::new("olga@example.com").unwrap();
    let users = unsafe { glib_sys::g_slist_prepend(ptr::null_mut(), user.as_ptr() as *mut _) };

    let mut out_freebusy: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    unsafe {
        let get_fb = class.sync_vfuncs().get_free_busy_sync.unwrap();
        get_fb(
            backend.as_ptr().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            users,
            1_788_220_800,
            1_788_307_200,
            &mut out_freebusy,
            &mut error,
        );
        assert!(error.is_null());
        g_slist_free(users);
        if !out_freebusy.is_null() {
            g_slist_free_full(out_freebusy, Some(glib_sys::g_free));
        }
    }
}

#[test]
fn a_connected_backend_source_changed_evaluates_without_panic() {
    let fixture = Fixture::start();
    let class = Class::get();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    unsafe {
        let source_changed = class.vfuncs().source_changed.unwrap();
        source_changed(backend.as_ptr());
    }
}

/// Verifies disconnect_sync drops the connection idempotently.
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

/// Verifies finalize drops the connection held by the instance.
#[test]
fn finalize_drops_the_connection_the_instance_still_holds() {
    let fixture = Fixture::start();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());

    // SAFETY: nothing else can reach this instance, which is what GObject
    // guarantees the real finalize.
    unsafe { JmapCalBackend::finalize(ptr::from_mut(&mut *backend.0)) };

    assert!(!backend.0.is_connected(), "finalize kept the connection");
}

// ---------------------------------------------------------------------------
// push subscriptions: teardown and stale-header reconnect

/// Creates a live push subscription for testing.
fn subscription(fixture: &Fixture) -> PushRefresh {
    let url = expand_url(
        &format!("{}/eventsource", fixture.server.origin()),
        &["CalendarEvent"],
        false,
        0,
    );
    PushRefresh::start(
        url,
        Vec::new(),
        fixture.account_id.clone(),
        vec!["CalendarEvent".to_owned()],
        |_types: &[String]| {},
    )
}

/// Verifies disconnect_sync stops active push subscriptions.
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

/// Verifies finalize stops active push subscriptions.
#[test]
fn finalize_stops_a_push_subscription_no_disconnect_ever_reached() {
    let fixture = Fixture::start();
    let mut backend = Detached::new();
    backend.0.store_connection(fixture.sync());
    backend.0.store_push(subscription(&fixture));
    assert!(backend.0.is_pushing());

    // SAFETY: nothing else can reach this instance, which is what GObject
    // guarantees the real finalize.
    unsafe { JmapCalBackend::finalize(ptr::from_mut(&mut *backend.0)) };

    assert!(
        !backend.0.is_pushing(),
        "finalize kept the push subscription, and its thread"
    );
    assert!(!backend.0.is_connected());
}

/// Verifies refreshing push headers allows a stalled subscription to reconnect.
#[test]
fn refresh_push_headers_lets_a_stalled_subscription_reconnect() {
    let server = MockServer::builder().bearer_token("fresh-token").start();
    let backend = Detached::new();
    let url = expand_url(
        &format!("{}/eventsource", server.origin()),
        &["CalendarEvent"],
        false,
        0,
    );
    backend.0.store_push(PushRefresh::start(
        url,
        vec![("Authorization".to_owned(), "Bearer stale-token".to_owned())],
        server.account_id(),
        vec!["CalendarEvent".to_owned()],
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

/// Verifies install_connection stores the connection before starting push.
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

/// Verifies the base EBackendClass default for get_destination_address.
fn e_backend_class() -> *mut EBackendClass {
    // SAFETY: `e_backend_get_type()` is valid to call, and `g_type_class_peek`
    // is safe for any type whose class is already initialised (which any type
    // that has a registered subclass guarantees).
    unsafe { g_type_class_peek(e_backend_get_type()) }.cast()
}

/// Verifies class_init overrides get_destination_address on EBackendClass.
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

/// `JmapCalBackend` embeds and delegates its connection and push lifecycle to
/// `MetaState<CalSync>` from `jmap-backend-core`.
#[test]
fn jmap_cal_backend_shares_core_meta_state() {
    let backend = JmapCalBackend::detached();
    let state: &jmap_backend_core::meta::MetaState<jmap_cal_sync::CalSync> = &backend;
    assert!(!state.is_connected());
    assert!(!state.is_pushing());
}
