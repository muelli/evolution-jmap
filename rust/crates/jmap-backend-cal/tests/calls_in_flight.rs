// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Vfunc calls while another call waits on the server.
//!
//! EDS runs the vfuncs of one backend on several worker threads at once. A
//! user can also press Stop or go offline while a call waits on the server.
//! These tests hold one request in the mock and act on the backend meanwhile.

use std::ffi::CString;
use std::ptr;
use std::sync::mpsc;
use std::time::Duration;

use eds_sys::{
    E_CAL_OPERATION_FLAG_NONE, E_CONFLICT_RESOLUTION_FAIL, ECalMetaBackend, ECalMetaBackendClass,
    e_cal_component_new_from_string, e_cal_meta_backend_info_free,
};
use gio_sys::{
    G_IO_ERROR_CANCELLED, GCancellable, g_cancellable_cancel, g_cancellable_new, g_io_error_quark,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free, g_slist_free_full,
    g_slist_length, g_slist_prepend, gboolean, gchar,
};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::subclass::register_static;

mod common;
use common::{Detached, Fixture, assert_offline};

/// The time a call can take after the event that must end it.
const PROMPT: Duration = Duration::from_secs(15);

/// The time the mock waits for a request to reach a hold.
const HELD: Duration = Duration::from_secs(20);

/// The class EDS dispatches through, referenced for the duration of a call.
struct Class(*mut JmapCalBackendClass);

impl Class {
    fn get() -> Self {
        let gtype = register_static::<JmapCalBackend>();
        assert_ne!(gtype, 0, "the backend type did not register");
        // SAFETY: a class reference runs class_init and returns the class struct.
        Self(unsafe { g_type_class_ref(gtype) }.cast())
    }

    fn vfuncs(&self) -> &ECalMetaBackendClass {
        // SAFETY: the class is referenced and leads with the parent's struct.
        unsafe { &(*self.0).parent_class }
    }
}

impl Drop for Class {
    fn drop(&mut self) {
        // SAFETY: gives back the one reference that `get` took.
        unsafe { g_type_class_unref(self.0.cast()) };
    }
}

/// A backend pointer that a worker thread can use, as EDS does.
#[derive(Clone, Copy)]
struct Instance(*mut ECalMetaBackend);

// SAFETY: the backend keeps its connection behind a lock, and EDS calls its
// vfuncs from several threads at once.
unsafe impl Send for Instance {}

/// A `GCancellable` that the test cancels from another thread.
struct Cancellable(*mut GCancellable);

// SAFETY: GObject reference counts and `g_cancellable_cancel` are thread-safe.
unsafe impl Send for Cancellable {}

impl Cancellable {
    fn new() -> Self {
        // SAFETY: a new cancellable, owned by this value.
        Self(unsafe { g_cancellable_new() })
    }

    /// A second owner of the same cancellable, for another thread.
    fn share(&self) -> Self {
        // SAFETY: a live cancellable; the new value owns the new reference.
        unsafe { gobject_sys::g_object_ref(self.0.cast()) };
        Self(self.0)
    }

    fn cancel(&self) {
        // SAFETY: a live cancellable.
        unsafe { g_cancellable_cancel(self.0) };
    }
}

impl Drop for Cancellable {
    fn drop(&mut self) {
        // SAFETY: the reference that this value owns.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// The result of one vfunc call: its return value and the domain and code of its error.
#[derive(Debug, PartialEq)]
struct Outcome {
    ok: gboolean,
    error: Option<(u32, i32)>,
}

impl Outcome {
    /// Reads and frees `error`.
    ///
    /// # Safety
    ///
    /// `error` must be NULL or a `GError` that the caller owns.
    unsafe fn new(ok: gboolean, error: *mut GError) -> Self {
        if error.is_null() {
            return Self { ok, error: None };
        }
        // SAFETY: an owned error, by the contract of this function.
        unsafe {
            let failure = ((*error).domain, (*error).code);
            g_error_free(error);
            Self {
                ok,
                error: Some(failure),
            }
        }
    }

    fn is_the_stop_the_user_pressed(&self) -> bool {
        // SAFETY: a quark lookup has no preconditions.
        let cancelled = (unsafe { g_io_error_quark() }, G_IO_ERROR_CANCELLED);
        self.ok == GFALSE && self.error == Some(cancelled)
    }
}

/// Calls `list_existing_sync` and returns the outcome and the number of events.
fn list(this: Instance, cancellable: *mut GCancellable) -> (Outcome, u32) {
    let class = Class::get();
    let mut tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live instance, a cancellable that is NULL or live, and NULL out-parameters.
    unsafe {
        let ok = class.vfuncs().list_existing_sync.expect("a listing vfunc")(
            this.0,
            &mut tag,
            &mut objects,
            cancellable,
            &mut error,
        );
        let count = g_slist_length(objects);
        g_free(tag.cast());
        g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
        (Outcome::new(ok, error), count)
    }
}

/// Saves a new event with the summary `title`.
fn save_new(this: Instance, title: &str, cancellable: *mut GCancellable) -> Outcome {
    let class = Class::get();
    let uid = title.to_lowercase().replace(' ', "-");
    let vevent = format!(
        "BEGIN:VEVENT\r\nUID:{uid}@localhost\r\nSUMMARY:{title}\r\nDTSTART:20260304T090000Z\r\nDURATION:PT1H\r\nEND:VEVENT\r\n"
    );
    let text = CString::new(vevent).unwrap();
    // SAFETY: a valid string; the test owns the new component.
    let component = unsafe { e_cal_component_new_from_string(text.as_ptr()) };
    assert!(!component.is_null(), "the event did not parse");
    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live instance and component, a cancellable that is NULL or live, and NULL out-parameters.
    unsafe {
        let instances = g_slist_prepend(ptr::null_mut(), component.cast());
        let ok = class.vfuncs().save_component_sync.expect("a save vfunc")(
            this.0,
            GFALSE,
            E_CONFLICT_RESOLUTION_FAIL,
            instances,
            ptr::null(),
            E_CAL_OPERATION_FLAG_NONE,
            &mut new_uid,
            &mut new_extra,
            cancellable,
            &mut error,
        );
        g_free(new_uid.cast());
        g_free(new_extra.cast());
        g_slist_free(instances);
        g_object_unref(component.cast());
        Outcome::new(ok, error)
    }
}

/// Removes the event with the identifier `uid`.
fn remove(this: Instance, uid: &str, cancellable: *mut GCancellable) -> Outcome {
    let class = Class::get();
    let uid = CString::new(uid).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live instance, a valid string, a cancellable that is NULL or live, and a NULL error.
    unsafe {
        let ok = class
            .vfuncs()
            .remove_component_sync
            .expect("a removal vfunc")(
            this.0,
            E_CONFLICT_RESOLUTION_FAIL,
            uid.as_ptr(),
            ptr::null(),
            ptr::null(),
            E_CAL_OPERATION_FLAG_NONE,
            cancellable,
            &mut error,
        );
        Outcome::new(ok, error)
    }
}

/// Calls `disconnect_sync`, which EDS calls when the backend goes offline.
fn disconnect(this: Instance) -> Outcome {
    let class = Class::get();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live instance and a NULL error.
    unsafe {
        let ok = class.vfuncs().disconnect_sync.expect("a disconnect vfunc")(
            this.0,
            ptr::null_mut(),
            &mut error,
        );
        Outcome::new(ok, error)
    }
}

/// Runs `call` on a worker thread, as EDS runs a vfunc.
fn in_worker<T: Send + 'static>(
    call: impl FnOnce() -> T + Send + 'static,
) -> (mpsc::Receiver<T>, std::thread::JoinHandle<()>) {
    let (done, finished) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = done.send(call());
    });
    (finished, worker)
}

/// Stop during a write ends the call, although the server has not answered.
#[test]
fn a_save_the_user_stops_while_the_server_works_ends_at_once() {
    let fixture = Fixture::start();
    let mut backend = Detached::with_sync(fixture.sync());
    let this = Instance(backend.as_ptr());
    let cancellable = Cancellable::new();
    let stop = cancellable.share();

    let hold = fixture.server.hold_next_method("CalendarEvent/set");
    let (finished, worker) = in_worker(move || {
        let stop = stop;
        save_new(this, "Sprint planning", stop.0)
    });
    hold.wait_until_held(HELD);
    cancellable.cancel();
    let save = finished.recv_timeout(PROMPT);
    hold.release();
    worker.join().expect("the save thread");

    let save = save.expect("the save still waited on the server after Stop");
    assert!(save.is_the_stop_the_user_pressed(), "{save:?}");
}

#[test]
fn a_removal_the_user_stops_while_the_server_works_ends_at_once() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Sprint review", "2026-03-04T09:00:00");
    let mut backend = Detached::with_sync(fixture.sync());
    let this = Instance(backend.as_ptr());
    let cancellable = Cancellable::new();
    let stop = cancellable.share();

    let hold = fixture.server.hold_next_method("CalendarEvent/set");
    let (finished, worker) = in_worker(move || {
        let stop = stop;
        remove(this, id.as_str(), stop.0)
    });
    hold.wait_until_held(HELD);
    cancellable.cancel();
    let removal = finished.recv_timeout(PROMPT);
    hold.release();
    worker.join().expect("the removal thread");

    let removal = removal.expect("the removal still waited on the server after Stop");
    assert!(removal.is_the_stop_the_user_pressed(), "{removal:?}");
}

/// EDS runs a refresh and the writes of the user on different threads.
#[test]
fn writes_while_a_listing_waits_on_the_server_reach_the_server() {
    let fixture = Fixture::start();
    let gone = fixture.seed_default("Sprint review", "2026-03-04T09:00:00");
    let mut backend = Detached::with_sync(fixture.sync());
    let this = Instance(backend.as_ptr());

    let hold = fixture.server.hold_next_method("CalendarEvent/query");
    let (listed, lister) = in_worker(move || list(this, ptr::null_mut()));
    hold.wait_until_held(HELD);

    let (saved, saver) = in_worker(move || save_new(this, "Sprint planning", ptr::null_mut()));
    let save = saved.recv_timeout(PROMPT);
    let (removed, remover) = in_worker(move || remove(this, gone.as_str(), ptr::null_mut()));
    let removal = removed.recv_timeout(PROMPT);
    let names = fixture.uids().len();
    hold.release();
    saver.join().expect("the save thread");
    remover.join().expect("the removal thread");
    let listing = listed.recv_timeout(PROMPT).expect("the held listing");
    lister.join().expect("the listing thread");

    let success = Outcome {
        ok: GTRUE,
        error: None,
    };
    assert_eq!(save, Ok(success), "a save waited for a held listing");
    let success = Outcome {
        ok: GTRUE,
        error: None,
    };
    assert_eq!(removal, Ok(success), "a removal waited for a held listing");
    assert_eq!(names, 1, "the writes did not reach the server");
    assert_eq!(
        listing.0.ok, GTRUE,
        "the held listing failed: {:?}",
        listing.0
    );
}

/// EDS calls `disconnect_sync` when the user goes offline, also while a refresh runs.
#[test]
fn going_offline_while_a_listing_waits_ends_both_and_later_calls_report_offline() {
    let fixture = Fixture::start();
    fixture.seed_default("Sprint review", "2026-03-04T09:00:00");
    let mut backend = Detached::with_sync(fixture.sync());
    let this = Instance(backend.as_ptr());

    let hold = fixture.server.hold_next_method("CalendarEvent/query");
    let (listed, lister) = in_worker(move || list(this, ptr::null_mut()));
    hold.wait_until_held(HELD);
    let (offline, disconnector) = in_worker(move || disconnect(this));
    hold.release();
    let disconnected = offline.recv_timeout(PROMPT);
    let listing = listed.recv_timeout(PROMPT);
    disconnector.join().expect("the disconnect thread");
    lister.join().expect("the listing thread");

    let success = Outcome {
        ok: GTRUE,
        error: None,
    };
    assert_eq!(
        disconnected,
        Ok(success),
        "going offline failed while a call ran"
    );
    let (listing, count) = listing.expect("the held listing did not end");
    assert!(
        listing.ok == GTRUE && count == 1 || listing.error.is_some(),
        "the held listing neither finished nor reported an error: {listing:?}"
    );
    let mut error: *mut GError = ptr::null_mut();
    let class = Class::get();
    // SAFETY: a live instance and NULL out-parameters.
    unsafe {
        assert_eq!(
            class.vfuncs().list_existing_sync.unwrap()(
                this.0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE,
            "a call after going offline went to the server"
        );
        assert_offline(&mut error);
    }
}

#[test]
fn two_saves_at_once_create_two_events() {
    let fixture = Fixture::start();
    let mut backend = Detached::with_sync(fixture.sync());
    let this = Instance(backend.as_ptr());

    let hold = fixture.server.hold_next_method("CalendarEvent/set");
    let (first, first_saver) =
        in_worker(move || save_new(this, "Sprint planning", ptr::null_mut()));
    hold.wait_until_held(HELD);
    let (second, second_saver) =
        in_worker(move || save_new(this, "Retrospective", ptr::null_mut()));
    let second = second.recv_timeout(PROMPT);
    hold.release();
    let first = first.recv_timeout(PROMPT);
    first_saver.join().expect("the first save thread");
    second_saver.join().expect("the second save thread");

    let second = second.expect("the second save waited for the held one");
    assert_eq!(second.ok, GTRUE, "the second save failed: {second:?}");
    let first = first.expect("the held save did not end");
    assert_eq!(first.ok, GTRUE, "the held save failed: {first:?}");
    assert_eq!(
        fixture.events_on_the_server(),
        2,
        "two saves at once did not give two events"
    );
}
