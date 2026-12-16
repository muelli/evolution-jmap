// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Google Meet link of an event that Google Calendar exports. Google states
//! it on an `X-GOOGLE-CONFERENCE` line, not on an RFC 7986 `CONFERENCE` line.
//! The mapping reads it as a virtual location and draws it back on both lines.

use jmap_ical::event::maps_virtual_locations;
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const MEET: &str = "https://meet.google.com/abc-defg-hij";

fn google_event(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
         BEGIN:VEVENT\r\nUID:meet@google.com\r\nDTSTART:20260115T120000Z\r\n\
         DTEND:20260115T130000Z\r\nSUMMARY:Planning\r\n{lines}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn places(event: &CalendarEvent) -> &BTreeMap<String, Value> {
    event
        .virtual_locations
        .as_ref()
        .expect("the event has a virtual location")
}

fn lines_named(ics: &str, name: &str) -> Vec<String> {
    ics.replace("\r\n ", "")
        .lines()
        .filter(|line| line.split([':', ';']).next() == Some(name))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_google_meet_link_is_read_as_a_virtual_location() {
    let event = ical_to_event(&google_event(&format!("X-GOOGLE-CONFERENCE:{MEET}\r\n"))).unwrap();

    let places = places(&event);
    assert_eq!(places.len(), 1, "{places:?}");
    let place = places.values().next().unwrap();
    assert_eq!(place, &json!({"@type": "VirtualLocation", "uri": MEET}));
    assert!(maps_virtual_locations(places));
}

#[test]
fn a_google_meet_link_goes_back_on_both_lines() {
    let event = ical_to_event(&google_event(&format!("X-GOOGLE-CONFERENCE:{MEET}\r\n"))).unwrap();

    let ics = event_to_ical(&event);
    let google = lines_named(&ics, "X-GOOGLE-CONFERENCE");
    assert_eq!(google, [format!("X-GOOGLE-CONFERENCE:{MEET}")], "{ics}");
    let conference = lines_named(&ics, "CONFERENCE");
    assert_eq!(conference.len(), 1, "{ics}");
    assert!(conference[0].ends_with(&format!(":{MEET}")), "{ics}");
}

#[test]
fn a_google_meet_link_is_one_place_after_a_round_trip() {
    let first = ical_to_event(&google_event(&format!("X-GOOGLE-CONFERENCE:{MEET}\r\n"))).unwrap();

    let again = ical_to_event(&event_to_ical(&first)).unwrap();

    assert_eq!(again.virtual_locations, first.virtual_locations);
}

#[test]
fn a_conference_line_with_the_same_link_is_the_same_place() {
    let event = ical_to_event(&google_event(&format!(
        "CONFERENCE;VALUE=URI;FEATURE=VIDEO;LABEL=Meet:{MEET}\r\nX-GOOGLE-CONFERENCE:{MEET}\r\n"
    )))
    .unwrap();

    let places = places(&event);
    assert_eq!(places.len(), 1, "{places:?}");
    let place = places.values().next().unwrap();
    assert_eq!(place["name"], "Meet");
    assert_eq!(place["features"], json!({"video": true}));
    let ics = event_to_ical(&event);
    assert_eq!(lines_named(&ics, "X-GOOGLE-CONFERENCE").len(), 1, "{ics}");
}

#[test]
fn a_google_meet_link_next_to_another_conference_is_a_second_place() {
    let event = ical_to_event(&google_event(&format!(
        "CONFERENCE;VALUE=URI:tel:+1-555-0100\r\nX-GOOGLE-CONFERENCE:{MEET}\r\n"
    )))
    .unwrap();

    let places = places(&event);
    assert_eq!(places.len(), 2, "{places:?}");
    let ics = event_to_ical(&event);
    assert_eq!(
        lines_named(&ics, "X-GOOGLE-CONFERENCE"),
        [format!("X-GOOGLE-CONFERENCE:{MEET}")],
        "{ics}"
    );
}

#[test]
fn a_meet_link_from_another_client_gets_no_google_line() {
    let mut event = CalendarEvent::default();
    event.title = Some("Planning".to_owned());
    event.start = Some("2026-01-15T12:00:00".to_owned());
    event.time_zone = Some("Etc/UTC".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.virtual_locations = Some(
        [(
            "v1".to_owned(),
            json!({"@type": "VirtualLocation", "uri": MEET}),
        )]
        .into(),
    );

    let ics = event_to_ical(&event);

    assert!(lines_named(&ics, "X-GOOGLE-CONFERENCE").is_empty(), "{ics}");
    assert_eq!(lines_named(&ics, "CONFERENCE").len(), 1, "{ics}");
}

#[test]
fn a_google_line_that_is_not_a_link_is_not_read() {
    let event = ical_to_event(&google_event("X-GOOGLE-CONFERENCE:join by phone\r\n")).unwrap();

    assert_eq!(event.virtual_locations, None);
}
