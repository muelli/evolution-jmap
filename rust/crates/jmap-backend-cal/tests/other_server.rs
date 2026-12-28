// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user changes the server of an account, and EDS keeps the cache of the calendar.

mod common;

use common::{Fixture, live::LiveCalBackend};
use jmap_backend_cal::backend::JmapCalBackend;

fn assert_only(backend: &LiveCalBackend, title: &str) {
    let components = backend.cached_components();
    assert_eq!(components.len(), 1, "{components:#?}");
    assert!(
        components.values().all(|ical| ical.contains(title)),
        "{components:#?}"
    );
}

#[test]
fn the_events_of_the_old_server_go_after_a_change_of_the_server() {
    // The ids and the state are equal for each server.
    let old = Fixture::start();
    old.seed_default("Alice visits", "2026-01-15T09:00:00");
    let new = Fixture::start();
    new.seed_default("Zoe visits", "2026-01-16T09:00:00");
    assert_eq!(old.ours, new.ours, "the servers must give equal ids");
    let backend = LiveCalBackend::new(&old.server, &old.ours);
    backend.refresh();
    assert_only(&backend, "Alice visits");

    // SAFETY: a live instance of `JmapCalBackend`.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(new.sync()) };
    backend.refresh();
    assert_only(&backend, "Zoe visits");

    // The next refresh asks only for the changes again.
    new.seed_default("Yann visits", "2026-01-17T09:00:00");
    backend.refresh();
    assert_eq!(backend.cached_components().len(), 2);
}
