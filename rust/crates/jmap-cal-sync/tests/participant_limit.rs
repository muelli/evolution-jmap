// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A create or an edit whose `participants` map holds more entries than the
//! server's `maxParticipantsPerEvent` capability must fail with a clear error
//! that names the count and the limit, not the server's raw `invalidProperties`
//! (draft-ietf-jmap-calendars section 5.9).

mod common;

use common::Fixture;
use jmap_cal_sync::SyncError;
use jmap_ical::event_to_ical;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, Value, json};

/// A `participants` map with `n` distinct guests.
fn participants(n: usize) -> Value {
    let mut map = Map::new();
    for i in 0..n {
        map.insert(
            format!("p{i}"),
            json!({
                "@type": "Participant",
                "name": format!("Guest {i}"),
                "calendarAddress": format!("mailto:guest{i}@example.com"),
                "roles": {"attendee": true},
            }),
        );
    }
    Value::Object(map)
}

#[test]
fn a_create_over_the_participant_limit_fails_with_a_clear_error() {
    let fixture = Fixture::start();
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .calendar_max_participants_per_event = Some(2);
    let sync = fixture.sync();

    let event: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "title": "Big meeting",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "participants": participants(3),
    }))
    .expect("a CalendarEvent");
    let ical = event_to_ical(&event);

    let err = sync
        .save_component(&ical, None)
        .expect_err("a create over the limit must fail");
    assert!(
        matches!(
            err,
            SyncError::TooManyParticipants {
                count: 3,
                limit: Some(2)
            }
        ),
        "expected TooManyParticipants, got: {err:?}"
    );

    let (_, listed) = sync.list_existing().unwrap();
    assert!(listed.is_empty(), "the oversized event must not be filed");
}

#[test]
fn an_edit_over_the_participant_limit_fails_without_changing_the_event() {
    let fixture = Fixture::start();
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .calendar_max_participants_per_event = Some(2);
    let id = fixture.seed(&fixture.ours, "Before edit", "2026-01-15T13:00:00");
    let sync = fixture.sync();

    let mut event: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "title": "Before edit",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "participants": participants(3),
    }))
    .expect("a CalendarEvent");
    event.id = Some(id.clone());
    event.uid = Some(id.to_string());
    let ical = event_to_ical(&event);

    let err = sync
        .save_component(&ical, Some(id.as_str()))
        .expect_err("an edit over the limit must fail");
    assert!(
        matches!(
            err,
            SyncError::TooManyParticipants {
                count: 3,
                limit: Some(2)
            }
        ),
        "expected TooManyParticipants, got: {err:?}"
    );
    assert_eq!(fixture.event(&id).title.as_deref(), Some("Before edit"));
}

#[test]
fn a_create_at_or_under_the_participant_limit_succeeds() {
    let fixture = Fixture::start();
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .calendar_max_participants_per_event = Some(2);
    let sync = fixture.sync();

    let event: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "title": "Small meeting",
        "start": "2026-01-15T13:00:00",
        "duration": "PT1H",
        "participants": participants(2),
    }))
    .expect("a CalendarEvent");
    let ical = event_to_ical(&event);

    sync.save_component(&ical, None)
        .expect("a create at the limit must succeed");
}
