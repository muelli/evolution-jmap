// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An override at a time that the rule does not give is an additional occurrence.

use jmap_ical::event::rule_has_occurrence;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn series(rule: &Value) -> CalendarEvent {
    let event = json!({"start": "2026-03-02T09:00:00", "timeZone": "Europe/Berlin",
        "duration": "PT1H", "recurrenceRule": rule});
    serde_json::from_value(event).unwrap()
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
