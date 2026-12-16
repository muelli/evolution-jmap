// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Event relationships: RFC 5545 Section 3.8.4.5 `RELATED-TO` and JSCalendar
//! `relatedTo` (RFC 8984 Sections 1.4.10 and 4.1.3;
//! draft-ietf-calext-jscalendar-icalendar Section 2.3.32), in both directions.

use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn with_lines(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:u1\r\nDTSTART:20260115T120000Z\r\n{lines}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn unfolded_lines(ics: &str) -> Vec<String> {
    let unfolded = ics.replace("\r\n ", "").replace("\r\n\t", "");
    unfolded.lines().map(str::to_owned).collect()
}

fn lines_starting_with(ics: &str, prefix: &str) -> Vec<String> {
    unfolded_lines(ics)
        .into_iter()
        .filter(|line| line.starts_with(prefix))
        .collect()
}

fn related(related_to: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Project Milestone".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.extra.insert("relatedTo".to_owned(), related_to);
    event
}

#[test]
fn related_to_with_reltype_is_read_into_jscalendar_relation() {
    let event = ical_to_event(&with_lines(
        "RELATED-TO;RELTYPE=PARENT:parent-uid-1\r\n\
         RELATED-TO;RELTYPE=Child:child-uid-2\r\n\
         RELATED-TO;RELTYPE=SIBLING:sibling-uid-3\r\n\
         RELATED-TO;RELTYPE=FIRST:first-uid-4\r\n\
         RELATED-TO;RELTYPE=NEXT:next-uid-5\r\n",
    ))
    .unwrap();

    assert_eq!(
        event.extra.get("relatedTo"),
        Some(&json!({
            "parent-uid-1": {"@type": "Relation", "relation": {"parent": true}},
            "child-uid-2": {"@type": "Relation", "relation": {"child": true}},
            "sibling-uid-3": {"@type": "Relation", "relation": {"sibling": true}},
            "first-uid-4": {"@type": "Relation", "relation": {"first": true}},
            "next-uid-5": {"@type": "Relation", "relation": {"next": true}},
        }))
    );
}

#[test]
fn related_to_without_reltype_omits_relation_map() {
    let event = ical_to_event(&with_lines(
        "RELATED-TO:4120A9B1-1133-4AC0-9185-C4C8396048ED\r\n",
    ))
    .unwrap();

    assert_eq!(
        event.extra.get("relatedTo"),
        Some(&json!({
            "4120A9B1-1133-4AC0-9185-C4C8396048ED": {
                "@type": "Relation",
            }
        }))
    );
}

#[test]
fn multiple_related_to_lines_for_same_uid_merge_relations() {
    let event = ical_to_event(&with_lines(
        "RELATED-TO;RELTYPE=CHILD:uid-shared\r\n\
         RELATED-TO;RELTYPE=NEXT:uid-shared\r\n\
         RELATED-TO;RELTYPE=FIRST;RELTYPE=PARENT:uid-multi\r\n",
    ))
    .unwrap();

    assert_eq!(
        event.extra.get("relatedTo"),
        Some(&json!({
            "uid-shared": {
                "@type": "Relation",
                "relation": {"child": true, "next": true},
            },
            "uid-multi": {
                "@type": "Relation",
                "relation": {"first": true, "parent": true},
            },
        }))
    );
}

#[test]
fn related_to_supports_iana_and_x_name_reltypes_and_ignores_other_params() {
    let event = ical_to_event(&with_lines(
        "RELATED-TO;RELTYPE=DEPENDS-ON;GAP=PT1H;X-CUSTOM=foo:dep-uid\r\n\
         RELATED-TO;RELTYPE=X-VENDOR-LINK:x-uid\r\n",
    ))
    .unwrap();

    assert_eq!(
        event.extra.get("relatedTo"),
        Some(&json!({
            "dep-uid": {
                "@type": "Relation",
                "relation": {"depends-on": true},
            },
            "x-uid": {
                "@type": "Relation",
                "relation": {"x-vendor-link": true},
            },
        }))
    );
}

#[test]
fn related_to_drops_empty_binary_control_char_and_invalid_reltype_lines() {
    for line in [
        "RELATED-TO:\r\n",
        "RELATED-TO;VALUE=BINARY:aGVsbG8=\r\n",
        "RELATED-TO:uid-a\\nuid-b\r\n",
        "RELATED-TO;RELTYPE=\"bad:rel\":uid-1\r\n",
        "RELATED-TO;RELTYPE=\"\":uid-2\r\n",
    ] {
        let event = ical_to_event(&with_lines(line)).unwrap();
        assert!(
            !event.extra.contains_key("relatedTo"),
            "{line}: {:?}",
            event.extra
        );
    }
}

#[test]
fn related_to_inside_valarm_does_not_populate_event_related_to() {
    let event = ical_to_event(&with_lines(
        "BEGIN:VALARM\r\n\
         UID:alarm-2\r\n\
         ACTION:DISPLAY\r\n\
         DESCRIPTION:Reminder\r\n\
         TRIGGER:-PT5M\r\n\
         RELATED-TO;RELTYPE=SNOOZE:alarm-1\r\n\
         END:VALARM\r\n",
    ))
    .unwrap();

    assert!(!event.extra.contains_key("relatedTo"), "{:?}", event.extra);
}

#[test]
fn related_to_writes_one_line_per_relation_type_and_bare_line_when_empty() {
    let ics = event_to_ical(&related(json!({
        "bare-1": {"@type": "Relation"},
        "empty-1": {"@type": "Relation", "relation": {}},
        "multi-1": {"@type": "Relation", "relation": {"next": true, "child": true}},
        "parent-1": {"@type": "Relation", "relation": {"parent": true}},
    })));

    assert_eq!(
        lines_starting_with(&ics, "RELATED-TO"),
        [
            "RELATED-TO:bare-1",
            "RELATED-TO:empty-1",
            "RELATED-TO;RELTYPE=CHILD:multi-1",
            "RELATED-TO;RELTYPE=NEXT:multi-1",
            "RELATED-TO;RELTYPE=PARENT:parent-1",
        ],
        "{ics}"
    );
}

#[test]
fn related_to_skips_false_malformed_and_hostile_entries_on_write() {
    let ics = event_to_ical(&related(json!({
        "": {"@type": "Relation", "relation": {"parent": true}},
        "bad\r\nSUMMARY:Injected": {"@type": "Relation", "relation": {"parent": true}},
        "not-object": "parent",
        "only-false": {"@type": "Relation", "relation": {"parent": false}},
        "vendor-colon": {"@type": "Relation", "relation": {"example.com:custom": true}},
        "hostile-rel": {"@type": "Relation", "relation": {"child\r\nSUMMARY:Injected": true}},
        "bad-rel-type": {"@type": "Relation", "relation": "parent"},
        "good-1": {"@type": "Relation", "relation": {"child": true, "parent": false}},
    })));

    assert_eq!(
        lines_starting_with(&ics, "RELATED-TO"),
        ["RELATED-TO;RELTYPE=CHILD:good-1"],
        "{ics}"
    );
    assert_eq!(lines_starting_with(&ics, "SUMMARY").len(), 1, "{ics}");

    // Non-object relatedTo bag is ignored cleanly.
    let non_object = event_to_ical(&related(json!("#e2")));
    assert!(
        lines_starting_with(&non_object, "RELATED-TO").is_empty(),
        "{non_object}"
    );
}

#[test]
fn related_to_serializes_at_top_level_in_json_and_round_trips() {
    let parsed = ical_to_event(&with_lines(
        "RELATED-TO;RELTYPE=PARENT:parent-uid-999\r\n\
         RELATED-TO;RELTYPE=CHILD:child-uid-123\r\n\
         RELATED-TO:bare-uid-456\r\n",
    ))
    .unwrap();

    let wire = serde_json::to_value(&parsed).expect("serialize");
    assert_eq!(
        wire.get("relatedTo"),
        Some(&json!({
            "parent-uid-999": {"@type": "Relation", "relation": {"parent": true}},
            "child-uid-123": {"@type": "Relation", "relation": {"child": true}},
            "bare-uid-456": {"@type": "Relation"},
        }))
    );
    assert!(wire.get("extra").is_none());

    let restored: CalendarEvent = serde_json::from_value(wire).expect("deserialize");
    let ics1 = event_to_ical(&restored);
    let back1 = ical_to_event(&ics1).unwrap();
    let ics2 = event_to_ical(&back1);
    let back2 = ical_to_event(&ics2).unwrap();

    assert_eq!(back1.extra.get("relatedTo"), parsed.extra.get("relatedTo"));
    assert_eq!(back2, back1);
    assert_eq!(ics2, ics1);
}
