// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Backslashes at the end of `CN` and `LABEL` parameter values must not
//! damage `ORGANIZER`, `ATTENDEE`, or `CONFERENCE` lines.

use std::collections::BTreeMap;

use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn meeting(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//Test//Test//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:bs-test-1\r\n\
         DTSTART:20261210T100000Z\r\n\
         DURATION:PT1H\r\n\
         SUMMARY:Lunch\r\n\
         {lines}\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

fn by_address(event: &CalendarEvent) -> BTreeMap<String, &Value> {
    event
        .participants
        .iter()
        .flatten()
        .filter_map(|(_, participant)| {
            let addr = participant.get("calendarAddress")?.as_str()?;
            Some((addr.to_owned(), participant))
        })
        .collect()
}

fn unfold(ics: &str) -> String {
    ics.replace("\r\n ", "").replace("\r\n\t", "")
}

#[test]
fn export_trims_trailing_backslashes_from_cn_and_label() {
    let event: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "uid": "bs-export-1",
        "start": "2026-12-10T10:00:00",
        "duration": "PT1H",
        "organizerCalendarAddress": "mailto:alice@example.org",
        "participants": {
            "p1": {
                "@type": "Participant",
                "name": "Smith, Alice\\",
                "calendarAddress": "mailto:alice@example.org",
                "sentBy": "sec@example.org",
                "roles": { "owner": true }
            },
            "p2": {
                "@type": "Participant",
                "name": "Carol\\",
                "calendarAddress": "mailto:carol@example.org",
                "roles": { "optional": true }
            },
            "p3": {
                "@type": "Participant",
                "name": "\\",
                "calendarAddress": "mailto:slash@example.org",
                "roles": { "attendee": true }
            },
            "p4": {
                "@type": "Participant",
                "name": "Eve \\\\\u{0007}",
                "calendarAddress": "mailto:eve@example.org",
                "roles": { "attendee": true }
            },
            "p5": {
                "@type": "Participant",
                "name": "Frank\\Mid",
                "calendarAddress": "mailto:frank@example.org",
                "roles": { "attendee": true }
            },
            "p6": {
                "@type": "Participant",
                "name": "M\u{00fc}ller, J\u{00fc}rgen\\",
                "calendarAddress": "mailto:juergen@example.org",
                "roles": { "attendee": true }
            }
        },
        "virtualLocations": {
            "v1": {
                "@type": "VirtualLocation",
                "name": "Room, A\\",
                "uri": "https://meet.example.org/1"
            }
        }
    }))
    .unwrap();

    let ics = event_to_ical(&event);
    let unfolded = unfold(&ics);
    assert!(
        unfolded.contains(
            "ORGANIZER;CN=\"Smith, Alice\";SENT-BY=\"mailto:sec@example.org\":mailto:alice@example.org\r\n"
        ),
        "unexpected organizer line:\n{unfolded}"
    );
    assert!(
        unfolded.contains("ATTENDEE;CN=Carol;ROLE=OPT-PARTICIPANT:mailto:carol@example.org\r\n"),
        "unexpected Carol line:\n{unfolded}"
    );
    assert!(
        unfolded.contains("ATTENDEE;ROLE=REQ-PARTICIPANT:mailto:slash@example.org\r\n"),
        "unexpected slash line:\n{unfolded}"
    );
    assert!(
        unfolded.contains("ATTENDEE;CN=Eve;ROLE=REQ-PARTICIPANT:mailto:eve@example.org\r\n"),
        "unexpected Eve line:\n{unfolded}"
    );
    assert!(
        unfolded
            .contains("ATTENDEE;CN=Frank\\\\Mid;ROLE=REQ-PARTICIPANT:mailto:frank@example.org\r\n"),
        "middle backslash must stay:\n{unfolded}"
    );
    assert!(
        unfolded.contains(
            "ATTENDEE;CN=\"M\u{00fc}ller, J\u{00fc}rgen\";ROLE=REQ-PARTICIPANT:mailto:juergen@example.org\r\n"
        ),
        "unexpected UTF-8 line:\n{unfolded}"
    );
    assert!(
        unfolded.contains(
            "CONFERENCE;VALUE=URI;LABEL=\"Room, A\";X-JMAP-KEY=v1:https://meet.example.org/1\r\n"
        ),
        "unexpected CONFERENCE line:\n{unfolded}"
    );

    // Fixed point on second round trip.
    let parsed1 = ical_to_event(&ics).unwrap();
    let ics2 = event_to_ical(&parsed1);
    let parsed2 = ical_to_event(&ics2).unwrap();
    assert_eq!(ics, ics2);
    assert_eq!(parsed1, parsed2);
}

#[test]
fn import_keeps_raw_rfc5545_quoted_and_unquoted_cn_ending_in_backslash() {
    let ics = meeting(
        "ORGANIZER;CN=\"Smith, Alice\\\":mailto:alice@example.org\r\n\
         ATTENDEE;CN=\"Doe, Bob\\\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE:mailto:bob@example.org\r\n\
         ATTENDEE;CN=Carol\\;ROLE=OPT-PARTICIPANT:mailto:carol@example.org\r\n\
         ATTENDEE;CN=Dan\\:mailto:dan@example.org\r\n\
         ATTENDEE;CN=\"M\u{00fc}ller, J\u{00fc}rgen\\\";\r\n SENT-BY=\"mailto:sec@example.org\":\r\n mailto:juergen@example.org\r\n",
    );

    let event = ical_to_event(&ics).expect("parse succeeds");
    assert_eq!(
        event.organizer_calendar_address.as_deref(),
        Some("mailto:alice@example.org")
    );
    let people = by_address(&event);
    assert_eq!(people["mailto:alice@example.org"]["name"], "Smith, Alice\\");
    assert_eq!(people["mailto:bob@example.org"]["name"], "Doe, Bob\\");
    assert_eq!(
        people["mailto:bob@example.org"]["participationStatus"],
        "accepted"
    );
    assert_eq!(people["mailto:bob@example.org"]["expectReply"], true);
    assert_eq!(people["mailto:carol@example.org"]["name"], "Carol\\");
    assert_eq!(
        people["mailto:carol@example.org"]["roles"]["optional"],
        true
    );
    assert_eq!(people["mailto:dan@example.org"]["name"], "Dan\\");
    assert_eq!(
        people["mailto:juergen@example.org"]["name"],
        "M\u{00fc}ller, J\u{00fc}rgen\\"
    );
    assert_eq!(
        people["mailto:juergen@example.org"]["sentBy"],
        "sec@example.org"
    );

    // Fixed-point stability after export and re-import.
    let ics2 = event_to_ical(&event);
    let event2 = ical_to_event(&ics2).unwrap();
    let ics3 = event_to_ical(&event2);
    let event3 = ical_to_event(&ics3).unwrap();
    assert_eq!(ics2, ics3);
    assert_eq!(event2, event3);
}

#[test]
fn import_recovers_libical_damaged_organizer_and_attendee_lines() {
    let ics = meeting(
        "ORGANIZER:CN=\"Smith, Alice\\\":mailto:alice@example.org\r\n\
         ATTENDEE:CN=\"Doe, Bob\\\";ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:\r\n mailto:bob@example.org\r\n\
         ATTENDEE:ROLE=OPT-PARTICIPANT;CN=\"M\u{00fc}ller, Eva\\\":mailto:eva@example.org\r\n",
    );

    let event = ical_to_event(&ics).expect("damaged lines recover");
    assert_eq!(
        event.organizer_calendar_address.as_deref(),
        Some("mailto:alice@example.org")
    );
    let people = by_address(&event);
    assert_eq!(people["mailto:alice@example.org"]["name"], "Smith, Alice\\");
    assert_eq!(people["mailto:bob@example.org"]["name"], "Doe, Bob\\");
    assert_eq!(
        people["mailto:bob@example.org"]["participationStatus"],
        "accepted"
    );
    assert_eq!(
        people["mailto:eva@example.org"]["name"],
        "M\u{00fc}ller, Eva\\"
    );
    assert_eq!(people["mailto:eva@example.org"]["roles"]["optional"], true);
}

#[test]
fn non_guest_properties_with_cn_like_text_are_not_rewritten() {
    let ics = "BEGIN:VCALENDAR\r\n\
               VERSION:2.0\r\n\
               PRODID:-//Test//Test//EN\r\n\
               BEGIN:VEVENT\r\n\
               UID:bs-summary-1\r\n\
               DTSTART:20261210T100000Z\r\n\
               SUMMARY:CN=\"Smith, Alice\\\\\":mailto:alice@example.org\r\n\
               END:VEVENT\r\n\
               END:VCALENDAR\r\n";

    let event = ical_to_event(ics).expect("summary parses");
    assert_eq!(
        event.title.as_deref(),
        Some("CN=\"Smith, Alice\\\":mailto:alice@example.org")
    );
}

#[test]
fn import_keeps_every_literal_backslash_at_the_end_of_a_quoted_cn() {
    for n in 1..=4 {
        let name = format!("Bob{}", "\\".repeat(n));
        let ics = meeting(&format!(
            "ATTENDEE;CN=\"{name}\":mailto:bob@example.org\r\n"
        ));
        let event = ical_to_event(&ics).unwrap();
        assert_eq!(
            by_address(&event)["mailto:bob@example.org"]["name"],
            name,
            "{n} backslashes"
        );
    }
}

#[test]
fn export_tzid_ending_in_backslash_reaches_fixed_point() {
    for tz in ["\\", "Europe/Berlin\\", "Foo\\ ", "Foo\\\u{0007}"] {
        let mut event = CalendarEvent::default();
        event.id = Some("bs-tz-1".into());
        event.start = Some("2026-01-15T13:00:00".into());
        event.time_zone = Some(tz.into());

        let ics1 = event_to_ical(&event);
        let parsed1 = ical_to_event(&ics1).expect("first parse succeeds");
        let ics2 = event_to_ical(&parsed1);
        let parsed2 = ical_to_event(&ics2).expect("second parse succeeds");
        let ics3 = event_to_ical(&parsed2);
        assert_eq!(ics2, ics3, "ics oscillated for tz={tz:?}");
        assert_eq!(parsed1, parsed2, "event oscillated for tz={tz:?}");
    }

    let custom: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "id": "bs-tz-custom",
        "start": "2026-01-15T13:00:00",
        "timeZone": "/custom\\",
        "timeZones": {
            "/custom\\": {
                "@type": "TimeZone",
                "tzId": "/custom\\",
                "standard": [{
                    "@type": "TimeZoneRule",
                    "start": "1970-01-01T00:00:00",
                    "offsetFrom": "+01:00",
                    "offsetTo": "+01:00"
                }]
            }
        }
    }))
    .unwrap();
    assert!(!jmap_ical::defines_time_zone(&custom, "/custom\\"));
    assert!(!jmap_ical::maps_time_zone(&custom));
    let ics1 = event_to_ical(&custom);
    let unfolded = unfold(&ics1);
    assert!(
        unfolded.contains("TZID:/custom\r\n")
            && unfolded.contains("DTSTART;TZID=/custom:20260115T130000\r\n"),
        "VTIMEZONE and DTSTART TZID must both use the cleaned name:\n{unfolded}"
    );
    let parsed1 = ical_to_event(&ics1).unwrap();
    let ics2 = event_to_ical(&parsed1);
    let parsed2 = ical_to_event(&ics2).unwrap();
    assert_eq!(ics1, ics2);
    assert_eq!(parsed1, parsed2);
}

#[test]
fn export_alarm_fmttype_and_invalid_jmap_keys_ending_in_backslash_reach_fixed_point() {
    let event: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "id": "bs-params-1",
        "start": "2026-01-15T13:00:00",
        "timeZone": "Etc/UTC",
        "alerts": {
            "a1": {
                "@type": "Alert",
                "trigger": {
                    "@type": "OffsetTrigger",
                    "offset": "-PT10M"
                },
                "action": "display",
                "iCalendar": {
                    "@type": "ICalComponent",
                    "name": "valarm",
                    "properties": [
                        ["action", {}, "text", "AUDIO"],
                        ["attach", {"fmttype": "audio/wav\\"}, "uri", "https://example.org/bell.wav"]
                    ]
                }
            }
        },
        "locations": {
            "loc\\": {
                "@type": "Location",
                "name": "Room 1",
                "coordinates": "geo:52.5,13.4"
            }
        },
        "virtualLocations": {
            "v1\\": {
                "@type": "VirtualLocation",
                "name": "Call",
                "uri": "https://meet.example.org/1"
            }
        },
        "links": {
            "k1\\": {
                "@type": "Link",
                "href": "https://example.org/doc.pdf"
            },
            "i1\\": {
                "@type": "Link",
                "rel": "icon",
                "href": "https://example.org/icon.png"
            },
            "u1\\": {
                "@type": "Link",
                "rel": "describedby",
                "href": "https://example.org/page"
            }
        }
    }))
    .unwrap();

    let ics1 = event_to_ical(&event);
    let unfolded = unfold(&ics1);
    assert!(
        !unfolded.contains("X-JMAP-KEY="),
        "invalid X-JMAP-KEY must not be written:\n{unfolded}"
    );
    assert!(
        unfolded.contains("ATTACH;FMTTYPE=audio/wav:https://example.org/bell.wav\r\n"),
        "alarm FMTTYPE must strip trailing backslash:\n{unfolded}"
    );
    let parsed1 = ical_to_event(&ics1).unwrap();
    let ics2 = event_to_ical(&parsed1);
    let parsed2 = ical_to_event(&ics2).unwrap();
    let ics3 = event_to_ical(&parsed2);
    assert_eq!(ics2, ics3);
    assert_eq!(parsed1, parsed2);
}
