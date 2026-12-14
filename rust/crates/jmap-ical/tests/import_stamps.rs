// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `CREATED` and `SEQUENCE` of an imported event (RFC 5545 §3.8.7.1 and
//! §3.8.7.4). The server owns both after the create, but the values that a
//! user imports are part of the event and go to the server with the create.

use jmap_ical::event::imported_stamps;
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;

fn document(vevents: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n{vevents}END:VCALENDAR\r\n")
}

fn vevent(extra: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:stamps\r\nDTSTART:20260115T120000Z\r\nDURATION:PT1H\r\n\
         SUMMARY:Planning\r\n{extra}END:VEVENT\r\n"
    )
}

#[test]
fn the_created_time_and_sequence_of_an_import_are_read() {
    let text = document(&vevent("CREATED:20190304T050607Z\r\nSEQUENCE:7\r\n"));
    let stamps = imported_stamps(&text).unwrap();
    assert_eq!(stamps.created.as_deref(), Some("2019-03-04T05:06:07Z"));
    assert_eq!(stamps.sequence, Some(7));
}

#[test]
fn the_stamps_come_from_the_series_and_not_from_an_occurrence() {
    let occurrence = "BEGIN:VEVENT\r\nUID:stamps\r\nRECURRENCE-ID:20260122T120000Z\r\n\
                      DTSTART:20260122T130000Z\r\nDURATION:PT1H\r\nSUMMARY:Moved\r\n\
                      CREATED:20240101T000000Z\r\nSEQUENCE:9\r\nEND:VEVENT\r\n";
    let series = vevent("RRULE:FREQ=WEEKLY\r\nCREATED:20190304T050607Z\r\nSEQUENCE:2\r\n");
    let text = document(&format!("{occurrence}{series}"));
    let stamps = imported_stamps(&text).unwrap();
    assert_eq!(stamps.created.as_deref(), Some("2019-03-04T05:06:07Z"));
    assert_eq!(stamps.sequence, Some(2));
}

#[test]
fn a_stamp_that_is_not_valid_is_not_read() {
    // RFC 5545 requires CREATED in UTC and SEQUENCE as a non-negative integer.
    for extra in [
        "CREATED:20190304T050607\r\nSEQUENCE:-1\r\n",
        "CREATED;TZID=Europe/Berlin:20190304T050607\r\nSEQUENCE:seven\r\n",
        "CREATED:20190304\r\nSEQUENCE:\r\n",
    ] {
        let stamps = imported_stamps(&document(&vevent(extra))).unwrap();
        assert_eq!(stamps.created, None, "{extra}");
        assert_eq!(stamps.sequence, None, "{extra}");
    }
}

#[test]
fn an_event_without_stamps_has_none() {
    let stamps = imported_stamps(&document(&vevent(""))).unwrap();
    assert_eq!(stamps.created, None);
    assert_eq!(stamps.sequence, None);
}

#[test]
fn an_edit_still_does_not_read_the_stamps() {
    // The server owns both values after the create. An edit must not send them.
    let text = document(&vevent("CREATED:20190304T050607Z\r\nSEQUENCE:7\r\n"));
    let event = ical_to_event(&text).unwrap();
    assert_eq!(event.created, None);
    assert_eq!(event.sequence, None);
}

#[test]
fn the_sequence_of_the_server_is_written() {
    let mut event = CalendarEvent::default();
    event.uid = Some("stamps".to_owned());
    event.title = Some("Planning".to_owned());
    event.start = Some("2026-01-15T12:00:00".to_owned());
    event.time_zone = Some("Etc/UTC".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.sequence = Some(8);
    let ics = event_to_ical(&event);
    assert!(ics.contains("\r\nSEQUENCE:8\r\n"), "{ics}");

    event.sequence = None;
    let ics = event_to_ical(&event);
    assert!(!ics.contains("SEQUENCE"), "{ics}");
}

#[test]
fn an_occurrence_is_written_with_the_sequence_of_the_series() {
    let mut event = CalendarEvent::default();
    event.uid = Some("stamps".to_owned());
    event.title = Some("Planning".to_owned());
    event.start = Some("2026-01-15T12:00:00".to_owned());
    event.time_zone = Some("Etc/UTC".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.sequence = Some(3);
    event.recurrence_rule = serde_json::from_value(serde_json::json!({
        "@type": "RecurrenceRule", "frequency": "weekly"
    }))
    .unwrap();
    event.recurrence_overrides = Some(
        [(
            "2026-01-22T12:00:00".to_owned(),
            serde_json::json!({"title": "Moved"}),
        )]
        .into(),
    );
    let ics = event_to_ical(&event);
    assert_eq!(ics.matches("\r\nSEQUENCE:3\r\n").count(), 2, "{ics}");
}
