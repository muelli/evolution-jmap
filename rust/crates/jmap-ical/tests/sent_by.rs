// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! RFC 5545 Section 3.2.18's `SENT-BY` and the Participant `sentBy` of
//! draft-ietf-calext-jscalendar-icalendar Section 2.3.4, in both directions.

use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn meeting(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:s1\r\nDTSTART:20260115T120000Z\r\nDURATION:PT1H\r\n\
         {lines}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn participant<'a>(event: &'a CalendarEvent, address: &str) -> &'a Value {
    event
        .participants
        .iter()
        .flatten()
        .map(|(_, participant)| participant)
        .find(|participant| participant["calendarAddress"] == address)
        .expect("participant")
}

fn unfolded(ics: &str) -> String {
    ics.replace("\r\n ", "")
}

fn lines_of<'a>(ics: &'a str, name: &str) -> Vec<&'a str> {
    ics.lines().filter(|line| line.starts_with(name)).collect()
}

fn with_guests(participants: Value) -> CalendarEvent {
    serde_json::from_value(json!({
        "@type": "Event",
        "uid": "s1",
        "title": "Planning",
        "start": "2026-01-15T13:00:00",
        "timeZone": "Europe/Berlin",
        "duration": "PT1H",
        "participants": participants,
    }))
    .expect("a CalendarEvent")
}

#[test]
fn a_delegates_reply_reads_sent_by_as_the_participant_sent_by() {
    let event = ical_to_event(&meeting(
        "ORGANIZER:mailto:alice@a.test\r\n\
         ATTENDEE;SENT-BY=\"mailto:bob@b.test\";PARTSTAT=ACCEPTED:mailto:carol@b.test\r\n",
    ))
    .expect("parses");

    let carol = participant(&event, "mailto:carol@b.test");
    assert_eq!(carol["sentBy"], "bob@b.test");
    assert_eq!(carol["participationStatus"], "accepted");
    assert!(
        participant(&event, "mailto:alice@a.test")
            .get("sentBy")
            .is_none()
    );
}

#[test]
fn a_participant_sent_by_is_written_as_a_quoted_mailto_sent_by() {
    let event = with_guests(json!({
        "c": {
            "@type": "Participant",
            "calendarAddress": "mailto:carol@b.test",
            "roles": {"attendee": true},
            "participationStatus": "accepted",
            "sentBy": "bob@b.test",
        },
    }));

    let ics = unfolded(&event_to_ical(&event));

    assert_eq!(
        lines_of(&ics, "ATTENDEE"),
        [
            "ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;SENT-BY=\"mailto:bob@b.test\":mailto:carol@b.test"
        ],
        "{ics}"
    );
    let back = ical_to_event(&ics).expect("parses");
    assert_eq!(
        participant(&back, "mailto:carol@b.test"),
        &event.participants.as_ref().expect("guests")["c"]
    );
}

#[test]
fn an_internationalised_sent_by_is_percent_decoded_and_encoded() {
    // draft-ietf-calext-jscalendar-icalendar-32 Figure 27.
    let event = ical_to_event(&meeting(
        "ATTENDEE;SENT-BY=\"mailto:sekret%C3%A4r@example.com\":mailto:juergen@example.com\r\n",
    ))
    .expect("parses");

    let juergen = participant(&event, "mailto:juergen@example.com");
    assert_eq!(juergen["sentBy"], "sekretär@example.com");

    let ics = unfolded(&event_to_ical(&event));
    assert!(
        ics.contains("SENT-BY=\"mailto:sekret%C3%A4r@example.com\""),
        "{ics}"
    );
}

#[test]
fn an_organizer_sent_by_is_the_owners_sent_by_on_both_lines() {
    let ics = meeting(
        "ORGANIZER;SENT-BY=\"mailto:sray@example.com\":mailto:jsmith@example.com\r\n\
         ATTENDEE;SENT-BY=\"mailto:sray@example.com\";PARTSTAT=ACCEPTED:\
         mailto:jsmith@example.com\r\n\
         ATTENDEE:mailto:guest@example.com\r\n",
    );
    let event = ical_to_event(&ics).expect("parses");

    let owner = participant(&event, "mailto:jsmith@example.com");
    assert_eq!(owner["sentBy"], "sray@example.com");
    assert!(
        participant(&event, "mailto:guest@example.com")
            .get("sentBy")
            .is_none()
    );

    let out = unfolded(&event_to_ical(&event));
    assert_eq!(
        lines_of(&out, "ORGANIZER"),
        ["ORGANIZER;SENT-BY=\"mailto:sray@example.com\":mailto:jsmith@example.com"],
        "{out}"
    );
    assert_eq!(
        lines_of(&out, "ATTENDEE;")
            .iter()
            .filter(|line| line.contains("SENT-BY=\"mailto:sray@example.com\""))
            .count(),
        1,
        "{out}"
    );
}

#[test]
fn an_owner_who_does_not_attend_has_sent_by_on_the_organizer_line() {
    let event = with_guests(json!({
        "o": {
            "@type": "Participant",
            "calendarAddress": "mailto:jsmith@example.com",
            "roles": {"owner": true},
            "sentBy": "sray@example.com",
        },
    }));

    let ics = unfolded(&event_to_ical(&event));

    assert_eq!(
        lines_of(&ics, "ORGANIZER"),
        ["ORGANIZER;SENT-BY=\"mailto:sray@example.com\":mailto:jsmith@example.com"],
        "{ics}"
    );
    let back = ical_to_event(&ics).expect("parses");
    assert_eq!(
        participant(&back, "mailto:jsmith@example.com")["sentBy"],
        "sray@example.com"
    );
}

#[test]
fn a_sent_by_that_is_not_one_mailto_address_is_not_read() {
    for value in [
        "ldap://corp.example.com",
        "mailto:bob@b.test?subject=hi",
        "mailto:bob@b.test,eve@b.test",
        "mailto:nobody",
        "mailto:@b.test",
        "mailto:bob@",
        "mailto:bob%20smith@b.test",
        "mailto:",
        "bob@b.test",
    ] {
        let event = ical_to_event(&meeting(&format!(
            "ATTENDEE;SENT-BY=\"{value}\":mailto:carol@b.test\r\n"
        )))
        .expect("parses");
        let carol = participant(&event, "mailto:carol@b.test");
        assert!(carol.get("sentBy").is_none(), "{value:?} read: {carol}");
        assert!(event.extra.is_empty(), "{value:?}");
    }
}

#[test]
fn a_sent_by_that_is_no_email_address_is_not_written() {
    for value in [json!("bob"), json!("bob smith@b.test"), json!(""), json!(7)] {
        let event = with_guests(json!({
            "c": {
                "@type": "Participant",
                "calendarAddress": "mailto:carol@b.test",
                "sentBy": value,
            },
        }));
        let ics = event_to_ical(&event);
        assert!(!ics.contains("SENT-BY"), "{value} written: {ics}");
    }
}
