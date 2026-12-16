/*
 * SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

//! The place and the guests of one occurrence, in both directions.

use std::collections::BTreeMap;

use jmap_ical::{
    event_to_ical, ical_to_event, maps_recurrence_override, sends_recurrence_override,
};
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

/// All `VEVENT` blocks with a `RECURRENCE-ID`, unfolded, in document order.
fn detached_instances(ical: &str) -> Vec<String> {
    let unfolded = ical.replace("\r\n ", "");
    let mut out = Vec::new();
    let mut rest = unfolded.as_str();
    while let Some(start) = rest.find("BEGIN:VEVENT") {
        let after = &rest[start..];
        let end = after.find("END:VEVENT").expect("closing END:VEVENT");
        let block = &after[..end + "END:VEVENT".len()];
        if block.contains("RECURRENCE-ID") {
            out.push(block.to_owned());
        }
        rest = &after[end + "END:VEVENT".len()..];
    }
    out
}

#[test]
fn server_keyed_participant_rsvp_override_draws_detached_vevent() {
    let mut event = series();
    event.participants = Some(BTreeMap::from([
        (
            "org-uuid".to_owned(),
            json!({
                "@type": "Participant",
                "name": "Organizer",
                "email": "org@example.com",
                "calendarAddress": "mailto:org@example.com",
                "sendTo": {"imip": "mailto:org@example.com"},
                "roles": {"owner": true},
            }),
        ),
        (
            "alice-uuid".to_owned(),
            json!({
                "@type": "Participant",
                "name": "Alice",
                "email": "alice@example.com",
                "calendarAddress": "mailto:alice@example.com",
                "sendTo": {"imip": "mailto:alice@example.com"},
                "roles": {"attendee": true},
                "participationStatus": "needs-action",
            }),
        ),
    ]));
    let patch = json!({"participants/alice-uuid/participationStatus": "declined"});
    event.recurrence_overrides = Some(BTreeMap::from([(OCCURRENCE.to_owned(), patch.clone())]));

    // Whole-map save guards stay false so whole-map replacement cannot strip server keys or sendTo.
    assert!(!maps_recurrence_override(&event, OCCURRENCE, &patch));
    assert!(!sends_recurrence_override(&event, OCCURRENCE, &patch));

    let ical = event_to_ical(&event);
    assert!(
        !ical.contains("RDATE"),
        "participant RSVP override must draw a detached VEVENT, not RDATE:\n{ical}"
    );
    let vevent = instance(&ical);
    assert!(
        vevent.contains("RECURRENCE-ID;TZID=Europe/Berlin:20261020T100000"),
        "{vevent}"
    );
    assert!(
        vevent.contains("ORGANIZER;CN=Organizer:mailto:org@example.com"),
        "{vevent}"
    );
    assert!(
        vevent.contains(
            "ATTENDEE;CN=Alice;ROLE=REQ-PARTICIPANT;PARTSTAT=DECLINED:mailto:alice@example.com"
        ),
        "{vevent}"
    );

    // Reading back and re-exporting must reach a fixed point.
    let parsed = ical_to_event(&ical).expect("parse detached RSVP");
    let reexported = event_to_ical(&parsed);
    let reparsed = ical_to_event(&reexported).expect("reparse detached RSVP");
    assert_eq!(parsed, reparsed);
}

#[test]
fn rich_location_and_pointer_override_draws_detached_vevent() {
    const SECOND: &str = "2026-10-27T10:00:00";
    let mut event = series();
    event.locations = Some(BTreeMap::from([(
        "room-a".to_owned(),
        json!({
            "@type": "Location",
            "name": "Room A",
            "description": "1st floor",
            "coordinates": "geo:52.52,13.40",
        }),
    )]));
    let patch_pointer = json!({"locations/room-a/name": "Room B"});
    let patch_multi = json!({
        "locations": {
            "room-c": {
                "@type": "Location",
                "name": "Room C",
                "description": "3rd floor",
                "coordinates": "geo:48.85,2.35",
            },
            "room-d": {
                "@type": "Location",
                "name": "Room D",
            },
        },
        "mainLocationId": "room-c",
    });
    event.recurrence_overrides = Some(BTreeMap::from([
        (OCCURRENCE.to_owned(), patch_pointer.clone()),
        (SECOND.to_owned(), patch_multi.clone()),
    ]));

    assert!(!maps_recurrence_override(
        &event,
        OCCURRENCE,
        &patch_pointer
    ));
    assert!(!sends_recurrence_override(
        &event,
        OCCURRENCE,
        &patch_pointer
    ));
    assert!(!maps_recurrence_override(&event, SECOND, &patch_multi));
    assert!(!sends_recurrence_override(&event, SECOND, &patch_multi));

    let ical = event_to_ical(&event);
    assert!(
        !ical.contains("RDATE"),
        "rich location overrides must draw detached VEVENTs, not RDATE:\n{ical}"
    );
    let instances = detached_instances(&ical);
    assert_eq!(instances.len(), 2, "{ical}");
    assert!(
        instances[0].contains("LOCATION;X-JMAP-KEY=room-a:Room B"),
        "{}",
        instances[0]
    );
    assert!(
        instances[0].contains("GEO;X-JMAP-KEY=room-a:52.52;13.40"),
        "{}",
        instances[0]
    );
    assert!(
        instances[1].contains("LOCATION;X-JMAP-KEY=room-c:Room C"),
        "{}",
        instances[1]
    );
    assert!(
        instances[1].contains("GEO;X-JMAP-KEY=room-c:48.85;2.35"),
        "{}",
        instances[1]
    );
}

#[test]
fn main_location_id_override_draws_selected_location_on_detached_vevent() {
    let mut event = series();
    event.locations = Some(BTreeMap::from([
        (
            "l1".to_owned(),
            json!({
                "@type": "Location",
                "name": "Room A",
                "coordinates": "geo:52.52,13.40",
            }),
        ),
        (
            "l2".to_owned(),
            json!({
                "@type": "Location",
                "name": "Room B",
                "coordinates": "geo:48.85,2.35",
            }),
        ),
    ]));
    event.main_location_id = Some("l1".into());
    event.recurrence_overrides = Some(BTreeMap::from([(
        OCCURRENCE.to_owned(),
        json!({"mainLocationId": "l2"}),
    )]));

    let ical = event_to_ical(&event);
    assert!(!ical.contains("RDATE"), "{ical}");
    let vevent = instance(&ical);
    assert!(vevent.contains("LOCATION;X-JMAP-KEY=l2:Room B"), "{vevent}");
    assert!(vevent.contains("GEO;X-JMAP-KEY=l2:48.85;2.35"), "{vevent}");
}

#[test]
fn rich_participant_and_location_override_with_title_draws_overridden_lines() {
    let mut event = series();
    event.locations = Some(BTreeMap::from([(
        "room-a".to_owned(),
        json!({
            "@type": "Location",
            "name": "Room A",
            "description": "1st floor",
        }),
    )]));
    event.participants = Some(BTreeMap::from([(
        "alice".to_owned(),
        json!({
            "@type": "Participant",
            "calendarAddress": "mailto:alice@example.com",
            "sendTo": {"imip": "mailto:alice@example.com"},
            "roles": {"attendee": true},
            "participationStatus": "needs-action",
        }),
    )]));
    event.recurrence_overrides = Some(BTreeMap::from([(
        OCCURRENCE.to_owned(),
        json!({
            "title": "Special",
            "locations/room-a/name": "Room B",
            "participants/alice/participationStatus": "accepted",
        }),
    )]));

    let ical = event_to_ical(&event);
    let vevent = instance(&ical);
    assert!(vevent.contains("SUMMARY:Special"), "{vevent}");
    assert!(
        vevent.contains("LOCATION;X-JMAP-KEY=room-a:Room B"),
        "{vevent}"
    );
    assert!(!vevent.contains("Room A"), "{vevent}");
    assert!(
        vevent.contains("ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:alice@example.com"),
        "{vevent}"
    );
}

#[test]
fn non_visual_rich_map_override_stays_rdate() {
    const SECOND: &str = "2026-10-27T10:00:00";
    let mut event = series();
    event.locations = Some(BTreeMap::from([(
        "room-a".to_owned(),
        json!({
            "@type": "Location",
            "name": "Room A",
            "description": "1st floor",
        }),
    )]));
    event.participants = Some(BTreeMap::from([(
        "alice".to_owned(),
        json!({
            "@type": "Participant",
            "calendarAddress": "mailto:alice@example.com",
            "sendTo": {"imip": "mailto:alice@example.com"},
            "roles": {"attendee": true},
            "scheduleSequence": 1,
        }),
    )]));
    event.recurrence_overrides = Some(BTreeMap::from([
        (
            OCCURRENCE.to_owned(),
            json!({"participants/alice/scheduleSequence": 2}),
        ),
        (
            SECOND.to_owned(),
            json!({"locations/room-a/description": "2nd floor"}),
        ),
    ]));

    let ical = event_to_ical(&event);
    assert!(
        detached_instances(&ical).is_empty(),
        "metadata-only map overrides must not emit identical detached VEVENTs:\n{ical}"
    );
    assert!(
        ical.contains("RDATE;TZID=Europe/Berlin:20261020T100000,20261027T100000"),
        "{ical}"
    );
}

#[test]
fn empty_map_override_clears_inherited_location_and_participants() {
    let mut event = series();
    event.locations = Some(BTreeMap::from([(
        "room-a".to_owned(),
        json!({
            "@type": "Location",
            "name": "Room A",
            "description": "1st floor",
        }),
    )]));
    event.participants = Some(BTreeMap::from([(
        "alice".to_owned(),
        json!({
            "@type": "Participant",
            "calendarAddress": "mailto:alice@example.com",
            "sendTo": {"imip": "mailto:alice@example.com"},
            "roles": {"attendee": true},
        }),
    )]));
    event.recurrence_overrides = Some(BTreeMap::from([(
        OCCURRENCE.to_owned(),
        json!({"locations": {}, "participants": {}}),
    )]));

    let ical = event_to_ical(&event);
    assert!(!ical.contains("RDATE"), "{ical}");
    let vevent = instance(&ical);
    assert!(!vevent.contains("LOCATION"), "{vevent}");
    assert!(!vevent.contains("ATTENDEE"), "{vevent}");
    assert!(!vevent.contains("ORGANIZER"), "{vevent}");
}
