// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The colour baseline of `source_changed` on a real `ECalMetaBackend`.
//!
//! A source change for another reason, for example a rename, must not send
//! the local colour to the server. Only a colour change by the user is sent.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::time::Duration;

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_SECURITY,
    ECalMetaBackend, ESource, ESourceSelectable, I_CAL_VEVENT_COMPONENT,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure, e_source_selectable_set_color, e_source_set_display_name,
};
use glib_sys::{GError, GTRUE, g_error_free};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_mock::MockServer;

/// A real backend object on a source that points to `server`.
struct Backend {
    raw: *mut ECalMetaBackend,
    source: OwnedSource,
}

impl Backend {
    fn new(server: &MockServer, color: Option<&str>) -> Self {
        Self::with_source(server, color, |_| {})
    }

    /// As [`Backend::new`]. `prepare` changes the source before the backend exists.
    fn with_source(
        server: &MockServer,
        color: Option<&str>,
        prepare: impl FnOnce(*mut ESource),
    ) -> Self {
        let port: u16 = server
            .origin()
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse().ok())
            .expect("the origin of the mock ends in a port");
        let source = OwnedSource::new("jmap-cal-color-baseline");
        // SAFETY: a live source; each extension is created on demand and owned
        // by the source, and each setter copies its value.
        unsafe {
            let calendar =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            if let Some(color) = color {
                let color = CString::new(color).unwrap();
                e_source_selectable_set_color(calendar.cast::<ESourceSelectable>(), color.as_ptr());
            }
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), c"127.0.0.1".as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            let security =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(security.cast(), 0);
        }
        prepare(source.as_ptr());
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: a registered type, construct properties of `ECalBackend`,
        // and a NULL terminator.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                c"kind".as_ptr(),
                I_CAL_VEVENT_COMPONENT,
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<ECalMetaBackend>();
        assert!(!raw.is_null(), "g_object_new returned NULL");
        Self { raw, source }
    }

    fn class(&self) -> &JmapCalBackendClass {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: the object holds a reference to its class.
        unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() }
    }

    fn connect(&self) {
        let connect = self
            .class()
            .parent_class
            .connect_sync
            .expect("connect_sync");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend; NULL credentials and out-parameters are allowed.
        let ok = unsafe {
            connect(
                self.raw,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            )
        };
        if !error.is_null() {
            // SAFETY: a GError that connect_sync set.
            let message = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            panic!("connect_sync failed: {message}");
        }
        assert_eq!(ok, GTRUE, "connect_sync failed");
    }

    fn disconnect(&self) {
        let disconnect = self
            .class()
            .parent_class
            .disconnect_sync
            .expect("disconnect_sync");
        // SAFETY: a live backend; a NULL cancellable and a NULL error are allowed.
        let ok = unsafe { disconnect(self.raw, ptr::null_mut(), ptr::null_mut()) };
        assert_eq!(ok, GTRUE, "disconnect_sync failed");
    }

    fn rename(&self, name: &str) {
        let name = CString::new(name).unwrap();
        // SAFETY: a live source; the setter copies the string.
        unsafe { e_source_set_display_name(self.source.as_ptr(), name.as_ptr()) };
        self.source_changed();
    }

    fn recolor(&self, color: &str) {
        self.set_source_color(color);
        self.source_changed();
    }

    /// Changes the colour of the source with no `source_changed` call.
    fn set_source_color(&self, color: &str) {
        let color = CString::new(color).unwrap();
        // SAFETY: a live source with a calendar extension; the setter copies.
        unsafe {
            let calendar =
                e_source_get_extension(self.source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            e_source_selectable_set_color(calendar.cast::<ESourceSelectable>(), color.as_ptr());
        }
    }

    fn source_changed(&self) {
        let source_changed = self
            .class()
            .parent_class
            .source_changed
            .expect("source_changed");
        // SAFETY: a live backend, with or without a connection.
        unsafe { source_changed(self.raw) };
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: the reference that g_object_new returned.
        unsafe { g_object_unref(self.raw.cast()) };
    }
}

fn calendar_sets(server: &MockServer) -> usize {
    let state = server.state();
    let state = state.lock().expect("mock state lock");
    state
        .method_calls
        .iter()
        .filter(|name| *name == "Calendar/set")
        .count()
}

fn server_colors(server: &MockServer) -> Vec<String> {
    let state = server.state();
    let state = state.lock().expect("mock state lock");
    let account = state
        .account(&server.account_id())
        .expect("the default account");
    account
        .calendars
        .iter()
        .filter_map(|(_, c)| c.color.clone())
        .collect()
}

/// A server without push. A push starts an EDS refresh, which connects at the
/// same time as the test but without the lock that EDS holds for `connect_sync`.
fn start_server() -> MockServer {
    MockServer::builder().without_event_source().start()
}

fn server_with_calendar() -> MockServer {
    let server = start_server();
    server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Personal", true);
    });
    server
}

#[test]
fn a_rename_of_a_calendar_without_a_colour_sends_no_colour() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, None);
    backend.connect();

    backend.rename("Personal, renamed");

    assert_eq!(
        calendar_sets(&server),
        0,
        "a rename sent the built-in default colour to the server"
    );
}

#[test]
fn a_rename_of_a_calendar_with_a_colour_sends_no_colour() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, Some("#ff8800"));
    backend.connect();

    backend.rename("Personal, renamed");

    assert_eq!(
        calendar_sets(&server),
        0,
        "a rename sent the colour to the server"
    );
}

#[test]
fn a_colour_change_by_the_user_is_sent_once() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, Some("#ff8800"));
    backend.connect();

    backend.recolor("#33d17a");
    backend.rename("Personal, renamed");

    assert_eq!(
        calendar_sets(&server),
        1,
        "the colour change must reach the server once"
    );
    let state = server.state();
    let state = state.lock().expect("mock state lock");
    let account = state
        .account(&server.account_id())
        .expect("the default account");
    let colors: Vec<_> = account
        .calendars
        .iter()
        .filter_map(|(_, c)| c.color.clone())
        .collect();
    assert_eq!(colors, vec!["#33d17a".to_owned()]);
}

#[test]
fn a_colour_change_on_the_server_is_not_sent_back() {
    let server = start_server();
    let id = server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Personal", true);
        account
            .calendars
            .get_mut(&id)
            .expect("the seeded calendar")
            .color = Some("#ff8800".to_owned());
        id
    });
    let backend = Backend::new(&server, Some("#ff8800"));
    backend.connect();

    // Another client changes the colour. The collection then writes it to the source.
    server.with_account_mut(server.account_id(), |account| {
        account
            .calendars
            .get_mut(&id)
            .expect("the seeded calendar")
            .color = Some("#33d17a".to_owned());
    });
    backend.recolor("#33d17a");
    backend.rename("Personal, renamed");

    assert_eq!(
        calendar_sets(&server),
        0,
        "the colour from the server went back to the server"
    );

    backend.recolor("#e01b24");
    assert_eq!(
        calendar_sets(&server),
        1,
        "a colour change by the user after a server change must reach the server"
    );
}

#[test]
fn a_colour_change_before_the_first_connection_is_sent_at_the_connection() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, Some("#ff8800"));

    backend.recolor("#33d17a");
    backend.connect();

    assert_eq!(
        calendar_sets(&server),
        1,
        "the colour that the user set before the first connection must reach the server once"
    );
    assert_eq!(server_colors(&server), vec!["#33d17a".to_owned()]);

    backend.rename("Personal, renamed");
    assert_eq!(calendar_sets(&server), 1, "a rename sent the colour again");
}

#[test]
fn a_colour_change_without_a_connection_is_sent_at_the_next_connection() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, Some("#ff8800"));
    backend.connect();
    backend.disconnect();

    backend.recolor("#33d17a");
    assert_eq!(calendar_sets(&server), 0, "no connection, no request");
    backend.connect();

    assert_eq!(
        calendar_sets(&server),
        1,
        "the colour that the user set with no connection must reach the server once"
    );
    assert_eq!(server_colors(&server), vec!["#33d17a".to_owned()]);
}

#[test]
fn a_rename_without_a_connection_sends_no_colour_at_the_next_connection() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, Some("#ff8800"));

    backend.rename("Personal, renamed");
    backend.connect();
    backend.disconnect();
    backend.rename("Personal, renamed again");
    backend.connect();

    assert_eq!(
        calendar_sets(&server),
        0,
        "a rename with no connection sent the colour to the server"
    );
}

#[test]
fn a_server_colour_that_comes_to_the_source_without_a_connection_is_not_sent_back() {
    let server = start_server();
    server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Personal", true);
        account
            .calendars
            .get_mut(&id)
            .expect("the seeded calendar")
            .color = Some("#33d17a".to_owned());
    });
    let backend = Backend::new(&server, Some("#ff8800"));

    // The collection writes the server colour to the source before the backend connects.
    backend.recolor("#33d17a");
    backend.connect();

    assert_eq!(
        calendar_sets(&server),
        0,
        "the colour from the server went back to the server"
    );
}

/// A backend after a restart. The last fan-out stored `stored`, and the user
/// then changed the colour to `color` with no connection.
fn restarted(server: &MockServer, stored: &str, color: &str) -> Backend {
    Backend::with_source(server, Some(color), |source| {
        // SAFETY: a live source.
        unsafe { jmap_config::server_color::write(source, stored) };
    })
}

fn server_with_color(color: &str) -> MockServer {
    let server = start_server();
    server.with_account_mut(server.account_id(), |account| {
        let id = account.seed_calendar("Personal", true);
        account
            .calendars
            .get_mut(&id)
            .expect("the seeded calendar")
            .color = Some(color.to_owned());
    });
    server
}

#[test]
fn a_colour_change_before_a_restart_is_sent_at_the_connection() {
    // The fan-out stores the text of the server, which can have capital letters.
    let server = server_with_color("#FF8800");
    let backend = restarted(&server, "#FF8800", "#33d17a");

    backend.connect();
    backend.rename("Personal, renamed");

    assert_eq!(
        server_colors(&server),
        vec!["#33d17a".to_owned()],
        "the colour that the user set before the restart did not reach the server"
    );
    assert_eq!(calendar_sets(&server), 1, "the colour must go out once");
}

#[test]
fn a_colour_change_before_a_restart_is_sent_to_a_calendar_without_a_server_colour() {
    let server = server_with_calendar();
    let backend = restarted(&server, "#ff8800", "#33d17a");

    backend.connect();

    assert_eq!(server_colors(&server), vec!["#33d17a".to_owned()]);
}

#[test]
fn a_restart_does_not_replace_a_newer_colour_of_another_client() {
    let server = server_with_color("#e01b24");
    let backend = restarted(&server, "#ff8800", "#33d17a");

    backend.connect();
    backend.rename("Personal, renamed");
    // The fan-out writes the server colour to the source.
    backend.recolor("#e01b24");

    assert_eq!(
        calendar_sets(&server),
        0,
        "the colour of the other client is lost"
    );

    backend.recolor("#3584e4");
    assert_eq!(
        server_colors(&server),
        vec!["#3584e4".to_owned()],
        "a later colour change by the user must reach the server"
    );
}

/// The collection connects first and shows the colour of the other client. The
/// user then chooses a colour, before the calendar backend connects.
#[test]
fn a_colour_that_the_user_sets_after_the_colour_of_another_client_is_sent() {
    let server = server_with_color("#e01b24");
    let backend = restarted(&server, "#ff8800", "#ff8800");
    // SAFETY: a live source.
    unsafe { jmap_config::server_color::write(backend.source.as_ptr(), "#e01b24") };
    backend.recolor("#e01b24");

    backend.recolor("#33d17a");
    backend.connect();

    assert_eq!(server_colors(&server), vec!["#33d17a".to_owned()]);
}

/// The backend sent a colour after the last fan-out. The server still has it.
#[test]
fn a_second_colour_change_without_a_connection_is_sent() {
    let server = server_with_color("#ff8800");
    let backend = restarted(&server, "#ff8800", "#ff8800");
    backend.connect();
    backend.recolor("#33d17a");
    backend.disconnect();

    backend.recolor("#3584e4");
    backend.connect();

    assert_eq!(server_colors(&server), vec!["#3584e4".to_owned()]);
}

/// The colour of the last fan-out is not a choice of the user.
#[test]
fn a_colour_of_the_last_fan_out_does_not_replace_a_newer_one() {
    let server = server_with_color("#e01b24");
    let backend = restarted(&server, "#ff8800", "#ff8800");
    // SAFETY: a live source.
    unsafe { jmap_config::server_color::write(backend.source.as_ptr(), "#3584e4") };
    backend.recolor("#3584e4");

    backend.connect();

    assert_eq!(calendar_sets(&server), 0);
}

thread_local! {
    /// Runs before and after the next colour read of this thread.
    static AROUND_READ: RefCell<(Option<Hook>, Option<Hook>)> = const { RefCell::new((None, None)) };
}

type Hook = Box<dyn FnOnce()>;

/// Takes the place of the EDS function in this test binary, and runs the hooks.
///
/// # Safety
///
/// The contract of the EDS function.
#[unsafe(no_mangle)]
unsafe extern "C" fn e_source_selectable_dup_color(
    selectable: *mut ESourceSelectable,
) -> *mut c_char {
    type DupColor = unsafe extern "C" fn(*mut ESourceSelectable) -> *mut c_char;
    let (before, after) = AROUND_READ.take();
    if let Some(before) = before {
        before();
    }
    // SAFETY: the next definition of this symbol is the one of EDS.
    let color = unsafe {
        let real = libc::dlsym(libc::RTLD_NEXT, c"e_source_selectable_dup_color".as_ptr());
        assert!(!real.is_null(), "EDS does not have the function");
        std::mem::transmute::<*mut c_void, DupColor>(real)(selectable)
    };
    if let Some(after) = after {
        after();
    }
    color
}

/// The user changed the colour offline. The fan-out writes the newer colour of
/// another client before (`true`) or after the connection reads the source.
fn connect_during_a_fan_out(before: bool) -> MockServer {
    let server = server_with_color("#e01b24");
    let backend = restarted(&server, "#ff8800", "#33d17a");
    let source = backend.source.as_ptr();
    let fan_out: Hook = Box::new(move || {
        // SAFETY: the backend holds the source during `connect`. The order of
        // the two writes is the order of the fan-out.
        unsafe {
            let calendar = e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            e_source_selectable_set_color(calendar.cast(), c"#e01b24".as_ptr());
            jmap_config::server_color::write(source, "#e01b24");
        }
    });
    AROUND_READ.set(match before {
        true => (Some(fan_out), None),
        false => (None, Some(fan_out)),
    });

    backend.connect();

    assert!(
        AROUND_READ.with_borrow(|hooks| hooks.0.is_none() && hooks.1.is_none()),
        "the connection read no colour"
    );
    server
}

#[test]
fn a_fan_out_during_the_connection_keeps_the_colour_of_another_client() {
    for before in [true, false] {
        let server = connect_during_a_fan_out(before);
        assert_eq!(
            server_colors(&server),
            ["#e01b24"],
            "the old choice replaced the newer colour, before: {before}"
        );
    }
}

#[test]
fn a_restart_with_no_colour_change_sends_nothing() {
    let server = server_with_color("#ff8800");
    // Evolution can store the same colour in a different form.
    let backend = restarted(&server, "#FF8800", "rgb(255,136,0)");

    backend.connect();

    assert_eq!(calendar_sets(&server), 0);
}

/// Lets a test thread use the backend while the main thread holds it.
struct Shared<'a>(&'a Backend);

// SAFETY: GObject reference counts and ESource setters are thread-safe, and
// EDS calls `source_changed` from a worker thread too.
unsafe impl Send for Shared<'_> {}

#[test]
fn a_colour_change_while_a_colour_push_runs_reaches_the_server() {
    let server = server_with_calendar();
    let backend = Backend::new(&server, Some("#ff8800"));
    backend.connect();

    let hold = server.hold_next_method("Calendar/set");
    std::thread::scope(|scope| {
        let shared = Shared(&backend);
        let first = scope.spawn(move || {
            let shared = shared;
            shared.0.recolor("#33d17a");
        });
        hold.wait_until_held(Duration::from_secs(10));
        // EDS drops a second `source_changed` while the first one runs.
        backend.set_source_color("#e01b24");
        hold.release();
        first.join().expect("the first source_changed");
    });

    assert_eq!(
        server_colors(&server),
        vec!["#e01b24".to_owned()],
        "the colour that the user set while the first push ran did not reach the server"
    );
}
