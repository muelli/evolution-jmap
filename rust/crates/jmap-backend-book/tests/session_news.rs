// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A vfunc whose response gives a new session state tells the account.
//!
//! A share changes the session state of the sharee, and no push tells the
//! sharee. The address book backend sees the new state in its next response
//! and asks the registry to populate the account again.

use std::ptr;

use eds_sys::{EBookMetaBackendClass, e_book_meta_backend_info_free};
use glib_sys::{GError, GSList, g_error_free, g_free, g_slist_free_full, gchar};
use gobject_sys::{g_type_class_ref, g_type_class_unref};
use jmap_backend_book::backend::{JmapBookBackend, JmapBookBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_tracing_capture::capture;
use tracing::Level;

mod common;
use common::{Detached, Fixture};

struct Class(*mut JmapBookBackendClass);

impl Class {
    fn get() -> Self {
        let gtype = register_static::<JmapBookBackend>();
        // SAFETY: the registered type gives its class struct.
        Self(unsafe { g_type_class_ref(gtype) }.cast())
    }

    fn vfuncs(&self) -> &EBookMetaBackendClass {
        // SAFETY: the class is referenced and leads with the parent's.
        unsafe { &(*self.0).parent_class }
    }
}

impl Drop for Class {
    fn drop(&mut self) {
        // SAFETY: the reference of `get`, given back one time.
        unsafe { g_type_class_unref(self.0.cast()) };
    }
}

fn list_existing(class: &Class, backend: &mut Detached) {
    let vfunc = class.vfuncs().list_existing_sync.unwrap();
    let mut tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a detached instance, no cancellable, writable out-parameters,
    // which this block frees as EDS does.
    unsafe {
        vfunc(
            backend.as_ptr(),
            &mut tag,
            &mut objects,
            ptr::null_mut(),
            &mut error,
        );
        g_slist_free_full(objects, Some(e_book_meta_backend_info_free));
        g_free(tag.cast());
        assert!(error.is_null(), "the listing failed");
        if !error.is_null() {
            g_error_free(error);
        }
    }
}

fn told(captured: &[(Level, String, String)], state: &str) -> bool {
    captured.iter().any(|(level, name, value)| {
        *level == Level::DEBUG && name == "session_state" && value == state
    })
}

#[test]
fn a_new_session_state_in_a_response_is_told() {
    let class = Class::get();
    let fixture = Fixture::start();
    let mut backend = Detached::with_sync(fixture.sync());
    fixture.server.state().lock().unwrap().session_state = 2;

    let ((), captured) = capture(|| list_existing(&class, &mut backend));

    assert!(
        told(&captured, "2"),
        "no line for the new state: {captured:?}"
    );
}

#[test]
fn an_unchanged_session_state_is_not_told() {
    let class = Class::get();
    let fixture = Fixture::start();
    let mut backend = Detached::with_sync(fixture.sync());

    let ((), captured) = capture(|| list_existing(&class, &mut backend));

    assert!(
        !captured.iter().any(|(_, name, _)| name == "session_state"),
        "a line for an unchanged state: {captured:?}"
    );
}

#[test]
fn a_new_session_state_is_told_one_time() {
    let class = Class::get();
    let fixture = Fixture::start();
    let mut backend = Detached::with_sync(fixture.sync());
    fixture.server.state().lock().unwrap().session_state = 2;
    list_existing(&class, &mut backend);

    let ((), captured) = capture(|| list_existing(&class, &mut backend));

    assert!(
        !told(&captured, "2"),
        "the state was told again: {captured:?}"
    );
}
