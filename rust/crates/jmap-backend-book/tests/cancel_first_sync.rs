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
use jmap_proto::contacts::{ContactCard, Media};
use jmap_vcard::GROUP_KIND;
use serde_json::json;

mod common;
use common::live::LiveBookBackend;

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

/// The book of the test and the cards that the later steps change.
struct Seeded {
    server: MockServer,
    account_id: Id,
    book_id: Id,
    edited: Id,
    removed: Id,
}

impl Seeded {
    fn client(&self) -> Client {
        Client::connect(self.server.origin(), Credentials::none()).expect("a client")
    }

    fn create(&self, card: &ContactCard) -> Id {
        self.client()
            .contact_create(&self.account_id, card)
            .expect("the server made the card")
            .id
            .expect("the server gave an id")
    }

    fn plain(&self, name: &str, uid: &str) -> Id {
        let mut card = ContactCard::simple(
            self.book_id.clone(),
            name,
            &format!("{}@example.test", name.to_lowercase().replace(' ', ".")),
        );
        card.uid = Some(uid.to_owned());
        self.create(&card)
    }

    /// A group with two members first, then cards with and without a photo blob.
    fn start() -> Self {
        let server = MockServer::builder().query_page_size(3).start();
        let account_id = server.account_id();
        let book_id = server.with_account_mut(account_id.clone(), |account| {
            account.seed_address_book("Personal", true)
        });
        let mut seeded = Self {
            server,
            account_id,
            book_id,
            edited: Id::from("none"),
            removed: Id::from("none"),
        };
        let mut group = ContactCard::simple(seeded.book_id.clone(), "Team", "team@example.test")
            .with_kind(GROUP_KIND);
        group.uid = Some("urn:test:team".to_owned());
        let group = seeded.create(&group);
        seeded.plain("Ada Adams", "urn:test:ada");
        seeded.plain("Bob Brown", "urn:test:bob");
        seeded
            .client()
            .contact_update(
                &seeded.account_id,
                &group,
                json!({"members": {"urn:test:ada": true, "urn:test:bob": true}}),
            )
            .expect("the members");
        for name in ["Cy Photo", "Di Photo"] {
            let blob = seeded
                .client()
                .upload_blob(&seeded.account_id, "image/png", name.as_bytes())
                .expect("the upload");
            let mut card = ContactCard::simple(seeded.book_id.clone(), name, "p@example.test");
            card.media = Some(BTreeMap::from([(
                "m".to_owned(),
                Media::from_blob_id(blob.blob_id)
                    .with_kind("photo")
                    .with_media_type("image/png"),
            )]));
            seeded.create(&card);
        }
        seeded.edited = seeded.plain("Ed Edited", "urn:test:ed");
        seeded.removed = seeded.plain("Fay Removed", "urn:test:fay");
        seeded
    }

    /// One create, one edit and one destroy from another client.
    fn change(&mut self, round: usize) {
        self.plain(&format!("New {round}"), &format!("urn:test:new{round}"));
        self.client()
            .contact_update(
                &self.account_id,
                &self.edited,
                json!({"notes": {"n1": {"note": format!("round {round}")}}}),
            )
            .expect("the edit");
        self.client()
            .contact_destroy(&self.account_id, &self.removed)
            .expect("the destroy");
        self.removed = self.plain(&format!("Gone {round}"), &format!("urn:test:gone{round}"));
    }

    /// What a new backend with an empty cache reads from the server now.
    fn on_the_server(&self) -> BTreeMap<String, String> {
        let control = LiveBookBackend::new(&self.server, &self.book_id);
        control.refresh();
        control.cached_contacts()
    }
}

/// The method calls of each request of one first sync with no stop, in order.
fn requests_of_a_first_sync() -> Vec<Vec<String>> {
    let seeded = Seeded::start();
    let before = seeded.server.method_calls().len();
    let requests_before = seeded.server.api_requests();
    let backend = LiveBookBackend::new(&seeded.server, &seeded.book_id);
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
    let backend = Arc::new(LiveBookBackend::new(&seeded.server, &seeded.book_id));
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
        let (cached, server) = (backend.cached_contacts(), seeded.on_the_server());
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
        requests.len() >= 6,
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
