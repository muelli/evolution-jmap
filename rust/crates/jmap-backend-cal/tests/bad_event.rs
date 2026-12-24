// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An event that does not parse on the server, through a real meta backend and cache.

use std::collections::BTreeMap;

use eds_sys::e_cal_meta_backend_set_sync_tag;
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_cal_sync::CalSync;
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

mod common;
use common::live::LiveCalBackend;
use common::spoil::{Spoil, spoiled_client};

/// A synced calendar with a single event and a weekly series with one moved
/// instance, now on a connection whose answers `Spoil` changes.
fn cached_events() -> (MockServer, LiveCalBackend, Id, Id, Spoil) {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (calendar, single, series) = server.with_account_mut(account_id.clone(), |account| {
        let calendar = account.seed_calendar("Personal", true);
        let mut seed = |event: serde_json::Value| {
            let id = account.calendar_events.alloc_id();
            let mut event: CalendarEvent = serde_json::from_value(event).expect("an event");
            event.id = Some(id.clone());
            event.calendar_ids = Some(BTreeMap::from([(calendar.clone(), true)]));
            account.calendar_events.seed_with_id(id.clone(), event);
            id
        };
        let single = seed(json!({
            "@type": "Event", "uid": "single-1", "title": "Standup",
            "start": "2026-01-15T09:00:00", "timeZone": "Etc/UTC", "duration": "PT1H"
        }));
        let series = seed(json!({
            "@type": "Event", "uid": "series-1", "title": "Board review",
            "start": "2026-01-16T10:00:00", "timeZone": "Etc/UTC", "duration": "PT1H",
            "recurrenceRules": [{"@type": "RecurrenceRule", "frequency": "weekly", "count": 4}],
            "recurrenceOverrides": {"2026-01-23T10:00:00": {"start": "2026-01-23T14:00:00"}}
        }));
        (calendar, single, series)
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    let spoil = Spoil::default();
    let sync = CalSync::new(
        spoiled_client(server.origin(), &spoil),
        account_id,
        calendar,
    );
    // SAFETY: the backend is a live instance of this type.
    unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
    (server, backend, single, series, spoil)
}

/// Makes the next refresh list the whole calendar: the mock cannot calculate changes from this state.
fn force_full_listing(backend: &LiveCalBackend) {
    // SAFETY: a live backend and a NUL-terminated tag.
    unsafe { e_cal_meta_backend_set_sync_tag(backend.raw, c"not-a-state".as_ptr()) };
}

/// The cached components without their `DTSTAMP`. A refresh writes the event that parses
/// again, and its `DTSTAMP` is the time of the refresh.
fn cached_without_stamp(backend: &LiveCalBackend) -> BTreeMap<String, String> {
    backend
        .cached_components()
        .into_iter()
        .map(|(key, ics)| {
            let lines = ics
                .split("\r\n")
                .filter(|line| !line.starts_with("DTSTAMP:"));
            (key, lines.collect::<Vec<_>>().join("\r\n"))
        })
        .collect()
}

#[test]
fn a_full_listing_keeps_the_cached_series_of_an_event_that_does_not_parse() {
    let (_server, backend, single, series, spoil) = cached_events();
    let before = cached_without_stamp(&backend);
    assert_eq!(before.len(), 3, "{:?}", before.keys());
    spoil.set(series.as_str(), "sequence", json!(-1));
    force_full_listing(&backend);

    backend.refresh();

    assert_eq!(cached_without_stamp(&backend), before);
    assert!(before.keys().any(|key| key.starts_with(single.as_str())));
}

#[test]
fn a_full_listing_keeps_the_cached_copy_of_a_single_event_that_does_not_parse() {
    let (_server, backend, single, _, spoil) = cached_events();
    let before = cached_without_stamp(&backend);
    spoil.set(single.as_str(), "showWithoutTime", json!("yes"));
    force_full_listing(&backend);

    backend.refresh();

    assert_eq!(cached_without_stamp(&backend), before);
}

#[test]
fn a_kept_event_takes_the_server_copy_when_it_parses_again() {
    let (server, backend, single, _, spoil) = cached_events();
    spoil.set(single.as_str(), "sequence", json!(-1));
    force_full_listing(&backend);
    backend.refresh();
    server.with_account_mut(server.account_id(), |account| {
        let event = account.calendar_events.get_mut(&single).expect("the event");
        event.title = Some("Standup, moved".to_owned());
    });
    spoil.clear();

    force_full_listing(&backend);
    backend.refresh();

    let cached = backend.cached_component_ical(single.as_str());
    assert!(cached.contains("SUMMARY:Standup\\, moved"), "{cached}");
}
