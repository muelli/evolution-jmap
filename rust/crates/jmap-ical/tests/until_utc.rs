// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `UNTIL` of a zoned event is a UTC instant (RFC 5545 §3.3.10).
//!
//! The drawing side has only the IANA name of the zone. The reading side uses
//! the `VTIMEZONE` of the document first, then the IANA name.

use jmap_ical::event::{Ends, Zoned, rrule_to_rule, rule_to_rrule};
use jmap_ical::{event_to_ical, ical_to_event, maps_recurrence_rule};
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};

fn weekly_until(until: &str) -> RecurrenceRule {
    let mut rule = RecurrenceRule::new("weekly");
    rule.until = Some(until.to_owned());
    rule
}

fn zoned(zone: &str, until: &str) -> String {
    rule_to_rrule(
        &weekly_until(until),
        Ends::In(Zoned::named(Some(zone))),
        false,
    )
    .expect("rule is writable")
}

#[test]
fn a_zoned_until_is_written_in_utc_in_summer_and_in_winter() {
    assert_eq!(
        zoned("Europe/Berlin", "2026-08-06T23:59:59"),
        "FREQ=WEEKLY;UNTIL=20260806T215959Z"
    );
    assert_eq!(
        zoned("America/New_York", "2026-11-20T10:00:00"),
        "FREQ=WEEKLY;UNTIL=20261120T150000Z"
    );
    assert_eq!(
        zoned("Asia/Kolkata", "2026-01-01T03:00:00"),
        "FREQ=WEEKLY;UNTIL=20251231T213000Z"
    );
}

/// Some systems have the old names only in an additional package, such as `tzdata-legacy`.
#[test]
fn an_until_converts_for_an_old_zone_name() {
    for (old, new, local) in [
        ("Asia/Calcutta", "Asia/Kolkata", "2026-01-01T03:00:00"),
        ("US/Eastern", "America/New_York", "2026-08-06T23:59:59"),
    ] {
        let text = zoned(new, local);
        assert_eq!(zoned(old, local), text, "{old}");
        let ends = Ends::In(Zoned::named(Some(old)));
        let rule = rrule_to_rule(&text, ends).expect("rule is readable");
        assert_eq!(rule.until.as_deref(), Some(local), "{old}");
    }
}

#[test]
fn a_zoned_until_in_a_repeated_hour_takes_the_later_instant() {
    // 02:30 happens twice on 2026-10-25 in Berlin. The later instant keeps
    // an occurrence at either 02:30 inside the rule.
    assert_eq!(
        zoned("Europe/Berlin", "2026-10-25T02:30:00"),
        "FREQ=WEEKLY;UNTIL=20261025T013000Z"
    );
}

#[test]
fn a_zoned_until_in_a_skipped_hour_moves_forward() {
    // 02:30 does not exist on 2026-03-29 in Berlin. RFC 5545 §3.3.5 reads it
    // with the offset before the gap, which is 03:30 CEST.
    assert_eq!(
        zoned("Europe/Berlin", "2026-03-29T02:30:00"),
        "FREQ=WEEKLY;UNTIL=20260329T013000Z"
    );
}

#[test]
fn a_zone_that_has_no_iana_name_keeps_the_local_until() {
    assert_eq!(
        zoned("Custom Zone", "2026-08-06T23:59:59"),
        "FREQ=WEEKLY;UNTIL=20260806T235959"
    );
    assert_eq!(
        rule_to_rrule(
            &weekly_until("2026-08-06T23:59:59"),
            Ends::In(Zoned::named(None)),
            false,
        )
        .as_deref(),
        Some("FREQ=WEEKLY;UNTIL=20260806T235959")
    );
}

#[test]
fn a_utc_until_with_no_vtimezone_is_read_with_the_iana_zone() {
    let rule = rrule_to_rule(
        "FREQ=WEEKLY;UNTIL=20260806T215959Z",
        Ends::In(Zoned::named(Some("Europe/Berlin"))),
    )
    .expect("rule reads");
    assert_eq!(rule.until.as_deref(), Some("2026-08-06T23:59:59"));
}

#[test]
fn an_exported_zoned_event_has_a_utc_until_and_reads_back_the_same() {
    let mut event = CalendarEvent::default();
    event.uid = Some("until-utc-1".to_owned());
    event.title = Some("Weekly sync".to_owned());
    event.start = Some("2026-07-02T10:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.recurrence_rule = Some(weekly_until("2026-08-06T23:59:59"));

    let ics = event_to_ical(&event);
    assert!(
        ics.contains("RRULE:FREQ=WEEKLY;UNTIL=20260806T215959Z"),
        "{ics}"
    );

    let back = ical_to_event(&ics).expect("parses");
    assert_eq!(
        back.recurrence_rule.and_then(|rule| rule.until).as_deref(),
        Some("2026-08-06T23:59:59")
    );
}

#[test]
fn an_all_day_series_with_a_date_time_until_stays_all_day_on_round_trip() {
    // Evolution's iTIP writer can emit a DATE DTSTART with a UTC DATE-TIME UNTIL
    // (against RFC 5545 §3.3.10). libical expands such a rule by the date of
    // UNTIL alone, independent of TZ or default time zone:
    //   20261209T230000Z -> 20261207, 20261208, 20261209 (same as UNTIL=20261209)
    //   20261210T050000Z -> 20261207..=20261210 (same as UNTIL=20261210)
    //   20261209T235959  -> 20261207, 20261208, 20261209 (same as UNTIL=20261209)
    for (wire_until, expected_jmap_until, expected_ical_until) in [
        ("20261209T230000Z", "2026-12-09T00:00:00", "20261209"),
        ("20261209T000000Z", "2026-12-09T00:00:00", "20261209"),
        ("20261210T050000Z", "2026-12-10T00:00:00", "20261210"),
        ("20261209T235959", "2026-12-09T00:00:00", "20261209"),
        ("20261209t230000z", "2026-12-09T00:00:00", "20261209"),
        ("20261210", "2026-12-10T00:00:00", "20261210"),
    ] {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
             BEGIN:VEVENT\r\nUID:allday-until-{wire_until}\r\n\
             DTSTAMP:20261201T000000Z\r\n\
             DTSTART;VALUE=DATE:20261207\r\n\
             DTEND;VALUE=DATE:20261208\r\n\
             SUMMARY:Offsite\r\n\
             RRULE:FREQ=DAILY;UNTIL={wire_until}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let event = ical_to_event(&ics).expect("parses");
        assert_eq!(event.show_without_time, Some(true), "{wire_until}");
        assert_eq!(event.time_zone, None, "{wire_until}");
        assert_eq!(
            event
                .recurrence_rule
                .as_ref()
                .and_then(|rule| rule.until.as_deref()),
            Some(expected_jmap_until),
            "{wire_until}"
        );

        let out = event_to_ical(&event);
        assert!(
            out.contains("DTSTART;VALUE=DATE:20261207\r\n"),
            "{wire_until}: {out}"
        );
        assert!(out.contains("DURATION:P1D\r\n"), "{wire_until}: {out}");
        assert!(
            out.contains(&format!("RRULE:FREQ=DAILY;UNTIL={expected_ical_until}\r\n")),
            "{wire_until}: {out}"
        );
        assert_eq!(ical_to_event(&out).expect("round-trip parses"), event);
    }
}

#[test]
fn an_all_day_series_with_vtimezone_and_override_stays_all_day() {
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
               BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n\
               BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\n\
               TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\n\
               END:STANDARD\r\nEND:VTIMEZONE\r\n\
               BEGIN:VEVENT\r\nUID:allday-override\r\n\
               DTSTAMP:20261201T000000Z\r\n\
               DTSTART;VALUE=DATE:20261207\r\nDTEND;VALUE=DATE:20261208\r\n\
               SUMMARY:Conference\r\n\
               RRULE:FREQ=DAILY;UNTIL=20261209T230000Z\r\n\
               END:VEVENT\r\n\
               BEGIN:VEVENT\r\nUID:allday-override\r\n\
               DTSTAMP:20261201T000000Z\r\n\
               RECURRENCE-ID;VALUE=DATE:20261208\r\n\
               DTSTART;VALUE=DATE:20261208\r\nDTEND;VALUE=DATE:20261209\r\n\
               SUMMARY:Keynote day\r\n\
               END:VEVENT\r\nEND:VCALENDAR\r\n";

    let event = ical_to_event(ics).expect("parses");
    assert_eq!(event.show_without_time, Some(true));
    assert_eq!(
        event
            .recurrence_rule
            .as_ref()
            .and_then(|rule| rule.until.as_deref()),
        Some("2026-12-09T00:00:00")
    );

    let out = event_to_ical(&event);
    assert!(out.contains("DTSTART;VALUE=DATE:20261207\r\n"), "{out}");
    assert!(out.contains("RRULE:FREQ=DAILY;UNTIL=20261209\r\n"), "{out}");
    assert!(
        out.contains("RECURRENCE-ID;VALUE=DATE:20261208\r\n"),
        "{out}"
    );
}

#[test]
fn an_all_day_series_keeps_a_malformed_until_unwritable() {
    for bad_until in ["whenever", "20260230T230000Z", "20261209T990000Z"] {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
             BEGIN:VEVENT\r\nUID:allday-bad\r\nDTSTAMP:20261201T000000Z\r\n\
             DTSTART;VALUE=DATE:20261207\r\nDTEND;VALUE=DATE:20261208\r\n\
             RRULE:FREQ=DAILY;UNTIL={bad_until}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let event = ical_to_event(&ics).expect("parses");
        let rule = event.recurrence_rule.as_ref().expect("rule preserved");
        assert!(!maps_recurrence_rule(rule), "{bad_until}: {rule:?}");
        let out = event_to_ical(&event);
        assert!(!out.contains("RRULE:"), "{bad_until}: {out}");
    }
}
