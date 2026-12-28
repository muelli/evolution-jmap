// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The EDS cache keeps the copy of an event while the server gives bad answers
//! about it, and gets the new version after the server recovers.

mod common;
#[path = "../../jmap-cal-sync/tests/common/spoil.rs"]
mod spoil;

use common::{Fixture, live::LiveCalBackend};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_cal_sync::CalSync;
use serde_json::{Value, json};
use spoil::{Spoil, spoiled_client};

/// The lines of `icalendar`. EDS can write a new `DTSTAMP` for the same event.
fn content(icalendar: &str) -> Vec<String> {
    icalendar
        .lines()
        .filter(|line| !line.starts_with("DTSTAMP:"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_cached_event_survives_bad_answers_of_different_kinds() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Ada", "2026-01-15T09:00:00");
    let backend = LiveCalBackend::new(&fixture.server, &fixture.ours);
    backend.refresh();
    let before = backend.cached_component_ical(id.as_str());
    let rename = |title: &str| {
        fixture
            .client()
            .event_update(&fixture.account_id, &id, json!({"title": title}))
            .unwrap();
    };
    let spoil = Spoil::default();
    let sync = CalSync::new(
        spoiled_client(fixture.server.origin(), &spoil),
        fixture.account_id.clone(),
        fixture.ours.clone(),
    );

    // A full listing, because the server does not know the state.
    spoil.set(id.as_str(), "sequence", json!(-1));
    rename("Ada New");
    // SAFETY: `backend` owns the live instance, and the tag is a C string.
    unsafe {
        (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync);
        eds_sys::e_cal_meta_backend_set_sync_tag(backend.raw, c"expired".as_ptr());
    }
    backend.refresh();
    let asked = spoil.take_asked();
    assert!(
        asked.iter().any(|ids| ids.contains(&id.to_string())),
        "{asked:?}"
    );
    assert_eq!(
        content(&backend.cached_component_ical(id.as_str())),
        content(&before)
    );
    spoil.clear();
    backend.refresh();
    assert!(
        backend
            .cached_component_ical(id.as_str())
            .contains("Ada New")
    );

    // Deltas. The second and third bad answers come to the retry.
    rename("Ada Back");
    for (property, value) in [
        ("sequence", json!(-1)),
        ("calendarIds", Value::Null),
        ("id", Value::Null),
    ] {
        spoil.set(id.as_str(), property, value);
        backend.refresh();
        assert!(
            backend
                .try_cached_component_ical(id.as_str())
                .is_some_and(|icalendar| icalendar.contains("Ada New")),
            "after a bad {property}: {:?}",
            backend.cached_components()
        );
    }
    spoil.clear();
    backend.refresh();
    assert!(
        backend
            .cached_component_ical(id.as_str())
            .contains("Ada Back")
    );
}
