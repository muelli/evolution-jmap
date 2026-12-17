// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the iCalendar/`CalendarEvent` conversion boundary:
//! `CalSync` logged no trace line with the iCalendar text EDS gives and
//! gets, or the `CalendarEvent` it maps to, so `trace` could not help debug
//! a mapping problem.

mod common;

use common::Fixture;
use jmap_tracing_capture::capture;
use tracing::Level;

const NEW_EVENT: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:local-conversion-1\r\n\
DTSTART:20260115T090000Z\r\n\
DTEND:20260115T100000Z\r\n\
SUMMARY:Quarterly Review\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

fn trace_field<'a>(captured: &'a [(Level, String, String)], name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(level, n, _)| *level == Level::TRACE && n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

#[test]
fn saving_an_event_traces_the_icalendar_text_eds_gives() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| sync.save_component(NEW_EVENT, None).unwrap());

    let icalendar = trace_field(&captured, "icalendar");
    assert!(
        icalendar
            .iter()
            .any(|v| v.contains("UID:local-conversion-1")),
        "expected a TRACE icalendar field with the text EDS sent, got {captured:?}"
    );
}

#[test]
fn saving_an_event_traces_the_calendarevent_it_maps_to() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| sync.save_component(NEW_EVENT, None).unwrap());

    let event = trace_field(&captured, "event");
    assert!(
        event.iter().any(|v| v.contains("Quarterly Review")),
        "expected a TRACE event field with the parsed CalendarEvent, got {captured:?}"
    );
}

#[test]
fn saving_an_event_traces_the_icalendar_text_eds_gets_back() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| sync.save_component(NEW_EVENT, None).unwrap());

    let icalendar = trace_field(&captured, "icalendar");
    assert!(
        icalendar
            .iter()
            .any(|v| v.contains("SUMMARY:Quarterly Review")),
        "expected a TRACE icalendar field with the text EDS gets back, got {captured:?}"
    );
}

#[test]
fn loading_an_event_traces_its_uid_and_the_icalendar_text_eds_gets() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let (saved, _) = capture(|| sync.save_component(NEW_EVENT, None).unwrap());

    let (_, captured) = capture(|| sync.load_component(&saved.uid).unwrap());

    assert!(
        trace_field(&captured, "uid").contains(&saved.uid.as_str()),
        "expected a TRACE uid field for the load, got {captured:?}"
    );
    let icalendar = trace_field(&captured, "icalendar");
    assert!(
        icalendar
            .iter()
            .any(|v| v.contains("SUMMARY:Quarterly Review")),
        "expected a TRACE icalendar field with the loaded text, got {captured:?}"
    );
}
