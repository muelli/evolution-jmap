// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A push refresh that waits for the server when the address book goes
//! offline, on a live `EBookMetaBackend`.
//!
//! The push refresh is an operation in the serial queue of the backend. EDS
//! queues the disconnect of "go offline" behind it, and each later operation
//! behind that. EDS cancels only the refresh that it scheduled itself.

mod common;

use std::ptr;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use common::live::LiveBookBackend;
use eds_sys::{
    EBackend, EBookBackend, e_backend_set_online, e_book_backend_schedule_custom_operation,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, GTRUE, gpointer};
use jmap_backend_book::backend::{JmapBookBackend, push_arrived};
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MethodHold, MockServer};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;

const WAIT: Duration = Duration::from_secs(10);
/// The request timeout of the client is 30 s. A stop must not wait for it.
const PROMPT: Duration = Duration::from_secs(3);

/// Runs the default main context in one thread for the life of the process.
///
/// A push refresh waits for the main loop before it starts.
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
    // SAFETY: `user_data` is the boxed sender that `wait_for_the_queue` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
}

/// Waits until the backend ran each operation that is in its queue now.
fn wait_for_the_queue(backend: &LiveBookBackend) {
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
    done_rx
        .recv_timeout(WAIT)
        .expect("the operation queue of the backend did not get empty");
}

fn instance(backend: &LiveBookBackend) -> &JmapBookBackend {
    // SAFETY: `raw` is a live instance of `JmapBookBackend`.
    unsafe { &*backend.raw.cast::<JmapBookBackend>() }
}

fn is_connected(backend: &LiveBookBackend) -> bool {
    instance(backend).is_connected()
}

fn set_online(backend: &LiveBookBackend, online: bool) {
    let online = if online { GTRUE } else { GFALSE };
    // SAFETY: a live backend.
    unsafe { e_backend_set_online(backend.raw.cast::<EBackend>(), online) };
}

fn push(backend: &LiveBookBackend) {
    // SAFETY: a live instance of `JmapBookBackend`.
    unsafe { push_arrived(backend.raw) };
}

struct Fixture {
    server: MockServer,
    book_id: Id,
    backend: Arc<LiveBookBackend>,
}

impl Fixture {
    /// A synchronized address book with an empty operation queue.
    fn start() -> Self {
        run_main_loop();
        let server = MockServer::builder().start();
        let book_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let fixture = Self {
            backend: Arc::new(LiveBookBackend::new(&server, &book_id)),
            server,
            book_id,
        };
        fixture.add_contact("Alice Adams");
        fixture.backend.refresh();
        // The backend got online in `new`, and EDS scheduled its own refresh for that.
        wait_for_the_queue(&fixture.backend);
        fixture
    }

    /// Makes a contact through the API, so that the state of the server changes.
    fn add_contact(&self, name: &str) -> Id {
        let card = ContactCard::simple(self.book_id.clone(), name, "a@example.com");
        Client::connect(self.server.origin(), Credentials::none())
            .expect("client connect")
            .contact_create(&self.server.account_id(), &card)
            .expect("the server made the card")
            .id
            .expect("the server gave an id")
    }

    /// Starts a push refresh and returns when the server holds its answer.
    fn push_refresh_that_waits_for_the_server(&self) -> MethodHold {
        let hold = self
            .server
            .hold_next_method_at("ContactCard/changes", HoldPoint::BeforeResponse);
        push(&self.backend);
        hold.wait_until_held(WAIT);
        hold
    }

    /// Gives the backend a connection again, as a connect does.
    fn connect_again(&self) {
        let client =
            Client::connect(self.server.origin(), Credentials::none()).expect("client connect");
        let sync =
            jmap_book_sync::BookSync::new(client, self.server.account_id(), self.book_id.clone());
        instance(&self.backend).store_connection(sync);
    }

    fn wait_until(&self, limit: Duration, what: &str, done: impl Fn() -> bool) -> Duration {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < limit, "{what} (waited {limit:?})");
            thread::sleep(Duration::from_millis(20));
        }
        start.elapsed()
    }
}

#[test]
fn going_offline_stops_a_push_refresh_that_waits_for_the_server() {
    let fixture = Fixture::start();
    let hold = fixture.push_refresh_that_waits_for_the_server();

    set_online(&fixture.backend, false);

    // The disconnect of "go offline" is behind the refresh in the queue.
    fixture.wait_until(
        PROMPT,
        "the address book stayed connected: the push refresh did not stop",
        || !is_connected(&fixture.backend),
    );
    assert!(
        hold.is_held(),
        "the server answered, so the test showed nothing"
    );
    hold.release();
}

#[test]
fn a_push_refresh_works_after_one_was_stopped_in_the_queue() {
    let fixture = Fixture::start();
    let hold = fixture.push_refresh_that_waits_for_the_server();
    // A second push refresh goes in the queue behind the first one.
    push(&fixture.backend);
    assert!(
        instance(&fixture.backend).push_refresh_is_queued(),
        "the second push refresh is not in the queue"
    );

    set_online(&fixture.backend, false);
    fixture.wait_until(
        PROMPT,
        "the address book stayed connected: the push refresh did not stop",
        || !is_connected(&fixture.backend),
    );
    hold.release();
    wait_for_the_queue(&fixture.backend);

    set_online(&fixture.backend, true);
    fixture.connect_again();
    let bob = fixture.add_contact("Bob Brown");
    push(&fixture.backend);

    fixture.wait_until(
        WAIT,
        "the push refresh after the stop did not bring the new contact",
        || {
            fixture
                .backend
                .try_cached_contact_vcard(bob.as_str())
                .is_some()
        },
    );
}
