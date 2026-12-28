// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// A delete whose destroy got no answer goes to the server after the next login.
// The tests call the `authenticate_sync` vfunc on a real backend with a real
// registry server object, against the mock server. No D-Bus is necessary.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::time::{Duration, Instant};

use eds_sys::{
    EBackend, ECollectionBackend, ESource, ESourceRegistryServer,
    e_collection_backend_list_calendar_sources, e_server_side_source_new,
    e_source_dup_display_name, e_source_get_enabled, e_source_registry_server_add_source,
    e_source_registry_server_new, e_source_set_enabled, g_file_new_for_path,
};
use glib_sys::{GFALSE, g_list_free, gchar};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_ref};
use jmap_backend_collection::backend::{JmapCollectionBackend, JmapCollectionBackendClass};
use jmap_backend_core::marshal::take_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::subclass::register_static;
use jmap_collection_sync::pending::Due;
use jmap_mock::MockServer;

mod common;
use common::with_timeout_duration;

/// An account on the mock server, with its backend.
///
/// The source has no `[Collection]` group, which means that all parts are on.
/// With the group, the registry server needs a factory module for the backend.
struct Account {
    server: *mut ESourceRegistryServer,
    source: *mut ESource,
    backend: *mut ECollectionBackend,
}

impl Account {
    fn new(uid: &str, port: u16) -> Self {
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
    fn log_in(&self) {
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
    fn delete(&self, child: *mut ESource) {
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

    /// The child for the calendar `name`.
    fn calendar(&self, name: &str) -> Owned<ESource> {
        let mut found = None;
        // SAFETY: a live backend. The list and one reference to each child go to
        // the caller.
        unsafe {
            let list = e_collection_backend_list_calendar_sources(self.backend);
            let mut node = list;
            while !node.is_null() {
                let child = Owned::from_raw((*node).data.cast::<ESource>()).expect("a child");
                if take_string(e_source_dup_display_name(child.as_ptr())).as_deref() == Some(name) {
                    found = Some(child);
                }
                node = (*node).next;
            }
            g_list_free(list);
        }
        found.unwrap_or_else(|| panic!("no child for the calendar {name}"))
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        // SAFETY: the three references that `new` took.
        unsafe {
            g_object_unref(self.backend.cast());
            g_object_unref(self.source.cast());
            g_object_unref(self.server.cast());
        }
    }
}

/// The directory for the keyfiles and the EDS cache of this test binary.
fn scratch() -> PathBuf {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let directory =
        std::env::temp_dir().join(format!("jmap-pending-delete-login-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(&directory).expect("create the scratch directory");
        // SAFETY: each test calls this first, and nothing reads the environment
        // before this call ends.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &directory) };
    });
    directory
}

fn port_of(server: &MockServer) -> u16 {
    let origin = server.origin();
    let (_, port) = origin.rsplit_once(':').expect("an origin with a port");
    port.parse().expect("the port is a number")
}

/// A delete of `child` whose undo window ended while the server gave no answer.
fn leave_pending(child: *mut ESource, login: &str) {
    // SAFETY: a live child source.
    unsafe {
        jmap_config::pending_delete_server::write(child, login);
        jmap_config::pending_delete::write(child, Due::from_stamp(1));
        e_source_set_enabled(child, GFALSE);
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn calendars(server: &MockServer) -> usize {
    let state = server.state();
    let mut state = state.lock().expect("the state of the mock");
    let account = state
        .account_mut(&server.account_id())
        .expect("the account of the mock");
    account.calendars.len()
}

fn mock_with_two_calendars() -> MockServer {
    let server = MockServer::builder().start();
    {
        let state = server.state();
        let mut state = state.lock().expect("the state of the mock");
        let account = state
            .account_mut(&server.account_id())
            .expect("the account of the mock");
        account.seed_calendar("Personal", true);
        account.seed_calendar("Work", false);
    }
    server
}

#[test]
fn a_login_sends_the_delete_that_got_no_answer() {
    with_timeout_duration(Duration::from_secs(30), || {
        let server = mock_with_two_calendars();
        let port = port_of(&server);
        let account = Account::new("jmap-pending-login", port);
        account.log_in();
        leave_pending(
            account.calendar("Work").as_ptr(),
            &format!("@127.0.0.1:{port}"),
        );

        account.log_in();

        wait_until("the calendar is still on the server", || {
            calendars(&server) == 1
        });
    });
}

/// The id of the deleted calendar is the id of a different calendar on the new
/// server.
#[test]
fn a_login_to_a_different_server_deletes_nothing_and_shows_the_calendar() {
    with_timeout_duration(Duration::from_secs(30), || {
        let server = mock_with_two_calendars();
        let account = Account::new("jmap-pending-moved", port_of(&server));
        account.log_in();
        let work = account.calendar("Work");
        leave_pending(work.as_ptr(), "@old.example.com:0");

        account.log_in();

        wait_until("the calendar stays hidden", || {
            // SAFETY: a live child source.
            unsafe {
                e_source_get_enabled(work.as_ptr()) != GFALSE
                    && jmap_config::pending_delete::read(work.as_ptr()).is_none()
            }
        });
        assert_eq!(calendars(&server), 2);
    });
}

/// The registry process starts, or the network is back, before the undo window
/// ends. The login must not end the window.
#[test]
fn a_login_in_the_undo_window_deletes_nothing() {
    with_timeout_duration(Duration::from_secs(30), || {
        let server = mock_with_two_calendars();
        let account = Account::new("jmap-pending-window", port_of(&server));
        account.log_in();
        let work = account.calendar("Work");
        account.delete(work.as_ptr());
        // SAFETY: a live child source.
        let login = unsafe { jmap_config::pending_delete_server::read(work.as_ptr()) };
        let expected = format!("@127.0.0.1:{}", port_of(&server));
        assert_eq!(login, Some(expected), "the login of the delete");

        account.log_in();

        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(calendars(&server), 2);
    });
}
