// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A first sync that the user stops at each request, then the next syncs.
//!
//! Evolution cancels the first sign-in of a new account, so a first sync can
//! stop at each request. The cache must agree with the server after the next sync.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gio_sys::{GCancellable, g_cancellable_cancel, g_cancellable_new};
use gobject_sys::g_object_unref;
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

mod common;
use common::live::LiveCalBackend;

const WAIT: Duration = Duration::from_secs(10);

/// A `GCancellable` that a test can hand to the refresh thread.
struct Stop(*mut GCancellable);

// SAFETY: GCancellable is thread-safe; the test keeps its reference until the thread ends.
unsafe impl Send for Stop {}
unsafe impl Sync for Stop {}

impl Stop {
    fn new() -> Self {
        // SAFETY: the call takes no argument and gives one reference.
        Self(unsafe { g_cancellable_new() })
    }

    fn press(&self) {
        // SAFETY: `self.0` is a live GCancellable.
        unsafe { g_cancellable_cancel(self.0) };
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        // SAFETY: gives back the reference of `g_cancellable_new`.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// The calendar of the test and the events that the later steps change.
struct Seeded {
    server: MockServer,
    account_id: Id,
    calendar_id: Id,
    edited: Id,
    removed: Id,
}

impl Seeded {
    fn client(&self) -> Client {
        Client::connect(self.server.origin(), Credentials::none()).expect("a client")
    }

    fn create(&self, event: &CalendarEvent) -> Id {
        self.client()
            .event_create(&self.account_id, event)
            .expect("the server made the event")
            .id
            .expect("the server gave an id")
    }

    fn plain(&self, title: &str, day: u32) -> Id {
        let start = format!("2026-03-{day:02}T10:00:00");
        let mut event = CalendarEvent::simple(self.calendar_id.clone(), title, &start, "PT1H");
        event.uid = Some(format!(
            "urn:test:{}",
            title.to_lowercase().replace(' ', "-")
        ));
        self.create(&event)
    }

    /// Seven events, one of them a series with a changed occurrence.
    fn start() -> Self {
        let server = MockServer::builder().query_page_size(3).start();
        let account_id = server.account_id();
        let calendar_id = server.with_account_mut(account_id.clone(), |account| {
            account.seed_calendar("Personal", true)
        });
        let mut seeded = Self {
            server,
            account_id,
            calendar_id,
            edited: Id::from("none"),
            removed: Id::from("none"),
        };
        for (title, day) in [("One", 1), ("Two", 2), ("Three", 3), ("Four", 4)] {
            seeded.plain(title, day);
        }
        let series = seeded.plain("Series", 5);
        seeded
            .client()
            .event_update(
                &seeded.account_id,
                &series,
                json!({
                    "recurrenceRules": [{"@type": "RecurrenceRule", "frequency": "weekly", "count": 4}],
                    "recurrenceOverrides": {"2026-03-12T10:00:00": {"title": "Series, moved"}},
                }),
            )
            .expect("the series");
        seeded.edited = seeded.plain("Edited", 6);
        seeded.removed = seeded.plain("Removed", 7);
        seeded
    }

    /// One create, one edit and one destroy from another client.
    fn change(&mut self, round: usize) {
        self.plain(&format!("New {round}"), 10 + round as u32);
        self.client()
            .event_update(
                &self.account_id,
                &self.edited,
                json!({"title": format!("Edited in round {round}")}),
            )
            .expect("the edit");
        self.client()
            .event_destroy(&self.account_id, &self.removed)
            .expect("the destroy");
        self.removed = self.plain(&format!("Gone {round}"), 20 + round as u32);
    }

    /// What a new backend with an empty cache reads from the server now.
    fn on_the_server(&self) -> BTreeMap<String, String> {
        let control = LiveCalBackend::new(&self.server, &self.calendar_id);
        control.refresh();
        control.cached_components()
    }
}

/// Removes `DTSTAMP`, the time of the read, from each component.
fn without_stamp(components: BTreeMap<String, String>) -> BTreeMap<String, String> {
    components
        .into_iter()
        .map(|(id, ical)| {
            let lines: Vec<&str> = ical
                .split("\r\n")
                .filter(|line| !line.starts_with("DTSTAMP:"))
                .collect();
            (id, lines.join("\r\n"))
        })
        .collect()
}

/// The method calls of each request of one first sync with no stop, in order.
fn requests_of_a_first_sync() -> Vec<Vec<String>> {
    let seeded = Seeded::start();
    let before = seeded.server.method_calls().len();
    let requests_before = seeded.server.api_requests();
    let backend = LiveCalBackend::new(&seeded.server, &seeded.calendar_id);
    backend.refresh();
    let mut calls = seeded.server.method_calls().split_off(before);
    // The first request has the state, all ids, the ids of the first page and its objects.
    let first: Vec<String> = calls.drain(..4).collect();
    let requests: Vec<Vec<String>> = std::iter::once(first)
        .chain(calls.into_iter().map(|call| vec![call]))
        .collect();
    let sent = seeded.server.api_requests() - requests_before;
    assert_eq!(requests.len(), sent, "{requests:?}");
    requests
}

/// Stops the first sync while request `index` of `requests` is at `point`, then syncs two times.
fn stop_at(requests: &[Vec<String>], index: usize, point: HoldPoint) -> Result<(), String> {
    let method = &requests[index][0];
    let at = format!("request {index} ({method}, {point:?})");
    let mut seeded = Seeded::start();
    let backend = Arc::new(LiveCalBackend::new(&seeded.server, &seeded.calendar_id));
    let earlier = requests[..index]
        .iter()
        .filter(|calls| calls.contains(method))
        .count();
    let passed: Vec<_> = (0..earlier)
        .map(|_| seeded.server.hold_next_method(method.clone()))
        .collect();
    let hold = seeded.server.hold_next_method_at(method.clone(), point);

    let stop = Arc::new(Stop::new());
    let (done_tx, done_rx) = mpsc::channel();
    let worker = {
        let (backend, stop) = (Arc::clone(&backend), Arc::clone(&stop));
        thread::spawn(move || {
            let _ = done_tx.send(backend.refresh_with(stop.0));
        })
    };
    for pass in passed {
        pass.wait_until_held(WAIT);
        pass.release();
    }
    hold.wait_until_held(WAIT);
    stop.press();
    let stopped = done_rx.recv_timeout(WAIT);
    hold.release();
    worker.join().expect("the refresh thread");
    if stopped.is_err() {
        return Err(format!("{at}: the stopped sync did not end in {WAIT:?}"));
    }

    for round in 1..=2 {
        seeded.change(round);
        backend
            .refresh_with(std::ptr::null_mut())
            .map_err(|error| format!("{at}: sync {round} after the stop failed: {error}"))?;
        let (cached, server) = (
            without_stamp(backend.cached_components()),
            without_stamp(seeded.on_the_server()),
        );
        if cached != server {
            let differ: Vec<&String> = cached
                .keys()
                .chain(server.keys())
                .filter(|uid| cached.get(*uid) != server.get(*uid))
                .collect();
            return Err(format!(
                "{at}: after sync {round} the cache differs from the server for {differ:?}\n\
                 cache: {cached:#?}\nserver: {server:#?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn a_first_sync_stopped_at_each_request_leaves_a_cache_the_next_sync_repairs() {
    let requests = requests_of_a_first_sync();
    assert!(
        requests.len() >= 5,
        "the first sync has fewer requests than the test expects: {requests:?}"
    );
    let mut defects = Vec::new();
    for index in 0..requests.len() {
        for point in [HoldPoint::BeforeDispatch, HoldPoint::BeforeResponse] {
            if let Err(defect) = stop_at(&requests, index, point) {
                defects.push(defect);
            }
        }
    }
    assert!(
        defects.is_empty(),
        "{} of {} stops left a defect (requests: {requests:?}):\n{}",
        defects.len(),
        requests.len() * 2,
        defects.join("\n")
    );
}
