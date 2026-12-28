// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The end of a rule stays in UTC when nothing says how to convert it to the
//! time zone of the event. The rule must still be in the written text.

use jmap_ical::{event_to_ical, ical_to_event, maps_recurrence_rule};

#[test]
fn a_rule_with_an_end_that_cannot_convert_is_written_as_it_was_read() {
    for rule in [
        "RRULE:FREQ=WEEKLY;UNTIL=20260331T120000Z",
        "RRULE:FREQ=DAILY;UNTIL=20260331T235959Z;INTERVAL=2;BYDAY=MO,TU",
    ] {
        let text = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:E1\r\n\
             DTSTART;TZID=Office Time:20260115T100000\r\n{rule}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let event = ical_to_event(&text).unwrap();
        let written = event_to_ical(&event);
        assert!(written.contains(&format!("{rule}\r\n")), "{written}");
        assert_eq!(ical_to_event(&written).unwrap(), event);

        // JSCalendar has no UTC form for the end, so a save still refuses it.
        assert!(!maps_recurrence_rule(
            event.recurrence_rule.as_ref().unwrap()
        ));
    }
}

#[test]
fn a_rule_with_an_unreadable_end_is_left_out() {
    for until in [
        "whenever",
        "Z",
        "2026-13-31T12:00:00Z",
        "2026-03-31T12:00:00ZZ",
        "20260331T1200:00Z",
        "20260331T120000Z",
    ] {
        let mut event = ical_to_event(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:E1\r\n\
             DTSTART:20260115T100000\r\nRRULE:FREQ=WEEKLY\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        event.recurrence_rule.as_mut().unwrap().until = Some(until.to_owned());
        let written = event_to_ical(&event);
        assert!(!written.contains("RRULE"), "{until}: {written}");
    }
}

#[test]
fn an_end_in_utc_does_not_save_a_rule_that_is_wrong_elsewhere() {
    let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:E1\r\n\
                DTSTART;TZID=Office Time:20260115T100000\r\n\
                RRULE:FREQ=WEEKLY;UNTIL=20260331T120000Z\r\n\
                END:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = ical_to_event(text).unwrap();
    let mut no_interval = event.clone();
    no_interval.recurrence_rule.as_mut().unwrap().interval = Some(0);
    let mut no_count = event.clone();
    no_count.recurrence_rule.as_mut().unwrap().count = Some(0);
    let mut no_frequency = event;
    no_frequency.recurrence_rule.as_mut().unwrap().frequency = String::new();
    for event in [no_interval, no_count, no_frequency] {
        let written = event_to_ical(&event);
        assert!(!written.contains("RRULE"), "{written}");
    }
}

#[test]
fn a_malformed_end_in_utc_is_not_repaired() {
    for start in ["", "DTSTART;TZID=Office Time:20260115T100000\r\n"] {
        let text = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:E1\r\n{start}\
             RRULE:FREQ=WEEKLY;UNTIL=20260331T1200:00Z\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let written = event_to_ical(&ical_to_event(&text).unwrap());
        assert!(!written.contains("RRULE"), "{written}");
    }
}
