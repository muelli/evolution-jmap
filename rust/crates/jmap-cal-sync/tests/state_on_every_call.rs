// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A server whose `CalendarEvent` state moves on every request. A sync and a
//! save each end after a fixed number of requests, and a save writes nothing.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict};
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mock::ServerState;
use jmap_proto::Id;

/// The most writes the transport sends. A retry without a bound fails here and does not hang the test.
const MAX_SETS: usize = 10;

/// Changes an event of the other calendar before each API request, so each
/// request sees a new state. Counts the API requests and the `CalendarEvent/set` calls.
struct MovingState {
    inner: UreqTransport,
    server: Arc<Mutex<ServerState>>,
    account_id: Id,
    other_event: Id,
    requests: AtomicUsize,
    sets: AtomicUsize,
}

impl MovingState {
    fn bump(&self, count: usize) {
        let mut state = self.server.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        account.calendar_events.transaction(|txn| {
            let mut event = txn.get(&self.other_event).expect("the other event").clone();
            event.description = Some(format!("bump {count}"));
            txn.update(&self.other_event, event);
        });
    }
}

impl Transport for MovingState {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = request
            .body
            .map(|body| String::from_utf8_lossy(body).into_owned())
            .unwrap_or_default();
        if body.contains("methodCalls") {
            let count = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
            if body.contains("CalendarEvent/set")
                && self.sets.fetch_add(1, Ordering::SeqCst) >= MAX_SETS
            {
                return Err(TransportError::Failed("too many writes".into()));
            }
            self.bump(count);
        }
        self.inner.execute(request)
    }
}

/// A fixture with one event in each calendar, and a client on a [`MovingState`] transport.
fn moving(fixture: &Fixture) -> (Id, Arc<MovingState>, Client) {
    let ours = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let other_event = fixture.seed(&fixture.theirs, "Shared review", "2026-01-16T10:00:00");
    let transport = Arc::new(MovingState {
        inner: UreqTransport::default(),
        server: fixture.server.state(),
        account_id: fixture.account_id.clone(),
        other_event,
        requests: AtomicUsize::new(0),
        sets: AtomicUsize::new(0),
    });
    let client = Client::builder()
        .transport(SharedTransport(Arc::clone(&transport)))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    (ours, transport, client)
}

struct SharedTransport(Arc<MovingState>);

impl Transport for SharedTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        self.0.execute(request)
    }
}

#[test]
fn each_sync_from_the_last_state_ends_after_a_fixed_number_of_requests() {
    let fixture = Fixture::start();
    let (_, transport, client) = moving(&fixture);
    let sync = fixture.sync_with(client);
    let (mut since, _) = sync.list_existing().unwrap();

    for round in 0..20 {
        let before = transport.requests.load(Ordering::SeqCst);
        let changes = sync.get_changes(&since).unwrap();
        let used = transport.requests.load(Ordering::SeqCst) - before;
        assert!(used <= 2, "round {round} used {used} requests");
        assert_ne!(changes.new_state, since, "round {round} did not advance");
        assert!(
            changes.changed.is_empty(),
            "round {round} reported an event of the other calendar: {:?}",
            changes.changed
        );
        since = changes.new_state;
    }
}

#[test]
fn a_save_against_a_state_that_always_moves_sends_five_writes_and_fails() {
    let fixture = Fixture::start();
    let (ours, transport, client) = moving(&fixture);
    let sync = fixture.sync_with(client);
    let loaded = sync.load_component(ours.as_str()).unwrap().icalendar;
    let edited = loaded.replacen("END:VEVENT", "DESCRIPTION:local\r\nEND:VEVENT", 1);

    let before = transport.requests.load(Ordering::SeqCst);
    let result = sync.save_component_since(
        Some(Base {
            icalendar: &loaded,
            on_conflict: OnConflict::KeepLocal,
        }),
        &edited,
        Some(ours.as_str()),
        Itip::Send,
    );
    let used = transport.requests.load(Ordering::SeqCst) - before;

    assert!(result.is_err(), "{result:?}");
    assert_eq!(transport.sets.load(Ordering::SeqCst), 5, "the writes sent");
    assert!(used <= 10, "the save used {used} requests");
    assert_eq!(fixture.event(&ours).description, None);
}
