/*
 * SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The place and the guests of one occurrence, in both directions.

use jmap_ical::{event_to_ical, ical_to_event, maps_recurrence_override};
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::{Value, json};

const OCCURRENCE: &str = "2026-10-20T10:00:00";

fn google_override() -> Value {
    let text = include_str!("fixtures/google_calendar_export.ics");
    let event = ical_to_event(text).unwrap();
    event.recurrence_overrides.unwrap()[OCCURRENCE].clone()
}

#[test]
fn an_occurrence_keeps_its_own_location() {
    let patch = google_override();
    assert_eq!(
        patch["locations"],
        json!({"l1": {"@type": "Location", "name": "Main Auditorium / Google Meet"}}),
        "{patch}"
    );
}

#[test]
fn an_occurrence_keeps_its_own_guests() {
    let patch = google_override();
    let guests = patch["participants"].as_object().expect("restated guests");
    let addresses: Vec<&str> = guests
        .values()
        .filter_map(|guest| guest["calendarAddress"].as_str())
        .collect();
    assert_eq!(addresses, ["mailto:jane.doe@example.com"], "{patch}");
}

fn series() -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.uid = Some("weekly@example.com".to_owned());
    event.title = Some("Weekly".to_owned());
    event.start = Some("2026-10-06T10:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.recurrence_rule = Some(RecurrenceRule::new("weekly"));
    event.locations = Some(
        [(
            "l1".to_owned(),
            json!({"@type": "Location", "name": "Room A"}),
        )]
        .into(),
    );
    event
}

fn with_override(patch: Value) -> CalendarEvent {
    let mut event = series();
    event.recurrence_overrides = Some([(OCCURRENCE.to_owned(), patch)].into());
    event
}

/// The `VEVENT` with a `RECURRENCE-ID`, unfolded.
fn instance(ical: &str) -> String {
    let unfolded = ical.replace("\r\n ", "");
    let at = unfolded.find("RECURRENCE-ID").expect("a detached instance");
    let start = unfolded[..at].rfind("BEGIN:VEVENT").unwrap();
    let end = start + unfolded[start..].find("END:VEVENT").unwrap();
    unfolded[start..end].to_owned()
}

#[test]
fn a_pointer_into_the_series_location_moves_one_occurrence() {
    let event = with_override(json!({"locations/l1/name": "Room B", "title": "Moved"}));
    let ical = event_to_ical(&event);
    let vevent = instance(&ical);
    assert!(vevent.contains("LOCATION;X-JMAP-KEY=l1:Room B"), "{ical}");
    assert!(!vevent.contains("Room A"), "{ical}");
}

#[test]
fn an_override_of_only_the_location_is_an_instance_of_its_own() {
    let event = with_override(json!({"locations/l1/name": "Room B"}));
    assert!(maps_recurrence_override(
        &event,
        OCCURRENCE,
        &event.recurrence_overrides.as_ref().unwrap()[OCCURRENCE]
    ));
    let ical = event_to_ical(&event);
    assert!(!ical.contains("RDATE"), "{ical}");
    assert!(instance(&ical).contains("Room B"), "{ical}");
}

#[test]
fn an_occurrence_with_its_own_guest_list_reads_back_as_written() {
    let guests = json!({"p1": {
        "@type": "Participant",
        "calendarAddress": "mailto:bob@example.com",
        "roles": {"attendee": true},
    }});
    let event = with_override(json!({"participants": guests}));
    let ical = event_to_ical(&event);
    assert!(
        instance(&ical).contains("ATTENDEE;ROLE=REQ-PARTICIPANT:mailto:bob@example.com"),
        "{ical}"
    );
    let back = ical_to_event(&ical).unwrap();
    assert_eq!(
        back.recurrence_overrides.unwrap()[OCCURRENCE],
        json!({"participants": guests}),
    );
}

#[test]
fn a_pointer_patch_reads_back_as_the_whole_location() {
    let event = with_override(json!({"locations/l1/name": "Room B"}));
    let back = ical_to_event(&event_to_ical(&event)).unwrap();
    assert_eq!(
        back.recurrence_overrides.unwrap()[OCCURRENCE],
        json!({"locations": {"l1": {"@type": "Location", "name": "Room B"}}}),
    );
}

#[test]
fn an_occurrence_without_the_series_location_has_none() {
    let event = with_override(json!({"locations": null}));
    let ical = event_to_ical(&event);
    assert!(!instance(&ical).contains("LOCATION"), "{ical}");
    let back = ical_to_event(&ical).unwrap();
    assert_eq!(
        back.recurrence_overrides.unwrap()[OCCURRENCE],
        json!({"locations": null}),
    );
}

#[test]
fn a_location_the_line_cannot_carry_whole_is_refused() {
    for patch in [
        json!({"locations": {"l1": {"@type": "Location", "name": "B", "description": "x"}}}),
        json!({"locations": {"l1": {"@type": "Location", "name": "B"}, "l2": {"@type": "Location", "name": "C"}}}),
        json!({"locations/l9/name": "Room B"}),
        json!({"locations": {"l1": {"@type": "Location", "name": "B"}}, "locations/l1/name": "C"}),
        json!({"participants": {"p1": {"@type": "Participant", "calendarAddress": "mailto:bob@example.com", "sendTo": {"imip": "mailto:bob@example.com"}}}}),
    ] {
        let event = with_override(patch.clone());
        assert!(
            !maps_recurrence_override(&event, OCCURRENCE, &patch),
            "{patch}"
        );
    }
}
