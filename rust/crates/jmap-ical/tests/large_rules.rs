// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A rule with too many occurrences stops EDS, so the text for EDS leaves it out.

use jmap_ical::event::maps_recurrence;
use jmap_ical::rule_cost::has_large_rule;
use jmap_ical::{defines_time_zone, event_to_ical};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

/// The numbers from 0 to `end`, without `end`.
fn all(end: u32) -> Value {
    (0..end).collect()
}

/// An event on Friday 2026-01-02 at 09:00 with the members `rule` of a recurrence rule.
fn event(rule: &Value) -> CalendarEvent {
    serde_json::from_value(json!({"start": "2026-01-02T09:00:00", "duration": "PT1H",
        "timeZone": "Europe/Berlin", "recurrenceRule": rule}))
    .unwrap()
}

#[track_caller]
fn assert_shown(is_shown: bool, rules: impl IntoIterator<Item = Value>) {
    for rule in rules {
        let event = event(&rule);
        assert_eq!(event_to_ical(&event).contains("RRULE"), is_shown, "{rule}");
        assert_eq!(maps_recurrence(&event), is_shown, "{rule}");
    }
}

#[test]
fn a_usual_rule_stays() {
    let weekdays =
        json!([{"day": "mo"}, {"day": "tu"}, {"day": "we"}, {"day": "th"}, {"day": "fr"}]);
    assert_shown(
        true,
        [
            json!({"frequency": "yearly"}),
            json!({"frequency": "weekly", "byDay": weekdays, "count": 5_000}),
            json!({"frequency": "daily", "count": 200_000}),
            json!({"frequency": "daily", "byHour": [8, 12, 18], "byMinute": [0, 30]}),
            json!({"frequency": "daily", "byHour": all(24)}),
            json!({"frequency": "daily", "byHour": all(24), "byMinute": [0, 15, 30, 45], "count": 200}),
            json!({"frequency": "yearly", "byMonth": ["2"], "byMonthDay": [29]}),
            json!({"frequency": "hourly"}),
            json!({"frequency": "hourly", "byMinute": [0, 30]}),
            json!({"frequency": "hourly", "interval": 4, "until": "2100-01-01T00:00:00"}),
            json!({"frequency": "hourly", "byHour": [9, 10, 11], "byDay": weekdays, "count": 40}),
            json!({"frequency": "hourly", "byMinute": [0], "bySecond": [0], "until": "2030-01-01T00:00:00"}),
            json!({"frequency": "hourly", "byMinute": [0, 30], "bySecond": [15], "count": 5}),
            // The interval is longer than one week.
            json!({"frequency": "hourly", "interval": 200, "count": 5}),
            json!({"frequency": "minutely", "interval": 15, "count": 6}),
            json!({"frequency": "minutely", "until": "2026-01-02T18:00:00"}),
            // The example of RFC 5545 section 3.8.5.3.
            json!({"frequency": "minutely", "interval": 20, "byHour": [9, 10, 11, 12, 13, 14, 15, 16]}),
        ],
    );
}

#[test]
fn a_rule_with_too_many_occurrences_is_left_out() {
    assert_shown(
        false,
        [
            json!({"frequency": "secondly"}),
            json!({"frequency": "secondly", "count": 1}),
            json!({"frequency": "minutely"}),
            // This one goes on for 3,900 years.
            json!({"frequency": "minutely", "interval": 20_863, "count": 99_999}),
            json!({"frequency": "minutely", "count": 100, "bySecond": all(60)}),
            json!({"frequency": "minutely", "interval": 1_440, "byMinute": all(60)}),
            json!({"frequency": "hourly", "interval": 20_863, "byHour": all(24), "byMinute": all(60)}),
            json!({"frequency": "hourly", "count": 200_001}),
            json!({"frequency": "hourly", "byMinute": all(60), "bySecond": all(60)}),
            json!({"frequency": "daily", "count": 200_001}),
            json!({"frequency": "daily", "byHour": all(24), "byMinute": [0, 20, 40]}),
            json!({"frequency": "yearly", "byHour": all(24), "byMinute": all(60), "bySecond": all(60),
                "byMonth": ["2"], "byMonthDay": [30], "count": 1}),
        ],
    );
}

fn event_from(start: &str, rule: &Value) -> CalendarEvent {
    let mut event = event(rule);
    event.start = Some(start.to_owned());
    event
}

/// EDS makes each occurrence from the start on, also for a view of the present month.
#[test]
fn a_rule_with_many_occurrences_in_the_past_is_left_out() {
    let day_and_hours = json!({"frequency": "daily", "byHour": all(24)});
    let long_ago = json!({"frequency": "hourly", "until": "2027-01-01T00:00:00"});
    for (start, rule) in [
        ("1601-01-01T09:00:00", json!({"frequency": "hourly"})),
        ("1970-01-01T09:00:00", json!({"frequency": "hourly"})),
        ("1970-01-01T09:00:00", day_and_hours),
        ("1601-01-01T09:00:00", long_ago),
        ("0001-01-01T09:00:00", json!({"frequency": "daily"})),
    ] {
        assert!(
            !maps_recurrence(&event_from(start, &rule)),
            "{start} {rule}"
        );
    }
    // These name each day, or nearly each day, of 2,035 years.
    let days = ["mo", "tu", "we", "th", "fr", "sa", "su"].map(|day| json!({"day": day}));
    let dates: Vec<u32> = (1..=31).collect();
    let weeks: Vec<u32> = (1..=53).collect();
    let year_days: Vec<u32> = (1..=366).collect();
    for rule in [
        json!({"frequency": "weekly", "byDay": days}),
        json!({"frequency": "monthly", "byDay": days}),
        json!({"frequency": "monthly", "byMonthDay": dates}),
        json!({"frequency": "yearly", "byDay": days}),
        json!({"frequency": "yearly", "byMonthDay": dates}),
        json!({"frequency": "yearly", "byMonth": ["1", "2", "3", "4", "5"], "byMonthDay": dates}),
        json!({"frequency": "yearly", "byYearDay": year_days}),
        json!({"frequency": "yearly", "byWeekNo": weeks, "byDay": days}),
    ] {
        let event = event_from("0001-01-01T09:00:00", &rule);
        assert!(!maps_recurrence(&event), "{rule}");
    }
}

#[test]
fn a_usual_rule_with_an_old_start_stays() {
    let weekdays = json!([{"day": "mo"}, {"day": "we"}]);
    for (start, rule) in [
        ("2015-06-01T09:00:00", json!({"frequency": "hourly"})),
        ("1970-01-01T09:00:00", json!({"frequency": "daily"})),
        (
            "1970-01-01T09:00:00",
            json!({"frequency": "daily", "byHour": [8, 12, 18]}),
        ),
        // Some programs give a birthday with no year such a start.
        ("0001-05-03T00:00:00", json!({"frequency": "yearly"})),
        (
            "0001-05-03T00:00:00",
            json!({"frequency": "yearly", "byMonth": ["5"], "byMonthDay": [3]}),
        ),
        (
            "0001-05-03T00:00:00",
            json!({"frequency": "monthly", "byMonthDay": [3, -1]}),
        ),
        (
            "0001-05-03T00:00:00",
            json!({"frequency": "weekly", "interval": 2, "byDay": weekdays}),
        ),
        (
            "1601-01-01T09:00:00",
            json!({"frequency": "hourly", "until": "1602-01-01T00:00:00"}),
        ),
        (
            "0001-05-03T00:00:00",
            json!({"frequency": "yearly", "byYearDay": [1, 100]}),
        ),
    ] {
        assert!(maps_recurrence(&event_from(start, &rule)), "{start} {rule}");
    }
}

/// Some programs write each change of the clock from the year 1 on.
#[test]
fn a_change_of_the_clock_with_an_old_start_stays() {
    for start in ["0001-01-01T02:00:00", "1601-10-28T03:00:00"] {
        let last_sunday = json!({"frequency": "yearly", "byMonth": ["10"],
            "byDay": [{"day": "su", "nthOfPeriod": -1}]});
        let each_sunday = json!({"frequency": "yearly", "byMonth": ["10"],
            "byDay": [{"day": "su"}], "byMonthDay": [25, 26, 27, 28, 29, 30, 31]});
        for rule in [last_sunday, each_sunday] {
            assert!(maps_recurrence(&event_from(start, &rule)), "{start} {rule}");
            let observance = json!({"start": start, "offsetFrom": "+0200", "offsetTo": "+0100",
                "recurrenceRules": [rule]});
            let mut event = event(&json!({"frequency": "daily"}));
            event.time_zones =
                serde_json::from_value(json!({"/Own": {"tzId": "Own", "standard": [observance]}}))
                    .unwrap();
            assert!(defines_time_zone(&event, "/Own"), "{start} {rule}");
        }
    }
}

/// The reader looks at each hour, minute or second until it finds the next occurrence.
#[test]
fn a_rule_with_a_long_search_for_the_next_occurrence_is_left_out() {
    assert_shown(
        false,
        [
            json!({"frequency": "minutely", "byMonth": ["2"], "byMonthDay": [30], "count": 1}),
            json!({"frequency": "hourly", "byYearDay": [366], "byMonth": ["1"]}),
            json!({"frequency": "minutely", "byHour": [9], "byMinute": [0]}),
            // From 09:00, no step of two minutes gives an odd minute.
            json!({"frequency": "minutely", "interval": 2, "byMinute": [1], "count": 1}),
            json!({"frequency": "hourly", "interval": 24, "byHour": [5], "count": 1}),
        ],
    );
}

/// The first rule of each pair is the largest one that stays, or near to it.
#[test]
fn each_limit_has_its_own_rule() {
    let weekdays = ["mo", "tu", "we", "th", "fr", "sa", "su"].map(|day| json!({"day": day}));
    for (shown, left_out) in [
        // The occurrences.
        (
            json!({"frequency": "daily", "count": 200_000}),
            json!({"frequency": "daily", "count": 200_001}),
        ),
        // The times in one day.
        (
            json!({"frequency": "daily", "byHour": all(10), "byMinute": all(10), "count": 9}),
            json!({"frequency": "daily", "byHour": all(4), "byMinute": all(26), "count": 9}),
        ),
        // The steps of a rule with a count and of one with no end.
        (
            json!({"frequency": "minutely", "byHour": [9], "count": 41_000}),
            json!({"frequency": "minutely", "byHour": [9], "count": 42_000}),
        ),
        (
            json!({"frequency": "minutely", "interval": 6, "byHour": [9]}),
            json!({"frequency": "minutely", "interval": 5, "byHour": [9]}),
        ),
        // The years of a rule with a count.
        (
            json!({"frequency": "hourly", "interval": 168, "count": 1_043}),
            json!({"frequency": "hourly", "interval": 168, "count": 1_045}),
        ),
        // The minutes of each hour are occurrences, but no steps.
        (
            json!({"frequency": "hourly", "byMinute": all(60), "count": 200_000}),
            json!({"frequency": "hourly", "byMinute": all(60), "count": 200_001}),
        ),
        (
            json!({"frequency": "hourly", "byMinute": [0, 30]}),
            json!({"frequency": "hourly", "byMinute": [0, 20, 40]}),
        ),
        // The hours of a rule by the hour with an interval.
        (
            json!({"frequency": "hourly", "interval": 24, "byHour": [9]}),
            json!({"frequency": "hourly", "interval": 25, "byHour": [9]}),
        ),
        // The seconds, and each list with all its values.
        (
            json!({"frequency": "hourly", "bySecond": [5], "byDay": weekdays, "byHour": all(24), "count": 9}),
            json!({"frequency": "hourly", "bySecond": [5, 6], "count": 9}),
        ),
    ] {
        assert_shown(true, [shown]);
        assert_shown(false, [left_out]);
    }
}

#[test]
fn a_rule_by_the_hour_names_no_dates() {
    for part in [
        json!({"byMonth": ["1"]}),
        json!({"byMonthDay": [2]}),
        json!({"byYearDay": [2]}),
        json!({"byHour": [9], "bySetPosition": [1]}),
    ] {
        let mut rule = json!({"frequency": "hourly", "count": 5});
        let part = part.as_object().unwrap().clone();
        rule.as_object_mut().unwrap().extend(part);
        assert_shown(false, [rule]);
    }
}

/// The check itself must also end, so it does not read a list with many equal values.
#[test]
fn a_list_with_many_equal_values_is_left_out() {
    let days = vec![json!({"day": "fr"}); 200_000];
    assert_shown(
        false,
        [
            json!({"frequency": "minutely", "byHour": vec![9; 200_000], "count": 5}),
            json!({"frequency": "minutely", "byMinute": vec![0; 200_000], "count": 5}),
            json!({"frequency": "minutely", "bySecond": vec![0; 200_000], "count": 5}),
            json!({"frequency": "minutely", "byDay": days, "count": 5}),
        ],
    );
}

/// The weekday decides which steps the rule selects.
#[test]
fn the_steps_of_a_week_start_at_the_weekday_of_the_event() {
    let weekly =
        |day: &str| json!({"frequency": "hourly", "interval": 168, "byDay": [{"day": day}]});
    assert_shown(true, [weekly("fr")]);
    assert_shown(false, ["mo", "tu", "we", "th", "sa", "su"].map(weekly));
}

/// EDS reads the time zone that an event defines itself from its first year on.
#[test]
fn a_time_zone_with_too_many_changes_is_left_out() {
    for (frequency, is_shown) in [("yearly", true), ("minutely", false)] {
        let observance = json!({"start": "2020-01-01T00:00:00", "offsetFrom": "+0100",
            "offsetTo": "+0200", "recurrenceRules": [{"frequency": frequency}]});
        let mut event = event(&json!({"frequency": "daily"}));
        event.time_zones =
            serde_json::from_value(json!({"/Own": {"tzId": "Own", "standard": [observance]}}))
                .unwrap();
        assert_eq!(defines_time_zone(&event, "/Own"), is_shown, "{frequency}");
    }
}

/// The lines are as libical writes them, also with a folded one.
#[test]
fn a_text_of_an_older_version_shows_that_its_rule_is_too_large() {
    let folded = "FREQ=DAILY;COUNT=2000000000;BYHOUR=0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,1\r\n 5,16";
    for (start, rule, is_large) in [
        (";TZID=Europe/Berlin:20260102T090000", "FREQ=SECONDLY", true),
        (";VALUE=DATE:20260102", "FREQ=DAILY;COUNT=2000000000", true),
        (":20260102T090000Z", folded, true),
        (
            ":20260102T090000Z",
            "FREQ=MINUTELY;UNTIL=20260102T180000Z",
            false,
        ),
        (
            ":20260102T090000Z",
            "FREQ=MINUTELY;UNTIL=20360102T180000Z",
            true,
        ),
        (";VALUE=DATE:20260102", "FREQ=YEARLY", false),
    ] {
        let text =
            format!("BEGIN:VEVENT\r\nUID:A\r\nDTSTART{start}\r\nRRULE:{rule}\r\nEND:VEVENT\r\n");
        assert_eq!(has_large_rule(&text), is_large, "{text}");
    }
    let text = "BEGIN:VEVENT\r\nDTSTART:20260102T090000Z\r\nSUMMARY:RRULE:FREQ=SECONDLY\r\n";
    assert!(!has_large_rule(text));
}
