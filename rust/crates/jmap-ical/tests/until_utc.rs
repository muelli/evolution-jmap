// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `UNTIL` of a zoned event is a UTC instant (RFC 5545 §3.3.10).
//!
//! The drawing side has only the IANA name of the zone. The reading side uses
//! the `VTIMEZONE` of the document first, then the IANA name.

use jmap_ical::event::{Ends, Zoned, rrule_to_rule, rule_to_rrule};
use jmap_ical::{event_to_ical, ical_to_event};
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
