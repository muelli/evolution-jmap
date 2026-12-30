// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! EDS writes the start of the last occurrence into a rule with a `COUNT`, in UTC.

use jmap_ical::last_counted_start;

fn series(start: &str, rule: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID:20260103T090000Z\r\n\
         RRULE;X-EVOLUTION-ENDDATE=20200101T000000Z:FREQ=DAILY;COUNT=2\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:a\r\nDTSTART{start}\r\nRRULE{rule}:FREQ=DAILY;COUNT=5\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[test]
fn the_date_of_the_last_occurrence_is_a_time_of_the_series() {
    let rule = ";X-EVOLUTION-ENDDATE=20260710T220000Z";
    for (start, expected) in [
        (":20260706T220000Z", "2026-07-10T22:00:00"),
        (":20260706T220000", "2026-07-10T22:00:00"),
        // The same moment is the next day in Berlin.
        (";TZID=Europe/Berlin:20260707T000000", "2026-07-11T00:00:00"),
        (";VALUE=DATE:20260706", "2026-07-10T00:00:00"),
    ] {
        let last = last_counted_start(&series(start, rule));
        assert_eq!(last.as_deref(), Some(expected), "{start}");
    }
}

#[test]
fn a_rule_with_no_date_or_a_date_in_an_unknown_zone_has_no_last_occurrence() {
    let rule = ";X-EVOLUTION-ENDDATE=20260710T220000Z";
    for (start, rule) in [
        (":20260706T220000Z", ""),
        (":20260706T220000Z", ";X-EVOLUTION-ENDDATE=soon"),
        (";TZID=Nowhere:20260707T000000", rule),
    ] {
        let last = last_counted_start(&series(start, rule));
        assert_eq!(last, None, "{start} {rule}");
    }
    assert_eq!(last_counted_start("no calendar"), None);
}
