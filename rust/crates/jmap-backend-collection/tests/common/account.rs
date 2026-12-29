// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A real collection backend with a registry server object, and no D-Bus.

#![allow(dead_code)]

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use eds_sys::{
    EBackend, ECollectionBackend, ESource, ESourceRegistryServer,
    e_collection_backend_list_calendar_sources, e_server_side_source_new,
    e_source_dup_display_name, e_source_registry_server_add_source, e_source_registry_server_new,
    g_file_new_for_path,
};
use gio_sys::{G_FILE_QUERY_INFO_NONE, g_file_query_file_type};
use glib_sys::{GFALSE, g_list_free, g_main_context_iteration, gchar};
use gobject_sys::{GObject, g_object_new, g_object_unref, g_type_class_ref};
use jmap_backend_collection::backend::{JmapCollectionBackend, JmapCollectionBackendClass};
use jmap_backend_core::marshal::take_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::subclass::register_static;
use jmap_mock::MockServer;

/// An account on the mock server, with its backend.
///
/// The source has no `[Collection]` group, which means that all parts are on.
/// With the group, the registry server needs a factory module for the backend.
pub struct Account {
    pub server: *mut ESourceRegistryServer,
    pub source: *mut ESource,
    pub backend: *mut ECollectionBackend,
}

impl Account {
    pub fn new(uid: &str, port: u16) -> Self {
        let directory = scratch();
        let keyfile = directory.join(format!("{uid}.source"));
        std::fs::write(
            &keyfile,
            format!(
                "[Data Source]\nDisplayName=Test\nEnabled=true\n\n\
                 [Authentication]\nHost=127.0.0.1\nPort={port}\nMethod=none\n\n\
                 [Security]\nMethod=none\n"
            ),
        )
        .expect("write the account keyfile");
        let path = CString::new(keyfile.into_os_string().into_encoded_bytes())
            .expect("no NUL in a temp path");
        let gtype = register_static::<JmapCollectionBackend>();
        let mut error = ptr::null_mut();
        // SAFETY: a NUL-terminated path that the callee copies, and a registered
        // `ECollectionBackend` subclass with its two construct-only properties.
        unsafe {
            let server = e_source_registry_server_new().cast::<ESourceRegistryServer>();
            let file = g_file_new_for_path(path.as_ptr());
            let source = e_server_side_source_new(server, file, &mut error);
            g_object_unref(file.cast());
            assert!(!source.is_null(), "e_server_side_source_new failed");
            let backend = g_object_new(
                gtype,
                c"server".as_ptr(),
                server,
                c"source".as_ptr(),
                source,
                ptr::null::<gchar>(),
            )
            .cast::<ECollectionBackend>();
            assert!(!backend.is_null(), "g_object_new returned NULL");
            e_source_registry_server_add_source(server, source);
            Self {
                server,
                source,
                backend,
            }
        }
    }

    /// Logs in as EDS does, and makes sure that the login succeeds.
    pub fn log_in(&self) {
        let mut error = ptr::null_mut();
        // SAFETY: a live instance of the type whose class has the vfunc. NULL
        // credentials and cancellable are valid; the error is a NULL `GError`.
        unsafe {
            let class = g_type_class_ref(register_static::<JmapCollectionBackend>())
                .cast::<JmapCollectionBackendClass>();
            let authenticate = (*class)
                .parent_class
                .parent_class
                .authenticate_sync
                .expect("no authenticate_sync vfunc");
            authenticate(
                self.backend.cast::<EBackend>(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            );
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message).to_string_lossy();
                panic!("the login failed: {message}");
            }
        }
    }

    /// Deletes `child` as EDS does for the "Delete" menu item.
    pub fn delete(&self, child: *mut ESource) {
        let mut error = ptr::null_mut();
        // SAFETY: as in `log_in`, with a live child of the backend.
        let deleted = unsafe {
            let class = g_type_class_ref(register_static::<JmapCollectionBackend>())
                .cast::<JmapCollectionBackendClass>();
            let delete = (*class)
                .parent_class
                .delete_resource_sync
                .expect("no delete_resource_sync vfunc");
            delete(self.backend, child, ptr::null_mut(), &mut error)
        };
        assert!(deleted != GFALSE && error.is_null(), "the delete failed");
    }

    /// The names and the sources of the calendars.
    fn children(&self) -> Vec<(String, Owned<ESource>)> {
        let mut children = Vec::new();
        // SAFETY: a live backend. The list and one reference to each child go to
        // the caller.
        unsafe {
            let list = e_collection_backend_list_calendar_sources(self.backend);
            let mut node = list;
            while !node.is_null() {
                let child = Owned::from_raw((*node).data.cast::<ESource>()).expect("a child");
                let name = take_string(e_source_dup_display_name(child.as_ptr()));
                children.push((name.unwrap_or_default(), child));
                node = (*node).next;
            }
            g_list_free(list);
        }
        children
    }

    /// Waits until only this struct holds the backend. A worker holds a reference while it
    /// runs, and it uses the registry server, which in EDS lives longer than each worker.
    /// The worker of an undo window runs longer than any test, so the wait has a limit.
    fn wait_for_the_workers(&self) {
        let end = Instant::now() + Duration::from_secs(5);
        // SAFETY: a live object of this struct. GLib changes the count with atomic operations.
        let count =
            unsafe { AtomicU32::from_ptr(&raw mut (*self.backend.cast::<GObject>()).ref_count) };
        while count.load(Ordering::Acquire) > 1 && Instant::now() < end {
            // A callback in the queue of the main context holds a reference too.
            // SAFETY: NULL is the default main context. If another thread has it, the call
            // does nothing.
            while unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) } != GFALSE {}
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The names of the calendars.
    pub fn calendars(&self) -> Vec<String> {
        self.children().into_iter().map(|(name, _)| name).collect()
    }

    /// The child for the calendar `name`.
    pub fn calendar(&self, name: &str) -> Owned<ESource> {
        let found = self.children().into_iter().find(|(own, _)| own == name);
        found
            .unwrap_or_else(|| panic!("no child for the calendar {name}"))
            .1
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        self.wait_for_the_workers();
        // SAFETY: the three references that `new` took. The account source goes last: the
        // server releases the children, and a child uses its parent when it ends.
        unsafe {
            g_object_unref(self.backend.cast());
            g_object_unref(self.server.cast());
            g_object_unref(self.source.cast());
        }
    }
}

/// The directory for the keyfiles and the EDS cache of this test binary.
pub fn scratch() -> PathBuf {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let directory =
        std::env::temp_dir().join(format!("jmap-collection-account-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(&directory).expect("create the scratch directory");
        // SAFETY: each test calls this first, and nothing reads the environment
        // before this call ends.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &directory) };
        // GIO sets a static variable with no lock at the first query of a file. Two registry
        // servers can do that at the same time, so one query comes before all of them.
        let path = CString::new(directory.as_os_str().as_encoded_bytes()).expect("no NUL");
        // SAFETY: a NUL-terminated path that the callee copies, and the one reference to the file.
        unsafe {
            let file = g_file_new_for_path(path.as_ptr());
            g_file_query_file_type(file, G_FILE_QUERY_INFO_NONE, ptr::null_mut());
            g_object_unref(file.cast());
        }
    });
    directory
}

pub fn port_of(server: &MockServer) -> u16 {
    let origin = server.origin();
    let (_, port) = origin.rsplit_once(':').expect("an origin with a port");
    port.parse().expect("the port is a number")
}
