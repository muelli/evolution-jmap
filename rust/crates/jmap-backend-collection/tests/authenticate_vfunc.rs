// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Calls the `authenticate_sync` vfunc on a real instance of the collection
// backend, as the authentication thread of EDS does. The vfunc must mark its
// login as running, so that the refresh tick and the push timer do not cancel
// it. A small tracing subscriber reads the mark at the entry trace of the
// vfunc.

use std::ffi::CString;
use std::ptr;
use std::sync::{Arc, Mutex};

use eds_sys::{
    EBackend, ESource, ESourceRegistryServer, e_server_side_source_new,
    e_source_registry_server_new, g_file_new_for_path,
};
use glib_sys::gchar;
use gobject_sys::{g_object_new, g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_backend_collection::backend::{JmapCollectionBackend, JmapCollectionBackendClass};
use jmap_backend_collection::refresh::login_running;
use jmap_backend_core::subclass::register_static;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

mod common;
use common::with_timeout;

const ACCOUNT_UID: &str = "jmap-authenticate-vfunc-account";
const ENTRY: &str = "authenticate_sync vfunc entered";

/// Reads the mark of `backend` at each event with the message [`ENTRY`].
struct MarkAtEntry {
    backend: usize,
    seen: Arc<Mutex<Vec<bool>>>,
}

struct Message(Option<String>);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

impl Subscriber for MarkAtEntry {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _span: &Id, _values: &Record<'_>) {}
    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut message = Message(None);
        event.record(&mut message);
        if message.0.as_deref() == Some(ENTRY) {
            // SAFETY: the backend is alive during the vfunc call that traces.
            let running = unsafe { login_running(self.backend as *mut EBackend) };
            self.seen.lock().unwrap().push(running);
        }
    }
    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}

#[test]
fn the_authenticate_vfunc_marks_its_login_as_running_until_it_returns() {
    let scratch =
        std::env::temp_dir().join(format!("jmap-authenticate-vfunc-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).expect("create the scratch directory");
    // SAFETY: no other thread of this test binary reads the environment yet.
    // The collection backend makes its cache directory under this path.
    unsafe { std::env::set_var("XDG_CACHE_HOME", &scratch) };
    let keyfile = scratch.join(format!("{ACCOUNT_UID}.source"));

    let (seen, after) = with_timeout(move || {
        let path = CString::new(keyfile.into_os_string().into_encoded_bytes())
            .expect("no NUL in a temp path");
        let mut error = ptr::null_mut();
        // SAFETY: the constructor takes no arguments. The path is
        // NUL-terminated and the callee copies it.
        let (server, source) = unsafe {
            let server = e_source_registry_server_new().cast::<ESourceRegistryServer>();
            let file = g_file_new_for_path(path.as_ptr());
            let source: *mut ESource = e_server_side_source_new(server, file, &mut error);
            g_object_unref(file.cast());
            (server, source)
        };
        assert!(!source.is_null(), "e_server_side_source_new failed");

        let gtype = register_static::<JmapCollectionBackend>();
        // SAFETY: a registered `ECollectionBackend` subclass. "server" and
        // "source" are its construct-only properties; the list ends with NULL.
        let backend = unsafe {
            g_object_new(
                gtype,
                c"server".as_ptr(),
                server,
                c"source".as_ptr(),
                source,
                ptr::null::<gchar>(),
            )
        }
        .cast::<EBackend>();
        assert!(!backend.is_null(), "g_object_new returned NULL");

        // SAFETY: the type is registered, so its class has this layout.
        let class = unsafe { g_type_class_ref(gtype) }.cast::<JmapCollectionBackendClass>();
        // SAFETY: a referenced class, two levels above which `EBackendClass` is.
        let authenticate = unsafe { (*class).parent_class.parent_class.authenticate_sync }
            .expect("no authenticate_sync vfunc");

        let seen = Arc::new(Mutex::new(Vec::new()));
        let subscriber = MarkAtEntry {
            backend: backend as usize,
            seen: Arc::clone(&seen),
        };
        let mut auth_error = ptr::null_mut();
        // SAFETY: a live instance of the type whose class gave the vfunc. NULL
        // credentials and cancellable are valid; the error is a NULL `GError`.
        tracing::subscriber::with_default(subscriber, || unsafe {
            authenticate(
                backend,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut auth_error,
            )
        });
        // SAFETY: a live backend.
        let after = unsafe { login_running(backend) };

        // SAFETY: each reference is the one this test took. The error is NULL
        // or owned by this test.
        unsafe {
            if !auth_error.is_null() {
                glib_sys::g_error_free(auth_error);
            }
            g_type_class_unref(class.cast());
            g_object_unref(backend.cast());
            g_object_unref(source.cast());
            g_object_unref(server.cast());
        }
        let seen = seen.lock().unwrap().clone();
        (seen, after)
    });
    let _ = std::fs::remove_dir_all(&scratch);

    assert_eq!(seen, vec![true], "the entry trace saw no running login");
    assert!(!after, "the mark outlived the vfunc");
}
