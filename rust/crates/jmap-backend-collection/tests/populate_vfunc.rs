// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Calls the `populate` vfunc on a real instance of the collection backend, as
// EDS does. The instance has a registry server object and a server-side account
// source, but no D-Bus and no `evolution-source-registry`. The account has no
// user name, so the populate asks only for an anonymous login.

use std::ffi::CString;
use std::ptr;

use eds_sys::{
    ECollectionBackend, ESource, ESourceRegistryServer, e_server_side_source_new,
    e_source_registry_server_new, g_file_new_for_path,
};
use glib_sys::gchar;
use gobject_sys::{g_object_new, g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_backend_collection::backend::{JmapCollectionBackend, JmapCollectionBackendClass};
use jmap_backend_core::subclass::register_static;
use jmap_tracing_capture::{capture, has};
use tracing::Level;

mod common;
use common::with_timeout;

const ACCOUNT_UID: &str = "jmap-populate-vfunc-account";

#[test]
fn the_populate_vfunc_traces_its_entry_with_the_account_uid() {
    let scratch = std::env::temp_dir().join(format!("jmap-populate-vfunc-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).expect("create the scratch directory");
    // SAFETY: no other thread of this test binary reads the environment yet.
    // The collection backend makes its cache directory under this path.
    unsafe { std::env::set_var("XDG_CACHE_HOME", &scratch) };
    let keyfile = scratch.join(format!("{ACCOUNT_UID}.source"));

    let captured = with_timeout(move || {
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
        .cast::<ECollectionBackend>();
        assert!(!backend.is_null(), "g_object_new returned NULL");

        // SAFETY: the type is registered, so its class has this layout.
        let class = unsafe { g_type_class_ref(gtype) }.cast::<JmapCollectionBackendClass>();
        // SAFETY: a referenced class.
        let populate = unsafe { (*class).parent_class.populate }.expect("no populate vfunc");

        // SAFETY: a live instance of the type whose class gave the vfunc.
        let ((), captured) = capture(|| unsafe { populate(backend) });

        // SAFETY: each reference is the one this test took.
        unsafe {
            g_type_class_unref(class.cast());
            g_object_unref(backend.cast());
            g_object_unref(source.cast());
            g_object_unref(server.cast());
        }
        captured
    });
    let _ = std::fs::remove_dir_all(&scratch);

    assert!(
        has(&captured, Level::TRACE, "account_uid", ACCOUNT_UID),
        "expected the populate entry trace with the account uid, got {captured:?}"
    );
}
