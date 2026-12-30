// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user changes only the reminders or the categories of one occurrence.
//!
//! Stalwart 1.3.2 answers `updated` and does not store such a change, because it changes no
//! property that all users of the event share.

mod common;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict};
use jmap_proto::Id;
use serde_json::{Value, json};

const DAY: &str = "2026-12-11T10:00:00";
const NEXT_DAY: &str = "2026-12-12T10:00:00";

fn alert(before: &str) -> Value {
    let trigger = json!({"@type": "OffsetTrigger", "offset": before});
    json!({"@type": "Alert", "action": "display", "trigger": trigger})
}

/// A daily series with the category "work", the reminder "r1" and the `overrides`.
fn series(overrides: Value) -> (Fixture, Id) {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-12-10T10:00:00");
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    fixture.patch(
        &id,
        json!({
            "recurrenceRule": rule,
            "keywords": {"work": true},
            "alerts": {"r1": alert("-PT10M")},
            "recurrenceOverrides": overrides,
        }),
    );
    let state = fixture.server.state();
    state.lock().unwrap().drops_per_user_overrides = true;
    (fixture, id)
}

fn shown(fixture: &Fixture, id: &Id) -> String {
    let text = fixture.sync().load_component(id.as_str()).unwrap();
    text.icalendar.replace("\r\n ", "")
}

/// The text of the series with its other occurrences, and of an occurrence with no change on `DAY`.
fn with_occurrence(text: &str) -> (String, String) {
    let end = "END:VEVENT\r\n";
    let start = text.find("BEGIN:VEVENT").unwrap();
    let series_end = text.find(end).unwrap() + end.len();
    let lines = text[start..series_end].split_inclusive("\r\n");
    let own: String = lines
        .filter(|line| !line.starts_with("RRULE"))
        .map(|line| line.replace("20261210", "20261211"))
        .collect();
    let named = "BEGIN:VEVENT\r\nRECURRENCE-ID:20261211T100000Z\r\n";
    let own = own.replacen("BEGIN:VEVENT\r\n", named, 1);
    let rest = text[series_end..].trim_end_matches("END:VCALENDAR\r\n");
    let others = rest.split_inclusive(end);
    let others = others.filter(|other| !other.contains("RECURRENCE-ID:20261211"));
    let series = text[..series_end].to_owned() + &others.collect::<String>();
    (series, own)
}

/// Saves the occurrence that `edit` gives, and returns the overrides on the server.
/// The saved text must be what the server has.
fn save(fixture: &Fixture, id: &Id, edit: impl Fn(&str) -> String) -> Value {
    let before = shown(fixture, id);
    let (series, own) = with_occurrence(&before);
    let edited = format!("{series}{}END:VCALENDAR\r\n", edit(&own));
    let base = Base {
        icalendar: &before,
        on_conflict: OnConflict::Fail,
    };
    let saved = fixture
        .sync()
        .save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
        .unwrap();
    assert_eq!(saved.icalendar.replace("\r\n ", ""), shown(fixture, id));
    json!(fixture.event(id).recurrence_overrides)
}

fn with_category(own: &str) -> String {
    own.replace("CATEGORIES:work", "CATEGORIES:work,mine")
}

#[test]
fn a_new_category_of_one_occurrence_is_stored() {
    let (fixture, id) = series(Value::Null);
    let own = json!({"keywords": {"work": true, "mine": true}});
    assert_eq!(save(&fixture, &id, with_category), json!({DAY: own}));
}

#[test]
fn a_changed_reminder_of_one_occurrence_is_stored_beside_another_one() {
    let (fixture, id) = series(json!({NEXT_DAY: {"description": "Other"}}));
    let overrides = save(&fixture, &id, |own| own.replace("-PT10M", "-PT30M"));
    let offset = &overrides[DAY]["alerts"]["r1"]["trigger"]["offset"];
    assert_eq!(offset, "-PT30M", "{overrides}");
    assert_eq!(overrides[NEXT_DAY], json!({"description": "Other"}));
}

/// The occurrence gets the categories of the series again.
#[test]
fn a_category_that_the_user_takes_back_goes() {
    let own = json!({"keywords": {"work": true, "mine": true}});
    for overrides in [
        json!({DAY: own}),
        json!({DAY: own, NEXT_DAY: {"description": "Other"}}),
    ] {
        let has_other = overrides.get(NEXT_DAY).is_some();
        let (fixture, id) = series(overrides);
        let after = save(&fixture, &id, str::to_owned);
        let own = after.get(DAY).cloned().unwrap_or_else(|| json!({}));
        assert_eq!(own, json!({}), "{after}");
        assert_eq!(after.get(NEXT_DAY).is_some(), has_other, "{after}");
    }
}

/// The new text has no occurrence, so the save removes the override.
#[test]
fn an_override_that_the_user_removes_goes() {
    let own = json!({"alerts": {"r1": alert("-PT30M")}});
    for overrides in [
        json!({DAY: own}),
        json!({DAY: own, NEXT_DAY: {"description": "Other"}}),
    ] {
        let has_other = overrides.get(NEXT_DAY).is_some();
        let (fixture, id) = series(overrides);
        let after = save(&fixture, &id, |_| String::new());
        let own = after.get(DAY).cloned().unwrap_or_else(|| json!({}));
        assert_eq!(own, json!({}), "{after}");
        assert_eq!(after.get(NEXT_DAY).is_some(), has_other, "{after}");
    }
}

/// A server that stores the change gets one request, and no title in the occurrence.
#[test]
fn a_server_that_stores_the_change_gets_no_second_update() {
    let (fixture, id) = series(Value::Null);
    let state = fixture.server.state();
    state.lock().unwrap().drops_per_user_overrides = false;
    let updates = || {
        let calls = fixture.server.method_calls();
        calls
            .iter()
            .filter(|call| *call == "CalendarEvent/set")
            .count()
    };
    let before = updates();
    let own = json!({"keywords": {"work": true, "mine": true}});
    assert_eq!(save(&fixture, &id, with_category), json!({DAY: own}));
    assert_eq!(updates() - before, 1);
}
