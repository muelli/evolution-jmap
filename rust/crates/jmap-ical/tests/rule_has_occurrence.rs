// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An override at a time that the rule does not give is an additional occurrence.

use jmap_ical::event::{RuleOccurrences, last_start_off_rule, starts_off_rule};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn series(rule: &Value) -> CalendarEvent {
    let event = json!({"start": "2026-03-02T09:00:00", "timeZone": "Europe/Berlin",
        "duration": "PT1H", "recurrenceRule": rule});
    serde_json::from_value(event).unwrap()
}

fn rule_has_occurrence(event: &CalendarEvent, id: &str) -> bool {
    RuleOccurrences::of(event).contains(id)
}

#[test]
fn a_rule_gives_only_its_own_times() {
    let monday = json!([{"@type": "NDay", "day": "mo"}]);
    let monthly = json!([{"@type": "NDay", "day": "mo", "nthOfPeriod": 1}]);
    for (rule, given, other) in [
        // The clocks change on 29 March. The local time stays.
        (
            json!({"frequency": "daily"}),
            "2026-04-01T09:00:00",
            "2026-04-01T10:00:00",
        ),
        (
            json!({"frequency": "daily", "count": 3}),
            "2026-03-04T09:00:00",
            "2026-03-05T09:00:00",
        ),
        (
            json!({"frequency": "daily", "until": "2026-03-04T09:00:00"}),
            "2026-03-04T09:00:00",
            "2026-03-05T09:00:00",
        ),
        (
            json!({"frequency": "daily", "interval": 2}),
            "2026-03-04T09:00:00",
            "2026-03-05T09:00:00",
        ),
        (
            json!({"frequency": "weekly", "byDay": monday}),
            "2036-03-03T09:00:00",
            "2036-03-04T09:00:00",
        ),
        (
            json!({"frequency": "monthly", "byDay": monthly}),
            "2026-04-06T09:00:00",
            "2026-04-13T09:00:00",
        ),
        (
            json!({"frequency": "hourly"}),
            "2026-03-20T17:00:00",
            "2026-03-20T17:30:00",
        ),
    ] {
        let event = series(&rule);
        assert!(rule_has_occurrence(&event, given), "{rule} {given}");
        assert!(!rule_has_occurrence(&event, other), "{rule} {other}");
    }
}

#[test]
fn a_whole_day_rule_gives_the_start_of_the_day() {
    let mut event = series(&json!({"frequency": "daily", "until": "2026-03-06T00:00:00"}));
    event.start = Some("2026-03-02T00:00:00".into());
    event.time_zone = None;
    event.show_without_time = Some(true);
    assert!(rule_has_occurrence(&event, "2026-03-06T00:00:00"));
    assert!(!rule_has_occurrence(&event, "2026-03-07T00:00:00"));
}

#[test]
fn an_unreadable_or_very_long_rule_gives_nothing() {
    let id = "2026-03-10T09:00:00";
    for rule in [Value::Null, json!({"frequency": "secondly"})] {
        assert!(!rule_has_occurrence(&series(&rule), id), "{rule}");
    }
    let daily = series(&json!({"frequency": "daily"}));
    assert!(!rule_has_occurrence(&daily, "soon"));
    assert!(!rule_has_occurrence(&daily, "2026-03-01T09:00:00"));
}

/// The start is on a Monday.
#[test]
fn a_count_includes_a_start_that_the_rule_does_not_give() {
    let tuesday = json!([{"@type": "NDay", "day": "tu"}]);
    let monday = json!([{"@type": "NDay", "day": "mo"}]);
    for (rule, last) in [
        (
            json!({"frequency": "weekly", "byDay": tuesday, "count": 1}),
            Some("2026-03-02T09:00:00"),
        ),
        (
            json!({"frequency": "weekly", "byDay": tuesday, "count": 4}),
            Some("2026-03-17T09:00:00"),
        ),
        (
            json!({"frequency": "monthly", "byMonthDay": [31], "count": 3}),
            Some("2026-05-31T09:00:00"),
        ),
        (
            json!({"frequency": "daily", "byHour": [8, 10], "count": 3}),
            Some("2026-03-03T08:00:00"),
        ),
        (
            json!({"frequency": "weekly", "byDay": monday, "count": 4}),
            None,
        ),
        (json!({"frequency": "weekly", "count": 4}), None),
        (json!({"frequency": "weekly", "byDay": tuesday}), None),
        // The rule gives no day at all, or too many.
        (
            json!({"frequency": "yearly", "byMonth": ["2"], "byMonthDay": [30], "count": 3}),
            None,
        ),
        (
            json!({"frequency": "weekly", "byDay": tuesday, "count": 200_000}),
            None,
        ),
    ] {
        let event = series(&rule);
        assert_eq!(last_start_off_rule(&event).as_deref(), last, "{rule}");
        if let Some(last) = last {
            let has_last = rule_has_occurrence(&event, last);
            assert_eq!(has_last, rule["count"] != json!(1), "{rule}");
        }
    }
    let rule = json!({"frequency": "weekly", "byDay": tuesday, "count": 4});
    assert!(!rule_has_occurrence(&series(&rule), "2026-03-24T09:00:00"));
    assert!(starts_off_rule(&series(&rule)));
}

/// A sender can write such a rule. Its first year has 31 million times, and one read of it took
/// 1.4 GB of memory.
#[test]
fn a_rule_with_too_many_times_in_one_day_is_not_read() {
    let numbers = |count: u32| (0..count).collect::<Vec<_>>();
    let seconds: Vec<_> = (1..60).collect();
    let all = json!({"frequency": "yearly", "count": 5, "byMonth": ["3"], "byMonthDay": [2],
        "byHour": numbers(24), "byMinute": numbers(60), "bySecond": seconds});
    let positions = json!({"frequency": "yearly", "count": 5, "byDay": [{"day": "tu"}],
        "bySetPosition": vec![1; 1000]});
    for rule in [all, positions] {
        let event = series(&rule);
        assert!(!starts_off_rule(&event), "{rule}");
        assert_eq!(last_start_off_rule(&event), None, "{rule}");
        assert!(!rule_has_occurrence(&event, "2026-03-02T09:00:01"));
    }
    // Four times in each hour of a day.
    let rule = json!({"frequency": "daily", "count": 3, "byHour": numbers(24),
        "byMinute": [5, 20, 35, 50]});
    let last = last_start_off_rule(&series(&rule));
    assert_eq!(last.as_deref(), Some("2026-03-02T09:20:00"));
}
