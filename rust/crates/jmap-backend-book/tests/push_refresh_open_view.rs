// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A push refresh while the Contacts view of Evolution is open.
//!
//! The Contacts view is a book view with a manual query. The view has a change
//! in its queue, and the main loop sends that change while the next refresh
//! holds the cache. The refresh must end, and the view must show each change.
//!
//! Kept in its own test binary: the main loop of a failed test stays blocked.

mod common;

use std::ffi::{CStr, CString};
use std::mem::ManuallyDrop;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use common::live::{LiveBookBackend, assert_no_gerror};
use eds_sys::{
    EBookBackend, EDataBookView, e_book_backend_add_view, e_book_backend_ref_view_user_data,
    e_book_backend_schedule_custom_operation, e_book_backend_sexp_new, e_data_book_view_get_id,
    e_data_book_view_new,
};
use gio_sys::{
    G_DBUS_CALL_FLAGS_NONE, G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_ALLOW_ANONYMOUS,
    G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT, G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_SERVER,
    GCancellable, GDBusConnection, GDBusConnectionFlags, g_dbus_connection_call_sync,
    g_dbus_connection_new_sync, g_dbus_generate_guid,
    g_socket_connection_factory_create_connection, g_socket_new_from_fd,
};
use glib_sys::{
    GError, GTRUE, GVariant, g_free, g_variant_get_child_value, g_variant_get_uint32,
    g_variant_get_variant, g_variant_new_string, g_variant_new_tuple, g_variant_new_uint32,
    g_variant_unref, gpointer,
};
use gobject_sys::g_object_unref;
use jmap_backend_book::backend::push_arrived;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;

const WAIT: Duration = Duration::from_secs(15);
const VIEW_PATH: &CStr = c"/org/gnome/evolution/dataserver/AddressBookView/test";
const VIEW_INTERFACE: &CStr = c"org.gnome.evolution.dataserver.AddressBookView";
/// `E_BOOK_CLIENT_VIEW_FLAGS_MANUAL_QUERY`, as the Contacts view of Evolution sets it.
const MANUAL_QUERY: u32 = 1 << 1;

/// Runs the default main context in one thread, as the main loop of the factory.
fn run_main_loop() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        thread::spawn(|| {
            loop {
                // SAFETY: NULL is the default main context.
                unsafe { glib_sys::g_main_context_iteration(ptr::null_mut(), GTRUE) };
            }
        });
    });
}

unsafe extern "C" fn tell_the_test(
    _backend: *mut EBookBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // SAFETY: `user_data` is the boxed sender that `queue_is_empty_in` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

/// Whether the backend runs each operation that is in its queue now, in `limit`.
fn queue_is_empty_in(backend: &LiveBookBackend, limit: Duration) -> bool {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let data = Box::into_raw(Box::new(done_tx));
    // SAFETY: a live backend. The operation takes the box one time.
    unsafe {
        e_book_backend_schedule_custom_operation(
            backend.raw.cast(),
            ptr::null_mut(),
            Some(tell_the_test),
            data.cast(),
            None,
        );
    }
    done_rx.recv_timeout(limit).is_ok()
}

/// One end of a private D-Bus connection over a socket pair.
fn dbus_end(stream: UnixStream, flags: GDBusConnectionFlags, guid: Option<CString>) -> usize {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the socket takes the descriptor; the connection takes the socket.
    let connection = unsafe {
        let socket = g_socket_new_from_fd(stream.into_raw_fd(), &mut error);
        assert_no_gerror(error, "g_socket_new_from_fd");
        let io = g_socket_connection_factory_create_connection(socket);
        g_object_unref(socket.cast());
        let connection = g_dbus_connection_new_sync(
            io.cast(),
            guid.as_ref().map_or(ptr::null(), |guid| guid.as_ptr()),
            flags,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        g_object_unref(io.cast());
        connection
    };
    assert_no_gerror(error, "g_dbus_connection_new_sync");
    connection as usize
}

/// The two ends of a private D-Bus connection: the factory end, then the client end.
fn dbus_pair() -> (*mut GDBusConnection, *mut GDBusConnection) {
    let (factory_end, client_end) = UnixStream::pair().expect("socket pair");
    // SAFETY: the call gives a new string.
    let guid = unsafe {
        let raw = g_dbus_generate_guid();
        let guid = CStr::from_ptr(raw).to_owned();
        g_free(raw.cast());
        guid
    };
    let factory = thread::spawn(move || {
        dbus_end(
            factory_end,
            G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_SERVER
                | G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_ALLOW_ANONYMOUS,
            Some(guid),
        )
    });
    let client = dbus_end(
        client_end,
        G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT,
        None,
    );
    let factory = factory.join().expect("the factory end connected");
    (
        factory as *mut GDBusConnection,
        client as *mut GDBusConnection,
    )
}

/// Calls `method` of `interface` on the test view; gives the reply.
fn call(
    client: *mut GDBusConnection,
    interface: &CStr,
    method: &CStr,
    args: &mut [*mut GVariant],
) -> *mut GVariant {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live connection. The tuple takes the floating arguments.
    let reply = unsafe {
        g_dbus_connection_call_sync(
            client,
            ptr::null(),
            VIEW_PATH.as_ptr(),
            interface.as_ptr(),
            method.as_ptr(),
            g_variant_new_tuple(args.as_mut_ptr().cast(), args.len()),
            ptr::null(),
            G_DBUS_CALL_FLAGS_NONE,
            10_000,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert_no_gerror(error, "g_dbus_connection_call_sync");
    reply
}

/// The number of contacts that the view reports to its client.
fn n_total(client: *mut GDBusConnection) -> u32 {
    // SAFETY: the strings are floating references that the tuple takes.
    let mut args = unsafe {
        [
            g_variant_new_string(VIEW_INTERFACE.as_ptr()),
            g_variant_new_string(c"n-total".as_ptr()),
        ]
    };
    let reply = call(
        client,
        c"org.freedesktop.DBus.Properties",
        c"Get",
        &mut args,
    );
    // SAFETY: the reply of `Get` has the type `(v)`; each call gives a new reference.
    unsafe {
        let boxed = g_variant_get_child_value(reply, 0);
        let value = g_variant_get_variant(boxed);
        let total = g_variant_get_uint32(value);
        g_variant_unref(value);
        g_variant_unref(boxed);
        g_variant_unref(reply);
        total
    }
}

struct Fixture {
    server: MockServer,
    book_id: Id,
    backend: LiveBookBackend,
    alice: Id,
}

impl Fixture {
    fn start() -> Self {
        run_main_loop();
        let server = MockServer::builder().start();
        let book_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let mut fixture = Self {
            backend: LiveBookBackend::new(&server, &book_id),
            server,
            book_id,
            alice: Id::from("none"),
        };
        fixture.alice = fixture.add_contact("Alice Adams");
        fixture.backend.refresh();
        assert!(
            queue_is_empty_in(&fixture.backend, WAIT),
            "the first refresh did not end"
        );
        fixture
    }

    fn add_contact(&self, name: &str) -> Id {
        let card = ContactCard::simple(self.book_id.clone(), name, "a@example.com");
        Client::connect(self.server.origin(), Credentials::none())
            .expect("client connect")
            .contact_create(&self.server.account_id(), &card)
            .expect("the server made the card")
            .id
            .expect("the server gave an id")
    }

    /// Opens a view with a manual query, as the Contacts view of Evolution does.
    fn open_contacts_view(&self) -> *mut GDBusConnection {
        let (factory, client) = dbus_pair();
        let backend = self.backend.raw.cast::<EBookBackend>();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend and connection; the view takes its own references.
        let view: *mut EDataBookView = unsafe {
            let sexp =
                e_book_backend_sexp_new(c"(contains \"x-evolution-any-field\" \"\")".as_ptr());
            let view = e_data_book_view_new(backend, sexp, factory, VIEW_PATH.as_ptr(), &mut error);
            g_object_unref(sexp.cast());
            view
        };
        assert_no_gerror(error, "e_data_book_view_new");
        // SAFETY: a live backend and view.
        unsafe { e_book_backend_add_view(backend, view) };
        // SAFETY: a floating reference that the tuple takes.
        let mut flags = unsafe { [g_variant_new_uint32(MANUAL_QUERY)] };
        // SAFETY: each reply is a new reference.
        unsafe {
            g_variant_unref(call(client, VIEW_INTERFACE, c"SetFlags", &mut flags));
            g_variant_unref(call(client, VIEW_INTERFACE, c"Start", &mut []));
        }
        // SAFETY: a live view.
        let view_id = unsafe { e_data_book_view_get_id(view) };
        let start = Instant::now();
        loop {
            // SAFETY: a live backend; the call gives a new reference or NULL.
            let watcher = unsafe { e_book_backend_ref_view_user_data(backend, view_id) };
            if !watcher.is_null() {
                // SAFETY: the reference that the call gave.
                unsafe { g_object_unref(watcher.cast()) };
                break;
            }
            assert!(start.elapsed() < WAIT, "the view did not start");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            queue_is_empty_in(&self.backend, WAIT),
            "the view start did not end"
        );
        client
    }
}

/// Opens the Contacts view, queues one change in it, and runs a refresh that
/// holds the cache while the main loop sends that change. `change` changes the
/// server before that refresh. Gives the client end of the view.
fn refresh_while_the_view_sends(
    change: impl FnOnce(&Fixture),
) -> (ManuallyDrop<Box<Fixture>>, *mut GDBusConnection, u32) {
    /// The address of each fixture, so that the leak check does not report them.
    static KEPT: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    // A failed run leaves blocked threads: leak, so that no drop waits. A test that passes
    // drops the fixture, and the mock server then waits for the end of its threads.
    let fixture = ManuallyDrop::new(Box::new(Fixture::start()));
    KEPT.lock()
        .unwrap()
        .push(ptr::from_ref::<Fixture>(&fixture) as usize);
    let client = fixture.open_contacts_view();
    let before = n_total(client);

    // This change waits in the view, and the main loop sends it in 2 s.
    fixture.add_contact("Bob Brown");
    // SAFETY: a live instance of `JmapBookBackend`.
    unsafe { push_arrived(fixture.backend.raw) };
    assert!(
        queue_is_empty_in(&fixture.backend, WAIT),
        "the first push refresh did not end"
    );

    // The next refresh holds the cache while the server works on its request.
    change(&fixture);
    let hold = fixture
        .server
        .hold_next_method_at("ContactCard/changes", HoldPoint::BeforeResponse);
    // SAFETY: as above.
    unsafe { push_arrived(fixture.backend.raw) };
    hold.wait_until_held(WAIT);
    // The main loop sends the queued change in this time.
    thread::sleep(Duration::from_secs(3));
    hold.release();

    assert!(
        queue_is_empty_in(&fixture.backend, WAIT),
        "the push refresh did not end"
    );
    (fixture, client, before)
}

/// Waits until the view reports `expected` contacts to its client.
fn wait_for_n_total(client: *mut GDBusConnection, expected: u32) {
    let start = Instant::now();
    while n_total(client) != expected {
        assert!(
            start.elapsed() < WAIT,
            "the view shows {} contacts, not {expected}",
            n_total(client)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_push_refresh_that_adds_a_contact_ends_while_the_contacts_view_sends_its_changes() {
    let mut carol = None;
    let (fixture, client, before) =
        refresh_while_the_view_sends(|fixture| carol = Some(fixture.add_contact("Carol Clark")));
    let carol = carol.expect("Carol has an id");
    assert!(
        fixture
            .backend
            .try_cached_contact_vcard(carol.as_str())
            .is_some(),
        "the cache has no Carol"
    );
    wait_for_n_total(client, before + 2);
    drop(ManuallyDrop::into_inner(fixture));
}

#[test]
fn a_push_refresh_that_removes_a_contact_ends_while_the_contacts_view_sends_its_changes() {
    let (fixture, client, before) = refresh_while_the_view_sends(|fixture| {
        Client::connect(fixture.server.origin(), Credentials::none())
            .expect("client connect")
            .contact_destroy(&fixture.server.account_id(), &fixture.alice)
            .expect("the server removed Alice");
    });
    assert!(
        fixture
            .backend
            .try_cached_contact_vcard(fixture.alice.as_str())
            .is_none(),
        "the cache still has Alice"
    );
    wait_for_n_total(client, before);
    drop(ManuallyDrop::into_inner(fixture));
}
