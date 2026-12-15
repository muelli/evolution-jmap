// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! `COMMENT` (RFC 5545 §3.8.1.4) and unknown `X-` properties have no RFC 8984
//! member of their own. The JSCalendar to iCalendar draft gives the Event
//! object an `iCalendar` member for exactly this (section 5.1 and Appendix
//! A.1.2.4), and Stalwart stores and returns it, as it already does for a
//! `VALARM`'s text (`tests/alarm_text.rs`).

use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn with_lines(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:passthrough\r\nDTSTART:20260115T120000Z\r\n\
         DURATION:PT1H\r\nSUMMARY:Review\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn member(event: &CalendarEvent) -> &Value {
    event
        .extra
        .get("iCalendar")
        .expect("the passthrough member is read")
}

fn titled_event(member: Option<Value>) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Review".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    if let Some(member) = member {
        event.extra.insert("iCalendar".to_owned(), member);
    }
    event
}

#[test]
fn a_comment_is_kept() {
    let event = ical_to_event(&with_lines("COMMENT:Bring the slides\r\n")).unwrap();

    assert_eq!(
        member(&event),
        &json!({
            "@type": "ICalComponent",
            "name": "vevent",
            "properties": [["comment", {}, "text", "Bring the slides"]],
        })
    );
}

#[test]
fn two_comments_are_both_kept() {
    let event = ical_to_event(&with_lines("COMMENT:First\r\nCOMMENT:Second\r\n")).unwrap();

    assert_eq!(
        member(&event)["properties"],
        json!([
            ["comment", {}, "text", "First"],
            ["comment", {}, "text", "Second"],
        ])
    );
}

#[test]
fn an_unknown_x_property_is_kept() {
    let event = ical_to_event(&with_lines("X-MICROSOFT-CDO-ALLDAYEVENT:FALSE\r\n")).unwrap();

    assert_eq!(
        member(&event)["properties"],
        json!([["x-microsoft-cdo-alldayevent", {}, "unknown", "FALSE"]])
    );
}

#[test]
fn an_event_with_neither_has_no_member() {
    let event = ical_to_event(&with_lines("")).unwrap();

    assert_eq!(event.extra.get("iCalendar"), None);
}

#[test]
fn an_x_property_this_mapping_already_models_is_not_duplicated() {
    let event = ical_to_event(&with_lines(
        "X-JMAP-UID:own-uid\r\nX-GOOGLE-CONFERENCE:https://meet.example/abc\r\n",
    ))
    .unwrap();

    assert_eq!(event.extra.get("iCalendar"), None);
}

#[test]
fn a_comment_and_an_x_property_round_trip() {
    let event = titled_event(Some(json!({
        "@type": "ICalComponent",
        "name": "vevent",
        "properties": [
            ["comment", {}, "text", "Bring the slides"],
            ["x-microsoft-cdo-alldayevent", {}, "unknown", "FALSE"],
        ],
    })));

    let again = ical_to_event(&event_to_ical(&event)).unwrap();

    assert_eq!(
        member(&again)["properties"],
        json!([
            ["comment", {}, "text", "Bring the slides"],
            ["x-microsoft-cdo-alldayevent", {}, "unknown", "FALSE"],
        ])
    );
}

#[test]
fn a_property_with_parameters_is_not_drawn() {
    let event = titled_event(Some(json!({
        "@type": "ICalComponent",
        "name": "vevent",
        "properties": [["comment", {"language": "de"}, "text", "Folien mitbringen"]],
    })));

    assert!(!event_to_ical(&event).contains("COMMENT"));
}

#[test]
fn a_property_the_mapping_does_not_own_is_not_drawn() {
    // A forged or hand-edited member naming a property this mapping writes itself
    // (here DTSTART) must not let the server dictate event data through a back door.
    let event = titled_event(Some(json!({
        "@type": "ICalComponent",
        "name": "vevent",
        "properties": [["dtstart", {}, "unknown", "20200101T000000Z"]],
    })));

    assert!(!event_to_ical(&event).contains("20200101T000000Z"));
}
