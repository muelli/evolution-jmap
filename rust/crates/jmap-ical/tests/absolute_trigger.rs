// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A reminder at a fixed instant: RFC 8984 Section 4.5.2's `AbsoluteTrigger`
//! and RFC 5545 Section 3.8.6.3's `TRIGGER;VALUE=DATE-TIME`, in both directions.

use jmap_ical::event::maps_alerts;
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use proptest::prelude::*;
use serde_json::{Value, json};

fn reminded(alert: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Sprint planning".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.alerts = Some([("k1".to_owned(), alert)].into());
    event
}

fn at(when: &str) -> Value {
    json!({
        "@type": "Alert",
        "trigger": {"@type": "AbsoluteTrigger", "when": when},
        "action": "display",
    })
}

fn unfolded(ics: &str) -> String {
    ics.replace("\r\n ", "")
}

fn trigger_line(ics: &str) -> String {
    unfolded(ics)
        .lines()
        .find(|line| line.starts_with("TRIGGER"))
        .unwrap_or_default()
        .to_owned()
}

fn with_valarm(trigger: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n{extra}\
         BEGIN:VEVENT\r\nUID:abs\r\nDTSTART:20260115T120000Z\r\n\
         BEGIN:VALARM\r\nUID:k1\r\nACTION:DISPLAY\r\n{trigger}\r\n\
         END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn an_absolute_reminder_is_written_as_a_utc_date_time_trigger() {
    let event = reminded(at("2026-01-15T12:45:00Z"));
    let ics = event_to_ical(&event);

    assert_eq!(
        trigger_line(&ics),
        "TRIGGER;VALUE=DATE-TIME:20260115T124500Z",
        "{ics}"
    );
    assert!(maps_alerts(&event));
}

#[test]
fn an_absolute_reminder_survives_the_round_trip() {
    let event = reminded(at("2026-01-15T12:45:00Z"));
    let back = ical_to_event(&event_to_ical(&event)).expect("parse");

    assert_eq!(back.alerts, event.alerts);
}

#[test]
fn a_utc_date_time_trigger_is_read_as_an_absolute_reminder() {
    for line in [
        "TRIGGER;VALUE=DATE-TIME:20260115T124500Z",
        "trigger;value=date-time:20260115T124500z",
    ] {
        let alerts = ical_to_event(&with_valarm(line, "")).expect("parse").alerts;
        assert_eq!(
            alerts,
            Some([("k1".to_owned(), at("2026-01-15T12:45:00Z"))].into()),
            "{line}"
        );
    }
}

#[test]
fn a_date_time_trigger_in_a_defined_zone_is_converted_to_utc() {
    // RFC 5545 Section 3.8.6.3 asks for UTC. A trigger in a zone the document
    // defines names one instant all the same, so it is read as that instant.
    let zone = "BEGIN:VTIMEZONE\r\nTZID:/example/Berlin\r\n\
                BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\n\
                RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n\
                TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\n\
                BEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\n\
                RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\n\
                TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nEND:DAYLIGHT\r\n\
                END:VTIMEZONE\r\n";
    for (line, when) in [
        (
            "TRIGGER;VALUE=DATE-TIME;TZID=/example/Berlin:20260115T134500",
            "2026-01-15T12:45:00Z",
        ),
        (
            "TRIGGER;VALUE=DATE-TIME;TZID=/example/Berlin:20260715T134500",
            "2026-07-15T11:45:00Z",
        ),
    ] {
        let alerts = ical_to_event(&with_valarm(line, zone))
            .expect("parse")
            .alerts;
        assert_eq!(alerts, Some([("k1".to_owned(), at(when))].into()), "{line}");
    }
}

#[test]
fn a_date_time_trigger_that_names_no_instant_is_not_read() {
    // A floating time, or a zone with no definition to convert by, names no
    // instant. A guessed one would fire the reminder at the wrong time.
    for line in [
        "TRIGGER;VALUE=DATE-TIME:20260115T124500",
        "TRIGGER;VALUE=DATE-TIME;TZID=/nowhere/Zone:20260115T124500",
        "TRIGGER;VALUE=DATE-TIME:20261315T124500Z",
    ] {
        let alerts = ical_to_event(&with_valarm(line, "")).expect("parse").alerts;
        assert_eq!(alerts, None, "{line}");
    }
}

#[test]
fn an_absolute_reminder_that_is_no_utc_instant_is_flagged_rather_than_drawn() {
    for when in [
        json!("2026-01-15T12:45:00"),
        json!("2026-01-15T12:45:00.Z"),
        json!("2026-01-15T12:45:00.5aZ"),
        json!("2026-13-15T12:45:00Z"),
        json!(""),
        json!(1_768_481_100),
        Value::Null,
    ] {
        let mut alert = at("");
        alert["trigger"]["when"] = when.clone();
        let event = reminded(alert);

        assert!(!maps_alerts(&event), "{when} was called covered");
        assert!(
            !event_to_ical(&event).contains("BEGIN:VALARM"),
            "{when} was drawn"
        );
    }
    let mut extra = at("2026-01-15T12:45:00Z");
    extra["trigger"]["relativeTo"] = json!("start");
    assert!(
        !maps_alerts(&reminded(extra)),
        "an unknown member was covered"
    );
}

#[test]
fn an_absolute_reminder_on_a_recurring_event_stays_one_instant() {
    let ics = with_valarm("TRIGGER;VALUE=DATE-TIME:20260115T124500Z", "").replace(
        "DTSTART:20260115T120000Z\r\n",
        "DTSTART:20260115T120000Z\r\nRRULE:FREQ=WEEKLY\r\n",
    );
    let event = ical_to_event(&ics).expect("parse");

    assert_eq!(
        event.alerts,
        Some([("k1".to_owned(), at("2026-01-15T12:45:00Z"))].into())
    );
    assert_eq!(event.recurrence_overrides, None);
    assert_eq!(
        trigger_line(&event_to_ical(&event)),
        "TRIGGER;VALUE=DATE-TIME:20260115T124500Z"
    );
}

#[test]
fn a_trigger_of_an_unknown_kind_is_still_not_read() {
    for line in [
        "TRIGGER;VALUE=DURATION:nonsense",
        "TRIGGER;VALUE=BINARY:20260115T124500Z",
        "TRIGGER:20260115T124500Z",
    ] {
        let alerts = ical_to_event(&with_valarm(line, "")).expect("parse").alerts;
        assert_eq!(alerts, None, "{line}");
    }
    let mut alert = at("2026-01-15T12:45:00Z");
    alert["trigger"]["@type"] = json!("UnknownTrigger");
    assert!(!maps_alerts(&reminded(alert)));
}

fn zone_definition(tzid: &str, std: (&str, &str, &str), dst: (&str, &str, &str)) -> String {
    let (std_rule, std_from, std_to) = std;
    let (dst_rule, dst_from, dst_to) = dst;
    format!(
        "BEGIN:VTIMEZONE\r\nTZID:{tzid}\r\n\
         BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nRRULE:{std_rule}\r\n\
         TZOFFSETFROM:{std_from}\r\nTZOFFSETTO:{std_to}\r\nEND:STANDARD\r\n\
         BEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\nRRULE:{dst_rule}\r\n\
         TZOFFSETFROM:{dst_from}\r\nTZOFFSETTO:{dst_to}\r\nEND:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    )
}

#[test]
fn a_repeated_or_missing_local_time_is_read_as_rfc_5545_section_3_3_5_says() {
    // A repeated time is its first occurrence; a missing time uses the offset before the gap.
    let berlin = zone_definition(
        "/example/Berlin",
        ("FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU", "+0200", "+0100"),
        ("FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU", "+0100", "+0200"),
    );
    let new_york = zone_definition(
        "/example/NewYork",
        ("FREQ=YEARLY;BYMONTH=11;BYDAY=1SU", "-0400", "-0500"),
        ("FREQ=YEARLY;BYMONTH=3;BYDAY=2SU", "-0500", "-0400"),
    );
    for (zone, tzid, local, when) in [
        (
            &berlin,
            "/example/Berlin",
            "20261025T023000",
            "2026-10-25T00:30:00Z",
        ),
        (
            &berlin,
            "/example/Berlin",
            "20260329T023000",
            "2026-03-29T01:30:00Z",
        ),
        (
            &new_york,
            "/example/NewYork",
            "20261101T013000",
            "2026-11-01T05:30:00Z",
        ),
        (
            &new_york,
            "/example/NewYork",
            "20260308T023000",
            "2026-03-08T07:30:00Z",
        ),
    ] {
        let line = format!("TRIGGER;VALUE=DATE-TIME;TZID={tzid}:{local}");
        let alerts = ical_to_event(&with_valarm(&line, zone))
            .expect("parse")
            .alerts;
        assert_eq!(alerts, Some([("k1".to_owned(), at(when))].into()), "{line}");
    }
}

proptest! {
    #[test]
    fn any_utc_instant_round_trips(
        year in 1970u32..2100,
        month in 1u32..=12,
        day in 1u32..=28,
        hour in 0u32..24,
        minute in 0u32..60,
        second in 0u32..60,
    ) {
        let when = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z");
        let event = reminded(at(&when));
        prop_assert!(maps_alerts(&event));
        let back = ical_to_event(&event_to_ical(&event)).expect("parse");
        prop_assert_eq!(back.alerts, event.alerts);
    }
}
