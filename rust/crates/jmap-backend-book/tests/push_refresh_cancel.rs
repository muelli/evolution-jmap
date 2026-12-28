// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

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

const WAIT: Duration = Duration::from_secs(20);
/// The request timeout of the client is 30 s. A stop must not wait for it.
const PROMPT: Duration = Duration::from_secs(15);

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

#[test]
fn going_offline_with_no_pending_push_refresh_succeeds_cleanly() {
    let fixture = Fixture::start();

    // No push refresh was ever scheduled, so `cancel_push_refresh` finds an empty slot.
    set_online(&fixture.backend, false);
    fixture.wait_until(
        PROMPT,
        "the address book did not disconnect when going offline",
        || !is_connected(&fixture.backend),
    );
    wait_for_the_queue(&fixture.backend);

    // Coming back online and reconnecting lets later push refreshes work normally.
    set_online(&fixture.backend, true);
    fixture.connect_again();
    let carol = fixture.add_contact("Carol Clark");
    push(&fixture.backend);
    fixture.wait_until(
        WAIT,
        "push refresh after offline without pending push did not fetch new contact",
        || {
            fixture
                .backend
                .try_cached_contact_vcard(carol.as_str())
                .is_some()
        },
    );
}

#[test]
fn multiple_pushes_while_one_is_already_queued_coalesce_into_a_single_refresh() {
    let fixture = Fixture::start();
    let changes_before = fixture
        .server
        .method_calls()
        .iter()
        .filter(|m| m.as_str() == "ContactCard/changes")
        .count();

    let hold = fixture.push_refresh_that_waits_for_the_server();
    // Second push queues one follow-up; third and fourth must coalesce while it waits.
    push(&fixture.backend);
    assert!(
        instance(&fixture.backend).push_refresh_is_queued(),
        "second push should mark a follow-up refresh as queued"
    );
    push(&fixture.backend);
    push(&fixture.backend);

    let dave = fixture.add_contact("Dave Davis");
    hold.release();
    wait_for_the_queue(&fixture.backend);

    assert!(
        fixture
            .backend
            .try_cached_contact_vcard(dave.as_str())
            .is_some(),
        "coalesced follow-up refresh did not fetch the contact added while first refresh ran"
    );
    let changes_after = fixture
        .server
        .method_calls()
        .iter()
        .filter(|m| m.as_str() == "ContactCard/changes")
        .count();
    assert_eq!(
        changes_after - changes_before,
        2,
        "three pushes while one refresh was in flight must coalesce into two refreshes total"
    );
}

#[test]
fn a_push_refresh_that_fails_on_server_error_does_not_wedge_later_pushes() {
    let fixture = Fixture::start();
    let account_id = fixture.server.account_id();

    // Temporarily remove the account so the push refresh fails without being cancelled.
    let saved_account = fixture
        .server
        .state()
        .lock()
        .unwrap()
        .accounts
        .remove(&account_id)
        .expect("seeded account exists");

    push(&fixture.backend);
    wait_for_the_queue(&fixture.backend);
    assert!(
        !instance(&fixture.backend).push_refresh_is_queued(),
        "failed push refresh must still clear refresh_queued"
    );

    // Restore the account and verify a subsequent push refresh succeeds normally.
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .accounts
        .insert(account_id, saved_account);

    let eve = fixture.add_contact("Eve Evans");
    push(&fixture.backend);
    fixture.wait_until(
        WAIT,
        "push refresh after a non-cancelled failure did not fetch the new contact",
        || {
            fixture
                .backend
                .try_cached_contact_vcard(eve.as_str())
                .is_some()
        },
    );
}
